//! Extension enforcement: a browser runs only with a live, genuine
//! Stillwater extension. Pure state machine; the daemon feeds it the
//! process list and the watcher's reports and carries out its actions.

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};

use crate::browsers::{BrowserProc, SUPPORTED};

/// A freshly started browser gets this long to connect its extension.
pub const START_GRACE_SECS: i64 = 20;
/// Warning shown before a non-compliant browser is closed.
pub const WARN_SECS: i64 = 15;
/// An extension silent for longer than this counts as gone.
pub const STALE_SECS: i64 = 15;

/// An extension connection, already attested by the daemon: `browser` is
/// what the daemon itself identified the connecting process as.
#[derive(Debug, Clone)]
pub struct VerifiedExtension {
    pub browser: &'static str,
    pub last_seen: Timestamp,
    pub incognito_allowed: bool,
    pub install_type: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Requirements {
    /// Extension must run in private windows too.
    pub incognito: bool,
    /// Chromium extension must be force-installed by policy (`admin`).
    pub policy_install: bool,
}

#[derive(Debug, Default)]
pub struct BrowserGuard {
    first_seen: BTreeMap<i32, Timestamp>,
    /// browser → (when the problem was first seen, why).
    violations: BTreeMap<&'static str, (Timestamp, String)>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Actions {
    /// (title, body) to show the user.
    pub notify: Vec<(String, String)>,
    /// Main browser processes to close.
    pub close: Vec<(i32, &'static str, String)>,
}

impl BrowserGuard {
    pub fn reset(&mut self) {
        self.violations.clear();
    }

    pub fn check(
        &mut self,
        now: Timestamp,
        procs: &[BrowserProc],
        exts: &[VerifiedExtension],
        req: Requirements,
    ) -> Actions {
        let mut out = Actions::default();
        let live: BTreeSet<i32> = procs.iter().map(|p| p.pid).collect();
        self.first_seen.retain(|pid, _| live.contains(pid));
        for p in procs.iter().filter(|p| p.main) {
            self.first_seen.entry(p.pid).or_insert(now);
        }

        let mut problems: BTreeMap<&'static str, String> = BTreeMap::new();
        for p in procs {
            if let Some(flag) = &p.forbidden_flag {
                problems
                    .entry(p.name)
                    .or_insert_with(|| format!("it was started with {flag}"));
            }
        }
        let mains: BTreeMap<&'static str, Vec<i32>> =
            procs
                .iter()
                .filter(|p| p.main)
                .fold(BTreeMap::new(), |mut m, p| {
                    m.entry(p.name).or_insert_with(Vec::new).push(p.pid);
                    m
                });
        for (name, pids) in &mains {
            if problems.contains_key(name) {
                continue;
            }
            if !SUPPORTED.contains(name) {
                problems.insert(name, "Stillwater cannot watch this browser".into());
                continue;
            }
            let oldest = pids
                .iter()
                .filter_map(|p| self.first_seen.get(p))
                .min()
                .copied()
                .unwrap_or(now);
            if now.duration_since(oldest) < SignedDuration::from_secs(START_GRACE_SECS) {
                continue;
            }
            let fresh: Vec<&VerifiedExtension> = exts
                .iter()
                .filter(|e| {
                    e.browser == *name
                        && now.duration_since(e.last_seen) <= SignedDuration::from_secs(STALE_SECS)
                })
                .collect();
            let problem = if fresh.is_empty() {
                Some("the Stillwater extension is not running in it")
            } else if req.incognito && !fresh.iter().any(|e| e.incognito_allowed) {
                Some("the Stillwater extension is not allowed in private windows")
            } else if req.policy_install
                && *name != "firefox"
                && !fresh.iter().any(|e| e.install_type == "admin")
            {
                Some("the Stillwater extension was not installed by policy")
            } else {
                None
            };
            if let Some(p) = problem {
                problems.insert(name, p.into());
            }
        }

        self.violations
            .retain(|name, _| problems.contains_key(name) && mains.contains_key(name));
        for (name, why) in problems {
            let Some(pids) = mains.get(name) else {
                continue;
            };
            match self.violations.get(name) {
                None => {
                    self.violations.insert(name, (now, why.clone()));
                    out.notify.push((
                        format!("{} will close in {WARN_SECS} seconds", title(name)),
                        format!("Stillwater: {why}.{}", fix_hint(name, &why)),
                    ));
                }
                Some((since, _))
                    if now.duration_since(*since) >= SignedDuration::from_secs(WARN_SECS) =>
                {
                    for pid in pids {
                        out.close.push((*pid, name, why.clone()));
                    }
                    // Start over if it is reopened.
                    self.violations.remove(name);
                }
                Some(_) => {}
            }
        }
        out
    }
}

pub(crate) fn title(name: &str) -> String {
    let mut c = name.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

fn fix_hint(name: &str, why: &str) -> &'static str {
    if why.contains("private windows") {
        if name == "firefox" {
            " Open about:addons → Stillwater → Run in Private Windows: Allow."
        } else {
            " Open the extensions page → Stillwater → Details → Allow in Incognito."
        }
    } else if why.contains("not running") {
        " Re-enable the extension, or reopen the browser."
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + s).unwrap_or(Timestamp::UNIX_EPOCH)
    }
    fn bp(pid: i32, name: &'static str, main: bool) -> BrowserProc {
        BrowserProc {
            pid,
            name,
            main,
            forbidden_flag: None,
        }
    }
    fn ext(name: &'static str, at: i64) -> VerifiedExtension {
        VerifiedExtension {
            browser: name,
            last_seen: t(at),
            incognito_allowed: true,
            install_type: "admin".into(),
        }
    }

    #[test]
    fn grace_then_warn_then_close() {
        let mut g = BrowserGuard::default();
        let procs = [bp(10, "brave", true), bp(11, "brave", false)];
        let r = Requirements {
            incognito: true,
            policy_install: true,
        };
        assert_eq!(g.check(t(0), &procs, &[], r), Actions::default());
        assert_eq!(g.check(t(19), &procs, &[], r), Actions::default());
        let a = g.check(t(20), &procs, &[], r);
        assert_eq!(a.notify.len(), 1);
        assert_eq!(a.close, [] as [(i32, &str, std::string::String); 0]);
        assert_eq!(
            g.check(t(30), &procs, &[], r).close,
            [] as [(i32, &str, std::string::String); 0]
        );
        let a = g.check(t(35), &procs, &[], r);
        assert_eq!(a.close.iter().map(|c| c.0).collect::<Vec<_>>(), vec![10]);
    }

    #[test]
    fn healthy_extension_keeps_browser_open_and_clears_warning() {
        let mut g = BrowserGuard::default();
        let procs = [bp(10, "brave", true)];
        let r = Requirements {
            incognito: true,
            policy_install: true,
        };
        g.check(t(0), &procs, &[], r);
        assert_eq!(g.check(t(25), &procs, &[], r).notify.len(), 1);
        // Extension comes back before the deadline.
        assert_eq!(
            g.check(t(30), &procs, &[ext("brave", 29)], r),
            Actions::default()
        );
        assert_eq!(
            g.check(t(60), &procs, &[ext("brave", 58)], r),
            Actions::default()
        );
        // Goes silent: counts as gone after STALE_SECS.
        assert_eq!(
            g.check(t(70), &procs, &[ext("brave", 58)], r),
            Actions::default()
        );
        assert_eq!(
            g.check(t(80), &procs, &[ext("brave", 58)], r).notify.len(),
            1
        );
    }

    #[test]
    fn incognito_policy_unsupported_and_flags() {
        let mut g = BrowserGuard::default();
        let r = Requirements {
            incognito: true,
            policy_install: true,
        };
        let mut e = ext("brave", 20);
        e.incognito_allowed = false;
        g.check(t(0), &[bp(1, "brave", true)], &[], r);
        let a = g.check(t(20), &[bp(1, "brave", true)], &[e.clone()], r);
        assert!(a.notify[0].1.contains("private windows"));

        let mut g = BrowserGuard::default();
        e.incognito_allowed = true;
        e.install_type = "development".into();
        g.check(t(0), &[bp(1, "brave", true)], &[], r);
        assert!(
            g.check(t(20), &[bp(1, "brave", true)], &[e], r).notify[0]
                .1
                .contains("policy")
        );

        // Unsupported browsers and forbidden flags need no start grace.
        let mut g = BrowserGuard::default();
        assert!(
            g.check(t(0), &[bp(1, "opera", true)], &[], r).notify[0]
                .1
                .contains("cannot watch")
        );
        let mut g = BrowserGuard::default();
        let flagged = BrowserProc {
            forbidden_flag: Some("--remote-debugging-port=9222".into()),
            ..bp(1, "chrome", true)
        };
        assert!(
            g.check(t(0), &[flagged], &[ext("chrome", 0)], r).notify[0]
                .1
                .contains("remote-debugging")
        );
    }
}
