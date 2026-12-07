//! Block items, global settings and the persisted state document.

use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::PolicyError;
use crate::allowance::Allowance;
use crate::apps::AppPattern;
use crate::lock::Lock;
use crate::schedule::{Schedule, WeekSchedule};
use crate::web::{MIN_KEYWORD_LEN, WebPattern};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ItemId(pub u64);

/// Accept a number or a numeric string, because JSON object keys are
/// always strings (`{"1": …}` in maps keyed by item id).
impl<'de> Deserialize<'de> for ItemId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl serde::de::Visitor<'_> for V {
            type Value = ItemId;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an item id")
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<ItemId, E> {
                Ok(ItemId(v))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<ItemId, E> {
                u64::try_from(v).map(ItemId).map_err(E::custom)
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<ItemId, E> {
                v.parse().map(ItemId).map_err(E::custom)
            }
        }
        d.deserialize_any(V)
    }
}

impl std::fmt::Display for ItemId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// Block the listed sites and apps.
    #[default]
    Blocker,
    /// Block every website except the allowed ones ("Monk mode").
    Focus,
}

/// What happens to a blocked web page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebAction {
    /// Replace the tab with the block page (strictest).
    #[default]
    Redirect,
    /// Cover the page and pause its media, keeping the tab as it was.
    Overlay,
}

/// What happens to a blocked app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppAction {
    /// Close apps matched by program, class or Flatpak id; minimise
    /// windows matched by title.
    #[default]
    Auto,
    /// Close the app.
    Close,
    /// Minimise its windows.
    Minimize,
}

/// Website rules of an item.
///
/// For a `Blocker`, `block`, `keywords`, `presets` and `youtube_channels`
/// block, and `allow` carves out exceptions. For a `Focus` item only `allow`
/// is used: everything else on the web is blocked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebRules {
    #[serde(default)]
    pub block: BTreeSet<WebPattern>,
    #[serde(default)]
    pub allow: BTreeSet<WebPattern>,
    #[serde(default)]
    pub keywords: BTreeSet<String>,
    /// Named lists shipped with Stillwater, e.g. `social`, `adult`.
    #[serde(default)]
    pub presets: BTreeSet<String>,
    /// YouTube channel handles (`@name`) or ids (`UC…`), enforced by the extension.
    #[serde(default)]
    pub youtube_channels: BTreeSet<String>,
    /// If set, YouTube pages of any other channel are blocked.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub youtube_allow: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockItem {
    pub id: ItemId,
    pub name: String,
    #[serde(default)]
    pub kind: ItemKind,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub web: WebRules,
    #[serde(default)]
    pub apps: BTreeSet<AppPattern>,
    #[serde(default)]
    pub schedule: Schedule,
    #[serde(default)]
    pub allowance: Allowance,
    /// The allowance only applies during these times (weekly ranges and
    /// calendar dates, read like a weekly schedule); at other moments the
    /// item is in force it blocks the whole time, as with no allowance.
    /// `None`: during all of the item's times. Needs an allowance other
    /// than `None`, and at least one range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowance_during: Option<WeekSchedule>,
    /// The item stops by itself at this time (quick blocks, focus sessions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_until: Option<Timestamp>,
    /// A requested pause starts here (pause delay); blocks until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_from: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<Lock>,
    /// Shown on the block page ("Instead, try…").
    #[serde(default)]
    pub reminders: Vec<String>,
    /// When the item was created (set by the daemon; stopwatch display).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<Timestamp>,
    #[serde(default)]
    pub web_action: WebAction,
    #[serde(default)]
    pub app_action: AppAction,
    /// Gentle prompt: instead of a flat block, ask (after a wait) what you
    /// came to do and let you in for a while.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<Prompt>,
    /// When the item turns itself on, and for how long.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub autostart: Vec<Autostart>,
    /// Hold back desktop notifications while this item is in force
    /// (applied by the tray in your session; display only).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dnd: bool,
    /// Turns the AI image blur on while this item is in force (when the
    /// filter is set to work only with blocks).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub image_blur: bool,
    /// Focus items: `apps` is an allowlist too, and every other app's
    /// windows are minimised while the item is in force.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub monk_apps: bool,
    /// A Writer session: Stillwater Writer ends it when the goal is met.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub writer: bool,
    /// Programs running in a terminal (Claude Code, Codex…) are closed when
    /// this rule blocks them. Off (the default): they keep running and
    /// their windows are kept out of reach (minimised) instead, so no work
    /// in them is cut off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub close_terminal_programs: bool,
    /// Short breaks you may take while it is in force, even when locked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breaks: Option<BreakRule>,
    /// Where (on which networks) it is in force; anywhere by default.
    #[serde(default, skip_serializing_if = "crate::place::Places::is_anywhere")]
    pub places: crate::place::Places,
    /// Re-entry wait: after each entry (a prompt session, a stretch of
    /// use, or a rotating allowed phase) the item blocks for a while.
    /// Needs an allowance other than `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reentry: Option<Reentry>,
    /// Turn the item back on at set times after it was switched off.
    /// Not with autostart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reenable: Option<Reenable>,
}

/// "Prevent re-entry for `wait_secs` from the last entry window; until the
/// day (or these time slots) is finished, each re-entry adds `add_secs` to
/// the wait."
///
/// An entry is a gentle-prompt session (items with a prompt), an allowed
/// phase of a rotating allowance in which it was used, or otherwise a
/// stretch of counted use that ends after
/// [`crate::allowance::STRETCH_IDLE_SECS`] without any. After the n-th
/// entry of the reset period (from 0) ends, the item blocks until its end
/// + `wait_secs` + n × `add_secs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reentry {
    pub wait_secs: u32,
    /// Added to the wait for each entry already made in the reset period
    /// (0 = none).
    #[serde(default)]
    pub add_secs: u32,
    #[serde(default)]
    pub reset: ReentryReset,
}

/// When the count of entries (for `add_secs`) starts again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReentryReset {
    /// Each in-force stretch of the item's schedule (and at local
    /// midnight; an `always` schedule counts per day).
    Slots,
    /// Each local calendar day.
    #[default]
    Day,
}

/// Longest re-entry wait.
pub const MAX_REENTRY_WAIT_SECS: u32 = 7 * 24 * 3600;
/// Largest re-entry increment.
pub const MAX_REENTRY_ADD_SECS: u32 = 24 * 3600;

impl Reentry {
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.wait_secs == 0 || self.wait_secs > MAX_REENTRY_WAIT_SECS {
            return Err(PolicyError::Item(
                "the re-entry wait must be 1 second to 7 days".into(),
            ));
        }
        if self.add_secs > MAX_REENTRY_ADD_SECS {
            return Err(PolicyError::Item(
                "each re-entry can add at most 24 hours to the wait".into(),
            ));
        }
        Ok(())
    }

    /// True when `self` never lets anyone back in sooner than `other`.
    pub fn is_at_least(&self, other: &Self) -> bool {
        self.wait_secs >= other.wait_secs
            && self.add_secs >= other.add_secs
            && self.reset >= other.reset
    }

    /// Seconds to wait after an entry with `n` entries before it in its
    /// reset period.
    pub fn wait_after(&self, n: u32) -> i64 {
        i64::from(self.wait_secs)
            .saturating_add(i64::from(self.add_secs).saturating_mul(i64::from(n)))
    }
}

/// Turn a switched-off item back on at `times` (minutes after local
/// midnight) on `days` (0 = Monday).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reenable {
    pub days: Vec<u8>,
    pub times: Vec<u16>,
}

/// Most times a day an item can be turned back on.
pub const MAX_REENABLE_TIMES: usize = 48;

impl Reenable {
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.days.is_empty() || self.days.len() > 7 || self.days.iter().any(|d| *d > 6) {
            return Err(PolicyError::Item(
                "turning back on needs 1 to 7 days (0 = Monday … 6 = Sunday)".into(),
            ));
        }
        if self.times.is_empty()
            || self.times.len() > MAX_REENABLE_TIMES
            || self.times.iter().any(|t| *t >= 24 * 60)
        {
            return Err(PolicyError::Item(format!(
                "turning back on needs 1 to {MAX_REENABLE_TIMES} times of day (00:00 to 23:59)"
            )));
        }
        Ok(())
    }

    /// Sorted, without repeats.
    pub fn normalize(&mut self) {
        self.days.sort_unstable();
        self.days.dedup();
        self.times.sort_unstable();
        self.times.dedup();
    }

    /// Every listed day and time of `other` is listed in `self` too.
    pub fn covers(&self, other: &Self) -> bool {
        other.days.iter().all(|d| self.days.contains(d))
            && other.times.iter().all(|t| self.times.contains(t))
    }

    /// The first listed moment strictly after `after`, on the local wall
    /// clock: a time skipped by a clock change counts as the moment after
    /// the gap, a repeated one as its first occurrence. Looks 8 days ahead.
    pub fn next_after(&self, after: Timestamp, tz: &jiff::tz::TimeZone) -> Option<Timestamp> {
        let mut times = self.times.clone();
        times.sort_unstable();
        let mut date = after.to_zoned(tz.clone()).date().yesterday().ok()?;
        for _ in 0..=9 {
            let wd = u8::try_from(date.weekday().to_monday_zero_offset()).ok()?;
            if self.days.contains(&wd) {
                for t in &times {
                    let at = date
                        .at(i8::try_from(t / 60).ok()?, i8::try_from(t % 60).ok()?, 0, 0)
                        .to_zoned(tz.clone())
                        .ok()?
                        .timestamp();
                    if at > after {
                        return Some(at);
                    }
                }
            }
            date = date.tomorrow().ok()?;
        }
        None
    }
}

/// Breaks from a block in force: `minutes` long, `per_day` of them, each
/// after typing a random code of `code_chars` characters (0: no code).
/// With `earn_every`, each that many minutes the block is in force earns
/// one more break that day (earned breaks).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BreakRule {
    pub minutes: u32,
    pub per_day: u32,
    #[serde(default)]
    pub code_chars: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub earn_every: u32,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Most breaks a day, earned ones included.
pub const MAX_BREAKS_PER_DAY: u32 = 20;

/// Turns an item on by itself for a while.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Autostart {
    /// When you sign in.
    SignIn { minutes: u32 },
    /// When the computer wakes from sleep.
    Wake { minutes: u32 },
    /// At a time of day (minutes after midnight) on some weekdays
    /// (0 = Monday). If the computer was off then, it still starts later
    /// within the window.
    Daily {
        time: u16,
        days: Vec<u8>,
        minutes: u32,
    },
    /// Once, at a set time.
    Once { at: Timestamp, minutes: u32 },
}

/// Longest autostart run.
pub const MAX_AUTOSTART_MINUTES: u32 = 24 * 60;

impl Autostart {
    pub fn minutes(&self) -> u32 {
        match self {
            Self::SignIn { minutes }
            | Self::Wake { minutes }
            | Self::Daily { minutes, .. }
            | Self::Once { minutes, .. } => *minutes,
        }
    }

    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.minutes() == 0 || self.minutes() > MAX_AUTOSTART_MINUTES {
            return Err(PolicyError::Item(
                "an autostart runs for 1 minute to 24 hours".into(),
            ));
        }
        if let Self::Daily { time, days, .. } = self
            && (*time >= 24 * 60 || days.is_empty() || days.iter().any(|d| *d > 6))
        {
            return Err(PolicyError::Item(
                "a daily autostart needs a time and at least one day".into(),
            ));
        }
        Ok(())
    }

    /// For timed rules: the window `[start, end)` that covers `now` and
    /// started after `last` (the previous firing), if any.
    pub fn due(
        &self,
        now: &jiff::Zoned,
        last: Option<Timestamp>,
    ) -> Option<(Timestamp, Timestamp)> {
        let mins = jiff::SignedDuration::from_mins(i64::from(self.minutes()));
        let ts = now.timestamp();
        let fits = |start: Timestamp| {
            let end = start.checked_add(mins).ok()?;
            (start <= ts && ts < end && last.is_none_or(|l| l < start)).then_some((start, end))
        };
        match self {
            Self::SignIn { .. } | Self::Wake { .. } => None,
            Self::Once { at, .. } => fits(*at),
            Self::Daily { time, days, .. } => {
                // Today's and yesterday's start (a window can cross midnight).
                (0..2).find_map(|back| {
                    let date = now.date().checked_sub(jiff::Span::new().days(back)).ok()?;
                    let wd = u8::try_from(date.weekday().to_monday_zero_offset()).ok()?;
                    if !days.contains(&wd) {
                        return None;
                    }
                    let start = date
                        .at(
                            i8::try_from(time / 60).ok()?,
                            i8::try_from(time % 60).ok()?,
                            0,
                            0,
                        )
                        .to_zoned(now.time_zone().clone())
                        .ok()?
                        .timestamp();
                    fits(start)
                })
            }
        }
    }
}

/// A gentle prompt in front of an item's allowance.
///
/// It only does something when the item has an allowance other than
/// `None`:
///
/// - With a time allowance you pass the prompt to spend allowed time (only
///   time actually on the site counts), and once the allowance is used up
///   the item blocks.
/// - With an `Unlimited` allowance every visit goes through the prompt and
///   ends after `max_minutes`, with `per_day` honoured, but there is no
///   budget to use up. The wait between sessions is the item's re-entry
///   wait.
///
/// An item that blocks the whole time stays fully blocked: the stricter
/// rule wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prompt {
    /// Seconds to wait before you may continue.
    #[serde(default)]
    pub wait_secs: u32,
    /// Ask "what are you here to do?" (shown on screen while you are in).
    #[serde(default = "yes")]
    pub ask_intent: bool,
    /// Longest session one pass can open.
    pub max_minutes: u32,
    /// Sessions allowed per day (0 = no limit).
    #[serde(default)]
    pub per_day: u32,
    /// After a session ends, seconds before another may start. Accepted
    /// for compatibility only: the daemon folds it into the item's
    /// re-entry wait ([`BlockItem::fold_prompt_cooldown`]), so a stored
    /// item always has 0 here.
    #[serde(default)]
    pub cooldown_secs: u32,
}

/// Default shortest intent for gentle prompts.
pub const DEFAULT_MIN_INTENT_CHARS: u32 = 40;
/// Intents are cut to this length.
pub const MAX_INTENT_CHARS: u32 = 200;

fn default_min_intent() -> u32 {
    DEFAULT_MIN_INTENT_CHARS
}

/// Longest gentle-prompt wait or cooldown: one week.
pub const MAX_PROMPT_WAIT_SECS: u32 = 7 * 24 * 3600;

impl Prompt {
    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.max_minutes == 0 || self.max_minutes > 24 * 60 {
            return Err(PolicyError::Item(
                "a prompt session must be 1 minute to 24 hours".into(),
            ));
        }
        if self.wait_secs > MAX_PROMPT_WAIT_SECS || self.cooldown_secs > MAX_PROMPT_WAIT_SECS {
            return Err(PolicyError::Item(
                "the prompt wait and cooldown can be at most 7 days".into(),
            ));
        }
        Ok(())
    }

    /// True when `self` lets in no more than `other`.
    pub fn is_at_most(&self, other: &Self) -> bool {
        let per_day = |n: u32| if n == 0 { u32::MAX } else { n };
        self.wait_secs >= other.wait_secs
            && self.max_minutes <= other.max_minutes
            && per_day(self.per_day) <= per_day(other.per_day)
            && self.cooldown_secs >= other.cooldown_secs
            && (self.ask_intent || !other.ask_intent)
    }
}

fn yes() -> bool {
    true
}

impl BlockItem {
    pub fn new(id: ItemId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            kind: ItemKind::Blocker,
            enabled: true,
            web: WebRules::default(),
            apps: BTreeSet::new(),
            schedule: Schedule::Always,
            allowance: Allowance::None,
            allowance_during: None,
            ends_at: None,
            paused_until: None,
            pause_from: None,
            lock: None,
            reminders: Vec::new(),
            created_at: None,
            web_action: WebAction::Redirect,
            app_action: AppAction::Auto,
            prompt: None,
            autostart: Vec::new(),
            dnd: false,
            image_blur: false,
            monk_apps: false,
            writer: false,
            close_terminal_programs: false,
            breaks: None,
            places: crate::place::Places::default(),
            reentry: None,
            reenable: None,
        }
    }

    /// Whether the allowance applies at `now` (always, unless it is
    /// limited to some times by `allowance_during`).
    pub fn allowance_applies(&self, now: &jiff::Zoned) -> bool {
        self.allowance_during
            .as_ref()
            .is_none_or(|w| w.is_active(now))
    }

    /// The allowance in effect at `now`: `None` outside the times it is
    /// limited to.
    pub fn allowance_at(&self, now: &jiff::Zoned) -> &Allowance {
        if self.allowance_applies(now) {
            &self.allowance
        } else {
            &Allowance::None
        }
    }

    /// Move a gentle prompt's cooldown (the wait after the last session)
    /// into the re-entry wait (the wait after each entry, which with a
    /// prompt is each session), so there is one setting for the wait
    /// between entries. Never looser: the new wait is the longer of the
    /// two (`{cooldown, add 0, per day}` when there was none), and every
    /// session end counts as an entry, the last one included. Without an
    /// allowance the cooldown did nothing and is just cleared. A cooldown
    /// longer than allowed is left for validation to refuse. Returns
    /// whether anything changed.
    pub fn fold_prompt_cooldown(&mut self) -> bool {
        let Some(p) = self.prompt.as_mut() else {
            return false;
        };
        let cooldown = p.cooldown_secs;
        if cooldown == 0 || cooldown > MAX_PROMPT_WAIT_SECS {
            return false;
        }
        p.cooldown_secs = 0;
        if self.allowance != Allowance::None {
            let r = self.reentry.get_or_insert(Reentry {
                wait_secs: 0,
                add_secs: 0,
                reset: ReentryReset::Day,
            });
            r.wait_secs = r.wait_secs.max(cooldown);
        }
        true
    }

    /// Drop calendar dates before `keep_from` from the schedule and from
    /// `allowance_during`. Returns whether anything was dropped.
    pub fn prune_dates_before(&mut self, keep_from: jiff::civil::Date) -> bool {
        let a = self.schedule.prune_dates_before(keep_from);
        let b = self
            .allowance_during
            .as_mut()
            .is_some_and(|w| w.prune_before(keep_from));
        // An allowance whose only times have all passed allows nothing any
        // more: that is "blocked the whole time" (equally strict), which
        // still validates, so the rule can be edited and restored.
        if self
            .allowance_during
            .as_ref()
            .is_some_and(WeekSchedule::is_empty)
        {
            self.allowance = Allowance::None;
            self.allowance_during = None;
            self.reentry = None;
            return true;
        }
        a || b
    }

    /// Finished items (past `ends_at`) no longer enforce anything and may be
    /// changed or deleted freely.
    pub fn is_finished(&self, now: Timestamp) -> bool {
        self.ends_at.is_some_and(|e| now >= e)
    }

    /// The item turns itself on again later (an autostart rule that can
    /// still fire), so the end of one run is not the end of the item.
    pub fn recurs(&self, now: Timestamp) -> bool {
        self.autostart.iter().any(|a| match a {
            Autostart::Once { at, minutes } => at
                .checked_add(jiff::SignedDuration::from_mins(i64::from(*minutes)))
                .is_ok_and(|end| now < end),
            Autostart::SignIn { .. } | Autostart::Wake { .. } | Autostart::Daily { .. } => true,
        })
    }

    /// Whether a lock currently prevents loosening this item. An item that
    /// will run again stays guarded between runs.
    pub fn is_locked(&self, now: Timestamp, tz: &jiff::tz::TimeZone) -> bool {
        (!self.is_finished(now) || self.recurs(now))
            && self
                .lock_needs(now, tz)
                .is_some_and(|n| !matches!(n, crate::lock::LockNeeds::Open { .. }))
    }

    /// What this item's lock needs to open, taking the schedule into
    /// account. `None` without a lock.
    pub fn lock_needs(
        &self,
        now: Timestamp,
        tz: &jiff::tz::TimeZone,
    ) -> Option<crate::lock::LockNeeds> {
        use crate::lock::{LockNeeds, StepKind};
        let lock = self.lock.as_ref()?;
        let in_force = self.lock_in_force(now, tz);
        if !lock.is_combined() && lock.has(StepKind::OutsideSchedule) {
            return Some(if in_force {
                LockNeeds::OutsideSchedule
            } else {
                LockNeeds::Open { until: None }
            });
        }
        // Never while in force (and a combined lock with an
        // outside-schedule step): closed, whatever else was done.
        if in_force {
            return Some(LockNeeds::OutsideSchedule);
        }
        Some(lock.needs_at(now, false))
    }

    /// Whether the item's schedule holds its lock closed right now: the
    /// lock never opens while in force (`hold_while_active`) or has an
    /// outside-schedule step, and the item is in force.
    pub fn lock_in_force(&self, now: Timestamp, tz: &jiff::tz::TimeZone) -> bool {
        self.lock
            .as_ref()
            .is_some_and(|l| l.hold_while_active || l.has(crate::lock::StepKind::OutsideSchedule))
            && self.enabled
            && !self.is_finished(now)
            && self.schedule.is_active(&now.to_zoned(tz.clone()))
    }

    /// The steps of opening this item's lock, with the schedule in mind.
    pub fn lock_steps(
        &self,
        now: Timestamp,
        tz: &jiff::tz::TimeZone,
    ) -> Option<Vec<crate::lock::LockStep>> {
        let lock = self.lock.as_ref()?;
        Some(lock.steps(now, self.lock_in_force(now, tz)))
    }

    /// Re-entry waits and turning back on.
    fn validate_return(&self) -> Result<(), PolicyError> {
        if let Some(r) = &self.reentry {
            if self.allowance == Allowance::None {
                return Err(PolicyError::Item(
                    "this rule blocks the whole time, so there is no entry to wait after; give it an allowance first"
                        .into(),
                ));
            }
            r.validate()?;
        }
        if let Some(r) = &self.reenable {
            if !self.autostart.is_empty() {
                return Err(PolicyError::Item(
                    "this rule turns itself on at set times and is off between its runs, so it can't also be turned back on after you switch it off"
                        .into(),
                ));
            }
            r.validate()?;
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.name.trim().is_empty() || self.name.len() > 200 {
            return Err(PolicyError::Item("name must be 1–200 characters".into()));
        }
        if let Some(p) = &self.prompt {
            p.validate()?;
        }
        self.schedule.validate()?;
        if let Some(w) = &self.allowance_during {
            if self.allowance == Allowance::None {
                return Err(PolicyError::Item(
                    "this rule blocks the whole time, so there is no allowance to limit to some times"
                        .into(),
                ));
            }
            w.validate()?;
            if w.is_empty() {
                return Err(PolicyError::Item(
                    "pick at least one time for the allowance".into(),
                ));
            }
        }
        self.validate_return()?;
        if self.autostart.len() > 16 {
            return Err(PolicyError::Item("at most 16 autostart rules".into()));
        }
        for a in &self.autostart {
            a.validate()?;
        }
        if let Some(k) = self
            .web
            .keywords
            .iter()
            .find(|k| k.trim().chars().count() < MIN_KEYWORD_LEN)
        {
            return Err(PolicyError::Item(format!(
                "keyword {k:?} is shorter than {MIN_KEYWORD_LEN} characters"
            )));
        }
        if let Allowance::Daily { minutes, period } = self.allowance {
            if minutes == 0 {
                return Err(PolicyError::Item(
                    "an allowance needs at least 1 minute".into(),
                ));
            }
            if minutes > period.max_minutes() {
                return Err(PolicyError::Item(format!(
                    "an allowance can't be more than {}",
                    period.length_text()
                )));
            }
        }
        if let Allowance::Rotate {
            allowed_minutes,
            blocked_minutes,
        } = self.allowance
            && (allowed_minutes == 0
                || blocked_minutes == 0
                || u64::from(allowed_minutes) + u64::from(blocked_minutes) > 24 * 60)
        {
            return Err(PolicyError::Item(
                "rotating allowance needs 1–1440 minutes in total".into(),
            ));
        }
        if let Some(b) = self.breaks
            && (!(1..=60).contains(&b.minutes)
                || b.per_day > MAX_BREAKS_PER_DAY
                || (b.per_day == 0 && b.earn_every == 0)
                || (b.earn_every != 0 && !(5..=480).contains(&b.earn_every))
                || b.code_chars > 400)
        {
            return Err(PolicyError::Item(
                "breaks: 1–60 minutes, 0–20 a day (or earned every 5–480 minutes), a code of at most 400 characters".into(),
            ));
        }
        if let Allowance::Rolling { minutes, hours } = self.allowance
            && (minutes == 0
                || hours == 0
                || hours > crate::allowance::MAX_ROLLING_HOURS
                || minutes > hours * 60)
        {
            return Err(PolicyError::Item(
                "rolling allowance needs a window of 1–168 hours and no more minutes than it holds"
                    .into(),
            ));
        }
        if self.reminders.len() > 50 || self.reminders.iter().any(|r| r.len() > 500) {
            return Err(PolicyError::Item("too many or too long reminders".into()));
        }
        Ok(())
    }
}

/// How private / incognito windows are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivateWindows {
    /// Disabled by browser policy.
    Disabled,
    /// Allowed only with the extension running in them (the default).
    #[default]
    WithExtension,
}

/// Global settings. Loosening any of them needs the protection lock open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// Guards loosening of these settings and uninstalling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protection_lock: Option<Lock>,
    /// The friend password opens every lock, not only friend locks.
    #[serde(default)]
    pub friend_is_master: bool,
    /// Close browsers whose Stillwater extension is missing or disabled.
    #[serde(default)]
    pub extension_enforcement: bool,
    #[serde(default)]
    pub private_windows: PrivateWindows,
    /// Block `file://` pages while any blocker is active.
    #[serde(default)]
    pub block_file_urls: bool,
    /// Force SafeSearch and YouTube restricted mode.
    #[serde(default)]
    pub safe_search: bool,
    /// Family-safe DNS (Cloudflare for Families).
    #[serde(default)]
    pub family_dns: bool,
    /// Minutes of warning before a scheduled block starts (0 = none).
    #[serde(default = "five")]
    pub warn_before_block_minutes: u32,
    /// Doom-scroll packs that are on (ids from `data/packs`).
    #[serde(default)]
    pub packs: BTreeSet<String>,
    #[serde(default)]
    pub image_filter: ImageFilter,
    /// Show times as 13:30 instead of 1:30 PM. Display only (never
    /// tightens or loosens anything).
    #[serde(default)]
    pub clock_24h: bool,
    /// Show the on-screen readout of allowance time used and left (and
    /// the intent of an open prompt session). Display only.
    #[serde(default = "yes")]
    pub usage_hud: bool,
    /// Shortest intent a gentle prompt accepts, in characters.
    #[serde(default = "default_min_intent")]
    pub min_intent_chars: u32,
    /// Your own blocklists, downloaded and kept up to date by the daemon.
    /// Each is used as `preset:custom-NAME`.
    #[serde(default)]
    pub custom_lists: BTreeSet<CustomList>,
    /// Pauses allowed per day across all blocks; 0 = no limit.
    #[serde(default)]
    pub pause_limit_per_day: u32,
    /// A pause starts this long after it is asked for.
    #[serde(default)]
    pub pause_delay_secs: u32,
    /// Keep usage statistics this many days (0 = don't collect).
    #[serde(default = "default_stats_days")]
    pub stats_keep_days: u32,
    /// Count tabs in private windows in the statistics.
    #[serde(default)]
    pub stats_private: bool,
    /// While any lock is closed, close tools that could undo blocks
    /// (date & time settings, Timeshift, System Monitor).
    #[serde(default)]
    pub block_tamper_tools: bool,
    /// Apps with a built-in web engine that are not a supported browser.
    #[serde(default)]
    pub web_apps: WebApps,
    /// Executable names of such apps that are fine (Steam, mail…).
    #[serde(default)]
    pub web_app_exceptions: BTreeSet<String>,
    /// Supported browsers you may use (empty = all of them). Others are
    /// closed while extension enforcement is on.
    #[serde(default)]
    pub allowed_browsers: BTreeSet<String>,
    /// The first day of the week (0 = Monday … 6 = Sunday): when weekly
    /// allowances (`"period":"week"`) renew.
    #[serde(default)]
    pub week_starts_on: u8,
    /// Set by the daemon when `week_starts_on` changes: the week then
    /// running lasts until the new day comes after its old end, so no
    /// allowance renews early. Ignored when sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub week_transition: Option<crate::allowance::WeekTransition>,
}

/// What to do about apps that can browse the web without Stillwater.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebApps {
    #[default]
    Allow,
    Warn,
    Close,
}

fn default_stats_days() -> u32 {
    90
}

/// Longest pause delay.
pub const MAX_PAUSE_DELAY_SECS: u32 = 60 * 60;

/// A blocklist from the web (plain domains or hosts-file format).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CustomList {
    /// Short name: lowercase letters, digits and dashes.
    pub name: String,
    /// `https://` address of the list.
    pub url: String,
}

/// Most custom lists one can add.
pub const MAX_CUSTOM_LISTS: usize = 20;

impl CustomList {
    /// The preset name items use for this list.
    pub fn preset(&self) -> String {
        format!("custom-{}", self.name)
    }

    pub fn validate(&self) -> Result<(), PolicyError> {
        let ok_name = !self.name.is_empty()
            && self.name.len() <= 40
            && self
                .name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !ok_name {
            return Err(PolicyError::Item(format!(
                "list name {:?}: use 1–40 lowercase letters, digits or dashes",
                self.name
            )));
        }
        let ok_url = self.url.starts_with("https://")
            && self.url.len() <= 2000
            && !self.url.chars().any(char::is_whitespace);
        if !ok_url {
            return Err(PolicyError::Item(format!(
                "list {}: the address must start with https://",
                self.name
            )));
        }
        Ok(())
    }
}

impl Settings {
    /// When weekly allowances renew.
    pub fn week_start(&self) -> crate::allowance::WeekStart {
        crate::allowance::WeekStart {
            day: self.week_starts_on.min(6),
            transition: self.week_transition,
        }
    }

    /// `strftime` pattern for a time of day in the chosen style.
    pub fn time_pattern(&self) -> &'static str {
        time_pattern(self.clock_24h)
    }
}

pub fn time_pattern(clock_24h: bool) -> &'static str {
    if clock_24h { "%H:%M" } else { "%-I:%M %p" }
}

/// Where images are classified.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisionBackend {
    /// On this computer (CPU).
    #[default]
    Local,
    /// OpenAI's moderation endpoint (free with an OpenAI key).
    OpenaiModeration,
    Anthropic,
    Openai,
    Gemini,
    Openrouter,
}

/// The AI image blur filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageFilter {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub backend: VisionBackend,
    /// Model name for chat backends (empty = the backend's default).
    #[serde(default)]
    pub model: String,
    /// Blur when the unsafe score is at least this many percent.
    #[serde(default = "seventy")]
    pub threshold: u8,
    /// Do not classify on battery (images are shown).
    #[serde(default = "yes")]
    pub pause_on_battery: bool,
    /// Most cloud requests per day; 0 = no limit.
    #[serde(default = "two_thousand")]
    pub daily_cloud_limit: u32,
    /// Blur only while a block with "blur images" is in force.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub only_with_blocks: bool,
}

fn seventy() -> u8 {
    70
}
fn two_thousand() -> u32 {
    2000
}

impl Default for ImageFilter {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: VisionBackend::Local,
            model: String::new(),
            threshold: 70,
            pause_on_battery: true,
            daily_cloud_limit: 2000,
            only_with_blocks: false,
        }
    }
}

fn five() -> u32 {
    5
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            protection_lock: None,
            friend_is_master: false,
            extension_enforcement: false,
            private_windows: PrivateWindows::WithExtension,
            block_file_urls: false,
            safe_search: false,
            family_dns: false,
            warn_before_block_minutes: 5,
            packs: BTreeSet::new(),
            image_filter: ImageFilter::default(),
            clock_24h: false,
            usage_hud: true,
            min_intent_chars: DEFAULT_MIN_INTENT_CHARS,
            custom_lists: BTreeSet::new(),
            pause_limit_per_day: 0,
            pause_delay_secs: 0,
            stats_keep_days: default_stats_days(),
            stats_private: false,
            block_tamper_tools: false,
            web_apps: WebApps::Allow,
            web_app_exceptions: BTreeSet::new(),
            allowed_browsers: BTreeSet::new(),
            week_starts_on: 0,
            week_transition: None,
        }
    }
}

/// The persisted policy document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    pub next_id: u64,
    #[serde(default)]
    pub items: Vec<BlockItem>,
    #[serde(default)]
    pub settings: Settings,
}

/// 2: `preset:adult` became a short list; the big one is `adult-mega`.
pub const STATE_VERSION: u32 = 2;

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            next_id: 1,
            items: Vec::new(),
            settings: Settings::default(),
        }
    }
}

impl State {
    /// Bring an older state document up to [`STATE_VERSION`] without
    /// loosening anything.
    pub fn migrate(&mut self) {
        if self.version < 2 {
            // v1's `adult` was the large list; keep those blocks as strict.
            for i in &mut self.items {
                if i.web.presets.remove("adult") {
                    i.web.presets.insert("adult-mega".into());
                }
            }
        }
        self.version = STATE_VERSION;
    }

    /// [`BlockItem::fold_prompt_cooldown`] for every item. Returns whether
    /// anything changed (worth saving).
    pub fn fold_prompt_cooldowns(&mut self) -> bool {
        let mut changed = false;
        for i in &mut self.items {
            changed |= i.fold_prompt_cooldown();
        }
        changed
    }

    pub fn alloc_id(&mut self) -> ItemId {
        let id = ItemId(self.next_id);
        self.next_id += 1;
        id
    }

    pub fn item(&self, id: ItemId) -> Option<&BlockItem> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn item_mut(&mut self, id: ItemId) -> Option<&mut BlockItem> {
        self.items.iter_mut().find(|i| i.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_windows() {
        let z = |s: &str| -> jiff::Zoned {
            format!("{s}[UTC]")
                .parse()
                .unwrap_or_else(|e| unreachable!("{e}"))
        };
        // Weekdays at 23:30 for 60 minutes.
        let a = Autostart::Daily {
            time: 23 * 60 + 30,
            days: vec![0, 1, 2, 3, 4],
            minutes: 60,
        };
        // 2027-01-15 is a Friday.
        let (start, end) = a
            .due(&z("2027-01-15T23:45"), None)
            .unwrap_or_else(|| unreachable!());
        assert_eq!(start, z("2027-01-15T23:30").timestamp());
        assert_eq!(end, z("2027-01-16T00:30").timestamp());
        // Past midnight, still yesterday's (Friday's) window.
        assert!(a.due(&z("2027-01-16T00:10"), None).is_some());
        // Already fired for it.
        assert!(a.due(&z("2027-01-16T00:10"), Some(start)).is_none());
        // Saturday's start does not count.
        assert!(a.due(&z("2027-01-16T23:40"), None).is_none());
        assert!(a.due(&z("2027-01-15T23:00"), None).is_none());
        assert!(
            Autostart::Daily {
                time: 0,
                days: vec![],
                minutes: 5
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn v1_adult_preset_becomes_mega() {
        let mut s = State {
            version: 1,
            ..State::default()
        };
        let mut i = BlockItem::new(ItemId(1), "a");
        i.web.presets.insert("adult".into());
        s.items.push(i);
        s.migrate();
        assert_eq!(s.version, STATE_VERSION);
        assert!(s.items[0].web.presets.contains("adult-mega"));
        assert!(!s.items[0].web.presets.contains("adult"));
        s.items[0].web.presets.insert("adult".into());
        s.migrate(); // already current: untouched
        assert!(s.items[0].web.presets.contains("adult"));
    }

    #[test]
    fn allowance_times_that_all_passed_become_blocked_the_whole_time() {
        let mut i = BlockItem::new(ItemId(1), "x");
        i.allowance = Allowance::Daily {
            minutes: 20,
            period: crate::allowance::Period::Day,
        };
        let mut w = WeekSchedule::default();
        w.dates.insert(
            jiff::civil::date(2026, 12, 7),
            vec![
                "13:00-17:00"
                    .parse()
                    .unwrap_or_else(|e| unreachable!("{e}")),
            ],
        );
        i.allowance_during = Some(w);
        assert!(i.validate().is_ok());
        assert!(i.prune_dates_before(jiff::civil::date(2026, 12, 9)));
        assert_eq!(i.allowance, Allowance::None);
        assert!(i.allowance_during.is_none());
        assert!(i.validate().is_ok());
    }

    #[test]
    fn allowance_during_json_and_validation() {
        use crate::allowance::Period;
        // Absent: all of the rule's times; not written out.
        let i = BlockItem::new(ItemId(1), "a");
        let j = serde_json::to_value(&i).unwrap_or_default();
        assert!(j.get("allowance_during").is_none());
        // Weekday keys may be left out; dates as in a schedule.
        let i: BlockItem = serde_json::from_str(
            r#"{"id":1,"name":"a","allowance":{"type":"daily","minutes":20},
                "allowance_during":{"mon":["13:00-17:00"],"fri":["13:00-17:00"],
                                    "dates":{"2026-12-25":[]}}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        let w = i.allowance_during.clone().unwrap_or_default();
        assert_eq!(w.mon.len(), 1);
        assert_eq!(w.tue, Vec::new());
        assert_eq!(w.dates.len(), 1);
        assert!(i.validate().is_ok());
        let back: BlockItem = serde_json::from_value(serde_json::to_value(&i).unwrap_or_default())
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back, i);
        // Needs an allowance, and at least one range.
        let mut none = i.clone();
        none.allowance = Allowance::None;
        assert!(none.validate().is_err());
        let mut empty = i.clone();
        empty.allowance_during = Some(WeekSchedule::default());
        assert!(empty.validate().is_err());
        let mut days_off_only = i.clone();
        days_off_only.allowance_during = Some(WeekSchedule {
            dates: [(jiff::civil::date(2026, 12, 25), Vec::new())].into(),
            ..WeekSchedule::default()
        });
        assert!(days_off_only.validate().is_err());
        // Same limits as a schedule.
        let mut many = i.clone();
        many.allowance_during = Some(WeekSchedule {
            mon: vec![crate::schedule::TimeRange::WHOLE_DAY; 49],
            ..WeekSchedule::default()
        });
        assert!(many.validate().is_err());
        for a in [
            Allowance::Unlimited,
            Allowance::Rotate {
                allowed_minutes: 10,
                blocked_minutes: 50,
            },
            Allowance::Rolling {
                minutes: 30,
                hours: 3,
            },
            Allowance::Daily {
                minutes: 60,
                period: Period::Week,
            },
        ] {
            let mut ok = i.clone();
            ok.allowance = a;
            assert!(ok.validate().is_ok());
        }
        // Past dates are dropped with the schedule's.
        let mut old = i;
        assert!(old.prune_dates_before(jiff::civil::date(2027, 1, 1)));
        assert!(old.allowance_during.is_some_and(|w| w.dates.is_empty()));
    }

    #[test]
    fn allowance_limits_are_checked() {
        use crate::allowance::Period;
        let with = |a: Allowance| {
            let mut i = BlockItem::new(ItemId(1), "a");
            i.allowance = a;
            i.validate()
        };
        let daily = |minutes, period| Allowance::Daily { minutes, period };
        // 30 hours a day is impossible.
        let err = with(daily(30 * 60, Period::Day))
            .err()
            .map(|e| e.to_string());
        assert!(
            err.as_deref()
                .is_some_and(|e| e.contains("can't be more than 24 hours a day")),
            "{err:?}"
        );
        assert!(with(daily(0, Period::Day)).is_err());
        assert!(with(daily(1, Period::Day)).is_ok());
        assert!(with(daily(1440, Period::Day)).is_ok());
        assert!(with(daily(1441, Period::Day)).is_err());
        assert!(with(daily(10_080, Period::Week)).is_ok());
        assert!(with(daily(10_081, Period::Week)).is_err());
        assert!(with(daily(44_640, Period::Month)).is_ok());
        assert!(with(daily(44_641, Period::Month)).is_err());
        // Unlimited is valid with or without a prompt.
        assert!(with(Allowance::Unlimited).is_ok());
        let mut i = BlockItem::new(ItemId(1), "a");
        i.allowance = Allowance::Unlimited;
        i.prompt = Some(Prompt {
            wait_secs: 30,
            ask_intent: true,
            max_minutes: 15,
            per_day: 3,
            cooldown_secs: 3600,
        });
        assert!(i.validate().is_ok());
        // An old document with an impossible allowance still loads (the
        // daemon only refuses it when it is created or changed).
        let json = r#"{"id":1,"name":"a","allowance":{"type":"daily","minutes":1800}}"#;
        let old: Result<BlockItem, _> = serde_json::from_str(json);
        assert!(old.is_ok_and(|i| i.validate().is_err()));
    }

    #[test]
    fn prompt_cooldown_folds_into_the_reentry_wait() {
        let prompt = |cooldown_secs| Prompt {
            wait_secs: 30,
            ask_intent: true,
            max_minutes: 15,
            per_day: 3,
            cooldown_secs,
        };
        let r = |wait_secs, add_secs, reset| Reentry {
            wait_secs,
            add_secs,
            reset,
        };
        let mut i = BlockItem::new(ItemId(1), "a");
        i.allowance = Allowance::Unlimited;
        // No wait yet: the cooldown becomes one, per day, adding nothing.
        i.prompt = Some(prompt(600));
        assert!(i.fold_prompt_cooldown());
        assert_eq!(i.prompt.as_ref().map(|p| p.cooldown_secs), Some(0));
        assert_eq!(i.reentry, Some(r(600, 0, ReentryReset::Day)));
        assert!(i.validate().is_ok());
        // Folding again changes nothing.
        assert!(!i.fold_prompt_cooldown());
        // A longer wait is kept; a shorter one grows to the cooldown; the
        // increment and reset period stay.
        i.prompt = Some(prompt(300));
        i.reentry = Some(r(1800, 900, ReentryReset::Slots));
        assert!(i.fold_prompt_cooldown());
        assert_eq!(i.reentry, Some(r(1800, 900, ReentryReset::Slots)));
        i.prompt = Some(prompt(3600));
        assert!(i.fold_prompt_cooldown());
        assert_eq!(i.reentry, Some(r(3600, 900, ReentryReset::Slots)));
        // Without an allowance the cooldown did nothing: just cleared.
        let mut none = BlockItem::new(ItemId(2), "b");
        none.prompt = Some(prompt(600));
        assert!(none.fold_prompt_cooldown());
        assert_eq!(none.prompt.as_ref().map(|p| p.cooldown_secs), Some(0));
        assert_eq!(none.reentry, None);
        // Too long: left for validation to refuse.
        i.prompt = Some(prompt(MAX_PROMPT_WAIT_SECS + 1));
        assert!(!i.fold_prompt_cooldown());
        assert!(i.validate().is_err());
        // No prompt, or no cooldown: nothing to do.
        i.prompt = None;
        assert!(!i.fold_prompt_cooldown());
        i.prompt = Some(prompt(0));
        assert!(!i.fold_prompt_cooldown());
    }

    #[test]
    fn reentry_and_reenable_json_and_validation() {
        let i: BlockItem = serde_json::from_str(
            r#"{"id":1,"name":"a","allowance":{"type":"unlimited"},
                "reentry":{"wait_secs":1800,"add_secs":900,"reset":"slots"},
                "reenable":{"days":[0,1,2,3,4,5,6],"times":[0]}}"#,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(
            i.reentry,
            Some(Reentry {
                wait_secs: 1800,
                add_secs: 900,
                reset: ReentryReset::Slots
            })
        );
        assert!(i.validate().is_ok());
        let j = serde_json::to_value(&i).unwrap_or_default();
        assert_eq!(
            j["reentry"],
            serde_json::json!({"wait_secs":1800,"add_secs":900,"reset":"slots"})
        );
        assert_eq!(
            j["reenable"],
            serde_json::json!({"days":[0,1,2,3,4,5,6],"times":[0]})
        );
        // Defaults: no increment, per day; absent fields stay absent.
        let d: Reentry =
            serde_json::from_str(r#"{"wait_secs":60}"#).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((d.add_secs, d.reset), (0, ReentryReset::Day));
        let plain = serde_json::to_value(BlockItem::new(ItemId(1), "a")).unwrap_or_default();
        assert!(plain.get("reentry").is_none() && plain.get("reenable").is_none());
        // Limits.
        let with = |r: Reentry| {
            let mut x = i.clone();
            x.reentry = Some(r);
            x.validate()
        };
        let r = |w, a| Reentry {
            wait_secs: w,
            add_secs: a,
            reset: ReentryReset::Day,
        };
        assert!(with(r(0, 0)).is_err());
        assert!(with(r(1, 0)).is_ok());
        assert!(with(r(MAX_REENTRY_WAIT_SECS, MAX_REENTRY_ADD_SECS)).is_ok());
        assert!(with(r(MAX_REENTRY_WAIT_SECS + 1, 0)).is_err());
        assert!(with(r(60, MAX_REENTRY_ADD_SECS + 1)).is_err());
        // Only with an allowance.
        let mut none = i.clone();
        none.allowance = Allowance::None;
        assert!(none.validate().is_err());
        none.reentry = None;
        assert!(none.validate().is_ok());
        // Turning back on: not with autostart, and sensible days and times.
        let mut auto = i.clone();
        auto.autostart = vec![Autostart::SignIn { minutes: 30 }];
        let err = auto.validate().err().map(|e| e.to_string());
        assert!(
            err.as_deref()
                .is_some_and(|e| e.contains("turns itself on")),
            "{err:?}"
        );
        let re = |days: Vec<u8>, times: Vec<u16>| {
            let mut x = i.clone();
            x.reenable = Some(Reenable { days, times });
            x.validate()
        };
        assert!(re(vec![], vec![0]).is_err());
        assert!(re(vec![7], vec![0]).is_err());
        assert!(re(vec![0], vec![]).is_err());
        assert!(re(vec![0], vec![1440]).is_err());
        assert!(re(vec![6], vec![1439]).is_ok());
    }

    #[test]
    fn reenable_next_time_is_wall_clock_and_dst_safe() {
        let tz = jiff::tz::TimeZone::get("Europe/Berlin").unwrap_or(jiff::tz::TimeZone::UTC);
        let ts = |s: &str| -> Timestamp {
            s.parse::<jiff::civil::DateTime>()
                .unwrap_or_else(|e| unreachable!("{e}"))
                .to_zoned(tz.clone())
                .unwrap_or_else(|e| unreachable!("{e}"))
                .timestamp()
        };
        let midnight = Reenable {
            days: (0..7).collect(),
            times: vec![0],
        };
        assert_eq!(
            midnight.next_after(ts("2026-12-07T15:00"), &tz),
            Some(ts("2026-12-08T00:00"))
        );
        // Strictly after: at midnight itself, the next one.
        assert_eq!(
            midnight.next_after(ts("2026-12-08T00:00"), &tz),
            Some(ts("2026-12-09T00:00"))
        );
        // Mondays and Wednesdays at 00:00 and 13:00 (2026-12-07 is a Monday).
        let mw = Reenable {
            days: vec![0, 2],
            times: vec![13 * 60, 0],
        };
        assert_eq!(
            mw.next_after(ts("2026-12-07T12:00"), &tz),
            Some(ts("2026-12-07T13:00"))
        );
        assert_eq!(
            mw.next_after(ts("2026-12-07T13:00"), &tz),
            Some(ts("2026-12-09T00:00"))
        );
        assert_eq!(
            mw.next_after(ts("2026-12-09T14:00"), &tz),
            Some(ts("2026-12-14T00:00"))
        );
        // 02:30 doesn't exist on 2027-03-28 in Berlin: it comes right
        // after the gap (03:30 summer time), an hour after 01:30 winter time.
        let night = Reenable {
            days: (0..7).collect(),
            times: vec![2 * 60 + 30],
        };
        let got = night.next_after(ts("2027-03-28T01:00"), &tz);
        assert_eq!(got, Some(ts("2027-03-28T03:30")));
        // 02:30 happens twice on 2027-10-31: the first one counts.
        let got = night.next_after(ts("2027-10-31T01:00"), &tz);
        assert_eq!(
            got.map(Timestamp::as_second),
            Some(ts("2027-10-31T01:00").as_second() + 90 * 60)
        );
    }

    #[test]
    fn custom_list_rules() {
        let ok = CustomList {
            name: "my-list2".into(),
            url: "https://example.com/hosts".into(),
        };
        assert!(ok.validate().is_ok());
        assert_eq!(ok.preset(), "custom-my-list2");
        assert!(
            CustomList {
                name: "Bad Name".into(),
                ..ok.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            CustomList {
                url: "http://example.com".into(),
                ..ok
            }
            .validate()
            .is_err()
        );
    }
}
