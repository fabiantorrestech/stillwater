//! Allowances (per day, week or month), rotating allowed/blocked cycles,
//! unlimited allowances, and sessions opened through a gentle prompt.

use std::collections::BTreeMap;

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp, Zoned};
use serde::{Deserialize, Serialize};

use crate::item::{BlockItem, ItemId, Reentry, ReentryReset};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Allowance {
    /// Blocked whenever the item is in force.
    #[default]
    None,
    /// Allowed with no time budget while the item is in force (the
    /// loosest allowance). With a gentle prompt every visit still goes
    /// through the prompt and ends after its `max_minutes`, with its
    /// `per_day` honoured; it is never used up.
    /// Without a prompt the item blocks nothing.
    Unlimited,
    /// Allowed for `minutes` of use per `period`, then blocked until the
    /// next period starts. `minutes` is 1 to the period's length
    /// ([`Period::max_minutes`]).
    Daily {
        minutes: u32,
        #[serde(default)]
        period: Period,
    },
    /// Allowed for `allowed_minutes` of use, then blocked for
    /// `blocked_minutes` of wall-clock time, repeating.
    Rotate {
        allowed_minutes: u32,
        blocked_minutes: u32,
    },
    /// Allowed for `minutes` of use in any stretch of `hours` (a rolling
    /// window rather than calendar days).
    Rolling { minutes: u32, hours: u32 },
}

/// Most hours a rolling window may span (a week).
pub const MAX_ROLLING_HOURS: u32 = 7 * 24;

/// How often a time allowance renews.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    #[default]
    Day,
    /// Monday to Sunday.
    Week,
    /// Calendar month.
    Month,
}

/// When weekly allowances renew: the first day of the week (0 = Monday …
/// 6 = Sunday), and a longer week while a change of that day is taking
/// effect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeekStart {
    pub day: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<WeekTransition>,
}

/// After the first day of the week changes, the week then running lasts
/// from `from` until the day before `until` (8 to 13 days, more if changed
/// again meanwhile), so a change
/// never renews an allowance sooner than the old day would have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeekTransition {
    pub from: Date,
    pub until: Date,
}

impl WeekStart {
    /// The first day of the week containing `d`.
    pub fn week_of(&self, d: Date) -> Date {
        if let Some(t) = self.transition
            && t.from <= d
            && d < t.until
        {
            return t.from;
        }
        let back = (i64::from(d.weekday().to_monday_zero_offset()) - i64::from(self.day.min(6)))
            .rem_euclid(7);
        d.checked_sub(jiff::Span::new().days(back)).unwrap_or(d)
    }

    /// The first day of the week after the one containing `d`.
    pub fn next_week(&self, d: Date) -> Option<Date> {
        if let Some(t) = self.transition
            && t.from <= d
            && d < t.until
        {
            return Some(t.until);
        }
        self.week_of(d).checked_add(jiff::Span::new().days(7)).ok()
    }

    /// Change the first day of the week to `day` on `today` without
    /// renewing anything sooner: the week running now goes on until the
    /// first `day` on or after its old end.
    #[must_use]
    pub fn change_to(&self, day: u8, today: Date) -> Self {
        if day == self.day {
            return *self;
        }
        let from = self.week_of(today);
        let end = self.next_week(today).unwrap_or(today);
        let ahead = (i64::from(day.min(6)) - i64::from(end.weekday().to_monday_zero_offset()))
            .rem_euclid(7);
        let until = end
            .checked_add(jiff::Span::new().days(ahead))
            .unwrap_or(end);
        Self {
            day,
            transition: Some(WeekTransition { from, until }),
        }
    }

    /// Forget a transition that is over by `today`.
    #[must_use]
    pub fn settled(&self, today: Date) -> Self {
        Self {
            day: self.day,
            transition: self.transition.filter(|t| today < t.until),
        }
    }
}

impl Period {
    /// First day of the period containing `d`; weeks start as `week` says.
    pub fn start(self, d: Date, week: &WeekStart) -> Date {
        match self {
            Self::Day => d,
            Self::Week => week.week_of(d),
            Self::Month => d.first_of_month(),
        }
    }

    /// First day of the next period after the one containing `d`.
    pub fn next_start(self, d: Date, week: &WeekStart) -> Option<Date> {
        match self {
            Self::Day => d.tomorrow().ok(),
            Self::Week => week.next_week(d),
            Self::Month => d
                .first_of_month()
                .checked_add(jiff::Span::new().months(1))
                .ok(),
        }
    }

    /// Most minutes a period holds (a month counts as 31 days).
    pub fn max_minutes(self) -> u32 {
        match self {
            Self::Day => 24 * 60,
            Self::Week => 7 * 24 * 60,
            Self::Month => 31 * 24 * 60,
        }
    }

    /// The period's whole length in words, for error messages.
    pub fn length_text(self) -> &'static str {
        match self {
            Self::Day => "24 hours a day",
            Self::Week => "7 days a week",
            Self::Month => "31 days a month",
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
        }
    }
}

impl Allowance {
    /// True when `self` never allows more use than `other`.
    ///
    /// `None` is the strictest and `Unlimited` the loosest. (A prompt in
    /// front of the allowance is judged separately.)
    pub fn is_at_most(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::None, _) | (_, Self::Unlimited) => true,
            (Self::Unlimited, _) | (_, Self::None) => false,
            // A different period restarts the count (used time is kept per
            // period), so only fewer minutes in the same period is stricter.
            (
                Self::Daily {
                    minutes: a,
                    period: pa,
                },
                Self::Daily {
                    minutes: b,
                    period: pb,
                },
            ) => a <= b && pa == pb,
            // Switching between rotating and daily counting starts the
            // count afresh (a running blocked phase would be lifted), so it
            // never counts as stricter.
            (Self::Daily { .. }, Self::Rotate { .. })
            | (Self::Rotate { .. }, Self::Daily { .. }) => false,
            // Switching between rolling and calendar counting starts the
            // count afresh, so it never counts as stricter.
            (
                Self::Rolling {
                    minutes: a,
                    hours: h,
                },
                Self::Rolling {
                    minutes: b,
                    hours: g,
                },
            ) => a <= b && h >= g,
            (
                Self::Rotate {
                    allowed_minutes: a,
                    blocked_minutes: ab,
                },
                Self::Rotate {
                    allowed_minutes: b,
                    blocked_minutes: bb,
                },
            ) => a <= b && ab >= bb,
            (Self::Rolling { .. } | Self::Daily { .. } | Self::Rotate { .. }, _) => false,
        }
    }
}

/// Usage counters for one item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemUsage {
    /// First local day of the period the counter belongs to.
    pub day: Option<Date>,
    pub used_secs: u64,
    /// Rotating mode: blocked until this instant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_until: Option<Timestamp>,
    /// Rolling mode: seconds used per minute (start of the minute).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<(Timestamp, u32)>,
}

fn window_start(now: Timestamp, hours: u32) -> Timestamp {
    now.checked_sub(SignedDuration::from_hours(i64::from(hours)))
        .unwrap_or(now)
}

/// Where an item's allowance stands right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AllowanceState {
    /// No allowance: always blocking while in force.
    NoAllowance,
    /// Still allowed; this many seconds left.
    Remaining { secs: u64 },
    /// Used up; blocked until this instant (midnight or end of the block phase).
    Exhausted { until: Option<Timestamp> },
    /// Unlimited allowance: never used up. Allowed while in force, or
    /// through the gentle prompt if the item has one.
    Unlimited,
}

/// Time let in through a gentle prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub started: Timestamp,
    pub until: Timestamp,
    /// What the user said they came to do.
    #[serde(default)]
    pub intent: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLedger {
    #[serde(default)]
    pub items: BTreeMap<ItemId, ItemUsage>,
    /// Open prompt sessions.
    #[serde(default)]
    pub sessions: BTreeMap<ItemId, Session>,
    /// Sessions started per item on a local day.
    #[serde(default)]
    pub sessions_today: BTreeMap<ItemId, (Date, u32)>,
    /// When each item's prompt wait started.
    #[serde(default)]
    pub prompt_opened: BTreeMap<ItemId, Timestamp>,
    /// When each item's last session ended (for the cooldown).
    #[serde(default)]
    pub last_session_end: BTreeMap<ItemId, Timestamp>,
    /// When weekly allowances renew (from the settings; not saved here:
    /// the daemon sets it from `Settings::week_start`).
    #[serde(skip)]
    pub week: WeekStart,
    /// Re-entry waits: recent entries per item.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reentry: BTreeMap<ItemId, ReentryState>,
}

/// Without a prompt, a stretch of use (an entry for re-entry waits) ends
/// after this many seconds without counted use.
pub const STRETCH_IDLE_SECS: i64 = 60;
/// Entry ends older than this are forgotten (a reset period is at most a
/// day).
const REENTRY_KEEP_HOURS: i64 = 48;
/// Most entry ends kept per item.
const MAX_REENTRY_ENDS: usize = 1000;

/// Entries of one item with a re-entry wait.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReentryState {
    /// When recent entries ended, oldest first (kept two days).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ends: Vec<Timestamp>,
    /// A stretch of use still open (no prompt): first and last counted use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<(Timestamp, Timestamp)>,
    /// The last prompt session end already counted as an entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_seen: Option<Timestamp>,
}

/// Where an item's re-entry wait stands (for views).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReentryInfo {
    /// Entries already made in the current reset period (the day, or the
    /// schedule's current time slot).
    pub entries_today: u32,
    /// The wait after the next entry ends, in seconds.
    pub next_wait_secs: i64,
    /// Blocked by the wait until then (absent when not waiting).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_until: Option<Timestamp>,
    /// An entry is under way (a prompt session or a stretch of use).
    #[serde(default)]
    pub entry_open: bool,
}

/// The start of the reset period `at` lies in (`None`: the item is out of
/// force then, so the count is 0).
fn reentry_period_start(item: &BlockItem, r: &Reentry, at: &Zoned) -> Option<Timestamp> {
    match r.reset {
        ReentryReset::Day => at.start_of_day().ok().map(|z| z.timestamp()),
        ReentryReset::Slots => item.schedule.run_start_today(at),
    }
}

fn day_start(d: Option<Date>, now: &Zoned) -> Option<Timestamp> {
    d?.to_zoned(now.time_zone().clone())
        .ok()
        .map(|z| z.timestamp())
}

impl UsageLedger {
    /// Seconds left in an open prompt session.
    pub fn session_left(&self, id: ItemId, now: Timestamp) -> Option<u64> {
        let s = self.sessions.get(&id)?;
        let left = s.until.duration_since(now).as_secs();
        (left > 0).then(|| u64::try_from(left).unwrap_or(0))
    }

    /// Sessions already started today for an item.
    pub fn sessions_started(&self, id: ItemId, today: Date) -> u32 {
        self.sessions_today
            .get(&id)
            .filter(|(d, _)| *d == today)
            .map_or(0, |(_, n)| *n)
    }

    pub fn start_session(&mut self, id: ItemId, session: Session, today: Date) {
        let n = self.sessions_started(id, today) + 1;
        self.sessions_today.insert(id, (today, n));
        self.sessions.insert(id, session);
        self.prompt_opened.remove(&id);
    }

    /// When the item's last session ended, counting one whose time is up
    /// but that has not been tidied away yet.
    pub fn session_ended(&self, id: ItemId, now: Timestamp) -> Option<Timestamp> {
        let expired = self
            .sessions
            .get(&id)
            .map(|s| s.until)
            .filter(|u| *u <= now);
        match (expired, self.last_session_end.get(&id).copied()) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// End a session now (early or on time) and remember when.
    pub fn end_session(&mut self, id: ItemId, now: Timestamp) {
        if let Some(s) = self.sessions.remove(&id) {
            self.last_session_end.insert(id, s.until.min(now));
        }
    }

    /// Seconds used in the current period (time allowances only; 0 for
    /// none and unlimited).
    pub fn used(&self, id: ItemId, allowance: &Allowance, now: &Zoned) -> u64 {
        let usage = self.items.get(&id);
        match allowance {
            Allowance::None | Allowance::Unlimited => 0,
            Allowance::Daily { period, .. } => usage
                .filter(|u| u.day == Some(period.start(now.date(), &self.week)))
                .map_or(0, |u| u.used_secs),
            Allowance::Rotate { .. } => usage
                .filter(|u| u.blocked_until.is_none())
                .map_or(0, |u| u.used_secs),
            Allowance::Rolling { hours, .. } => {
                let from = window_start(now.timestamp(), *hours);
                usage.map_or(0, |u| {
                    u.recent
                        .iter()
                        .filter(|(t, _)| *t > from)
                        .map(|(_, s)| u64::from(*s))
                        .sum()
                })
            }
        }
    }

    pub fn state(&self, id: ItemId, allowance: &Allowance, now: &Zoned) -> AllowanceState {
        let usage = self.items.get(&id);
        match allowance {
            Allowance::None => AllowanceState::NoAllowance,
            Allowance::Unlimited => AllowanceState::Unlimited,
            Allowance::Daily { minutes, period } => {
                let limit = u64::from(*minutes) * 60;
                let used = self.used(id, allowance, now);
                if used >= limit {
                    AllowanceState::Exhausted {
                        until: day_start(period.next_start(now.date(), &self.week), now),
                    }
                } else {
                    AllowanceState::Remaining { secs: limit - used }
                }
            }
            Allowance::Rotate {
                allowed_minutes, ..
            } => {
                if let Some(until) = usage.and_then(|u| u.blocked_until)
                    && now.timestamp() < until
                {
                    return AllowanceState::Exhausted { until: Some(until) };
                }
                let used = usage
                    .filter(|u| u.blocked_until.is_none())
                    .map_or(0, |u| u.used_secs);
                let limit = u64::from(*allowed_minutes) * 60;
                AllowanceState::Remaining {
                    secs: limit.saturating_sub(used),
                }
            }
            Allowance::Rolling { minutes, hours } => {
                let limit = u64::from(*minutes) * 60;
                let mut used = self.used(id, allowance, now);
                if used < limit {
                    return AllowanceState::Remaining { secs: limit - used };
                }
                // Blocked until enough of the oldest use leaves the window.
                let from = window_start(now.timestamp(), *hours);
                let window = SignedDuration::from_hours(i64::from(*hours));
                let until = usage.and_then(|u| {
                    u.recent
                        .iter()
                        .filter(|(t, _)| *t > from)
                        .find_map(|(t, s)| {
                            used = used.saturating_sub(u64::from(*s));
                            (used < limit).then(|| t.checked_add(window).ok()).flatten()
                        })
                });
                AllowanceState::Exhausted { until }
            }
        }
    }

    /// Add `secs` of use to an item and advance its cycle.
    pub fn record(&mut self, id: ItemId, allowance: &Allowance, secs: u64, now: &Zoned) {
        let today = now.date();
        let week = self.week;
        let entry = self.items.entry(id).or_default();
        match allowance {
            // Nothing to count against: no budget to use up.
            Allowance::None | Allowance::Unlimited => {}
            Allowance::Daily { period, .. } => {
                let start = period.start(today, &week);
                if entry.day != Some(start) {
                    *entry = ItemUsage {
                        day: Some(start),
                        ..ItemUsage::default()
                    };
                }
                entry.used_secs = entry.used_secs.saturating_add(secs);
            }
            Allowance::Rotate {
                allowed_minutes,
                blocked_minutes,
            } => {
                if let Some(until) = entry.blocked_until {
                    if now.timestamp() < until {
                        return; // still in the blocked phase; nothing counts
                    }
                    entry.blocked_until = None;
                    entry.used_secs = 0;
                }
                entry.day = Some(today);
                entry.used_secs = entry.used_secs.saturating_add(secs);
                if entry.used_secs >= u64::from(*allowed_minutes) * 60 {
                    let block = SignedDuration::from_mins(i64::from(*blocked_minutes));
                    entry.blocked_until = now.timestamp().checked_add(block).ok();
                    entry.used_secs = 0;
                }
            }
            Allowance::Rolling { hours, .. } => {
                let ts = now.timestamp();
                let from = window_start(ts, *hours);
                entry.recent.retain(|(t, _)| *t > from);
                let minute = Timestamp::from_second(ts.as_second() - ts.as_second().rem_euclid(60))
                    .unwrap_or(ts);
                let add = u32::try_from(secs).unwrap_or(u32::MAX);
                match entry.recent.last_mut() {
                    Some((t, s)) if *t == minute => *s = s.saturating_add(add),
                    _ => entry.recent.push((minute, add)),
                }
            }
        }
    }

    /// Drop counters for items that no longer exist.
    pub fn retain(&mut self, mut keep: impl FnMut(ItemId) -> bool) {
        self.items.retain(|id, _| keep(*id));
        self.sessions.retain(|id, _| keep(*id));
        self.sessions_today.retain(|id, _| keep(*id));
        self.prompt_opened.retain(|id, _| keep(*id));
        self.last_session_end.retain(|id, _| keep(*id));
        self.reentry.retain(|id, _| keep(*id));
    }

    /// Add `secs` of counted use to `item`: its allowance, and its
    /// re-entry entries (a stretch of use opens or goes on; a rotating
    /// allowance's used-up phase ends an entry). Returns whether the
    /// re-entry state changed (worth saving).
    pub fn record_item(&mut self, item: &BlockItem, secs: u64, now: &Zoned) -> bool {
        let ts = now.timestamp();
        let blocked = self.reentry_until(item, now).is_some_and(|u| u > ts);
        let phase_before = self.items.get(&item.id).and_then(|u| u.blocked_until);
        self.record(item.id, &item.allowance, secs, now);
        if item.reentry.is_none() || secs == 0 || blocked || item.prompt.is_some() {
            return false;
        }
        let st = self.reentry.entry(item.id).or_default();
        if let Allowance::Rotate { .. } = item.allowance {
            let phase_after = self.items.get(&item.id).and_then(|u| u.blocked_until);
            if phase_after.is_some() && phase_after != phase_before {
                st.ends.push(ts);
                return true;
            }
            return false;
        }
        match st.open {
            Some((start, last)) if ts.duration_since(last).as_secs() < STRETCH_IDLE_SECS => {
                st.open = Some((start, ts.max(last)));
            }
            Some((_, last)) => {
                st.ends.push(last);
                st.open = Some((ts, ts));
            }
            None => st.open = Some((ts, ts)),
        }
        true
    }

    /// Record entries that ended by themselves (a prompt session over, a
    /// stretch without use for [`STRETCH_IDLE_SECS`]) and forget old ones.
    /// Returns whether anything changed.
    pub fn settle_reentry(&mut self, item: &BlockItem, now: Timestamp) -> bool {
        if item.reentry.is_none() {
            return self.reentry.remove(&item.id).is_some();
        }
        let session = if item.prompt.is_some() {
            self.session_ended(item.id, now)
        } else {
            None
        };
        let st = self.reentry.entry(item.id).or_default();
        let before = st.clone();
        if let Some((_, last)) = st.open
            && now.duration_since(last).as_secs() >= STRETCH_IDLE_SECS
        {
            st.ends.push(last);
            st.open = None;
        }
        // Keep ends for the per-day count (48 h) and for as long as any of
        // them can still hold the rule back: a long wait (up to 7 days,
        // plus what each entry adds) must not end early because its entry
        // was forgotten.
        let longest = item.reentry.as_ref().map_or(0, |r| {
            r.wait_after(u32::try_from(st.ends.len() + 1).unwrap_or(u32::MAX))
        });
        let keep_secs = (REENTRY_KEEP_HOURS * 3600).max(longest);
        let keep_from = now
            .checked_sub(SignedDuration::from_secs(keep_secs))
            .unwrap_or(now);
        if let Some(t) = session
            && st.session_seen.is_none_or(|s| t > s)
        {
            st.session_seen = Some(t);
            if t > keep_from {
                st.ends.push(t);
            }
        }
        st.ends.sort_unstable();
        st.ends.dedup();
        st.ends.retain(|e| *e > keep_from);
        if st.ends.len() > MAX_REENTRY_ENDS {
            let drop = st.ends.len() - MAX_REENTRY_ENDS;
            st.ends.drain(..drop);
        }
        *st != before
    }

    /// An item's recent entry ends, with those that ended but are not
    /// recorded yet (see [`Self::settle_reentry`]), oldest first.
    fn reentry_ends(&self, item: &BlockItem, now: Timestamp) -> Vec<Timestamp> {
        let st = self.reentry.get(&item.id);
        let mut ends: Vec<Timestamp> = st.map(|s| s.ends.clone()).unwrap_or_default();
        if let Some((_, last)) = st.and_then(|s| s.open)
            && now.duration_since(last).as_secs() >= STRETCH_IDLE_SECS
        {
            ends.push(last);
        }
        if item.prompt.is_some()
            && let Some(t) = self.session_ended(item.id, now)
            && st.and_then(|s| s.session_seen).is_none_or(|s| t > s)
        {
            ends.push(t);
        }
        ends.sort_unstable();
        ends.dedup();
        ends
    }

    /// Until when `item` is held back by its re-entry wait (the latest of
    /// its entries' ends plus their waits; may be in the past). `None`
    /// without a re-entry wait or entries.
    pub fn reentry_until(&self, item: &BlockItem, now: &Zoned) -> Option<Timestamp> {
        let r = item.reentry.as_ref()?;
        let ends = self.reentry_ends(item, now.timestamp());
        let tz = now.time_zone();
        ends.iter()
            .enumerate()
            .map(|(k, end)| {
                let at = end.to_zoned(tz.clone());
                let n = reentry_period_start(item, r, &at)
                    .map_or(0, |s| ends[..k].iter().filter(|e| **e >= s).count());
                let wait = r.wait_after(u32::try_from(n).unwrap_or(u32::MAX));
                end.checked_add(SignedDuration::from_secs(wait))
                    .unwrap_or(Timestamp::MAX)
            })
            .max()
    }

    /// The re-entry figures shown with an item.
    pub fn reentry_info(&self, item: &BlockItem, now: &Zoned) -> Option<ReentryInfo> {
        let r = item.reentry.as_ref()?;
        let ts = now.timestamp();
        let ends = self.reentry_ends(item, ts);
        let n = reentry_period_start(item, r, now)
            .map_or(0, |s| ends.iter().filter(|e| **e >= s && **e <= ts).count());
        let n = u32::try_from(n).unwrap_or(u32::MAX);
        let st = self.reentry.get(&item.id);
        let stretch_open = st
            .and_then(|s| s.open)
            .is_some_and(|(_, last)| ts.duration_since(last).as_secs() < STRETCH_IDLE_SECS);
        Some(ReentryInfo {
            entries_today: n,
            next_wait_secs: r.wait_after(n),
            blocked_until: self.reentry_until(item, now).filter(|u| *u > ts),
            entry_open: stretch_open
                || (item.prompt.is_some() && self.session_left(item.id, ts).is_some()),
        })
    }

    /// Forget sessions that have ended.
    pub fn end_sessions(&mut self, now: Timestamp) {
        let ended: Vec<ItemId> = self
            .sessions
            .iter()
            .filter(|(_, s)| s.until <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in ended {
            self.end_session(id, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::tz::TimeZone;

    fn at(s: &str) -> Zoned {
        let dt: jiff::civil::DateTime = s.parse().unwrap_or_else(|e| unreachable!("{e}"));
        dt.to_zoned(TimeZone::UTC)
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn daily_resets_next_day() {
        let a = Allowance::Daily {
            minutes: 10,
            period: Period::Day,
        };
        let mut l = UsageLedger::default();
        let id = ItemId(1);
        l.record(id, &a, 600, &at("2026-12-07T10:00"));
        assert!(matches!(
            l.state(id, &a, &at("2026-12-07T10:01")),
            AllowanceState::Exhausted { .. }
        ));
        assert_eq!(
            l.state(id, &a, &at("2026-12-08T00:00")),
            AllowanceState::Remaining { secs: 600 }
        );
    }

    #[test]
    fn rotate_cycles() {
        let a = Allowance::Rotate {
            allowed_minutes: 1,
            blocked_minutes: 5,
        };
        let mut l = UsageLedger::default();
        let id = ItemId(1);
        l.record(id, &a, 30, &at("2026-12-07T10:00"));
        assert_eq!(
            l.state(id, &a, &at("2026-12-07T10:00")),
            AllowanceState::Remaining { secs: 30 }
        );
        l.record(id, &a, 30, &at("2026-12-07T10:01"));
        assert!(matches!(
            l.state(id, &a, &at("2026-12-07T10:03")),
            AllowanceState::Exhausted { .. }
        ));
        assert_eq!(
            l.state(id, &a, &at("2026-12-07T10:06")),
            AllowanceState::Remaining { secs: 60 }
        );
    }

    #[test]
    fn ledger_survives_json() {
        let mut l = UsageLedger::default();
        l.record(
            ItemId(7),
            &Allowance::Daily {
                minutes: 5,
                period: Period::Day,
            },
            30,
            &at("2026-12-07T10:00"),
        );
        let json = serde_json::to_string(&l).unwrap_or_default();
        let back: UsageLedger = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(back, l);
    }

    #[test]
    fn ordering() {
        let d = |m, p| Allowance::Daily {
            minutes: m,
            period: p,
        };
        assert!(Allowance::None.is_at_most(&d(5, Period::Day)));
        assert!(!d(5, Period::Day).is_at_most(&Allowance::None));
        assert!(d(5, Period::Day).is_at_most(&d(6, Period::Day)));
        assert!(!d(60, Period::Week).is_at_most(&d(60, Period::Day)));
        assert!(!d(10, Period::Day).is_at_most(&d(60, Period::Week)));
        // Old documents without a period are per day.
        let old: Allowance =
            serde_json::from_str(r#"{"type":"daily","minutes":5}"#).unwrap_or_default();
        assert_eq!(old, d(5, Period::Day));
    }

    #[test]
    fn unlimited_is_loosest_and_never_used_up() {
        let u = Allowance::Unlimited;
        let json = serde_json::to_string(&u).unwrap_or_default();
        assert_eq!(json, r#"{"type":"unlimited"}"#);
        assert_eq!(
            serde_json::from_str::<Allowance>(&json).unwrap_or_default(),
            u
        );
        let others = [
            Allowance::None,
            Allowance::Daily {
                minutes: 1440,
                period: Period::Day,
            },
            Allowance::Daily {
                minutes: 44_640,
                period: Period::Month,
            },
            Allowance::Rotate {
                allowed_minutes: 50,
                blocked_minutes: 10,
            },
            Allowance::Rolling {
                minutes: 60,
                hours: 3,
            },
        ];
        for o in &others {
            assert!(o.is_at_most(&u), "{o:?} should be at most unlimited");
            assert!(!u.is_at_most(o), "unlimited should not be at most {o:?}");
        }
        assert!(u.is_at_most(&u));
        let mut l = UsageLedger::default();
        let id = ItemId(1);
        let now = at("2026-12-07T10:00");
        l.record(id, &u, 100_000, &now);
        assert_eq!(l.state(id, &u, &now), AllowanceState::Unlimited);
        assert_eq!(l.used(id, &u, &now), 0);
        assert_eq!(
            serde_json::to_string(&AllowanceState::Unlimited).unwrap_or_default(),
            r#"{"type":"unlimited"}"#
        );
    }

    #[test]
    fn weekly_and_monthly_periods() {
        let a = Allowance::Daily {
            minutes: 60,
            period: Period::Week,
        };
        let mut l = UsageLedger::default();
        let id = ItemId(1);
        // 2026-12-07 is a Monday.
        l.record(id, &a, 1800, &at("2026-12-07T10:00"));
        l.record(id, &a, 1800, &at("2026-12-10T10:00"));
        match l.state(id, &a, &at("2026-12-13T23:00")) {
            AllowanceState::Exhausted { until: Some(t) } => {
                assert_eq!(t.to_string(), "2026-12-14T00:00:00Z");
            }
            s => unreachable!("{s:?}"),
        }
        assert_eq!(
            l.state(id, &a, &at("2026-12-14T00:00")),
            AllowanceState::Remaining { secs: 3600 }
        );
        let m = Allowance::Daily {
            minutes: 1,
            period: Period::Month,
        };
        l.record(ItemId(2), &m, 60, &at("2026-12-31T10:00"));
        assert!(matches!(
            l.state(ItemId(2), &m, &at("2026-12-02T10:00")),
            AllowanceState::Exhausted { .. }
        ));
        assert_eq!(
            l.state(ItemId(2), &m, &at("2027-01-01T00:00")),
            AllowanceState::Remaining { secs: 60 }
        );
    }

    #[test]
    fn first_day_of_the_week() {
        let d = |m: i8, day: i8| jiff::civil::date(2026, m, day);
        // 2026-12-07 is a Monday.
        let sunday = WeekStart {
            day: 6,
            transition: None,
        };
        assert_eq!(sunday.week_of(d(12, 7)), d(12, 6));
        assert_eq!(sunday.week_of(d(12, 6)), d(12, 6));
        assert_eq!(sunday.week_of(d(12, 12)), d(12, 6));
        assert_eq!(sunday.next_week(d(12, 12)), Some(d(12, 13)));
        assert_eq!(WeekStart::default().week_of(d(12, 13)), d(12, 7));

        // Moving Monday to Sunday on Saturday the 12th: the week from the
        // 7th runs on to the first Sunday from its old end (the 14th), the
        // 20th, so nothing renews on the 13th.
        let moved = WeekStart::default().change_to(6, d(12, 12));
        assert_eq!(
            moved.transition,
            Some(WeekTransition {
                from: d(12, 7),
                until: d(12, 20)
            })
        );
        assert_eq!(moved.week_of(d(12, 13)), d(12, 7));
        assert_eq!(moved.next_week(d(12, 13)), Some(d(12, 20)));
        assert_eq!(moved.week_of(d(12, 20)), d(12, 20));
        assert_eq!(moved.next_week(d(12, 20)), Some(d(12, 27)));
        assert_eq!(moved.settled(d(12, 20)).transition, None);
        // Monday to Tuesday: an eight-day week.
        let tue = WeekStart::default().change_to(1, d(12, 9));
        assert_eq!(
            tue.transition.map(|t| (t.from, t.until)),
            Some((d(12, 7), d(12, 15)))
        );
        // Changing again during it: never shorter than what runs now.
        let back = tue.change_to(0, d(12, 10));
        assert_eq!(
            back.transition.map(|t| (t.from, t.until)),
            Some((d(12, 7), d(12, 21)))
        );

        // The used time of the week is kept across the change.
        let a = Allowance::Daily {
            minutes: 60,
            period: Period::Week,
        };
        let id = ItemId(1);
        let mut l = UsageLedger::default();
        l.record(id, &a, 3600, &at("2026-12-12T10:00"));
        l.week = moved;
        match l.state(id, &a, &at("2026-12-13T10:00")) {
            AllowanceState::Exhausted { until: Some(t) } => {
                assert_eq!(t.to_string(), "2026-12-20T00:00:00Z");
            }
            s => unreachable!("{s:?}"),
        }
        assert_eq!(
            l.state(id, &a, &at("2026-12-20T00:00")),
            AllowanceState::Remaining { secs: 3600 }
        );
        // Without the transition the 13th would have been a new week.
        l.week = sunday;
        assert_eq!(
            l.state(id, &a, &at("2026-12-13T10:00")),
            AllowanceState::Remaining { secs: 3600 }
        );
        // The setting itself.
        let mut s = crate::item::Settings::default();
        assert_eq!(s.week_start(), WeekStart::default());
        let j = serde_json::to_value(&s).unwrap_or_default();
        assert_eq!(j["week_starts_on"], 0);
        assert!(j.get("week_transition").is_none());
        s.week_starts_on = 6;
        s.week_transition = moved.transition;
        assert_eq!(s.week_start(), moved);
        let old: crate::item::Settings = serde_json::from_str("{}").unwrap_or_default();
        assert_eq!(old.week_starts_on, 0);
    }

    #[test]
    fn rolling_window() {
        let a = Allowance::Rolling {
            minutes: 10,
            hours: 3,
        };
        let id = ItemId(1);
        let mut l = UsageLedger::default();
        let z = |s: &str| {
            s.parse::<jiff::civil::DateTime>()
                .unwrap_or_else(|e| unreachable!("{e}"))
                .to_zoned(jiff::tz::TimeZone::UTC)
                .unwrap_or_else(|e| unreachable!("{e}"))
        };
        for m in 0..6 {
            l.record(id, &a, 60, &z(&format!("2026-12-07T10:0{m}:00")));
        }
        for m in 0..4 {
            l.record(id, &a, 60, &z(&format!("2026-12-07T11:0{m}:00")));
        }
        assert_eq!(l.used(id, &a, &z("2026-12-07T11:05")), 600);
        let AllowanceState::Exhausted { until } = l.state(id, &a, &z("2026-12-07T11:05")) else {
            unreachable!()
        };
        // The first minute (10:00) leaves the window at 13:00.
        assert_eq!(until, Some(z("2026-12-07T13:00").timestamp()));
        assert_eq!(
            l.state(id, &a, &z("2026-12-07T13:00:30")),
            AllowanceState::Remaining { secs: 60 }
        );
        assert!(a.is_at_most(&Allowance::Rolling {
            minutes: 10,
            hours: 2
        }));
        assert!(!a.is_at_most(&Allowance::Rolling {
            minutes: 9,
            hours: 3
        }));
        assert!(
            !Allowance::Rolling {
                minutes: 10,
                hours: 24
            }
            .is_at_most(&Allowance::Daily {
                minutes: 10,
                period: Period::Day
            })
        );
        assert!(!a.is_at_most(&Allowance::Daily {
            minutes: 10,
            period: Period::Day
        }));
    }
}
