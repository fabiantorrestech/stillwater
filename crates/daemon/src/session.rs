//! Finding the owner's graphical session so the watcher can read window
//! titles and idle time.

use std::os::unix::fs::{PermissionsExt, chown};
use std::path::{Path, PathBuf};

use stillwater_sys::procs::ProcessTable;

/// The X display of the owner's session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Display {
    pub display: String,
    pub xauthority: PathBuf,
}

/// Session processes that reliably carry `DISPLAY` and `XAUTHORITY`.
const SESSION_COMMS: &[&str] = &[
    "cinnamon-sessio",
    "cinnamon-session",
    "cinnamon",
    "gnome-session-b",
    "xfce4-session",
    "mate-session",
    "plasmashell",
    "nemo-desktop",
];

/// Rewrite every local (`FamilyLocal` = 256) entry of an Xauthority file
/// to `FamilyWild` (65535), which matches any host. Other entries and
/// malformed tails are kept as they are.
pub fn wildcard_xauth(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    let mut i = 0;
    let field = |i: usize| -> Option<usize> {
        let len = usize::from(u16::from_be_bytes([*data.get(i)?, *data.get(i + 1)?]));
        (i + 2 + len <= data.len()).then_some(i + 2 + len)
    };
    while i + 2 <= data.len() {
        let family = u16::from_be_bytes([data[i], data[i + 1]]);
        let Some(end) = field(i + 2).and_then(field).and_then(field).and_then(field) else {
            break;
        };
        if family == 256 {
            out[i] = 0xFF;
            out[i + 1] = 0xFF;
        }
        i = end;
    }
    out
}

pub fn find_display(procs: &dyn ProcessTable, owner_uid: u32) -> Option<Display> {
    let mut candidates: Vec<_> = procs
        .list()
        .into_iter()
        .filter(|p| p.uid == owner_uid)
        .collect();
    // Prefer well-known session processes, then anything with a display.
    candidates.sort_by_key(|p| !SESSION_COMMS.contains(&p.comm.as_str()));
    for p in candidates {
        let Some(env) = procs.environ(p.pid) else {
            continue;
        };
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        if let (Some(display), Some(xauth)) = (get("DISPLAY"), get("XAUTHORITY"))
            && display.starts_with(':')
        {
            return Some(Display {
                display,
                xauthority: xauth.into(),
            });
        }
    }
    None
}

/// Copy the X cookie file where the watcher (and only it) can read it.
/// Entries are made host-independent: a cookie is tied to the hostname at
/// login, which no longer matches once the hostname changes.
pub fn share_xauthority(src: &Path, dest: &Path, watcher_uid: u32) -> std::io::Result<()> {
    let data = wildcard_xauth(&std::fs::read(src)?);
    stillwater_sys::fsutil::atomic_write(dest, &data, 0o600)?;
    chown(dest, Some(watcher_uid), None)?;
    std::fs::set_permissions(dest, std::fs::Permissions::from_mode(0o600))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(family: u16, addr: &[u8], num: &[u8], name: &[u8], cookie: &[u8]) -> Vec<u8> {
        let mut v = family.to_be_bytes().to_vec();
        for f in [addr, num, name, cookie] {
            v.extend((f.len() as u16).to_be_bytes());
            v.extend(f);
        }
        v
    }

    #[test]
    fn local_entries_become_wildcards() {
        let mut data = entry(256, b"old-host", b"0", b"MIT-MAGIC-COOKIE-1", &[7; 16]);
        data.extend(entry(
            0,
            &[127, 0, 0, 1],
            b"0",
            b"MIT-MAGIC-COOKIE-1",
            &[8; 16],
        ));
        let out = wildcard_xauth(&data);
        assert_eq!(&out[..2], &[0xFF, 0xFF]);
        assert_eq!(out.len(), data.len());
        let second = entry(256, b"old-host", b"0", b"MIT-MAGIC-COOKIE-1", &[7; 16]).len();
        assert_eq!(&out[second..second + 2], &[0, 0]);
        assert_eq!(&out[2..], &data[2..]);
    }
}
