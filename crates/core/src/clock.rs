//! A clock that setting the system time cannot roll back.
//!
//! The daemon feeds it the wall clock and the monotonic boot-time clock
//! (`CLOCK_BOOTTIME`, which keeps counting through suspend). Time never goes
//! backwards, and forward jumps bigger than the real elapsed time are only
//! believed when the system clock is NTP-synchronised. Across reboots the
//! persisted high-water mark stops the clock from going back before the last
//! instant seen. An offline change of the hardware clock between boots is
//! the remaining gap; it needs a reboot into firmware setup.

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

/// Slack for ordinary clock corrections.
const TOLERANCE: SignedDuration = SignedDuration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Anchor {
    boot: SignedDuration,
    trusted: Timestamp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedClock {
    /// Latest trusted instant ever produced (persisted).
    pub high_water: Option<Timestamp>,
    #[serde(skip)]
    anchor: Option<Anchor>,
}

impl TrustedClock {
    pub fn new(high_water: Option<Timestamp>) -> Self {
        Self {
            high_water,
            anchor: None,
        }
    }

    /// Feed one observation; returns the trusted current time.
    pub fn observe(
        &mut self,
        wall: Timestamp,
        boot: SignedDuration,
        ntp_synced: bool,
    ) -> Timestamp {
        let trusted = match self.anchor {
            None => self.high_water.map_or(wall, |hw| wall.max(hw)),
            Some(a) => {
                let elapsed = (boot - a.boot).max(SignedDuration::ZERO);
                let expected = a.trusted.saturating_add(elapsed).unwrap_or(a.trusted);
                let upper = expected.saturating_add(TOLERANCE).unwrap_or(expected);
                if wall <= expected {
                    // Backwards (or slow): keep counting real time.
                    expected
                } else if wall <= upper || ntp_synced {
                    wall
                } else {
                    // Unverified jump forward: ignore it.
                    expected
                }
            }
        };
        let trusted = self.high_water.map_or(trusted, |hw| trusted.max(hw));
        self.anchor = Some(Anchor { boot, trusted });
        self.high_water = Some(trusted);
        trusted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap_or(Timestamp::UNIX_EPOCH)
    }
    fn b(s: i64) -> SignedDuration {
        SignedDuration::from_secs(s)
    }

    #[test]
    fn rollback_is_ignored() {
        let mut c = TrustedClock::default();
        assert_eq!(c.observe(t(1000), b(10), false), t(1000));
        // User sets the clock back an hour; 5 real seconds pass.
        assert_eq!(c.observe(t(1000 - 3600), b(15), false), t(1005));
    }

    #[test]
    fn unsynced_forward_jump_is_ignored_synced_is_believed() {
        let mut c = TrustedClock::default();
        c.observe(t(0), b(0), false);
        assert_eq!(c.observe(t(7200), b(1), false), t(1));
        assert_eq!(c.observe(t(7200), b(2), true), t(7200));
    }

    #[test]
    fn high_water_survives_reboot() {
        let mut c = TrustedClock::new(Some(t(5000)));
        assert_eq!(c.observe(t(100), b(3), false), t(5000));
    }

    #[test]
    fn normal_ticking() {
        let mut c = TrustedClock::default();
        for i in 0..10 {
            assert_eq!(c.observe(t(i), b(i), false), t(i));
        }
    }
}
