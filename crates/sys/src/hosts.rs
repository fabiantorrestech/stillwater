//! The managed section of `/etc/hosts`.
//!
//! Stillwater owns only the lines between its markers and rewrites them
//! whenever they drift from the policy. Everything else in the file is kept
//! byte for byte.

use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;

use crate::fsutil::atomic_write;

pub const BEGIN: &str = "# BEGIN stillwater (managed automatically; edits are reverted)";
pub const END: &str = "# END stillwater";

pub trait HostsBackend: Send {
    fn read(&self) -> io::Result<String>;
    fn write(&mut self, content: &str) -> io::Result<()>;
    /// A cheap value that changes whenever the file changes (size and
    /// modification time). `None` means "unknown: always re-check".
    fn fingerprint(&self) -> Option<(u64, i128)> {
        None
    }
}

/// The real `/etc/hosts` (or another path, for tests).
#[derive(Debug)]
pub struct HostsFile {
    pub path: PathBuf,
}

impl HostsBackend for HostsFile {
    fn read(&self) -> io::Result<String> {
        match std::fs::read_to_string(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            r => r,
        }
    }
    fn write(&mut self, content: &str) -> io::Result<()> {
        atomic_write(&self.path, content.as_bytes(), 0o644)
    }
    fn fingerprint(&self) -> Option<(u64, i128)> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::metadata(&self.path).ok()?;
        Some((
            m.len() ^ m.ino(),
            i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
        ))
    }
}

/// In-memory fake.
#[derive(Debug, Default)]
pub struct FakeHosts {
    pub content: String,
    pub writes: usize,
}

impl HostsBackend for FakeHosts {
    fn read(&self) -> io::Result<String> {
        Ok(self.content.clone())
    }
    fn write(&mut self, content: &str) -> io::Result<()> {
        content.clone_into(&mut self.content);
        self.writes += 1;
        Ok(())
    }
}

/// Remove any managed section (including a damaged one with a missing end
/// marker) and return the rest of the file.
pub fn strip_managed(existing: &str) -> String {
    let mut out = String::with_capacity(existing.len());
    let mut inside = false;
    for line in existing.lines() {
        if line.starts_with("# BEGIN stillwater") {
            inside = true;
            continue;
        }
        if inside && line.trim_end() == END {
            inside = false;
            continue;
        }
        if !inside {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The full desired file content for a set of blocked hosts.
pub fn render(existing: &str, hosts: &BTreeSet<String>) -> String {
    let mut out = strip_managed(existing);
    while out.ends_with("\n\n") {
        out.pop();
    }
    if hosts.is_empty() {
        return out;
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(BEGIN);
    out.push('\n');
    for h in hosts {
        out.push_str("0.0.0.0 ");
        out.push_str(h);
        out.push('\n');
        out.push_str(":: ");
        out.push_str(h);
        out.push('\n');
    }
    out.push_str(END);
    out.push('\n');
    out
}

/// Bring the backend in line with `hosts`. Returns true if it was rewritten.
pub fn sync(backend: &mut dyn HostsBackend, hosts: &BTreeSet<String>) -> io::Result<bool> {
    let current = backend.read()?;
    let desired = render(&current, hosts);
    if desired == current {
        return Ok(false);
    }
    backend.write(&desired)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STOCK: &str = "127.0.0.1\tlocalhost\n127.0.1.1\tmint\n\n::1 ip6-localhost\n";

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn adds_and_removes_section_preserving_rest() -> io::Result<()> {
        let mut f = FakeHosts {
            content: STOCK.into(),
            writes: 0,
        };
        assert!(sync(&mut f, &set(&["reddit.com"]))?);
        assert!(f.content.starts_with(STOCK));
        assert!(f.content.contains("0.0.0.0 reddit.com\n:: reddit.com\n"));
        assert!(!sync(&mut f, &set(&["reddit.com"]))?, "idempotent");
        assert!(sync(&mut f, &set(&[]))?);
        assert_eq!(f.content, STOCK);
        Ok(())
    }

    #[test]
    fn repairs_tampering() -> io::Result<()> {
        let mut f = FakeHosts {
            content: STOCK.into(),
            writes: 0,
        };
        sync(&mut f, &set(&["x.com"]))?;
        f.content = f.content.replace("0.0.0.0 x.com\n", "");
        assert!(sync(&mut f, &set(&["x.com"]))?);
        assert!(f.content.contains("0.0.0.0 x.com"));
        // Damaged section without an end marker is replaced, not duplicated.
        f.content = format!("{STOCK}{BEGIN}\n0.0.0.0 x.com\n");
        sync(&mut f, &set(&["x.com"]))?;
        assert_eq!(f.content.matches("BEGIN stillwater").count(), 1);
        Ok(())
    }
}
