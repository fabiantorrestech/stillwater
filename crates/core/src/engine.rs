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
    /// session's time left). With `allowance_during`, also no more than
    /// the time until those times end (while the item is still in force).
    Allowed {
        remaining_secs: u64,
    },
    /// In force, but its allowance is unlimited and it has no gentle
    /// prompt: nothing is blocked or counted (use is counted only for a
    /// re-entry wait).
    Unlimited,
    /// Blocking now. `until` is when it stops, if known. Outside the
    /// times an allowance is limited to (`allowance_during`), it is when
    /// the allowance applies again or the item stops being in force,
    /// whichever comes first (within a week). During a gentle prompt's
    /// cooldown or a re-entry wait, it is when the later of them ends (or
    /// the allowance renews, if it is used up and that is later).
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

/// The sooner of two optional times.
fn next_midnight(now: &Zoned) -> Option<Timestamp> {
    let day = now.date().tomorrow().ok()?;
    day.to_zoned(now.time_zone().clone())
        .ok()
        .map(|z| z.timestamp())
}

fn earliest(a: Option<Timestamp>, b: Option<Timestamp>) -> Option<Timestamp> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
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
    // Outside the times the allowance is limited to: blocked the whole
    // time (a prompt does not let anyone in), until the allowance applies
    // again or the item stops being in force.
    if let Some(w) = &item.allowance_during
        && !w.is_active(now)
    {
        return ItemStatus::Blocking {
            until: earliest(w.next_covered_or_off(&item.schedule, now), item.ends_at),
        };
    }
    // Inside them: access ends where they do, if the item is still in
    // force then.
    let window_left = || {
        item.allowance_during
            .as_ref()
            .and_then(|w| w.next_uncovered_in(&item.schedule, now))
            .map(|t| u64::try_from(t.duration_since(ts).as_secs()).unwrap_or(0))
    };
    let allowed = |secs: u64| ItemStatus::Allowed {
        remaining_secs: window_left().map_or(secs, |w| w.min(secs)),
    };
    let session = usage.session_left(item.id, ts);
    let sessions_left = item.prompt.as_ref().filter(|p| p.per_day > 0).map(|p| {
        p.per_day
            .saturating_sub(usage.sessions_started(item.id, now.date()))
    });
    if session.is_none() && sessions_left == Some(0) {
        // No passes left today: they come back at the next local midnight.
        return ItemStatus::Blocking {
            until: earliest(next_midnight(now), item.ends_at),
        };
    }
    // Cooling down after the last session, or waiting before re-entry
    // (the later of the two holds). The daemon folds every prompt's
    // cooldown into the re-entry wait (`BlockItem::fold_prompt_cooldown`),
    // so `cooldown_secs` is always 0 on stored items and only the re-entry
    // wait holds; this branch is kept for items evaluated unfolded.
    let cooldown = if session.is_none()
        && let Some(p) = &item.prompt
        && p.cooldown_secs > 0
        && let Some(ended) = usage.session_ended(item.id, ts)
        && let Ok(until) = ended.checked_add(SignedDuration::from_secs(i64::from(p.cooldown_secs)))
        && ts < until
        && item.allowance != crate::allowance::Allowance::None
    {
        Some(until)
    } else {
        None
    };
    let reentry = if session.is_none() && item.allowance != crate::allowance::Allowance::None {
        usage.reentry_until(item, now).filter(|u| ts < *u)
    } else {
        None
    };
    let hold = cooldown.max(reentry);
    let state = usage.state(item.id, &item.allowance, now);
    if let Some(h) = hold {
        let until = match state {
            // Used up too: blocked until both are over.
            AllowanceState::Exhausted { until } => until.map(|u| u.max(h)),
            _ => Some(h),
        };
        return ItemStatus::Blocking {
            until: earliest(until, item.ends_at),
        };
    }
    let wait_started = usage.prompt_opened.get(&item.id).copied();
    match state {
        AllowanceState::Remaining { secs } => match (&item.prompt, session) {
            (None, _) => allowed(secs),
            (Some(_), Some(s)) => allowed(s.min(secs)),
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
            (Some(_), Some(s)) => allowed(s),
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
            until: earliest(until, item.ends_at),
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
            // Nothing to block, but entries are counted for the re-entry
            // wait.
            ItemStatus::Unlimited if item.reentry.is_some() => counting.push(item.id),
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

/// Which blocking item, if any, matches a program left running in a
/// terminal (its rule doesn't close terminal programs): the watcher keeps
/// that program's terminal window, or its own window, out of reach.
pub fn terminal_verdict(state: &State, eval: &Evaluation, p: &ProcInfo) -> Option<ItemId> {
    blocking_app_rules(state, eval)
        .into_iter()
        .filter(|(id, _)| state.item(*id).is_some_and(|i| !i.close_terminal_programs))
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
        .filter(|i| match eval.status.get(&i.id) {
            Some(ItemStatus::Allowed { .. }) => true,
            Some(ItemStatus::Unlimited) => i.reentry.is_some(),
            _ => false,
        })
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

    /// Reddit blocked Mon–Fri 09:00–12:00 and 13:00–17:00, with an
    /// allowance limited to 13:00–17:00. 2026-12-07 is a Monday.
    fn afternoons_only(allowance: Allowance) -> BlockItem {
        let r = |s: &str| s.parse().unwrap_or_else(|e| unreachable!("{e}"));
        let mut i = BlockItem::new(ItemId(1), "reddit");
        i.web.block.insert(wp("reddit.com"));
        i.apps
            .insert(AppPattern::parse("exe:steam").unwrap_or(AppPattern::Steam));
        i.schedule = Schedule::Weekly(WeekSchedule::on_days(
            &[0, 1, 2, 3, 4],
            &[r("09:00-12:00"), r("13:00-17:00")],
        ));
        i.allowance = allowance;
        i.allowance_during = Some(WeekSchedule::on_days(&[0, 1, 2, 3, 4], &[r("13:00-17:00")]));
        i
    }

    #[test]
    fn allowance_only_during_some_times() {
        let id = ItemId(1);
        let lib = PresetLibrary::new();
        let pg = page("https://www.reddit.com/r/rust");
        let steam = ProcInfo {
            pid: 5,
            comm: "steam".into(),
            ..ProcInfo::default()
        };
        let mut i = afternoons_only(Allowance::Daily {
            minutes: 20,
            period: crate::allowance::Period::Day,
        });
        i.prompt = Some(crate::item::Prompt {
            wait_secs: 10,
            ask_intent: false,
            max_minutes: 15,
            per_day: 0,
            cooldown_secs: 0,
        });
        let s = state_with(i.clone());
        let mut u = UsageLedger::default();

        // Morning: blocked the whole time, until the schedule's gap at noon.
        let morning = at("2026-12-07T10:00");
        let e = evaluate(&s, &u, &morning);
        assert_eq!(
            e.status[&id],
            ItemStatus::Blocking {
                until: Some(at("2026-12-07T12:00").timestamp())
            }
        );
        assert_eq!(
            page_verdict(&s, &e, &lib, &pg),
            PageVerdict::Block { item: id }
        );
        assert!(hosts_domains(&s, &e, &lib).contains("reddit.com"));
        assert_eq!(process_verdict(&s, &e, &steam), Some(id));
        // An open session doesn't let anyone in there either.
        let ts = morning.timestamp();
        u.start_session(
            id,
            crate::allowance::Session {
                started: ts,
                until: ts.checked_add(SignedDuration::from_mins(15)).unwrap_or(ts),
                intent: String::new(),
            },
            morning.date(),
        );
        assert!(evaluate(&s, &u, &morning).status[&id].is_blocking());
        u.end_session(id, ts);
        // The lunch gap: not in force.
        assert!(matches!(
            evaluate(&s, &u, &at("2026-12-07T12:30")).status[&id],
            ItemStatus::Scheduled { .. }
        ));

        // Afternoon: the prompt and the allowance apply.
        let afternoon = at("2026-12-07T13:30");
        let e = evaluate(&s, &u, &afternoon);
        assert_eq!(
            e.status[&id],
            ItemStatus::Gated {
                remaining_secs: Some(1200),
                sessions_left: None,
                wait_started: None,
            }
        );
        assert!(hosts_domains(&s, &e, &lib).is_empty());
        // A session late in the afternoon: the rule ends at 17:00 along
        // with the allowed times, so the session's own time is shown.
        let late = at("2026-12-07T16:50");
        let lt = late.timestamp();
        u.start_session(
            id,
            crate::allowance::Session {
                started: lt,
                until: lt.checked_add(SignedDuration::from_mins(15)).unwrap_or(lt),
                intent: String::new(),
            },
            late.date(),
        );
        let e = evaluate(&s, &u, &late);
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
        // Used up in the afternoon: blocked until tomorrow.
        u.record(id, &i.allowance, 1200, &afternoon);
        assert_eq!(
            evaluate(&s, &u, &afternoon).status[&id],
            ItemStatus::Blocking {
                until: Some(at("2026-12-08T00:00").timestamp())
            }
        );
        // Tomorrow morning: blocked again, budget renewed for the afternoon.
        let u = UsageLedger::default();
        assert!(evaluate(&s, &u, &at("2026-12-08T09:30")).status[&id].is_blocking());
    }

    #[test]
    fn blocked_until_the_allowed_times() {
        let (id, u, morning) = (ItemId(1), UsageLedger::default(), at("2026-12-07T10:00"));
        // Allowed only until 16:00 while the rule runs to 17:00: the time
        // left stops at 16:00, and it blocks from then to 17:00.
        let mut early = afternoons_only(Allowance::Daily {
            minutes: 20,
            period: crate::allowance::Period::Day,
        });
        early.allowance_during = Some(WeekSchedule::on_days(
            &[0, 1, 2, 3, 4],
            &["13:00-16:00"
                .parse()
                .unwrap_or_else(|e| unreachable!("{e}"))],
        ));
        let s_early = state_with(early);
        assert_eq!(
            evaluate(&s_early, &u, &at("2026-12-07T15:50")).status[&id],
            ItemStatus::Allowed {
                remaining_secs: 600
            }
        );
        assert_eq!(
            evaluate(&s_early, &u, &at("2026-12-07T16:50")).status[&id],
            ItemStatus::Blocking {
                until: Some(at("2026-12-07T17:00").timestamp())
            }
        );
        // One stretch 09:00–17:00 with the allowance in the afternoon:
        // blocked until 13:00, or the end of the rule if sooner.
        let mut long = afternoons_only(Allowance::Daily {
            minutes: 20,
            period: crate::allowance::Period::Day,
        });
        long.schedule = Schedule::Weekly(WeekSchedule::on_days(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"
                .parse()
                .unwrap_or_else(|e| unreachable!("{e}"))],
        ));
        long.ends_at = Some(at("2026-12-07T12:30").timestamp());
        assert_eq!(
            evaluate(&state_with(long.clone()), &u, &morning).status[&id],
            ItemStatus::Blocking {
                until: Some(at("2026-12-07T12:30").timestamp())
            }
        );
        long.ends_at = None;
        assert_eq!(
            evaluate(&state_with(long), &u, &morning).status[&id],
            ItemStatus::Blocking {
                until: Some(at("2026-12-07T13:00").timestamp())
            }
        );
    }

    #[test]
    fn unlimited_and_rotate_only_during_some_times() {
        let id = ItemId(1);
        let lib = PresetLibrary::new();
        let pg = page("https://reddit.com/");
        let u = UsageLedger::default();
        let (morning, afternoon) = (at("2026-12-07T10:00"), at("2026-12-07T14:00"));

        // Unlimited, no prompt: free in the afternoon, blocked in the morning.
        let s = state_with(afternoons_only(Allowance::Unlimited));
        assert!(evaluate(&s, &u, &morning).status[&id].is_blocking());
        let e = evaluate(&s, &u, &afternoon);
        assert_eq!(e.status[&id], ItemStatus::Unlimited);
        assert_eq!(page_verdict(&s, &e, &lib, &pg), PageVerdict::Allow);
        // With a prompt: gated in the afternoon.
        let mut i = afternoons_only(Allowance::Unlimited);
        i.prompt = Some(crate::item::Prompt {
            wait_secs: 0,
            ask_intent: false,
            max_minutes: 10,
            per_day: 0,
            cooldown_secs: 0,
        });
        let s = state_with(i);
        assert!(evaluate(&s, &u, &morning).status[&id].is_blocking());
        assert!(matches!(
            evaluate(&s, &u, &afternoon).status[&id],
            ItemStatus::Gated {
                remaining_secs: None,
                ..
            }
        ));

        // Rotate: blocked in the morning; rotates in the afternoon.
        let rot = Allowance::Rotate {
            allowed_minutes: 10,
            blocked_minutes: 50,
        };
        let s = state_with(afternoons_only(rot.clone()));
        assert!(evaluate(&s, &u, &morning).status[&id].is_blocking());
        assert_eq!(
            evaluate(&s, &u, &afternoon).status[&id],
            ItemStatus::Allowed {
                remaining_secs: 600
            }
        );
        // Close to 17:00 the rule itself ends, so the full turn shows.
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-07T16:57")).status[&id],
            ItemStatus::Allowed {
                remaining_secs: 600
            }
        );
        // With the rule running on past the allowed times, the time left
        // is the time until they end.
        let mut longer = afternoons_only(rot.clone());
        longer.schedule = Schedule::Always;
        assert_eq!(
            evaluate(&state_with(longer.clone()), &u, &at("2026-12-07T16:57")).status[&id],
            ItemStatus::Allowed {
                remaining_secs: 180
            }
        );
        // ... and blocked from then until the allowed times come back.
        assert_eq!(
            evaluate(&state_with(longer), &u, &at("2026-12-07T17:00")).status[&id],
            ItemStatus::Blocking {
                until: Some(at("2026-12-08T13:00").timestamp())
            }
        );
        let mut used = UsageLedger::default();
        used.record(id, &rot, 600, &afternoon);
        assert_eq!(
            evaluate(&s, &used, &afternoon).status[&id],
            ItemStatus::Blocking {
                until: Some(at("2026-12-07T14:50").timestamp())
            }
        );
        assert!(matches!(
            evaluate(&s, &used, &at("2026-12-07T14:50")).status[&id],
            ItemStatus::Allowed { .. }
        ));

        // A day off listed in the allowed times: blocked all day.
        let mut off = afternoons_only(Allowance::Unlimited);
        if let Some(w) = off.allowance_during.as_mut() {
            w.dates.insert(jiff::civil::date(2026, 12, 7), Vec::new());
        }
        let s = state_with(off);
        assert_eq!(
            evaluate(&s, &u, &afternoon).status[&id],
            ItemStatus::Blocking {
                until: Some(at("2026-12-07T17:00").timestamp())
            }
        );
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-08T14:00")).status[&id],
            ItemStatus::Unlimited
        );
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

    fn reentry_item(allowance: Allowance, wait: u32, add: u32) -> BlockItem {
        let mut i = BlockItem::new(ItemId(1), "yt");
        i.web.block.insert(wp("youtube.com"));
        i.allowance = allowance;
        i.reentry = Some(crate::item::Reentry {
            wait_secs: wait,
            add_secs: add,
            reset: crate::item::ReentryReset::Day,
        });
        i
    }

    fn at_ts(s: &str) -> Timestamp {
        at(s).timestamp()
    }

    #[test]
    fn a_week_long_reentry_wait_outlives_the_48_hour_record() {
        let id = ItemId(1);
        let i = reentry_item(Allowance::Unlimited, 7 * 24 * 3600, 0);
        let s = state_with(i.clone());
        let mut u = UsageLedger::default();
        assert!(u.record_item(&i, 30, &at("2026-12-07T10:00:00")));
        // Housekeeping every few hours for four days must not forget it.
        for day in 7..=11 {
            for h in [0, 6, 12, 18] {
                u.settle_reentry(&i, at_ts(&format!("2026-12-{day:02}T{h:02}:00:00")));
            }
        }
        assert!(evaluate(&s, &u, &at("2026-12-11T18:00")).status[&id].is_blocking());
        assert!(!evaluate(&s, &u, &at("2026-12-14T10:02")).status[&id].is_blocking());
    }

    #[test]
    fn reentry_without_a_prompt_waits_after_each_stretch() {
        let id = ItemId(1);
        let lib = PresetLibrary::new();
        let pg = page("https://www.youtube.com/watch?v=1");
        let i = reentry_item(
            Allowance::Daily {
                minutes: 120,
                period: crate::allowance::Period::Day,
            },
            30 * 60,
            15 * 60,
        );
        let s = state_with(i.clone());
        let mut u = UsageLedger::default();
        // A stretch of use 10:00–10:01, reported every 30 seconds.
        for t in [
            "2026-12-07T10:00:00",
            "2026-12-07T10:00:30",
            "2026-12-07T10:01:00",
        ] {
            assert!(u.record_item(&i, 30, &at(t)));
        }
        // Still going 59 seconds after the last use.
        let e = evaluate(&s, &u, &at("2026-12-07T10:01:59"));
        assert!(matches!(e.status[&id], ItemStatus::Allowed { .. }));
        let info = u.reentry_info(&i, &at("2026-12-07T10:01:59"));
        assert_eq!(
            info.map(|r| (r.entries_today, r.next_wait_secs, r.entry_open)),
            Some((0, 1800, true))
        );
        // A minute without use ends it: blocked 30 minutes from the last
        // use, even before the ledger is settled.
        let e = evaluate(&s, &u, &at("2026-12-07T10:02:00"));
        assert_eq!(
            e.status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T10:31:00"))
            }
        );
        assert_eq!(
            page_verdict(&s, &e, &lib, &pg),
            PageVerdict::Block { item: id }
        );
        assert!(hosts_domains(&s, &e, &lib).contains("youtube.com"));
        assert!(u.settle_reentry(&i, at_ts("2026-12-07T10:02:00")));
        assert!(!u.settle_reentry(&i, at_ts("2026-12-07T10:02:01")));
        let info = u.reentry_info(&i, &at("2026-12-07T10:10"));
        assert_eq!(
            info.map(|r| (r.entries_today, r.next_wait_secs, r.blocked_until)),
            Some((1, 2700, Some(at_ts("2026-12-07T10:31:00"))))
        );
        // Use reported while blocked (a late report) opens nothing.
        assert!(!u.record_item(&i, 5, &at("2026-12-07T10:20")));
        assert!(evaluate(&s, &u, &at("2026-12-07T10:30:59")).status[&id].is_blocking());
        // Back in at 10:31; the second wait is 30 + 15 minutes.
        assert!(matches!(
            evaluate(&s, &u, &at("2026-12-07T10:31")).status[&id],
            ItemStatus::Allowed { .. }
        ));
        u.record_item(&i, 5, &at("2026-12-07T10:31:00"));
        u.record_item(&i, 5, &at("2026-12-07T10:31:30"));
        u.settle_reentry(&i, at_ts("2026-12-07T10:33"));
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-07T10:33")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T11:16:30"))
            }
        );
        // Late in the day, a third stretch: 30 + 2 × 15 minutes, running
        // on past midnight.
        u.record_item(&i, 5, &at("2026-12-07T23:50"));
        u.record_item(&i, 5, &at("2026-12-07T23:50:30"));
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-08T00:00:40")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-08T00:50:30"))
            }
        );
        // A new day: the count starts again.
        u.settle_reentry(&i, at_ts("2026-12-08T09:00"));
        u.record_item(&i, 5, &at("2026-12-08T09:00"));
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-08T09:01")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-08T09:30"))
            }
        );
        assert_eq!(
            u.reentry_info(&i, &at("2026-12-08T09:01"))
                .map(|r| r.entries_today),
            Some(1)
        );
        // Survives a restart (the ledger is saved as JSON).
        let back: UsageLedger =
            serde_json::from_str(&serde_json::to_string(&u).unwrap_or_default())
                .unwrap_or_default();
        assert_eq!(back, u);
        // Without the re-entry wait, nothing holds it back.
        let mut plain = i;
        plain.reentry = None;
        assert!(matches!(
            evaluate(&state_with(plain), &u, &at("2026-12-08T09:01")).status[&id],
            ItemStatus::Allowed { .. }
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one scenario, step by step
    fn reentry_with_a_prompt_counts_sessions_per_time_slot() {
        let id = ItemId(1);
        let r = |s: &str| s.parse().unwrap_or_else(|e| unreachable!("{e}"));
        let mut i = reentry_item(Allowance::Unlimited, 3600, 1800);
        i.reentry = Some(crate::item::Reentry {
            wait_secs: 3600,
            add_secs: 1800,
            reset: crate::item::ReentryReset::Slots,
        });
        i.schedule = Schedule::Weekly(WeekSchedule::on_days(
            &[0, 1, 2, 3, 4],
            &[r("09:00-12:00"), r("13:00-17:00")],
        ));
        i.prompt = Some(crate::item::Prompt {
            wait_secs: 0,
            ask_intent: false,
            max_minutes: 15,
            per_day: 0,
            cooldown_secs: 600,
        });
        let s = state_with(i.clone());
        let mut u = UsageLedger::default();
        let visit = |u: &mut UsageLedger, from: &str, to: &str| {
            u.start_session(
                id,
                crate::allowance::Session {
                    started: at_ts(from),
                    until: at_ts(to),
                    intent: String::new(),
                },
                at(from).date(),
            );
            u.end_sessions(at_ts(to));
        };
        visit(&mut u, "2026-12-07T09:10", "2026-12-07T09:25");
        // The wait (an hour) outlasts the cooldown (10 minutes).
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-07T09:30")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T10:25"))
            }
        );
        u.settle_reentry(&i, at_ts("2026-12-07T09:30"));
        assert!(matches!(
            evaluate(&s, &u, &at("2026-12-07T10:25")).status[&id],
            ItemStatus::Gated { .. }
        ));
        // An open session is never held back.
        u.start_session(
            id,
            crate::allowance::Session {
                started: at_ts("2026-12-07T10:30"),
                until: at_ts("2026-12-07T10:40"),
                intent: String::new(),
            },
            at("2026-12-07T10:30").date(),
        );
        assert!(matches!(
            evaluate(&s, &u, &at("2026-12-07T10:35")).status[&id],
            ItemStatus::Allowed { .. }
        ));
        assert!(
            u.reentry_info(&i, &at("2026-12-07T10:35"))
                .is_some_and(|r| r.entry_open && r.entries_today == 1)
        );
        u.end_session(id, at_ts("2026-12-07T10:38"));
        u.settle_reentry(&i, at_ts("2026-12-07T10:38"));
        // Second visit of the slot: an hour and a half.
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-07T10:45")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T12:08"))
            }
        );
        // The lunch gap: not in force at all.
        assert!(matches!(
            evaluate(&s, &u, &at("2026-12-07T12:05")).status[&id],
            ItemStatus::Scheduled { .. }
        ));
        // The afternoon slot starts the count again: back to one hour.
        visit(&mut u, "2026-12-07T13:05", "2026-12-07T13:10");
        u.settle_reentry(&i, at_ts("2026-12-07T13:10"));
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-07T13:15")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T14:10"))
            }
        );
        // Counted per day instead, it would be the third: two hours.
        let mut per_day = i.clone();
        per_day.reentry = per_day.reentry.map(|r| crate::item::Reentry {
            reset: crate::item::ReentryReset::Day,
            ..r
        });
        assert_eq!(
            evaluate(&state_with(per_day), &u, &at("2026-12-07T13:15")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T15:10"))
            }
        );
        // A short wait: the cooldown is the longer one and holds.
        let mut short = i;
        short.reentry = Some(crate::item::Reentry {
            wait_secs: 60,
            add_secs: 0,
            reset: crate::item::ReentryReset::Day,
        });
        assert_eq!(
            evaluate(&state_with(short), &u, &at("2026-12-07T13:15")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T13:20"))
            }
        );
    }

    #[test]
    fn reentry_after_a_rotating_phase_and_on_unlimited() {
        let id = ItemId(1);
        let lib = PresetLibrary::new();
        let pg = page("https://youtube.com/");
        // Rotate 10 on / 50 off with a two-hour re-entry wait: the wait
        // runs from the end of the allowed phase and outlasts the off phase.
        let rot = reentry_item(
            Allowance::Rotate {
                allowed_minutes: 10,
                blocked_minutes: 50,
            },
            7200,
            0,
        );
        let s = state_with(rot.clone());
        let mut u = UsageLedger::default();
        assert!(!u.record_item(&rot, 300, &at("2026-12-07T10:00")));
        // Partly used and idle: the phase isn't over.
        assert!(matches!(
            evaluate(&s, &u, &at("2026-12-07T10:30")).status[&id],
            ItemStatus::Allowed {
                remaining_secs: 300
            }
        ));
        assert!(u.record_item(&rot, 300, &at("2026-12-07T10:35")));
        assert_eq!(
            evaluate(&s, &u, &at("2026-12-07T11:30")).status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T12:35"))
            }
        );
        assert!(matches!(
            evaluate(&s, &u, &at("2026-12-07T12:35")).status[&id],
            ItemStatus::Allowed { .. }
        ));

        // Unlimited without a prompt: nothing blocked, but use is counted,
        // and after a stretch it waits.
        let un = reentry_item(Allowance::Unlimited, 600, 0);
        let s = state_with(un.clone());
        let mut u = UsageLedger::default();
        let e = evaluate(&s, &u, &at("2026-12-07T10:00"));
        assert_eq!(e.status[&id], ItemStatus::Unlimited);
        assert_eq!(
            page_verdict(&s, &e, &lib, &pg),
            PageVerdict::Count { items: vec![id] }
        );
        assert!(hosts_domains(&s, &e, &lib).is_empty());
        u.record_item(&un, 5, &at("2026-12-07T10:00"));
        let e = evaluate(&s, &u, &at("2026-12-07T10:01"));
        assert_eq!(
            e.status[&id],
            ItemStatus::Blocking {
                until: Some(at_ts("2026-12-07T10:10"))
            }
        );
        assert_eq!(
            page_verdict(&s, &e, &lib, &pg),
            PageVerdict::Block { item: id }
        );
        // Without a re-entry wait, unlimited counts nothing.
        let mut plain = un;
        plain.reentry = None;
        let s = state_with(plain);
        let e = evaluate(&s, &UsageLedger::default(), &at("2026-12-07T10:00"));
        assert_eq!(page_verdict(&s, &e, &lib, &pg), PageVerdict::Allow);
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
