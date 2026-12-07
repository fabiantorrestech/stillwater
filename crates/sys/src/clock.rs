//! Clock readings for the trusted clock.

use jiff::{SignedDuration, Timestamp};
use nix::time::{ClockId, clock_gettime};

pub trait ClockSource: Send {
    fn wall(&self) -> Timestamp;
    /// Time since boot, including suspend.
    fn boottime(&self) -> SignedDuration;
    fn ntp_synced(&self) -> bool;
}

#[derive(Debug, Default)]
pub struct SystemClock;

impl ClockSource for SystemClock {
    fn wall(&self) -> Timestamp {
        Timestamp::now()
    }

    fn boottime(&self) -> SignedDuration {
        clock_gettime(ClockId::CLOCK_BOOTTIME).map_or(SignedDuration::ZERO, |t| {
            SignedDuration::new(t.tv_sec(), t.tv_nsec() as i32)
        })
    }

    fn ntp_synced(&self) -> bool {
        ntp_synced()
    }
}

/// Whether the kernel considers the clock synchronised (`adjtimex` without
/// `STA_UNSYNC`), the same test `timedatectl` uses.
#[allow(unsafe_code)]
fn ntp_synced() -> bool {
    let mut tx: libc::timex = unsafe { std::mem::zeroed() };
    // SAFETY: `tx` is a valid, zero-initialised `timex`; modes = 0 makes
    // adjtimex a read-only query.
    let r = unsafe { libc::adjtimex(&raw mut tx) };
    r != libc::TIME_ERROR && (tx.status & libc::STA_UNSYNC) == 0
}

/// A controllable clock for tests.
#[derive(Debug, Clone)]
pub struct FakeClock {
    pub wall: Timestamp,
    pub boot: SignedDuration,
    pub synced: bool,
}

impl ClockSource for FakeClock {
    fn wall(&self) -> Timestamp {
        self.wall
    }
    fn boottime(&self) -> SignedDuration {
        self.boot
    }
    fn ntp_synced(&self) -> bool {
        self.synced
    }
}
