//! The process table, read from `/proc`, and signals.

use std::fs;
use std::path::Path;

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use stillwater_core::apps::ProcInfo;

pub trait ProcessTable: Send {
    fn list(&self) -> Vec<ProcInfo>;
    fn signal(&mut self, pid: i32, sig: Signal) -> bool;
    fn alive(&self, pid: i32) -> bool;
    /// A process's environment, if readable.
    fn environ(&self, _pid: i32) -> Option<Vec<(String, String)>> {
        None
    }
    /// One process by pid.
    fn get(&self, pid: i32) -> Option<ProcInfo> {
        self.list().into_iter().find(|p| p.pid == pid)
    }
    /// A process's arguments, if readable.
    fn cmdline(&self, _pid: i32) -> Option<Vec<String>> {
        None
    }
    /// The shared libraries mapped into a process (`/proc/PID/maps` paths).
    fn libraries(&self, _pid: i32) -> Option<Vec<String>> {
        None
    }
    /// The login uid (audit) of a process: the user whose login session it
    /// belongs to, even after `sudo`. `None` for system services.
    fn loginuid(&self, _pid: i32) -> Option<u32> {
        None
    }
    /// Run state and start time (`/proc/PID/stat`), if readable.
    fn stat(&self, _pid: i32) -> Option<ProcStat> {
        None
    }
}

/// A process's run state and start time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcStat {
    /// `R`, `S`, `T` (stopped), `t` (stopped by a tracer), …
    pub state: char,
    /// Clock ticks after boot: with the pid, identifies one process even
    /// when pids are reused.
    pub start_time: u64,
    /// Controlling terminal (`tty_nr`); 0 when the process has none.
    pub tty: i64,
}

impl ProcStat {
    /// Stopped (by a signal or a tracer): not running.
    pub fn stopped(&self) -> bool {
        matches!(self.state, 'T' | 't')
    }
}

/// Parse `/proc/PID/stat`. The command name (field 2) may hold spaces
/// and parentheses, so fields are counted after its last `)`.
pub fn parse_stat(text: &str) -> Option<ProcStat> {
    let rest = &text[text.rfind(')')? + 1..];
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let f: Vec<&str> = fields.collect();
    // After the state: ppid, pgrp, session, tty_nr (field 7) …
    let tty = f.get(3)?.parse().ok()?;
    // Field 22 (starttime) is the 19th after the state (field 3).
    let start_time = f.get(18)?.parse().ok()?;
    Some(ProcStat {
        state,
        start_time,
        tty,
    })
}

/// Reads the real `/proc`. Needs root to resolve every process's `exe` and
/// Flatpak identity.
#[derive(Debug)]
pub struct LinuxProcs {
    pub proc_root: std::path::PathBuf,
}

impl Default for LinuxProcs {
    fn default() -> Self {
        Self {
            proc_root: "/proc".into(),
        }
    }
}

fn read_trim(p: &Path) -> Option<String> {
    fs::read_to_string(p)
        .ok()
        .map(|s| s.trim_end_matches('\n').to_owned())
}

/// `name=` from the `[Application]` group of a `.flatpak-info` file.
pub fn parse_flatpak_info(text: &str) -> Option<String> {
    let mut in_app = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_app = line == "[Application]";
        } else if in_app && let Some(v) = line.strip_prefix("name=") {
            return Some(v.trim().to_owned());
        }
    }
    None
}

/// Flatpak id from a cgroup path like `…/app-flatpak-com.example.App-1234.scope`.
pub fn flatpak_id_from_cgroup(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let scope = l.rsplit('/').next()?;
        let rest = scope.strip_prefix("app-flatpak-")?.strip_suffix(".scope")?;
        let (id, n) = rest.rsplit_once('-')?;
        n.chars().all(|c| c.is_ascii_digit()).then(|| id.to_owned())
    })
}

fn uid_of(status: &str) -> Option<u32> {
    status.lines().find_map(|l| {
        l.strip_prefix("Uid:")?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    })
}

impl LinuxProcs {
    fn read_one(&self, pid: i32) -> Option<ProcInfo> {
        let dir = self.proc_root.join(pid.to_string());
        let status = fs::read_to_string(dir.join("status")).ok()?;
        // Skip kernel threads: they have no memory map and an empty cmdline.
        let cmdline = fs::read(dir.join("cmdline")).ok()?;
        if cmdline.is_empty() {
            return None;
        }
        let argv0 = cmdline
            .split(|b| *b == 0)
            .next()
            .map(|a| String::from_utf8_lossy(a).into_owned());
        let exe = fs::read_link(dir.join("exe"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let flatpak_id = fs::read_to_string(dir.join("root/.flatpak-info"))
            .ok()
            .and_then(|t| parse_flatpak_info(&t))
            .or_else(|| {
                fs::read_to_string(dir.join("cgroup"))
                    .ok()
                    .and_then(|t| flatpak_id_from_cgroup(&t))
            });
        Some(ProcInfo {
            pid,
            uid: uid_of(&status)?,
            comm: read_trim(&dir.join("comm")).unwrap_or_default(),
            exe,
            argv0,
            flatpak_id,
        })
    }
}

impl ProcessTable for LinuxProcs {
    fn list(&self) -> Vec<ProcInfo> {
        let Ok(rd) = fs::read_dir(&self.proc_root) else {
            return Vec::new();
        };
        rd.filter_map(Result::ok)
            .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
            .filter_map(|pid| self.read_one(pid))
            .collect()
    }

    fn signal(&mut self, pid: i32, sig: Signal) -> bool {
        kill(Pid::from_raw(pid), sig).is_ok()
    }

    fn alive(&self, pid: i32) -> bool {
        kill(Pid::from_raw(pid), None).is_ok()
    }

    fn environ(&self, pid: i32) -> Option<Vec<(String, String)>> {
        let raw = fs::read(self.proc_root.join(pid.to_string()).join("environ")).ok()?;
        Some(
            raw.split(|b| *b == 0)
                .filter_map(|kv| {
                    let s = String::from_utf8_lossy(kv);
                    let (k, v) = s.split_once('=')?;
                    Some((k.to_owned(), v.to_owned()))
                })
                .collect(),
        )
    }

    fn get(&self, pid: i32) -> Option<ProcInfo> {
        self.read_one(pid)
    }

    fn libraries(&self, pid: i32) -> Option<Vec<String>> {
        let text = fs::read_to_string(self.proc_root.join(pid.to_string()).join("maps")).ok()?;
        let mut out: Vec<String> = text
            .lines()
            .filter_map(|l| l.split_whitespace().nth(5))
            .filter(|p| p.contains(".so"))
            .map(|p| p.rsplit('/').next().unwrap_or(p).to_owned())
            .collect();
        out.sort();
        out.dedup();
        Some(out)
    }

    fn loginuid(&self, pid: i32) -> Option<u32> {
        let v: u32 = read_trim(&self.proc_root.join(pid.to_string()).join("loginuid"))?
            .parse()
            .ok()?;
        (v != u32::MAX).then_some(v)
    }

    fn stat(&self, pid: i32) -> Option<ProcStat> {
        parse_stat(&fs::read_to_string(self.proc_root.join(pid.to_string()).join("stat")).ok()?)
    }

    fn cmdline(&self, pid: i32) -> Option<Vec<String>> {
        let raw = fs::read(self.proc_root.join(pid.to_string()).join("cmdline")).ok()?;
        Some(
            raw.split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect(),
        )
    }
}

/// In-memory fake.
#[derive(Debug, Default)]
pub struct FakeProcs {
    pub procs: Vec<ProcInfo>,
    pub signals: Vec<(i32, Signal)>,
    pub cmdlines: std::collections::HashMap<i32, Vec<String>>,
    pub libs: std::collections::HashMap<i32, Vec<String>>,
    /// Pids stopped by SIGSTOP (and not continued since).
    pub stopped: std::collections::BTreeSet<i32>,
    /// Start times by pid (0 when not given).
    pub start_times: std::collections::HashMap<i32, u64>,
    /// Controlling terminals by pid (0 when not given).
    pub ttys: std::collections::HashMap<i32, i64>,
}

impl ProcessTable for FakeProcs {
    fn list(&self) -> Vec<ProcInfo> {
        self.procs.clone()
    }
    fn signal(&mut self, pid: i32, sig: Signal) -> bool {
        self.signals.push((pid, sig));
        match sig {
            Signal::SIGKILL | Signal::SIGTERM => {
                self.procs.retain(|p| p.pid != pid);
                self.stopped.remove(&pid);
            }
            Signal::SIGSTOP => {
                self.stopped.insert(pid);
            }
            Signal::SIGCONT => {
                self.stopped.remove(&pid);
            }
            _ => {}
        }
        true
    }
    fn stat(&self, pid: i32) -> Option<ProcStat> {
        self.alive(pid).then(|| ProcStat {
            state: if self.stopped.contains(&pid) {
                'T'
            } else {
                'S'
            },
            start_time: self.start_times.get(&pid).copied().unwrap_or(0),
            tty: self.ttys.get(&pid).copied().unwrap_or(0),
        })
    }
    fn alive(&self, pid: i32) -> bool {
        self.procs.iter().any(|p| p.pid == pid)
    }
    fn cmdline(&self, pid: i32) -> Option<Vec<String>> {
        self.cmdlines.get(&pid).cloned()
    }
    fn libraries(&self, pid: i32) -> Option<Vec<String>> {
        self.libs.get(&pid).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flatpak_parsing() {
        assert_eq!(
            parse_flatpak_info("[Application]\nname=com.brave.Browser\nruntime=x\n").as_deref(),
            Some("com.brave.Browser")
        );
        assert_eq!(
            flatpak_id_from_cgroup("0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-flatpak-com.brave.Browser-7399.scope\n")
                .as_deref(),
            Some("com.brave.Browser")
        );
        assert_eq!(
            flatpak_id_from_cgroup("0::/user.slice/session-2.scope"),
            None
        );
    }

    #[test]
    fn reads_own_process() {
        let p = LinuxProcs::default();
        let me = std::process::id() as i32;
        let info = p.list().into_iter().find(|i| i.pid == me);
        assert!(info.is_some_and(|i| i.exe.is_some() && !i.comm.is_empty()));
        let st = p.stat(me);
        assert!(st.is_some_and(|s| !s.stopped() && s.start_time > 0));
    }

    #[test]
    fn stat_parsing() {
        let line = "4242 (Web Content (x)) T 1 4242 4242 0 -1 4194304 100 0 0 0 5 3 0 0 20 0 30 0 987654 1000 50 18446744073709551615\n";
        assert_eq!(
            parse_stat(line),
            Some(ProcStat {
                state: 'T',
                start_time: 987_654,
                tty: 0
            })
        );
        assert!(parse_stat(line).is_some_and(|s| s.stopped()));
        assert_eq!(parse_stat("4242 (x) S 1"), None);
    }
}
