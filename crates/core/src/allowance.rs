//! Daily allowances and rotating allowed/blocked cycles.

use std::collections::BTreeMap;

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp, Zoned};
use serde::{Deserialize, Serialize};

use crate::item::ItemId;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Allowance {
    /// Blocked whenever the item is in force.
    #[default]
    None,
    /// Allowed for `minutes` of use per day, then blocked until midnight.
    Daily { minutes: u32 },
    /// Allowed for `allowed_minutes` of use, then blocked for
    /// `blocked_minutes` of wall-clock time, repeating.
    Rotate {
        allowed_minutes: u32,
        blocked_minutes: u32,
    },
}

impl Allowance {
    /// True when `self` never allows more use than `other`.
    pub fn is_at_most(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::None, _) => true,
            (_, Self::None) => false,
            (Self::Daily { minutes: a }, Self::Daily { minutes: b }) => a <= b,
            (
                Self::Daily { minutes: a },
                Self::Rotate {
                    allowed_minutes: b, ..
                },
            ) => a <= b,
            (Self::Rotate { .. }, Self::Daily { .. }) => false,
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
        }
    }
}

/// Usage counters for one item.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemUsage {
    /// Local day the counter belongs to.
    pub day: Option<Date>,
    pub used_secs: u64,
    /// Rotating mode: blocked until this instant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_until: Option<Timestamp>,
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
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLedger {
    #[serde(default)]
    pub items: BTreeMap<ItemId, ItemUsage>,
}

fn next_midnight(now: &Zoned) -> Option<Timestamp> {
    now.date()
        .tomorrow()
        .ok()?
        .to_zoned(now.time_zone().clone())
        .ok()
        .map(|z| z.timestamp())
}

impl UsageLedger {
    pub fn state(&self, id: ItemId, allowance: &Allowance, now: &Zoned) -> AllowanceState {
        let usage = self.items.get(&id);
        let today = now.date();
        let used_today = usage
            .filter(|u| u.day == Some(today))
            .map_or(0, |u| u.used_secs);
        match allowance {
            Allowance::None => AllowanceState::NoAllowance,
            Allowance::Daily { minutes } => {
                let limit = u64::from(*minutes) * 60;
                if used_today >= limit {
                    AllowanceState::Exhausted {
                        until: next_midnight(now),
                    }
                } else {
                    AllowanceState::Remaining {
                        secs: limit - used_today,
                    }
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
        }
    }

    /// Add `secs` of use to an item and advance its cycle.
    pub fn record(&mut self, id: ItemId, allowance: &Allowance, secs: u64, now: &Zoned) {
        let today = now.date();
        let entry = self.items.entry(id).or_default();
        match allowance {
            Allowance::None => {}
            Allowance::Daily { .. } => {
                if entry.day != Some(today) {
                    *entry = ItemUsage {
                        day: Some(today),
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
        }
    }

    /// Drop counters for items that no longer exist.
    pub fn retain(&mut self, mut keep: impl FnMut(ItemId) -> bool) {
        self.items.retain(|id, _| keep(*id));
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
        let a = Allowance::Daily { minutes: 10 };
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
            &Allowance::Daily { minutes: 5 },
            30,
            &at("2026-12-07T10:00"),
        );
        let json = serde_json::to_string(&l).unwrap_or_default();
        let back: UsageLedger = serde_json::from_str(&json).unwrap_or_default();
        assert_eq!(back, l);
    }

    #[test]
    fn ordering() {
        assert!(Allowance::None.is_at_most(&Allowance::Daily { minutes: 5 }));
        assert!(!Allowance::Daily { minutes: 5 }.is_at_most(&Allowance::None));
        assert!(Allowance::Daily { minutes: 5 }.is_at_most(&Allowance::Daily { minutes: 6 }));
    }
}
