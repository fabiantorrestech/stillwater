//! Evaluation: which items are in force right now, and what that means for
//! hosts entries, processes, windows and individual pages.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use jiff::{SignedDuration, Timestamp, Zoned};
use serde::{Deserialize, Serialize};

use crate::allowance::{AllowanceState, UsageLedger};
use crate::apps::{AppPattern, ProcInfo, WindowInfo};
use crate::item::{AppAction, BlockItem, ItemId, ItemKind, State};
use crate::web::{Page, WebPattern, domain_covers, keyword_matches};

/// A named website list shipped with Stillwater.
#[derive(Debug, Clone, Default)]
pub struct Preset {
    /// Plain domains (subdomains included), checked by suffix lookup so
    /// lists with tens of thousands of entries stay fast.
    pub domains: HashSet<String>,
    /// Anything more complex than a plain domain.
    pub patterns: Vec<WebPattern>,
    /// `kw:` lines: words matched in the address and title.
    pub keywords: Vec<String>,
    /// `include:` lines: other presets merged in by [`resolve_includes`].
    pub includes: Vec<String>,
}

impl Preset {
    pub fn from_lines(text: &str) -> Self {
        let mut p = Self::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            // Accept hosts-file format ("0.0.0.0 example.com") as well.
            let entry = line.split_whitespace().last().unwrap_or("");
            if entry.is_empty() || entry == "0.0.0.0" || entry == "localhost" {
                continue;
            }
            if let Some(k) = entry.strip_prefix("kw:") {
                if k.chars().count() >= crate::web::MIN_KEYWORD_LEN {
                    p.keywords.push(k.to_lowercase());
                }
                continue;
            }
            if let Some(name) = entry.strip_prefix("include:") {
                p.includes.push(name.to_owned());
                continue;
            }
            if let Ok(pat) = WebPattern::parse(entry) {
                match pat.whole_domain() {
                    Some(d) => {
                        p.domains.insert(d.to_owned());
                    }
                    None => p.patterns.push(pat),
                }
            }
        }
        p
    }

    pub fn matches(&self, page: &Page) -> bool {
        let host = page.host();
        let mut h = host.as_str();
        loop {
            if self.domains.contains(h) {
                return true;
            }
            match h.split_once('.') {
                Some((_, rest)) if rest.contains('.') => h = rest,
                _ => break,
            }
        }
        self.patterns.iter().any(|p| p.matches(page))
            || self.keywords.iter().any(|k| keyword_matches(k, page))
    }

    /// Entries in total (for display).
    pub fn len(&self) -> usize {
        self.domains.len() + self.patterns.len() + self.keywords.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Merge `include:` presets into the presets that name them (one level:
/// an included preset's own includes are not followed).
pub fn resolve_includes(lib: &mut PresetLibrary) {
    let names: Vec<String> = lib.keys().cloned().collect();
    for name in names {
        let includes = lib
            .get(&name)
            .map(|p| p.includes.clone())
            .unwrap_or_default();
        for inc in includes {
            if inc == name {
                continue;
            }
            let Some(other) = lib.get(&inc).cloned() else {
                continue;
            };
            if let Some(p) = lib.get_mut(&name) {
                p.domains.extend(other.domains);
                p.patterns.extend(other.patterns);
                p.keywords.extend(other.keywords);
            }
        }
    }
}

pub type PresetLibrary = BTreeMap<String, Preset>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ItemStatus {
    Disabled,
    Finished,
    Paused {
        until: Timestamp,
    },
    /// Outside its schedule; becomes active in this many minutes (within a week).
    Scheduled {
        starts_in_minutes: Option<usize>,
    },
    /// In force but within its allowance: usage is being counted.
    /// `remaining_secs`: allowance left, or time left in an open prompt
    /// session if that ends sooner (for an unlimited allowance, always the
    /// session's time left).
    Allowed {
        remaining_secs: u64,
    },
    /// In force, but its allowance is unlimited and it has no gentle
    /// prompt: nothing is blocked or counted.
    Unlimited,
    /// Blocking now. `until` is when it stops, if known.
    Blocking {
        until: Option<Timestamp>,
    },
    /// In force behind a gentle prompt: blocked until you pass the prompt.
    /// `remaining_secs`: allowance left, if the item has a time allowance
    /// (`None` for an unlimited one).
    Gated {
        remaining_secs: Option<u64>,
        /// Passes left today, if the prompt limits them.
        #[serde(default)]
        sessions_left: Option<u32>,
        /// When the prompt's wait started, if it has.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait_started: Option<Timestamp>,
    },
    /// Not in force on the network the computer is on (see
    /// [`crate::place`]).
    Elsewhere,
}

impl ItemStatus {
    /// Fully blocking (hosts file, network rules).
    pub fn is_blocking(&self) -> bool {
        matches!(self, Self::Blocking { .. })
    }

    /// Blocked apps are closed (a prompt cannot be shown inside an app;
    /// open a session from Stillwater instead).
    pub fn blocks_apps(&self) -> bool {
        matches!(self, Self::Blocking { .. } | Self::Gated { .. })
    }
}

/// The result of evaluating the whole state at one instant.
#[derive(Debug, Clone, Default)]
pub struct Evaluation {
    pub status: BTreeMap<ItemId, ItemStatus>,
}

pub fn item_status(item: &BlockItem, usage: &UsageLedger, now: &Zoned) -> ItemStatus {
    let ts = now.timestamp();
    if !item.enabled {
        return ItemStatus::Disabled;
    }
    if item.is_finished(ts) {
        return ItemStatus::Finished;
    }
    if let Some(p) = item.paused_until
        && ts < p
        && item.pause_from.is_none_or(|f| f <= ts)
    {
        return ItemStatus::Paused { until: p };
    }
    if !item.schedule.is_active(now) {
        return ItemStatus::Scheduled {
            starts_in_minutes: item.schedule.minutes_until_active(now),
        };
    }
    let session = usage.session_left(item.id, ts);
    let sessions_left = item.prompt.as_ref().filter(|p| p.per_day > 0).map(|p| {
        p.per_day
            .saturating_sub(usage.sessions_started(item.id, now.date()))
    });
    if session.is_none() && sessions_left == Some(0) {
        // No passes left today.
        return ItemStatus::Blocking {
            until: item.ends_at,
        };
    }
    // Cooling down after the last session.
    if session.is_none()
        && let Some(p) = &item.prompt
        && p.cooldown_secs > 0
        && let Some(ended) = usage.session_ended(item.id, ts)
        && let Ok(until) = ended.checked_add(SignedDuration::from_secs(i64::from(p.cooldown_secs)))
        && ts < until
        && item.allowance != crate::allowance::Allowance::None
    {
        return ItemStatus::Blocking {
            until: Some(item.ends_at.map_or(until, |e| e.min(until))),
        };
    }
    let wait_started = usage.prompt_opened.get(&item.id).copied();
    match usage.state(item.id, &item.allowance, now) {
        AllowanceState::Remaining { secs } => match (&item.prompt, session) {
            (None, _) => ItemStatus::Allowed {
                remaining_secs: secs,
            },
            (Some(_), Some(s)) => ItemStatus::Allowed {
                remaining_secs: s.min(secs),
            },
            (Some(_), None) => ItemStatus::Gated {
                remaining_secs: Some(secs),
                sessions_left,
                wait_started,
            },
        },
        // No budget: without a prompt nothing is blocked; with one, every
        // visit goes through it and lasts as long as the session.
        AllowanceState::Unlimited => match (&item.prompt, session) {
            (None, _) => ItemStatus::Unlimited,
            (Some(_), Some(s)) => ItemStatus::Allowed { remaining_secs: s },
            (Some(_), None) => ItemStatus::Gated {
                remaining_secs: None,
                sessions_left,
                wait_started,
            },
        },
        // Blocked the whole time: a prompt does not let anyone in.
        AllowanceState::NoAllowance => ItemStatus::Blocking {
            until: item.ends_at,
        },
        AllowanceState::Exhausted { until } => ItemStatus::Blocking {
            until: match (until, item.ends_at) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        },
    }
}

pub fn evaluate(state: &State, usage: &UsageLedger, now: &Zoned) -> Evaluation {
    Evaluation {
        status: state
            .items
            .iter()
            .map(|i| (i.id, item_status(i, usage, now)))
            .collect(),
    }
}

/// Is `page` one that Stillwater never blocks (browser pages, the new tab)?
pub fn is_exempt(page: &Page, block_file_urls: bool) -> bool {
    match page.url.scheme() {
        "http" | "https" => false,
        "file" => !block_file_urls,
        _ => true,
    }
}

/// Does a Blocker item's rule set match this page (ignoring time)?
pub fn blocker_matches(item: &BlockItem, presets: &PresetLibrary, page: &Page) -> bool {
    let w = &item.web;
    let same = |b: &String, c: &str| {
        b.trim().eq_ignore_ascii_case(c)
            || format!("@{}", b.trim().trim_start_matches('@')).eq_ignore_ascii_case(c)
    };
    let channel_hit = !w.youtube_channels.is_empty()
        && page
            .youtube_channel()
            .is_some_and(|c| w.youtube_channels.iter().any(|b| same(b, &c)));
    // Channel allowlist: any known channel not on it.
    let not_allowed = !w.youtube_allow.is_empty()
        && page
            .youtube_channel()
            .is_some_and(|c| !w.youtube_allow.iter().any(|b| same(b, &c)));
    let hit = channel_hit
        || not_allowed
        || w.block.iter().any(|p| p.matches(page))
        || w.keywords.iter().any(|k| keyword_matches(k, page))
        || w.presets
            .iter()
            .filter_map(|n| presets.get(n))
            .any(|p| p.matches(page));
    hit && !w.allow.iter().any(|p| p.matches(page))
}

/// What should happen to a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PageVerdict {
    Allow,
    /// Allowed, and time on it counts towards these items' allowances.
    Count {
        items: Vec<ItemId>,
    },
    Block {
        item: ItemId,
    },
}

pub fn page_verdict(
    state: &State,
    eval: &Evaluation,
    presets: &PresetLibrary,
    page: &Page,
) -> PageVerdict {
    if is_exempt(page, state.settings.block_file_urls) {
        return PageVerdict::Allow;
    }
    let mut counting = Vec::new();
    // A full block wins over a prompt for the same page.
    let mut gated = None;
    for item in &state.items {
        let Some(status) = eval.status.get(&item.id) else {
            continue;
        };
        let matches = match item.kind {
            ItemKind::Blocker => {
                page.url.scheme() == "file"
                    && status.is_blocking()
                    && state.settings.block_file_urls
                    || blocker_matches(item, presets, page)
            }
            ItemKind::Focus => !item.web.allow.iter().any(|p| p.matches(page)),
        };
        if !matches {
            continue;
        }
        match status {
            ItemStatus::Blocking { .. } => return PageVerdict::Block { item: item.id },
            ItemStatus::Allowed { .. } => counting.push(item.id),
            ItemStatus::Gated { .. } => {
                gated.get_or_insert(item.id);
            }
            _ => {}
        }
    }
    if let Some(item) = gated {
        return PageVerdict::Block { item };
    }
    if counting.is_empty() {
        PageVerdict::Allow
    } else {
        PageVerdict::Count { items: counting }
    }
}

fn hosts_expansion(domain: &str) -> Vec<String> {
    if domain.starts_with("www.") || domain.split('.').count() > 2 {
        vec![domain.to_owned()]
    } else {
        vec![
            domain.to_owned(),
            format!("www.{domain}"),
            format!("m.{domain}"),
        ]
    }
}

/// Hosts that can be blocked outright in `/etc/hosts` right now.
pub fn hosts_domains(
    state: &State,
    eval: &Evaluation,
    presets: &PresetLibrary,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for item in &state.items {
        if item.kind != ItemKind::Blocker
            || !eval
                .status
                .get(&item.id)
                .is_some_and(ItemStatus::is_blocking)
        {
            continue;
        }
        let carved_out = |h: &str| item.web.allow.iter().any(|a| a.could_match_host(h));
        for d in item.web.block.iter().filter_map(WebPattern::whole_domain) {
            out.extend(hosts_expansion(d).into_iter().filter(|h| !carved_out(h)));
        }
        // Preset lists already contain their own www./m. variants.
        for p in item.web.presets.iter().filter_map(|n| presets.get(n)) {
            out.extend(p.domains.iter().filter(|h| !carved_out(h)).cloned());
        }
    }
    // Hosts files cannot do wildcards, so every host is listed explicitly.
    out.retain(|h| !h.is_empty() && h.len() <= 253);
    out
}

/// Process rules that apply right now, with the item each comes from.
pub fn blocking_app_rules<'a>(
    state: &'a State,
    eval: &Evaluation,
) -> Vec<(ItemId, &'a AppPattern)> {
    state
        .items
        .iter()
        .filter(|i| {
            i.kind == ItemKind::Blocker
                && eval.status.get(&i.id).is_some_and(ItemStatus::blocks_apps)
        })
        .flat_map(|i| i.apps.iter().map(move |a| (i.id, a)))
        .collect()
}

/// Which blocking item, if any, makes the daemon close this process.
/// Items that only minimise are left to the watcher.
pub fn process_verdict(state: &State, eval: &Evaluation, p: &ProcInfo) -> Option<ItemId> {
    blocking_app_rules(state, eval)
        .into_iter()
        .filter(|(id, _)| {
            state
                .item(*id)
                .is_some_and(|i| i.app_action != AppAction::Minimize)
        })
        .find(|(_, rule)| rule.matches_process(p))
        .map(|(id, _)| id)
}

/// Which "minimise" item, if any, covers this window by its window or by
/// its process (the watcher can only minimise, not close, for these).
pub fn minimize_verdict(
    state: &State,
    eval: &Evaluation,
    w: &WindowInfo,
    p: Option<&ProcInfo>,
) -> Option<ItemId> {
    blocking_app_rules(state, eval)
        .into_iter()
        .filter(|(id, _)| {
            state
                .item(*id)
                .is_some_and(|i| i.app_action == AppAction::Minimize)
        })
        .find(|(_, rule)| rule.matches_window(w) || p.is_some_and(|p| rule.matches_process(p)))
        .map(|(id, _)| id)
}

/// Windows Monk mode for apps never touches: the desktop, panels, the
/// screensaver, Stillwater itself.
const MONK_ALWAYS: &[&str] = &[
    "cinnamon",
    "nemo-desktop",
    "cinnamon-screensaver",
    "stillwater",
    "stillwater-ui",
    "xfdesktop",
    "plank",
    "polkit-gnome-authentication-agent-1",
    "polkit-mate-authentication-agent-1",
    "lxpolkit",
    "gcr-prompter",
    "nm-applet",
    "nm-connection-editor",
    "xdg-desktop-portal-gtk",
    "xdg-desktop-portal-gnome",
    "xfce4-panel",
    "xfce4-notifyd",
    "mate-panel",
    "plasmashell",
    "conky",
    "onboard",
];

/// Monk mode for apps: the in-force focus item that wants this window out
/// of the way, if any. Browsers are left to the website rules.
pub fn monk_verdict(
    state: &State,
    eval: &Evaluation,
    w: &WindowInfo,
    p: Option<&ProcInfo>,
    is_browser: bool,
) -> Option<ItemId> {
    if is_browser
        || w.class.is_empty()
        || MONK_ALWAYS.iter().any(|c| w.class.eq_ignore_ascii_case(c))
    {
        return None;
    }
    state
        .items
        .iter()
        .filter(|i| {
            i.kind == ItemKind::Focus
                && i.monk_apps
                && eval.status.get(&i.id).is_some_and(ItemStatus::is_blocking)
        })
        .find(|i| {
            !i.apps
                .iter()
                .any(|a| a.matches_window(w) || p.is_some_and(|p| a.matches_process(p)))
        })
        .map(|i| i.id)
}

/// Which blocking item, if any, forbids this window.
pub fn window_verdict(state: &State, eval: &Evaluation, w: &WindowInfo) -> Option<ItemId> {
    blocking_app_rules(state, eval)
        .into_iter()
        .find(|(_, rule)| rule.matches_window(w))
        .map(|(id, _)| id)
}

/// Items whose allowance a focused app counts towards.
pub fn counting_items_for_app(
    state: &State,
    eval: &Evaluation,
    p: Option<&ProcInfo>,
    w: &WindowInfo,
) -> Vec<ItemId> {
    state
        .items
        .iter()
        .filter(|i| matches!(eval.status.get(&i.id), Some(ItemStatus::Allowed { .. })))
        .filter(|i| {
            i.apps
                .iter()
                .any(|a| a.matches_window(w) || p.is_some_and(|p| a.matches_process(p)))
        })
        .map(|i| i.id)
        .collect()
}

/// Whether any Blocker would block `host` (used to sanity check presets).
pub fn any_domain_rule_covers(state: &State, host: &str) -> bool {
    state
        .items
        .iter()
        .flat_map(|i| i.web.block.iter())
        .filter_map(WebPattern::whole_domain)
        .any(|d| domain_covers(d, host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::allowance::Allowance;
    use crate::schedule::{Schedule, WeekSchedule};
    use jiff::tz::TimeZone;

    fn at(s: &str) -> Zoned {
        let dt: jiff::civil::DateTime = s.parse().unwrap_or_else(|e| unreachable!("{e}"));
        dt.to_zoned(TimeZone::UTC)
            .unwrap_or_else(|e| unreachable!("{e}"))
    }
    fn wp(s: &str) -> WebPattern {
        WebPattern::parse(s).unwrap_or_else(|e| unreachable!("{e}"))
    }
    fn page(u: &str) -> Page {
        Page::parse(u, None).unwrap_or_else(|| unreachable!())
    }

    fn state_with(item: BlockItem) -> State {
        let mut s = State::default();
        s.items.push(item);
        s
    }

    #[test]
    fn gentle_prompt_gates_until_a_session_opens() {
        let mut s = State::default();
        let mut i = BlockItem::new(ItemId(1), "yt");
        i.web
            .block
            .insert(WebPattern::parse("youtube.com").unwrap_or_else(|e| unreachable!("{e}")));
        i.prompt = Some(crate::item::Prompt {
            wait_secs: 10,
            ask_intent: true,
            max_minutes: 15,
            per_day: 0,
            cooldown_secs: 0,
        });
        i.allowance = Allowance::Daily {
            minutes: 30,
            period: crate::allowance::Period::Day,
        };
        s.items.push(i);
        let now = jiff::civil::date(2026, 12, 7)
            .at(10, 0, 0, 0)
            .to_zoned(jiff::tz::TimeZone::UTC)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let mut u = UsageLedger::default();
        let pg = page("https://www.youtube.com/watch?v=x");
        let e = evaluate(&s, &u, &now);
        assert_eq!(
            e.status[&ItemId(1)],
            ItemStatus::Gated {
                remaining_secs: Some(1800),
                sessions_left: None,
                wait_started: None,
            }
        );
        assert_eq!(
            page_verdict(&s, &e, &PresetLibrary::new(), &pg),
            PageVerdict::Block { item: ItemId(1) }
        );
        assert!(hosts_domains(&s, &e, &PresetLibrary::new()).is_empty());
        let ts = now.timestamp();
        u.start_session(
            ItemId(1),
            crate::allowance::Session {
                started: ts,
                until: ts
                    .checked_add(jiff::SignedDuration::from_mins(5))
                    .unwrap_or(ts),
                intent: "watch a talk".into(),
            },
            now.date(),
        );
        let e = evaluate(&s, &u, &now);
        assert_eq!(
            e.status[&ItemId(1)],
            ItemStatus::Allowed {
                remaining_secs: 300
            }
        );
        assert_eq!(
            page_verdict(&s, &e, &PresetLibrary::new(), &pg),
            PageVerdict::Count {
                items: vec![ItemId(1)]
            }
        );
        // A flat block ignores the prompt.
        let mut flat = s.clone();
        flat.items[0].allowance = Allowance::None;
        assert!(evaluate(&flat, &UsageLedger::default(), &now).status[&ItemId(1)].is_blocking());
        // Cooldown after a session ends.
        let mut cool = s.clone();
        if let Some(p) = cool.items[0].prompt.as_mut() {
            p.cooldown_secs = 600;
        }
        let mut u2 = UsageLedger::default();
        u2.last_session_end.insert(ItemId(1), ts);
        assert!(evaluate(&cool, &u2, &now).status[&ItemId(1)].is_blocking());
        let later = now
            .checked_add(SignedDuration::from_mins(11))
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(
            evaluate(&cool, &u2, &later).status[&ItemId(1)],
            ItemStatus::Gated { .. }
        ));
        // Allowance used up: blocked even with a session open.
        u.record(ItemId(1), &s.items[0].allowance, 1800, &now);
        assert!(evaluate(&s, &u, &now).status[&ItemId(1)].is_blocking());
    }

    #[test]
    fn unlimited_allowance_goes_through_the_prompt() {
        let mut i = BlockItem::new(ItemId(1), "yt");
        i.web.block.insert(wp("youtube.com"));
        i.apps
            .insert(AppPattern::parse("exe:steam").unwrap_or(AppPattern::Steam));
        i.allowance = Allowance::Unlimited;
        let id = ItemId(1);
        let now = at("2026-12-07T10:00");
        let ts = now.timestamp();
        let lib = PresetLibrary::new();
        let pg = page("https://www.youtube.com/watch?v=x");
        let steam = ProcInfo {
            pid: 5,
            comm: "steam".into(),
            ..ProcInfo::default()
        };

        // Without a prompt it blocks nothing and counts nothing.
        let s = state_with(i.clone());
        let e = evaluate(&s, &UsageLedger::default(), &now);
        assert_eq!(e.status[&id], ItemStatus::Unlimited);
        assert_eq!(page_verdict(&s, &e, &lib, &pg), PageVerdict::Allow);
        assert!(hosts_domains(&s, &e, &lib).is_empty());
        assert_eq!(process_verdict(&s, &e, &steam), None);

        // With a prompt: gated, with no allowance figure.
        i.prompt = Some(crate::item::Prompt {
            wait_secs: 10,
            ask_intent: true,
            max_minutes: 15,
            per_day: 2,
            cooldown_secs: 600,
        });
        let s = state_with(i);
        let mut u = UsageLedger::default();
        let e = evaluate(&s, &u, &now);
        assert_eq!(
            e.status[&id],
            ItemStatus::Gated {
                remaining_secs: None,
                sessions_left: Some(2),
                wait_started: None,
            }
        );
        assert_eq!(
            page_verdict(&s, &e, &lib, &pg),
            PageVerdict::Block { item: id }
        );
        assert_eq!(process_verdict(&s, &e, &steam), Some(id));
        assert!(hosts_domains(&s, &e, &lib).is_empty());

        // A session lets you in for its length, however much was used.
        let session = |from: Timestamp, mins: i64| crate::allowance::Session {
            started: from,
            until: from
                .checked_add(SignedDuration::from_mins(mins))
                .unwrap_or(from),
            intent: "watch a talk".into(),
        };
        u.start_session(id, session(ts, 15), now.date());
        u.record(id, &s.items[0].allowance, 100_000, &now);
        let e = evaluate(&s, &u, &now);
        assert_eq!(
            e.status[&id],
            ItemStatus::Allowed {
                remaining_secs: 900
            }
        );
        assert_eq!(
            page_verdict(&s, &e, &lib, &pg),
            PageVerdict::Count { items: vec![id] }
        );

        // Session over: cooling down, then gated again (never exhausted).
        let after = |m: i64| {
            now.checked_add(SignedDuration::from_mins(m))
                .unwrap_or_else(|e| unreachable!("{e}"))
        };
        u.end_sessions(after(15).timestamp());
        assert!(evaluate(&s, &u, &after(20)).status[&id].is_blocking());
        assert!(matches!(
            evaluate(&s, &u, &after(26)).status[&id],
            ItemStatus::Gated {
                remaining_secs: None,
                sessions_left: Some(1),
                ..
            }
        ));

        // Second and last visit of the day used: blocked until tomorrow.
        u.start_session(id, session(after(26).timestamp(), 5), now.date());
        u.end_sessions(after(31).timestamp());
        assert!(evaluate(&s, &u, &after(60)).status[&id].is_blocking());
        assert!(matches!(
            evaluate(&s, &u, &at("2026-12-08T10:00")).status[&id],
            ItemStatus::Gated { .. }
        ));
    }

    #[test]
    fn presets_with_keywords_and_includes() {
        let mut lib = PresetLibrary::new();
        lib.insert(
            "small".into(),
            Preset::from_lines("# x\nexample-adult.com\nkw:porn\nkw:xx\n"),
        );
        lib.insert(
            "big".into(),
            Preset::from_lines("0.0.0.0 other-adult.net\ninclude:small\n"),
        );
        resolve_includes(&mut lib);
        let small = &lib["small"];
        assert_eq!(small.keywords, vec!["porn".to_owned()]);
        assert!(small.matches(&page("https://www.example-adult.com/x")));
        assert!(small.matches(&page("https://search.example/?q=free+porn")));
        assert!(!small.matches(&page("https://docs.rs/")));
        let big = &lib["big"];
        assert!(big.matches(&page("https://other-adult.net/")));
        assert!(big.matches(&page("https://example-adult.com/")));
        assert!(big.matches(&page("https://x.example/porn")));
        assert_eq!(big.len(), 3);
    }

    #[test]
    fn minimize_items_are_left_to_the_watcher() {
        let mut i = BlockItem::new(ItemId(1), "discord");
        i.apps.insert(
            crate::apps::AppPattern::parse("exe:discord").unwrap_or_else(|e| unreachable!("{e}")),
        );
        i.app_action = crate::item::AppAction::Minimize;
        let s = state_with(i);
        let e = evaluate(&s, &UsageLedger::default(), &at("2026-12-07T10:00"));
        let p = ProcInfo {
            pid: 5,
            comm: "discord".into(),
            ..ProcInfo::default()
        };
        let w = WindowInfo {
            class: "discord".into(),
            title: "Discord".into(),
            pid: Some(5),
        };
        assert_eq!(process_verdict(&s, &e, &p), None);
        assert_eq!(minimize_verdict(&s, &e, &w, Some(&p)), Some(ItemId(1)));
    }

    #[test]
    fn blocker_blocks_and_allow_carves_out() {
        let mut i = BlockItem::new(ItemId(1), "yt");
        i.web.block.insert(wp("youtube.com"));
        i.web.allow.insert(wp("youtube.com/feed/subscriptions"));
        let s = state_with(i);
        let now = at("2026-12-07T10:00");
        let e = evaluate(&s, &UsageLedger::default(), &now);
        let p = PresetLibrary::new();
        assert_eq!(
            page_verdict(&s, &e, &p, &page("https://www.youtube.com/shorts/x")),
            PageVerdict::Block { item: ItemId(1) }
        );
        assert_eq!(
            page_verdict(&s, &e, &p, &page("https://youtube.com/feed/subscriptions")),
            PageVerdict::Allow
        );
        // The allow rule means hosts-level blocking of youtube.com must be skipped.
        assert!(hosts_domains(&s, &e, &p).is_empty());
    }

    #[test]
    fn hosts_lists_plain_domains_with_variants() {
        let mut i = BlockItem::new(ItemId(1), "social");
        i.web.block.insert(wp("reddit.com"));
        i.web.block.insert(wp("x.com/home"));
        let s = state_with(i);
        let e = evaluate(&s, &UsageLedger::default(), &at("2026-12-07T10:00"));
        let h = hosts_domains(&s, &e, &PresetLibrary::new());
        assert_eq!(
            h.into_iter().collect::<Vec<_>>(),
            vec!["m.reddit.com", "reddit.com", "www.reddit.com"]
        );
    }

    #[test]
    fn focus_blocks_everything_but_allowlist() {
        let mut i = BlockItem::new(ItemId(1), "deep work");
        i.kind = ItemKind::Focus;
        i.web.allow.insert(wp("docs.rs"));
        let s = state_with(i);
        let e = evaluate(&s, &UsageLedger::default(), &at("2026-12-07T10:00"));
        let p = PresetLibrary::new();
        assert_eq!(
            page_verdict(&s, &e, &p, &page("https://docs.rs/tokio")),
            PageVerdict::Allow
        );
        assert!(matches!(
            page_verdict(&s, &e, &p, &page("https://news.ycombinator.com/")),
            PageVerdict::Block { .. }
        ));
        assert_eq!(
            page_verdict(&s, &e, &p, &page("chrome://newtab/")),
            PageVerdict::Allow
        );
    }

    #[test]
    fn schedule_and_allowance() {
        let mut i = BlockItem::new(ItemId(1), "work hours");
        i.web.block.insert(wp("reddit.com"));
        i.schedule = Schedule::Weekly(WeekSchedule::on_days(
            &[0],
            &["09:00-17:00".parse().unwrap_or(crate::TimeRange::WHOLE_DAY)],
        ));
        i.allowance = Allowance::Daily {
            minutes: 1,
            period: crate::allowance::Period::Day,
        };
        let s = state_with(i);
        let mut u = UsageLedger::default();
        let p = PresetLibrary::new();
        let r = page("https://reddit.com/");
        // Monday 2026-12-07, 08:00: outside the schedule.
        let e = evaluate(&s, &u, &at("2026-12-07T08:00"));
        assert_eq!(page_verdict(&s, &e, &p, &r), PageVerdict::Allow);
        // 10:00: in schedule, allowance left, so usage counts.
        let now = at("2026-12-07T10:00");
        let e = evaluate(&s, &u, &now);
        assert_eq!(
            page_verdict(&s, &e, &p, &r),
            PageVerdict::Count {
                items: vec![ItemId(1)]
            }
        );
        u.record(ItemId(1), &s.items[0].allowance, 60, &now);
        let e = evaluate(&s, &u, &now);
        assert_eq!(
            page_verdict(&s, &e, &p, &r),
            PageVerdict::Block { item: ItemId(1) }
        );
    }

    #[test]
    fn presets_match_by_suffix() {
        let pr = Preset::from_lines("# comment\n0.0.0.0 badsite.com\nother.net\n");
        let mut lib = PresetLibrary::new();
        lib.insert("adult".into(), pr);
        let mut i = BlockItem::new(ItemId(1), "adult");
        i.web.presets.insert("adult".into());
        let s = state_with(i);
        let e = evaluate(&s, &UsageLedger::default(), &at("2026-12-07T10:00"));
        assert!(matches!(
            page_verdict(&s, &e, &lib, &page("https://cdn.badsite.com/x")),
            PageVerdict::Block { .. }
        ));
        assert!(hosts_domains(&s, &e, &lib).contains("other.net"));
    }

    #[test]
    fn youtube_channels() {
        let mut i = BlockItem::new(ItemId(1), "yt");
        i.web.youtube_channels.insert("@MrBeast".into());
        let s = state_with(i);
        let e = evaluate(&s, &UsageLedger::default(), &at("2026-12-07T10:00"));
        let lib = PresetLibrary::new();
        assert!(matches!(
            page_verdict(
                &s,
                &e,
                &lib,
                &page("https://www.youtube.com/@mrbeast/videos")
            ),
            PageVerdict::Block { .. }
        ));
        let watch = page("https://www.youtube.com/watch?v=1").with_channel(Some("@MrBeast".into()));
        assert!(matches!(
            page_verdict(&s, &e, &lib, &watch),
            PageVerdict::Block { .. }
        ));
        let other =
            page("https://www.youtube.com/watch?v=2").with_channel(Some("@veritasium".into()));
        assert_eq!(page_verdict(&s, &e, &lib, &other), PageVerdict::Allow);
    }

    #[test]
    fn monk_apps() {
        let mut i = BlockItem::new(ItemId(1), "monk");
        i.kind = ItemKind::Focus;
        i.monk_apps = true;
        i.apps
            .insert(AppPattern::parse("class:code").unwrap_or(AppPattern::Steam));
        let s = state_with(i);
        let e = evaluate(&s, &UsageLedger::default(), &at("2026-12-07T10:00"));
        let win = |c: &str| WindowInfo {
            class: c.into(),
            title: String::new(),
            pid: None,
        };
        assert_eq!(monk_verdict(&s, &e, &win("Code"), None, false), None);
        assert_eq!(
            monk_verdict(&s, &e, &win("discord"), None, false),
            Some(ItemId(1))
        );
        assert_eq!(monk_verdict(&s, &e, &win("Cinnamon"), None, false), None);
        assert_eq!(
            monk_verdict(&s, &e, &win("brave-browser"), None, true),
            None
        );
    }

    #[test]
    fn youtube_allowlist() {
        let mut i = BlockItem::new(ItemId(1), "yt");
        i.web.youtube_allow.insert("veritasium".into());
        let s = state_with(i);
        let e = evaluate(&s, &UsageLedger::default(), &at("2026-12-07T10:00"));
        let lib = PresetLibrary::new();
        let ok = page("https://www.youtube.com/watch?v=2").with_channel(Some("@Veritasium".into()));
        assert_eq!(page_verdict(&s, &e, &lib, &ok), PageVerdict::Allow);
        let other = page("https://www.youtube.com/watch?v=1").with_channel(Some("@MrBeast".into()));
        assert!(matches!(
            page_verdict(&s, &e, &lib, &other),
            PageVerdict::Block { .. }
        ));
        // Channel not known yet: not blocked on a guess.
        let unknown = page("https://www.youtube.com/watch?v=3");
        assert_eq!(page_verdict(&s, &e, &lib, &unknown), PageVerdict::Allow);
        assert_eq!(
            page_verdict(&s, &e, &lib, &page("https://example.com/")),
            PageVerdict::Allow
        );
    }

    #[test]
    fn finished_and_paused() {
        let now = at("2026-12-07T10:00");
        let mut i = BlockItem::new(ItemId(1), "x");
        i.web.block.insert(wp("x.com"));
        i.ends_at = Some(now.timestamp());
        assert_eq!(
            item_status(&i, &UsageLedger::default(), &now),
            ItemStatus::Finished
        );
        i.ends_at = None;
        let later = now
            .timestamp()
            .checked_add(jiff::SignedDuration::from_mins(5))
            .unwrap_or(now.timestamp());
        i.paused_until = Some(later);
        assert_eq!(
            item_status(&i, &UsageLedger::default(), &now),
            ItemStatus::Paused { until: later }
        );
    }
}
