//! Nuclear mode: admin rights (sudo, su, desktop password prompts) are off
//! until a set time. The enforcement is `admin-gate`, a small script PAM
//! runs; it reads one root-owned file and needs no daemon, so admin rights
//! come back on time even if Stillwater is broken.

use std::io;

use jiff::{SignedDuration, Timestamp};
use stillwater_sys::sysconf::{Applier, Runner};

pub const GATE: &str = "/usr/local/libexec/stillwater/admin-gate";
const UNTIL: &str = "var/lib/stillwater-gate/until";
/// Present when the gate's message should use a 24-hour clock.
const CLOCK_24H: &str = "var/lib/stillwater-gate/clock-24h";
const TRIAL_DONE: &str = "var/lib/stillwater/nuclear-trial-done";
const TRIAL_PENDING: &str = "var/lib/stillwater/nuclear-trial-pending";
const GRUB_DROPIN: &str = "etc/default/grub.d/99-stillwater.cfg";
/// PAM services gated. `polkit-1` does not exist on Mint by default (it
/// falls back to `other`); Stillwater creates it.
const PAM_FILES: &[&str] = &[
    "etc/pam.d/sudo",
    "etc/pam.d/sudo-i",
    "etc/pam.d/su",
    "etc/pam.d/su-l",
    "etc/pam.d/polkit-1",
];
const MARK: &str =
    "# stillwater-gate: admin rights are off while nuclear mode is on (see RECOVERY.md)";
const OUR_POLKIT: &str = "# Created by Stillwater (same as 'other', plus the nuclear-mode gate).";

pub const TRIAL_MINUTES: u32 = 5;
pub const MAX_MINUTES: u32 = 24 * 60;

pub fn gate_line(user: &str) -> String {
    format!("auth requisite pam_exec.so quiet stdout {GATE} --user {user}")
}

/// Put the gate at the top of a PAM file (after the `#%PAM-1.0` header).
/// Idempotent; replaces an older gate line.
pub fn add_gate(content: &str, user: &str) -> String {
    let body = remove_gate(content);
    let mut lines: Vec<&str> = body.lines().collect();
    let at = usize::from(lines.first().is_some_and(|l| l.starts_with("#%PAM")));
    let line = gate_line(user);
    lines.insert(at, &line);
    lines.insert(at, MARK);
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn remove_gate(content: &str) -> String {
    let mut out: String = content
        .lines()
        .filter(|l| *l != MARK && !(l.contains("pam_exec.so") && l.contains(GATE)))
        .collect::<Vec<_>>()
        .join("\n");
    out.push('\n');
    out
}

fn polkit_file(user: &str) -> String {
    add_gate(
        &format!(
            "#%PAM-1.0\n{OUR_POLKIT}\n@include common-auth\n@include common-account\n@include common-password\n@include common-session\n"
        ),
        user,
    )
}

/// Why nuclear mode cannot start, if it cannot.
pub fn preflight(files: &Applier, runner: &mut dyn Runner) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let gate = files.root.join(GATE.trim_start_matches('/'));
    let meta =
        std::fs::metadata(&gate).map_err(|_| format!("{GATE} is missing; reinstall Stillwater"))?;
    if meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(format!(
            "{GATE} must be owned by root and not writable by others"
        ));
    }
    match runner.run(&gate.to_string_lossy(), &["--self-test"], None) {
        Ok(out) if out.trim() == "ok" => {}
        Ok(out) => return Err(format!("the gate's self-test failed: {}", out.trim())),
        Err(e) => return Err(format!("the gate's self-test failed: {e}")),
    }
    if runner
        .run(
            "systemctl",
            &["is-enabled", "--quiet", "stillwater-failsafe.timer"],
            None,
        )
        .is_err()
    {
        return Err(
            "the failsafe timer (stillwater-failsafe.timer) is not enabled; reinstall Stillwater"
                .into(),
        );
    }
    for f in &PAM_FILES[..4] {
        if !files.exists(f) {
            return Err(format!(
                "/{f} is missing; nuclear mode supports Debian/Ubuntu-style PAM only"
            ));
        }
    }
    Ok(())
}

pub fn install_pam(files: &Applier, user: &str) -> io::Result<()> {
    for f in PAM_FILES {
        let content = match files.read(f) {
            Some(c) => add_gate(&c, user),
            None if f.ends_with("polkit-1") => polkit_file(user),
            None => continue,
        };
        files.ensure_file(f, Some(&content), 0o644)?;
    }
    Ok(())
}

pub fn uninstall_pam(files: &Applier) -> io::Result<()> {
    for f in PAM_FILES {
        let Some(c) = files.read(f) else { continue };
        if c.contains(OUR_POLKIT) {
            files.ensure_file(f, None, 0o644)?;
        } else if c.contains(MARK) || c.contains(GATE) {
            files.ensure_file(f, Some(&remove_gate(&c)), 0o644)?;
        }
    }
    Ok(())
}

pub fn until(files: &Applier, now: Timestamp) -> Option<Timestamp> {
    let secs: i64 = files.read(UNTIL)?.trim().parse().ok()?;
    let t = Timestamp::from_second(secs).ok()?;
    (t > now).then_some(t)
}

pub fn set_until(files: &Applier, t: Option<Timestamp>) -> io::Result<()> {
    if let Some(dir) = files.path(UNTIL).parent() {
        stillwater_sys::fsutil::ensure_dir(dir, 0o755)?;
    }
    let content = t.map(|t| format!("{}\n", t.as_second()));
    files
        .ensure_file(UNTIL, content.as_deref(), 0o644)
        .map(|_| ())
}

/// Tell the gate which clock style to print its message in.
pub fn set_clock_style(files: &Applier, clock_24h: bool) -> io::Result<()> {
    files
        .ensure_file(CLOCK_24H, clock_24h.then_some("1\n"), 0o644)
        .map(|_| ())
}

pub fn trial_done(files: &Applier) -> bool {
    files.exists(TRIAL_DONE)
}

pub fn mark_trial(files: &Applier, pending: bool) -> io::Result<()> {
    if pending {
        files
            .ensure_file(TRIAL_PENDING, Some(""), 0o600)
            .map(|_| ())
    } else {
        files.ensure_file(TRIAL_PENDING, None, 0o600)?;
        files.ensure_file(TRIAL_DONE, Some(""), 0o600).map(|_| ())
    }
}

pub fn trial_pending(files: &Applier) -> bool {
    files.exists(TRIAL_PENDING)
}

/// Turn GRUB's recovery entries off (they give a root shell without a
/// password). Returns whether anything changed.
pub fn harden_boot(files: &Applier, runner: &mut dyn Runner) -> io::Result<bool> {
    let changed = files.ensure_file(
        GRUB_DROPIN,
        Some("# Stillwater: no recovery-mode entries (they open a root shell without a password).\nGRUB_DISABLE_RECOVERY=\"true\"\n"),
        0o644,
    )?;
    if changed {
        runner.run("update-grub", &[], None)?;
    }
    Ok(changed)
}

pub fn unharden_boot(files: &Applier, runner: &mut dyn Runner) -> io::Result<()> {
    if files.ensure_file(GRUB_DROPIN, None, 0o644)? {
        runner.run("update-grub", &[], None)?;
    }
    Ok(())
}

/// Clamp a requested length: the first time is a 5-minute trial.
pub fn effective_minutes(requested: u32, trial_done: bool) -> u32 {
    if trial_done {
        requested.clamp(1, MAX_MINUTES)
    } else {
        TRIAL_MINUTES
    }
}

pub fn end_time(now: Timestamp, minutes: u32) -> Timestamp {
    now.checked_add(SignedDuration::from_mins(i64::from(minutes)))
        .unwrap_or(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUDO: &str = "#%PAM-1.0\n\nsession    required   pam_limits.so\n@include common-auth\n";

    #[test]
    fn gate_lines_go_first_and_come_out_cleanly() {
        let a = add_gate(SUDO, "alice");
        let lines: Vec<&str> = a.lines().collect();
        assert_eq!(lines[0], "#%PAM-1.0");
        assert_eq!(lines[1], MARK);
        assert_eq!(lines[2], gate_line("alice"));
        assert_eq!(add_gate(&a, "alice"), a, "idempotent");
        assert_eq!(remove_gate(&a), SUDO);
        // No header (su has none on some systems).
        assert!(add_gate("auth sufficient pam_rootok.so\n", "u").starts_with(MARK));
    }

    #[test]
    fn install_and_uninstall() -> io::Result<()> {
        let d = tempfile::tempdir()?;
        let files = Applier {
            root: d.path().to_owned(),
        };
        for f in &PAM_FILES[..4] {
            files.ensure_file(f, Some(SUDO), 0o644)?;
        }
        install_pam(&files, "alice")?;
        assert!(
            files
                .read("etc/pam.d/su-l")
                .is_some_and(|c| c.contains("--user alice"))
        );
        assert!(
            files
                .read("etc/pam.d/polkit-1")
                .is_some_and(|c| c.contains("@include common-auth") && c.contains(GATE))
        );
        uninstall_pam(&files)?;
        assert_eq!(files.read("etc/pam.d/sudo").as_deref(), Some(SUDO));
        assert!(!files.exists("etc/pam.d/polkit-1"));
        Ok(())
    }

    #[test]
    fn until_and_trial() -> io::Result<()> {
        let d = tempfile::tempdir()?;
        let files = Applier {
            root: d.path().to_owned(),
        };
        let now = Timestamp::from_second(1_800_000_000).unwrap_or(Timestamp::UNIX_EPOCH);
        assert_eq!(until(&files, now), None);
        set_until(&files, Some(end_time(now, 5)))?;
        assert_eq!(until(&files, now), Some(end_time(now, 5)));
        assert_eq!(until(&files, end_time(now, 6)), None);
        assert_eq!(effective_minutes(120, false), TRIAL_MINUTES);
        assert_eq!(effective_minutes(5000, true), MAX_MINUTES);
        Ok(())
    }
}
