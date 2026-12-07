//! Weekly schedules made of time ranges.
//!
//! A range whose end is earlier than its start runs past midnight into the
//! next day, so "22:00–07:00" on Monday covers Monday night and early
//! Tuesday with no gap at midnight.

use jiff::Zoned;
use jiff::civil::Weekday;
use serde::{Deserialize, Serialize};

use crate::PolicyError;

/// Minutes in a day.
pub const MINUTES_PER_DAY: u16 = 1440;
/// Minutes in a week.
pub const MINUTES_PER_WEEK: usize = 7 * MINUTES_PER_DAY as usize;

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

/// Ranges for each weekday, Monday first.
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

    /// Whether minute `minute` of the week (0 = Monday 00:00) is covered.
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
            _ => self.covers(minute_of_week(now)),
        }
    }

    /// Weekly coverage of a minute of the week. A cycle has no weekly
    /// pattern and covers nothing here.
    pub fn covers(&self, minute_of_week: usize) -> bool {
        match self {
            Self::Always => true,
            Self::Weekly(w) => w.covers(minute_of_week),
            Self::Cycle(_) => false,
        }
    }

    /// True when every moment covered by `other` is also covered by `self`.
    pub fn is_superset_of(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Always, _) => true,
            (Self::Cycle(a), Self::Cycle(b)) => a == b,
            // A weekly schedule only contains a cycle if it covers all week.
            (Self::Weekly(_), Self::Cycle(_)) => (0..MINUTES_PER_WEEK).all(|m| self.covers(m)),
            (Self::Cycle(_), _) => false,
            _ => (0..MINUTES_PER_WEEK).all(|m| !other.covers(m) || self.covers(m)),
        }
    }

    /// Minutes from `now` until the schedule next becomes active, within the
    /// next week. `Some(0)` when already active.
    pub fn minutes_until_active(&self, now: &Zoned) -> Option<usize> {
        if let Self::Cycle(c) = self {
            return c.minutes_until_active(now.timestamp());
        }
        let start = minute_of_week(now);
        (0..=MINUTES_PER_WEEK).find(|d| self.covers(start + d))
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
        assert!(Schedule::Always.is_superset_of(&s));
        assert!(s.is_superset_of(&s));
        assert!(!s.is_superset_of(&Schedule::Always));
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
        assert!(wide.is_superset_of(&narrow));
        assert!(!narrow.is_superset_of(&wide));
        assert!(Schedule::Always.is_superset_of(&wide));
        assert!(!wide.is_superset_of(&Schedule::Always));
    }
}
