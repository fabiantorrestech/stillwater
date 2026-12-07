//! System backends. Each is a trait with a real Linux implementation and an
//! in-memory fake, so the daemon's logic is testable without root.

pub mod clock;
pub mod fsutil;
pub mod hosts;
pub mod net;
pub mod netid;
pub mod notify;
pub mod presets;
pub mod procs;
pub mod sysconf;
