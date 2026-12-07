//! Weekly schedules made of time ranges.
//!
//! A range whose end is earlier than its start runs past midnight into the
//! next day, so "22:00–07:00" on Monday covers Monday night and early
//! Tuesday with no gap at midnight.
//!
//! # Calendar dates ("routine + exceptions")
//!
//! A weekly schedule may list calendar dates (`dates`). On a listed date,
//! that date's ranges *replace* the weekday routine for the ranges that
//! start that day:
//!
//! - an empty list turns the rule off that day (a day off, e.g. a holiday);
//! - a date with ranges on a rule whose routine is empty is a one-off.
//!
//! Overnight spill-over belongs to the day the range starts on. The early
//! hours of a date are covered by the date's own ranges, plus the
//! overnight ranges that started the evening before, taken from the
//! previous day's schedule: that day's exception if it is listed itself,
//! otherwise its routine. So a routine Friday 22:00–02:00 still covers
//! 00:00–02:00 on a Saturday listed as a day off, unless that Friday is
//! itself listed (then its own ranges decide).
//!
//! Dates are local civil dates and minutes are wall-clock minutes, like the
//! weekday routine: on a day with a clock change the schedule follows the
//! clock on the wall.

use std::collections::BTreeMap;

use jiff::Zoned;
use jiff::civil::{Date, Weekday};
use serde::{Deserialize, Serialize};

use crate::PolicyError;

/// Minutes in a day.
pub const MINUTES_PER_DAY: u16 = 1440;
/// Minutes in a week.
pub const MINUTES_PER_WEEK: usize = 7 * MINUTES_PER_DAY as usize;
/// Most time ranges on one weekday or one listed date.
pub const MAX_RANGES_PER_DAY: usize = 48;
/// Most calendar dates one schedule may list.
pub const MAX_DATES: usize = 366;

/// A range of minutes within a day, `start` inclusive, `end` exclusive.
/// `end < start` means the range continues into the next day.
/// `start == 0 && end == 1440` is the whole day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TimeRange {
    pub start: u16,
    pub end: u16,
}

impl TimeRange {
    pub const WHOLE_DAY: Self = Self {
        start: 0,
        end: MINUTES_PER_DAY,
    };

    pub fn new(start: u16, end: u16) -> Result<Self, PolicyError> {
        if start >= MINUTES_PER_DAY || end > MINUTES_PER_DAY || start == end {
            return Err(PolicyError::TimeRange(format!(
                "{start}-{end} is not a valid range"
            )));
        }
        Ok(Self { start, end })
    }

    fn wraps(self) -> bool {
        self.end < self.start
    }

    /// The part of this range on the day it starts, `[start, end)`.
    fn first_day(self) -> (u16, u16) {
        (
            self.start,
            if self.wraps() {
                MINUTES_PER_DAY
            } else {
                self.end
            },
        )
    }

    /// The part that spills into the next day, `[0, end)`, if any.
    fn spill(self) -> Option<(u16, u16)> {
        self.wraps().then_some((0, self.end))
    }
}

/// One bit per minute of a day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DayMask([u64; 23]);

impl DayMask {
    const EMPTY: Self = Self([0; 23]);

    fn full() -> Self {
        let mut m = Self::EMPTY;
        m.set(0, MINUTES_PER_DAY);
        m
    }

    /// Mark minutes `[a, b)`, a word at a time.
    fn set(&mut self, a: u16, b: u16) {
        let b = b.min(MINUTES_PER_DAY);
        let mut i = a;
        while i < b {
            let word = i / 64;
            let end = ((word + 1) * 64).min(b);
            let n = end - i;
            let bits = if n == 64 {
                u64::MAX
            } else {
                ((1u64 << n) - 1) << (i % 64)
            };
            self.0[usize::from(word)] |= bits;
            i = end;
        }
    }

    fn get(&self, i: u16) -> bool {
        i < MINUTES_PER_DAY && self.0[usize::from(i / 64)] & (1 << (i % 64)) != 0
    }

    /// The coverage of a day: ranges starting that day, plus the overnight
    /// ranges that started the day before.
    fn of(own: &[TimeRange], prev: &[TimeRange]) -> Self {
        let mut m = Self::EMPTY;
        for r in own {
            let (a, b) = r.first_day();
            m.set(a, b);
        }
        for (a, b) in prev.iter().filter_map(|r| r.spill()) {
            m.set(a, b);
        }
        m
    }

    /// Every minute from `from` on that `other` covers, `self` covers too.
    fn contains_from(&self, other: &Self, from: u16) -> bool {
        (from..MINUTES_PER_DAY).all(|i| !other.get(i) || self.get(i))
    }

    /// The first marked minute from `from` on, a word at a time (bits past
    /// the end of the day are ignored).
    fn first_from(&self, from: u16) -> Option<u16> {
        let mut i = from;
        while i < MINUTES_PER_DAY {
            let rest = self.0[usize::from(i / 64)] >> (i % 64);
            if rest != 0 {
                let m = i + u16::try_from(rest.trailing_zeros()).unwrap_or(64);
                return (m < MINUTES_PER_DAY).then_some(m);
            }
            i = (i / 64 + 1) * 64;
        }
        None
    }

    /// Combine two masks word by word (bits past the end of the day are
    /// never looked at).
    fn zip(self, other: Self, f: impl Fn(u64, u64) -> u64) -> Self {
        let mut out = Self::EMPTY;
        for (o, (a, b)) in out.0.iter_mut().zip(self.0.iter().zip(other.0)) {
            *o = f(*a, b);
        }
        out
    }
}

/// The first wall-clock moment from `now` on (within a week) at a minute
/// that `mask` marks on its date.
fn first_moment(now: &Zoned, mask: impl Fn(Date) -> DayMask) -> Option<jiff::Timestamp> {
    let m0 = minute_of_day(now);
    let mut date = now.date();
    for k in 0..=7 {
        let from = if k == 0 { m0 } else { 0 };
        if let Some(m) = mask(date).first_from(from) {
            let h = i8::try_from(m / 60).ok()?;
            let min = i8::try_from(m % 60).ok()?;
            return date
                .at(h, min, 0, 0)
                .to_zoned(now.time_zone().clone())
                .ok()
                .map(|z| z.timestamp());
        }
        date = date.tomorrow().ok()?;
    }
    None
}

/// Day index 0 = Monday … 6 = Sunday.
fn weekday_index(d: Date) -> usize {
    usize::try_from(d.weekday().to_monday_zero_offset()).unwrap_or(0)
}

/// Minute of the day on the wall clock.
pub fn minute_of_day(now: &Zoned) -> u16 {
    u16::try_from(now.hour()).unwrap_or(0) * 60 + u16::try_from(now.minute()).unwrap_or(0)
}

fn parse_hhmm(s: &str) -> Result<u16, PolicyError> {
    let (h, m) = s
        .split_once(':')
        .ok_or_else(|| PolicyError::TimeRange(format!("{s:?} is not HH:MM")))?;
    let h: u16 = h
        .trim()
        .parse()
        .map_err(|_| PolicyError::TimeRange(format!("bad hour in {s:?}")))?;
    let m: u16 = m
        .trim()
        .parse()
        .map_err(|_| PolicyError::TimeRange(format!("bad minute in {s:?}")))?;
    if h > 24 || m > 59 || (h == 24 && m != 0) {
        return Err(PolicyError::TimeRange(format!("{s:?} is out of range")));
    }
    Ok(h * 60 + m)
}

fn fmt_hhmm(m: u16) -> String {
    format!("{:02}:{:02}", m / 60, m % 60)
}

impl TryFrom<String> for TimeRange {
    type Error = PolicyError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl std::str::FromStr for TimeRange {
    type Err = PolicyError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (a, b) = s
            .split_once('-')
            .ok_or_else(|| PolicyError::TimeRange(format!("{s:?} is not HH:MM-HH:MM")))?;
        Self::new(parse_hhmm(a)?, parse_hhmm(b)?)
    }
}

impl From<TimeRange> for String {
    fn from(r: TimeRange) -> Self {
        r.to_string()
    }
}

impl std::fmt::Display for TimeRange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}", fmt_hhmm(self.start), fmt_hhmm(self.end))
    }
}

/// Ranges for each weekday, Monday first (the routine), and calendar dates
/// whose ranges replace the routine on that date (see the module docs).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WeekSchedule {
    #[serde(default)]
    pub mon: Vec<TimeRange>,
    #[serde(default)]
    pub tue: Vec<TimeRange>,
    #[serde(default)]
    pub wed: Vec<TimeRange>,
    #[serde(default)]
    pub thu: Vec<TimeRange>,
    #[serde(default)]
    pub fri: Vec<TimeRange>,
    #[serde(default)]
    pub sat: Vec<TimeRange>,
    #[serde(default)]
    pub sun: Vec<TimeRange>,
    /// Exceptions: on these dates, these ranges instead of the routine
    /// (empty = off all day). `{"2026-12-25":[],"2026-12-31":["09:00-12:00"]}`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dates: BTreeMap<Date, Vec<TimeRange>>,
}

impl WeekSchedule {
    /// Day index 0 = Monday … 6 = Sunday.
    pub fn day(&self, idx: usize) -> &[TimeRange] {
        match idx % 7 {
            0 => &self.mon,
            1 => &self.tue,
            2 => &self.wed,
            3 => &self.thu,
            4 => &self.fri,
            5 => &self.sat,
            _ => &self.sun,
        }
    }

    pub fn day_mut(&mut self, idx: usize) -> &mut Vec<TimeRange> {
        match idx % 7 {
            0 => &mut self.mon,
            1 => &mut self.tue,
            2 => &mut self.wed,
            3 => &mut self.thu,
            4 => &mut self.fri,
            5 => &mut self.sat,
            _ => &mut self.sun,
        }
    }

    /// The same ranges on the given days (0 = Monday).
    pub fn on_days(days: &[usize], ranges: &[TimeRange]) -> Self {
        let mut s = Self::default();
        for &d in days {
            s.day_mut(d).extend_from_slice(ranges);
        }
        s
    }

    /// Whether minute `minute` of the week (0 = Monday 00:00) is covered by
    /// the weekday routine. Listed dates are ignored here; use
    /// [`Self::covers_at`] for a real moment.
    pub fn covers(&self, minute_of_week: usize) -> bool {
        let minute_of_week = minute_of_week % MINUTES_PER_WEEK;
        let day = minute_of_week / MINUTES_PER_DAY as usize;
        let m = (minute_of_week % MINUTES_PER_DAY as usize) as u16;
        let today = self.day(day).iter().any(|r| {
            if r.wraps() {
                m >= r.start
            } else {
                m >= r.start && m < r.end
            }
        });
        let yesterday = self.day(day + 6).iter().any(|r| r.wraps() && m < r.end);
        today || yesterday
    }

    /// The ranges that start on `date`: its own if the date is listed,
    /// otherwise the routine for its weekday.
    pub fn ranges_on(&self, date: Date) -> &[TimeRange] {
        self.dates
            .get(&date)
            .map_or_else(|| self.day(weekday_index(date)), Vec::as_slice)
    }

    /// Whether minute `minute` (wall clock) of `date` is covered, with the
    /// listed dates taken into account.
    pub fn covers_at(&self, date: Date, minute: u16) -> bool {
        let today = self.ranges_on(date).iter().any(|r| {
            let (a, b) = r.first_day();
            minute >= a && minute < b
        });
        today
            || date.yesterday().is_ok_and(|y| {
                self.ranges_on(y)
                    .iter()
                    .any(|r| r.wraps() && minute < r.end)
            })
    }

    fn routine_mask(&self, day: usize) -> DayMask {
        DayMask::of(self.day(day), self.day(day + 6))
    }

    fn date_mask(&self, date: Date) -> DayMask {
        let prev = date.yesterday().map_or(&[][..], |y| self.ranges_on(y));
        DayMask::of(self.ranges_on(date), prev)
    }

    /// Dates whose coverage may differ from the routine: each listed date
    /// and the day after it (its overnight spill-over).
    fn touched_dates(&self) -> impl Iterator<Item = Date> + '_ {
        self.dates
            .keys()
            .flat_map(|d| std::iter::once(*d).chain(d.tomorrow().ok()))
    }

    /// Drop listed dates before `keep_from`. Pass yesterday: its overnight
    /// ranges still reach into today. Returns whether anything was dropped.
    pub fn prune_before(&mut self, keep_from: Date) -> bool {
        let before = self.dates.len();
        self.dates.retain(|d, _| *d >= keep_from);
        self.dates.len() != before
    }

    /// Whether `now` (wall clock, listed dates included) is covered.
    pub fn is_active(&self, now: &Zoned) -> bool {
        self.covers_at(now.date(), minute_of_day(now))
    }

    /// Covers no time at all: no ranges in the routine or on any date.
    pub fn is_empty(&self) -> bool {
        (0..7).all(|d| self.day(d).is_empty()) && self.dates.values().all(Vec::is_empty)
    }

    /// The coverage of `schedule` on `date`; a cycle counts as covering
    /// everything (it has no calendar pattern).
    fn in_force_mask(schedule: &Schedule, date: Date) -> DayMask {
        match schedule {
            Schedule::Cycle(_) => DayMask::full(),
            s => s.date_mask(date),
        }
    }

    /// For an allowance limited to `self` on an item with `schedule`, at a
    /// moment `self` doesn't cover: the next moment, within a week, at
    /// which `self` covers the minute (the allowance applies again) or
    /// `schedule` doesn't (the item is no longer in force).
    pub fn next_covered_or_off(&self, schedule: &Schedule, now: &Zoned) -> Option<jiff::Timestamp> {
        first_moment(now, |d| {
            self.date_mask(d)
                .zip(Self::in_force_mask(schedule, d), |a, s| a | !s)
        })
    }

    /// For an allowance limited to `self` on an item with `schedule`, at a
    /// moment `self` covers: the next moment, within a week, at which
    /// `schedule` is in force but `self` doesn't cover it (the allowance
    /// stops applying while the item still is).
    pub fn next_uncovered_in(&self, schedule: &Schedule, now: &Zoned) -> Option<jiff::Timestamp> {
        first_moment(now, |d| {
            self.date_mask(d)
                .zip(Self::in_force_mask(schedule, d), |a, s| !a & s)
        })
    }

    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.dates.len() > MAX_DATES {
            return Err(PolicyError::TimeRange(format!(
                "a schedule can list at most {MAX_DATES} dates"
            )));
        }
        if (0..7).any(|d| self.day(d).len() > MAX_RANGES_PER_DAY)
            || self.dates.values().any(|r| r.len() > MAX_RANGES_PER_DAY)
        {
            return Err(PolicyError::TimeRange(format!(
                "at most {MAX_RANGES_PER_DAY} time slots a day"
            )));
        }
        Ok(())
    }
}

/// When an item is in force.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Schedule {
    #[default]
    Always,
    Weekly(WeekSchedule),
    /// Pomodoro-style cycles from `start`: `work_minutes` blocked, then
    /// `break_minutes` free, `rounds` times.
    Cycle(Cycle),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cycle {
    pub start: jiff::Timestamp,
    pub work_minutes: u32,
    pub break_minutes: u32,
    pub rounds: u32,
    /// Every `long_every` rounds the break is `long_break_minutes` instead
    /// (0 = never).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub long_break_minutes: u32,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub long_every: u32,
    /// Start each work round by itself after a break. When off, the break
    /// lasts until you press Start.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub auto_start: bool,
    /// Without auto start: work rounds started so far (the first starts
    /// with the session).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub started_rounds: u32,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(v: &u32) -> bool {
    *v == 0
}

fn yes() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_true(v: &bool) -> bool {
    *v
}

/// Where `t` falls in a cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CyclePhase {
    /// Round (from 1), working, seconds left in the work phase.
    Work { round: u32, left: i64 },
    /// Round (from 1) whose break this is, seconds left in it.
    Break { round: u32, left: i64 },
    /// Break over; round `round` starts when you press Start.
    Waiting { round: u32 },
}

impl Cycle {
    fn break_secs(&self, round: u32) -> i64 {
        let long = self.long_every > 0
            && self.long_break_minutes > 0
            && (round + 1) % self.long_every == 0;
        i64::from(if long {
            self.long_break_minutes
        } else {
            self.break_minutes
        }) * 60
    }

    /// (round from 0, work start, work end, round end) offsets from `start`.
    fn rounds_iter(&self) -> impl Iterator<Item = (u32, i64, i64, i64)> + '_ {
        let work = i64::from(self.work_minutes) * 60;
        let mut at = 0i64;
        (0..self.rounds.min(1000)).map(move |r| {
            let ws = at;
            let we = ws + work;
            at = we + self.break_secs(r);
            (r, ws, we, at)
        })
    }

    /// Seconds from `start` to `t` (negative before the start).
    fn offset(&self, t: jiff::Timestamp) -> i64 {
        t.as_second() - self.start.as_second()
    }

    /// The round (from 0) whose start is still to be confirmed by the user.
    fn needs_start(&self, round: u32) -> bool {
        !self.auto_start && round + 1 > self.started_rounds.max(1)
    }

    pub fn phase_at(&self, t: jiff::Timestamp) -> Option<CyclePhase> {
        let off = self.offset(t);
        if off < 0 || self.work_minutes == 0 {
            return None;
        }
        for (r, ws, we, end) in self.rounds_iter() {
            if self.needs_start(r) && off >= ws {
                return Some(CyclePhase::Waiting { round: r + 1 });
            }
            if off < we {
                return Some(CyclePhase::Work {
                    round: r + 1,
                    left: we - off,
                });
            }
            // The last round has no break.
            if off < end && r + 1 < self.rounds {
                return Some(CyclePhase::Break {
                    round: r + 1,
                    left: end - off,
                });
            }
        }
        None
    }

    pub fn is_active_at(&self, t: jiff::Timestamp) -> bool {
        matches!(self.phase_at(t), Some(CyclePhase::Work { .. }))
    }

    /// When the last work phase ends (if every round starts on time).
    pub fn end(&self) -> jiff::Timestamp {
        let secs = self.rounds_iter().last().map_or(0, |(_, _, we, _)| we);
        self.start
            .checked_add(jiff::SignedDuration::from_secs(secs.max(0)))
            .unwrap_or(self.start)
    }

    /// Minutes until the next work phase, `Some(0)` during one.
    pub fn minutes_until_active(&self, t: jiff::Timestamp) -> Option<usize> {
        let off = self.offset(t);
        if off < 0 {
            return usize::try_from((-off + 59) / 60).ok();
        }
        match self.phase_at(t)? {
            CyclePhase::Work { .. } => Some(0),
            CyclePhase::Waiting { .. } => None,
            CyclePhase::Break { left, .. } => usize::try_from((left + 59) / 60).ok(),
        }
    }

    /// (round number from 1, is work phase, seconds left in phase).
    pub fn phase(&self, t: jiff::Timestamp) -> Option<(u32, bool, i64)> {
        match self.phase_at(t)? {
            CyclePhase::Work { round, left } => Some((round, true, left)),
            CyclePhase::Break { round, left } => Some((round, false, left)),
            CyclePhase::Waiting { round } => Some((round, false, 0)),
        }
    }

    /// Start the waiting round now: the rest of the cycle shifts later.
    pub fn start_round(&mut self, now: jiff::Timestamp) -> bool {
        let Some(CyclePhase::Waiting { round }) = self.phase_at(now) else {
            return false;
        };
        let Some((_, ws, _, _)) = self.rounds_iter().nth((round - 1) as usize) else {
            return false;
        };
        let late = self.offset(now) - ws;
        self.start = self
            .start
            .checked_add(jiff::SignedDuration::from_secs(late.max(0)))
            .unwrap_or(self.start);
        self.started_rounds = round;
        true
    }
}

/// Minute of the week for a zoned time, Monday 00:00 = 0.
pub fn minute_of_week(now: &Zoned) -> usize {
    let day = match now.weekday() {
        Weekday::Monday => 0,
        Weekday::Tuesday => 1,
        Weekday::Wednesday => 2,
        Weekday::Thursday => 3,
        Weekday::Friday => 4,
        Weekday::Saturday => 5,
        Weekday::Sunday => 6,
    };
    day * MINUTES_PER_DAY as usize + now.hour() as usize * 60 + now.minute() as usize
}

impl Schedule {
    pub fn is_active(&self, now: &Zoned) -> bool {
        match self {
            Self::Cycle(c) => c.is_active_at(now.timestamp()),
            _ => self.covers_at(now.date(), minute_of_day(now)),
        }
    }

    /// Coverage of a wall-clock minute of a local date, listed dates
    /// included. A cycle has no calendar pattern and covers nothing here.
    pub fn covers_at(&self, date: Date, minute: u16) -> bool {
        match self {
            Self::Always => true,
            Self::Weekly(w) => w.covers_at(date, minute),
            Self::Cycle(_) => false,
        }
    }

    /// The coverage of one weekday of the routine (no dates).
    fn routine_mask(&self, day: usize) -> DayMask {
        match self {
            Self::Always => DayMask::full(),
            Self::Weekly(w) => w.routine_mask(day),
            Self::Cycle(_) => DayMask::EMPTY,
        }
    }

    fn date_mask(&self, date: Date) -> DayMask {
        match self {
            Self::Always => DayMask::full(),
            Self::Weekly(w) => w.date_mask(date),
            Self::Cycle(_) => DayMask::EMPTY,
        }
    }

    fn touched_dates(&self) -> Vec<Date> {
        match self {
            Self::Weekly(w) => w.touched_dates().collect(),
            _ => Vec::new(),
        }
    }

    /// True when every moment from `now` on that `other` covers, `self`
    /// covers too.
    ///
    /// The routine must cover at least as much on every weekday (it applies
    /// to every date not listed, forever), and each date listed in either
    /// schedule, and the day after it (overnight spill-over), must be
    /// covered at least as much from now on. Dates before today don't
    /// matter.
    pub fn is_superset_of(&self, other: &Self, now: &Zoned) -> bool {
        match (self, other) {
            (Self::Always, _) => true,
            (Self::Cycle(a), Self::Cycle(b)) => a == b,
            // A weekly schedule only contains a cycle if it covers
            // everything from now on.
            (Self::Weekly(_), Self::Cycle(_)) => self.is_superset_of(&Self::Always, now),
            (Self::Cycle(_), _) => false,
            _ => {
                let routine = (0..7).all(|d| {
                    self.routine_mask(d)
                        .contains_from(&other.routine_mask(d), 0)
                });
                let today = now.date();
                let minute = minute_of_day(now);
                routine
                    && self
                        .touched_dates()
                        .into_iter()
                        .chain(other.touched_dates())
                        .filter(|d| *d >= today)
                        .all(|d| {
                            let from = if d == today { minute } else { 0 };
                            self.date_mask(d).contains_from(&other.date_mask(d), from)
                        })
            }
        }
    }

    /// Minutes from `now` until the schedule next becomes active, within the
    /// next week (wall-clock minutes, listed dates included). `Some(0)`
    /// when already active.
    pub fn minutes_until_active(&self, now: &Zoned) -> Option<usize> {
        if let Self::Cycle(c) = self {
            return c.minutes_until_active(now.timestamp());
        }
        let m0 = minute_of_day(now);
        let mut date = now.date();
        for k in 0..=7usize {
            let from = if k == 0 { m0 } else { 0 };
            if let Some(m) = self.date_mask(date).first_from(from) {
                let mins = k * MINUTES_PER_DAY as usize + usize::from(m) - usize::from(m0);
                return (mins <= MINUTES_PER_WEEK).then_some(mins);
            }
            date = date.tomorrow().ok()?;
        }
        None
    }

    /// While this schedule is in force at `now` and an allowance limited
    /// to `during` (all of the schedule's times if `None`) applies: the end
    /// of that stretch, the first moment either stops (the schedule's run
    /// ends, or `during` stops covering), date-aware, on the wall clock. A
    /// cycle's run is its current work phase. `None` when the allowance
    /// doesn't apply now, or nothing ends within a week.
    pub fn allowed_stretch_end(
        &self,
        during: Option<&WeekSchedule>,
        now: &Zoned,
    ) -> Option<jiff::Timestamp> {
        if !self.is_active(now) || during.is_some_and(|w| !w.is_active(now)) {
            return None;
        }
        let ts = now.timestamp();
        let calendar = first_moment(now, |d| {
            let allowed = during.map_or_else(DayMask::full, |w| w.date_mask(d));
            allowed.zip(WeekSchedule::in_force_mask(self, d), |a, s| !(a & s))
        });
        let work_end = match self {
            Self::Cycle(c) => match c.phase_at(ts) {
                Some(CyclePhase::Work { left, .. }) => {
                    ts.checked_add(jiff::SignedDuration::from_secs(left)).ok()
                }
                _ => None,
            },
            _ => None,
        };
        let end = match (calendar, work_end) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }?;
        (end.duration_since(ts) <= jiff::SignedDuration::from_hours(7 * 24)).then_some(end)
    }

    /// The start of the in-force stretch that `now` lies in, but no earlier
    /// than today's local midnight; `None` when not in force at `now`. A
    /// cycle's stretch is its current work phase; `always` starts at
    /// midnight.
    pub fn run_start_today(&self, now: &Zoned) -> Option<jiff::Timestamp> {
        let midnight = now.start_of_day().ok()?.timestamp();
        match self {
            Self::Always => Some(midnight),
            Self::Cycle(c) => match c.phase_at(now.timestamp())? {
                CyclePhase::Work { left, .. } => {
                    let start = now
                        .timestamp()
                        .checked_add(jiff::SignedDuration::from_secs(
                            left - i64::from(c.work_minutes) * 60,
                        ))
                        .ok()?;
                    Some(start.max(midnight))
                }
                _ => None,
            },
            Self::Weekly(w) => {
                let mask = w.date_mask(now.date());
                let m = minute_of_day(now);
                if !mask.get(m) {
                    return None;
                }
                let mut start = m;
                while start > 0 && mask.get(start - 1) {
                    start -= 1;
                }
                if start == 0 {
                    return Some(midnight);
                }
                now.date()
                    .at(
                        i8::try_from(start / 60).ok()?,
                        i8::try_from(start % 60).ok()?,
                        0,
                        0,
                    )
                    .to_zoned(now.time_zone().clone())
                    .ok()
                    .map(|z| z.timestamp().max(midnight))
            }
        }
    }

    pub fn validate(&self) -> Result<(), PolicyError> {
        match self {
            Self::Weekly(w) => w.validate(),
            _ => Ok(()),
        }
    }

    /// Drop listed dates before `keep_from` (see
    /// [`WeekSchedule::prune_before`]).
    pub fn prune_dates_before(&mut self, keep_from: Date) -> bool {
        match self {
            Self::Weekly(w) => w.prune_before(keep_from),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> TimeRange {
        s.parse().unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn pomodoro_cycle() {
        let t0 = jiff::Timestamp::from_second(1_800_000_000).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
        let at = |m: i64| {
            t0.checked_add(jiff::SignedDuration::from_mins(m))
                .unwrap_or(t0)
        };
        let c = Cycle {
            start: t0,
            work_minutes: 25,
            break_minutes: 5,
            rounds: 2,
            long_break_minutes: 0,
            long_every: 0,
            auto_start: true,
            started_rounds: 0,
        };
        assert!(!c.is_active_at(at(-1)));
        assert!(c.is_active_at(at(0)) && c.is_active_at(at(24)));
        assert!(!c.is_active_at(at(25)) && !c.is_active_at(at(29)));
        assert!(c.is_active_at(at(30)) && c.is_active_at(at(54)));
        assert!(!c.is_active_at(at(55)) && !c.is_active_at(at(60)));
        assert_eq!(c.end(), at(55));
        assert_eq!(c.minutes_until_active(at(26)), Some(4));
        assert_eq!(c.minutes_until_active(at(56)), None);
        assert_eq!(c.phase(at(31)), Some((2, true, 24 * 60)));
        let s = Schedule::Cycle(c);
        assert!(Schedule::Always.is_superset_of(&s, &mon()));
        assert!(s.is_superset_of(&s, &mon()));
        assert!(!s.is_superset_of(&Schedule::Always, &mon()));
        // Long break after every 2nd round, manual start.
        let mut m = Cycle {
            start: t0,
            work_minutes: 25,
            break_minutes: 5,
            rounds: 4,
            long_break_minutes: 20,
            long_every: 2,
            auto_start: false,
            started_rounds: 1,
        };
        assert_eq!(
            m.phase_at(at(26)),
            Some(CyclePhase::Break {
                round: 1,
                left: 4 * 60
            })
        );
        assert_eq!(m.phase_at(at(31)), Some(CyclePhase::Waiting { round: 2 }));
        assert!(!m.is_active_at(at(40)));
        assert!(m.start_round(at(40)));
        assert!(m.is_active_at(at(40)) && m.is_active_at(at(64)));
        // Round 2's break is the long one: 65..85.
        assert_eq!(
            m.phase_at(at(70)),
            Some(CyclePhase::Break {
                round: 2,
                left: 15 * 60
            })
        );
        let mut a = m;
        a.auto_start = true;
        assert!(a.is_active_at(at(85)));
    }

    #[test]
    fn parses_and_displays() {
        assert_eq!(r("09:00-17:30").to_string(), "09:00-17:30");
        assert_eq!(r("00:00-24:00"), TimeRange::WHOLE_DAY);
        assert!("09:00-09:00".parse::<TimeRange>().is_err());
        assert!("25:00-26:00".parse::<TimeRange>().is_err());
    }

    #[test]
    fn overnight_range_has_no_midnight_gap() {
        let s = WeekSchedule::on_days(&[0], &[r("22:00-07:00")]);
        let mon = 0;
        let tue = MINUTES_PER_DAY as usize;
        assert!(!s.covers(mon + 21 * 60 + 59));
        assert!(s.covers(mon + 22 * 60));
        assert!(s.covers(mon + 23 * 60 + 59));
        assert!(s.covers(tue)); // midnight
        assert!(s.covers(tue + 6 * 60 + 59));
        assert!(!s.covers(tue + 7 * 60));
    }

    #[test]
    fn sunday_overnight_wraps_to_monday() {
        let s = WeekSchedule::on_days(&[6], &[r("23:00-01:00")]);
        assert!(s.covers(0)); // Monday 00:00
        assert!(!s.covers(60));
    }

    #[test]
    fn superset() {
        let wide = Schedule::Weekly(WeekSchedule::on_days(&[0, 1, 2, 3, 4], &[r("08:00-18:00")]));
        let narrow = Schedule::Weekly(WeekSchedule::on_days(&[0, 2], &[r("09:00-17:00")]));
        assert!(wide.is_superset_of(&narrow, &mon()));
        assert!(!narrow.is_superset_of(&wide, &mon()));
        assert!(Schedule::Always.is_superset_of(&wide, &mon()));
        assert!(!wide.is_superset_of(&Schedule::Always, &mon()));
    }

    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use proptest::prelude::*;

    /// Monday 2026-12-07 10:00 UTC.
    fn mon() -> Zoned {
        at(date(2026, 12, 7), 10, 0)
    }

    fn at(d: Date, h: i8, m: i8) -> Zoned {
        d.at(h, m, 0, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn weekly(days: &[usize], ranges: &[&str], dates: &[(Date, &[&str])]) -> Schedule {
        let rs: Vec<TimeRange> = ranges.iter().map(|s| r(s)).collect();
        let mut w = WeekSchedule::on_days(days, &rs);
        for (d, rs) in dates {
            w.dates.insert(*d, rs.iter().map(|s| r(s)).collect());
        }
        Schedule::Weekly(w)
    }

    #[test]
    fn dates_json() {
        let s = weekly(
            &[0],
            &["09:00-17:00"],
            &[
                (date(2026, 12, 25), &[]),
                (date(2026, 12, 31), &["09:00-12:00", "22:00-02:00"]),
            ],
        );
        let j = serde_json::to_value(&s).unwrap_or_default();
        assert_eq!(
            j["dates"],
            serde_json::json!({"2026-12-25":[],"2026-12-31":["09:00-12:00","22:00-02:00"]})
        );
        let back: Schedule = serde_json::from_value(j).unwrap_or_default();
        assert_eq!(back, s);
        // Without dates the field is left out, and old data still loads.
        let plain = weekly(&[0], &["09:00-17:00"], &[]);
        let j = serde_json::to_value(&plain).unwrap_or_default();
        assert!(j.get("dates").is_none());
        let old: Schedule =
            serde_json::from_str(r#"{"type":"weekly","mon":["09:00-17:00"]}"#).unwrap_or_default();
        assert_eq!(old, plain);
        assert!(
            serde_json::from_str::<Schedule>(r#"{"type":"weekly","dates":{"2026-02-30":[]}}"#)
                .is_err()
        );
    }

    #[test]
    fn a_listed_date_replaces_the_routine() {
        // Weekdays 09-17; Christmas (a Friday) off; 2026-12-31 (Thursday)
        // only in the morning and late evening; Saturday 2026-12-12 a
        // one-off afternoon.
        let s = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[
                (date(2026, 12, 25), &[]),
                (date(2026, 12, 31), &["09:00-12:00", "22:00-02:00"]),
                (date(2026, 12, 12), &["13:00-15:00"]),
            ],
        );
        assert!(s.is_active(&at(date(2026, 12, 24), 10, 0)));
        assert!(!s.is_active(&at(date(2026, 12, 25), 10, 0)));
        assert!(s.is_active(&at(date(2026, 12, 31), 11, 59)));
        assert!(!s.is_active(&at(date(2026, 12, 31), 12, 0)));
        assert!(!s.is_active(&at(date(2026, 12, 31), 16, 0)));
        assert!(s.is_active(&at(date(2026, 12, 31), 23, 0)));
        // The overnight range runs into New Year's Day.
        assert!(s.is_active(&at(date(2027, 1, 1), 1, 59)));
        assert!(!s.is_active(&at(date(2027, 1, 1), 2, 0)));
        assert!(s.is_active(&at(date(2027, 1, 1), 9, 0)));
        assert!(s.is_active(&at(date(2026, 12, 12), 14, 0)));
        assert!(!s.is_active(&at(date(2026, 12, 19), 14, 0)));
        // "Starts in": Thursday 24th 18:00 → Monday 28th 09:00, skipping
        // Christmas and the weekend.
        assert_eq!(
            s.minutes_until_active(&at(date(2026, 12, 24), 18, 0)),
            Some((3 * 24 + 15) * 60)
        );
        // A one-off only rule: nothing in the routine.
        let once = weekly(&[], &[], &[(date(2026, 12, 9), &["20:00-21:00"])]);
        assert_eq!(
            once.minutes_until_active(&mon()),
            Some(2 * 24 * 60 + 10 * 60)
        );
        assert!(once.is_active(&at(date(2026, 12, 9), 20, 30)));
        assert!(!once.is_active(&at(date(2026, 12, 16), 20, 30)));
        assert_eq!(
            once.minutes_until_active(&at(date(2026, 12, 9), 21, 0)),
            None
        );
    }

    #[test]
    fn overnight_spill_belongs_to_the_day_it_starts() {
        // Routine Friday 22:00-02:00; Saturday 2026-12-12 listed as off.
        let fri = weekly(&[4], &["22:00-02:00"], &[(date(2026, 12, 12), &[])]);
        assert!(fri.is_active(&at(date(2026, 12, 12), 1, 0)));
        assert!(!fri.is_active(&at(date(2026, 12, 12), 2, 0)));
        // The Friday itself listed off: nothing spills into Saturday.
        let fri_off = weekly(&[4], &["22:00-02:00"], &[(date(2026, 12, 11), &[])]);
        assert!(!fri_off.is_active(&at(date(2026, 12, 11), 23, 0)));
        assert!(!fri_off.is_active(&at(date(2026, 12, 12), 1, 0)));
        // A listed Friday with its own overnight range.
        let fri_late = weekly(
            &[4],
            &["22:00-02:00"],
            &[(date(2026, 12, 11), &["23:00-04:00"])],
        );
        assert!(!fri_late.is_active(&at(date(2026, 12, 11), 22, 30)));
        assert!(fri_late.is_active(&at(date(2026, 12, 12), 3, 0)));
        assert!(!fri_late.is_active(&at(date(2026, 12, 19), 3, 0)));
    }

    #[test]
    fn date_strictness() {
        let now = mon();
        let base = weekly(&[0, 1, 2, 3, 4], &["09:00-17:00"], &[]);
        let xmas_off = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[(date(2026, 12, 25), &[])],
        );
        // A day off loosens; taking it away tightens.
        assert!(!xmas_off.is_superset_of(&base, &now));
        assert!(base.is_superset_of(&xmas_off, &now));
        // Extra slots on a date tighten; fewer loosen.
        let sat = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[(date(2026, 12, 12), &["10:00-12:00"])],
        );
        assert!(sat.is_superset_of(&base, &now));
        assert!(!base.is_superset_of(&sat, &now));
        let wider = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[(date(2026, 12, 9), &["08:00-18:00"])],
        );
        assert!(wider.is_superset_of(&base, &now));
        let narrower = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[(date(2026, 12, 9), &["09:00-12:00"])],
        );
        assert!(!narrower.is_superset_of(&base, &now));
        // Moving a date's slots is a loosening too.
        let moved = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[(date(2026, 12, 12), &["13:00-15:00"])],
        );
        assert!(!moved.is_superset_of(&sat, &now));
        // Dates in the past never matter.
        let past_off = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[(date(2026, 12, 4), &[])],
        );
        assert!(past_off.is_superset_of(&base, &now));
        // Today: only what is still ahead counts (it is 10:00).
        let today_morning = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[(date(2026, 12, 7), &["06:00-08:00", "09:00-17:00"])],
        );
        assert!(base.is_superset_of(&today_morning, &now));
        let today_off = weekly(
            &[0, 1, 2, 3, 4],
            &["09:00-17:00"],
            &[(date(2026, 12, 7), &[])],
        );
        assert!(!today_off.is_superset_of(&base, &now));
        // A day off right after an overnight routine keeps the spill-over;
        // the day before off removes it.
        let night = weekly(&[4], &["22:00-02:00"], &[]);
        let sat_off = weekly(&[4], &["22:00-02:00"], &[(date(2026, 12, 12), &[])]);
        assert!(sat_off.is_superset_of(&night, &now));
        let fri_short = weekly(
            &[4],
            &["22:00-02:00"],
            &[(date(2026, 12, 11), &["22:00-23:59"])],
        );
        assert!(!fri_short.is_superset_of(&night, &now));
        // The routine still has to cover what it did.
        let less = weekly(
            &[0, 1, 2, 3],
            &["09:00-17:00"],
            &[(date(2026, 12, 11), &["09:00-17:00"])],
        );
        assert!(!less.is_superset_of(&base, &now));
        // Always contains everything; a schedule with dates only contains
        // "always" if it covers everything from now on.
        assert!(Schedule::Always.is_superset_of(&xmas_off, &now));
        let all = weekly(
            &[0, 1, 2, 3, 4, 5, 6],
            &["00:00-24:00"],
            &[(date(2026, 12, 7), &["10:00-24:00"])],
        );
        assert!(all.is_superset_of(&Schedule::Always, &now));
        let gap = weekly(
            &[0, 1, 2, 3, 4, 5, 6],
            &["00:00-24:00"],
            &[(date(2026, 12, 8), &[])],
        );
        assert!(!gap.is_superset_of(&Schedule::Always, &now));
    }

    #[test]
    fn validation_and_pruning() {
        let mut w = WeekSchedule::default();
        let mut d = date(2027, 1, 1);
        for _ in 0..MAX_DATES {
            w.dates.insert(d, Vec::new());
            d = d.tomorrow().unwrap_or(d);
        }
        assert!(w.validate().is_ok());
        w.dates.insert(d, Vec::new());
        assert!(w.validate().is_err());
        let mut w = WeekSchedule::default();
        let many: Vec<TimeRange> = (0..=MAX_RANGES_PER_DAY as u16)
            .map(|i| TimeRange::new(i * 20, i * 20 + 10).unwrap_or(TimeRange::WHOLE_DAY))
            .collect();
        w.dates.insert(date(2027, 1, 1), many.clone());
        assert!(w.validate().is_err());
        w.dates.clear();
        w.mon = many;
        assert!(w.validate().is_err());
        let mut s = weekly(
            &[0],
            &["09:00-17:00"],
            &[
                (date(2026, 12, 5), &[]),
                (date(2026, 12, 6), &["22:00-02:00"]),
                (date(2026, 12, 25), &[]),
            ],
        );
        assert!(s.prune_dates_before(date(2026, 12, 6)));
        assert!(!s.prune_dates_before(date(2026, 12, 6)));
        let Schedule::Weekly(w) = &s else {
            unreachable!()
        };
        assert_eq!(
            w.dates.keys().copied().collect::<Vec<_>>(),
            vec![date(2026, 12, 6), date(2026, 12, 25)]
        );
    }

    #[test]
    fn dates_follow_the_wall_clock_across_dst() {
        // Central Europe: clocks go forward at 02:00 on Sunday 2027-03-28.
        let tz = TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap_or(TimeZone::UTC);
        let z = |d: Date, h: i8, m: i8| {
            d.at(h, m, 0, 0)
                .to_zoned(tz.clone())
                .unwrap_or_else(|e| unreachable!("{e}"))
        };
        // Saturday night routine 22:00-08:00; that Sunday listed with a
        // morning only.
        let s = weekly(
            &[5],
            &["22:00-08:00"],
            &[(date(2027, 3, 28), &["10:00-11:00"])],
        );
        assert!(s.is_active(&z(date(2027, 3, 28), 3, 30)));
        assert!(!s.is_active(&z(date(2027, 3, 28), 8, 0)));
        assert!(s.is_active(&z(date(2027, 3, 28), 10, 30)));
        assert!(!s.is_active(&z(date(2027, 4, 4), 10, 30)));
        // In UTC the same instant is still Saturday: the local date decides.
        let late = z(date(2027, 3, 28), 0, 30);
        assert_eq!(
            late.timestamp().to_zoned(TimeZone::UTC).date(),
            date(2027, 3, 27)
        );
        assert!(s.is_active(&late));
    }

    // ---- Soundness: a schedule classed as a superset never stops
    // covering a moment the old one covered, from now on.

    const RANGES: [&[&str]; 6] = [
        &[],
        &["09:00-17:00"],
        &["22:00-02:00"],
        &["00:00-24:00"],
        &["13:00-14:00", "20:00-23:00"],
        &["08:00-18:00"],
    ];

    fn arb_weekly() -> impl Strategy<Value = Schedule> {
        (
            0usize..4,
            prop::collection::vec((0i64..21, 0usize..RANGES.len()), 0..5),
        )
            .prop_map(|(routine, dates)| {
                let mut w = match routine {
                    0 => WeekSchedule::default(),
                    1 => WeekSchedule::on_days(&[0, 1, 2, 3, 4], &[r("09:00-17:00")]),
                    2 => WeekSchedule::on_days(&[4, 5], &[r("22:00-02:00")]),
                    _ => WeekSchedule::on_days(&[0, 1, 2, 3, 4, 5, 6], &[r("08:00-18:00")]),
                };
                // From the Friday before "now" to three weeks on.
                let first = date(2026, 12, 4);
                for (off, ri) in dates {
                    let d = first
                        .checked_add(jiff::Span::new().days(off))
                        .unwrap_or(first);
                    w.dates.insert(d, RANGES[ri].iter().map(|s| r(s)).collect());
                }
                Schedule::Weekly(w)
            })
    }

    fn arb_schedule() -> impl Strategy<Value = Schedule> {
        prop_oneof![
            1 => Just(Schedule::Always),
            6 => arb_weekly(),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(600))]
        #[test]
        fn superset_with_dates_never_uncovers(old in arb_schedule(), new in arb_schedule(), now_min in 0i64..(3 * 1440)) {
            let start = date(2026, 12, 5).at(0, 0, 0, 0).to_zoned(TimeZone::UTC).unwrap_or_else(|e| unreachable!("{e}"));
            let now = start.checked_add(jiff::SignedDuration::from_mins(now_min)).unwrap_or_else(|e| unreachable!("{e}"));
            if new.is_superset_of(&old, &now) {
                // Every 10 minutes for four weeks from now.
                for step in 0..(4 * 7 * 144) {
                    let t = now.checked_add(jiff::SignedDuration::from_mins(step * 10)).unwrap_or_else(|e| unreachable!("{e}"));
                    prop_assert!(!old.is_active(&t) || new.is_active(&t), "{:?} -> {:?} uncovers {}", old, new, t);
                }
            }
        }

        /// Adding a whole day off to a date the old schedule covered is
        /// never a superset.
        #[test]
        fn a_day_off_is_never_a_superset(old in arb_weekly(), off in 0i64..14) {
            let now = mon();
            let d = now.date().checked_add(jiff::Span::new().days(off)).unwrap_or(now.date());
            let Schedule::Weekly(mut w) = old.clone() else { unreachable!() };
            w.dates.insert(d, Vec::new());
            let new = Schedule::Weekly(w);
            let covered_before = (0..MINUTES_PER_DAY).any(|m| {
                old.covers_at(d, m) && !new.covers_at(d, m) && (d > now.date() || m >= minute_of_day(&now))
            });
            if covered_before {
                prop_assert!(!new.is_superset_of(&old, &now));
            }
        }

        /// The word-at-a-time mask matches minute by minute.
        #[test]
        fn mask_words_match_minutes(a in 0u16..1440, len in 1u16..1440, from in 0u16..1440) {
            let b = (a + len).min(MINUTES_PER_DAY);
            let mut m = DayMask::EMPTY;
            m.set(a, b);
            for i in 0..MINUTES_PER_DAY {
                prop_assert_eq!(m.get(i), (a..b).contains(&i));
            }
            prop_assert_eq!(m.first_from(from), (from..MINUTES_PER_DAY).find(|i| (a..b).contains(i)));
            let inv = m.zip(DayMask::EMPTY, |x, _| !x);
            prop_assert_eq!(inv.first_from(from), (from..MINUTES_PER_DAY).find(|i| !(a..b).contains(i)));
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(150))]
        /// The ends of the allowed times are the first minutes, found one
        /// by one, at which the coverage changes that way.
        #[test]
        fn allowance_boundaries_match_minutes(during in arb_weekly(), sched in arb_schedule(), now_min in 0i64..(3 * 1440)) {
            let Schedule::Weekly(during) = during else { unreachable!() };
            let start = date(2026, 12, 5).at(0, 0, 0, 0).to_zoned(TimeZone::UTC).unwrap_or_else(|e| unreachable!("{e}"));
            let now = start.checked_add(jiff::SignedDuration::from_mins(now_min)).unwrap_or_else(|e| unreachable!("{e}"));
            let brute = |want: &dyn Fn(&Zoned) -> bool| {
                (0..=8 * 1440).map(|k| now.checked_add(jiff::SignedDuration::from_mins(k)).unwrap_or_else(|e| unreachable!("{e}")))
                    .take_while(|t| t.date() <= now.date().checked_add(jiff::Span::new().days(7)).unwrap_or(now.date()))
                    .find(|t| want(t))
                    .map(|t| t.timestamp())
            };
            prop_assert_eq!(
                during.next_covered_or_off(&sched, &now),
                brute(&|t| during.is_active(t) || !sched.is_active(t))
            );
            prop_assert_eq!(
                during.next_uncovered_in(&sched, &now),
                brute(&|t| !during.is_active(t) && sched.is_active(t))
            );
            // The end of the allowed stretch: the first minute either stops.
            let week = jiff::SignedDuration::from_hours(7 * 24);
            let stretch = |during: Option<&WeekSchedule>| {
                let applies = |t: &Zoned| sched.is_active(t) && during.is_none_or(|w| w.is_active(t));
                if applies(&now) {
                    brute(&|t| !applies(t)).filter(|e| e.duration_since(now.timestamp()) <= week)
                } else {
                    None
                }
            };
            prop_assert_eq!(sched.allowed_stretch_end(Some(&during), &now), stretch(Some(&during)));
            prop_assert_eq!(sched.allowed_stretch_end(None, &now), stretch(None));
        }
    }
}
