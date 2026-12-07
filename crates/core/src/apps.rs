//! App patterns and the process facts they match against.
//!
//! Syntax (stored as text):
//! - `exe:firefox` — executable base name (also matched against the process
//!   name and `argv[0]`); `exe:/opt/x/bin/app` — full executable path
//! - `flatpak:com.discordapp.Discord` — a Flatpak application id
//! - `class:discord` — X11 window class (enforced by the watcher)
//! - `title:Netflix` — window title substring (enforced by the watcher)
//! - `steam` — Steam and every game installed through it

use serde::{Deserialize, Serialize};

use crate::PolicyError;

/// Facts about a running process, gathered from `/proc` by the daemon.
#[derive(Debug, Clone, Default)]
pub struct ProcInfo {
    pub pid: i32,
    pub uid: u32,
    /// Kernel process name (`/proc/<pid>/comm`, up to 15 bytes).
    pub comm: String,
    /// Resolved executable path, if readable.
    pub exe: Option<String>,
    /// `argv[0]`.
    pub argv0: Option<String>,
    /// Flatpak application id, if the process runs in a Flatpak sandbox.
    pub flatpak_id: Option<String>,
}

/// Facts about a window, gathered from X11 by the watcher.
#[derive(Debug, Clone, Default)]
pub struct WindowInfo {
    pub class: String,
    pub title: String,
    pub pid: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum AppPattern {
    Exe(String),
    Flatpak(String),
    WindowClass(String),
    WindowTitle(String),
    Steam,
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

impl AppPattern {
    pub fn parse(input: &str) -> Result<Self, PolicyError> {
        let s = input.trim();
        let bad = |why: &str| PolicyError::AppPattern(s.to_owned(), why.to_owned());
        if s.eq_ignore_ascii_case("steam") {
            return Ok(Self::Steam);
        }
        let (kind, value) = s
            .split_once(':')
            .ok_or_else(|| bad("expected exe:, flatpak:, class:, title: or steam"))?;
        let value = value.trim();
        if value.is_empty() {
            return Err(bad("empty value"));
        }
        match kind.trim().to_ascii_lowercase().as_str() {
            "exe" | "app" => Ok(Self::Exe(value.to_owned())),
            "flatpak" => {
                if value.split('.').count() < 3
                    || !value
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                {
                    return Err(bad("not a Flatpak app id like org.example.App"));
                }
                Ok(Self::Flatpak(value.to_owned()))
            }
            "class" => Ok(Self::WindowClass(value.to_owned())),
            "title" => {
                if value.chars().count() < 3 {
                    return Err(bad("title text must be at least 3 characters"));
                }
                Ok(Self::WindowTitle(value.to_owned()))
            }
            _ => Err(bad("unknown kind")),
        }
    }

    /// Whether the daemon can enforce this from `/proc` alone.
    pub fn is_process_rule(&self) -> bool {
        matches!(self, Self::Exe(_) | Self::Flatpak(_) | Self::Steam)
    }

    pub fn matches_process(&self, p: &ProcInfo) -> bool {
        match self {
            Self::Exe(want) => {
                let want_l = want.to_lowercase();
                if want.contains('/') {
                    p.exe
                        .as_deref()
                        .is_some_and(|e| e.trim_end_matches(" (deleted)") == want)
                } else {
                    let names = [
                        p.exe.as_deref().map(base_name),
                        Some(p.comm.as_str()),
                        p.argv0.as_deref().map(base_name),
                    ];
                    names.into_iter().flatten().any(|n| {
                        let n = n.trim_end_matches(" (deleted)").to_lowercase();
                        // comm is truncated to 15 bytes by the kernel.
                        n == want_l || (n.len() == 15 && want_l.starts_with(&n))
                    })
                }
            }
            Self::Flatpak(id) => p
                .flatpak_id
                .as_deref()
                .is_some_and(|f| f.eq_ignore_ascii_case(id)),
            Self::Steam => {
                p.exe
                    .as_deref()
                    .is_some_and(|e| e.contains("/steamapps/common/") || base_name(e) == "steam")
                    || p.comm == "steam"
                    || p.comm == "steamwebhelper"
                    || p.flatpak_id.as_deref() == Some("com.valvesoftware.Steam")
            }
            Self::WindowClass(_) | Self::WindowTitle(_) => false,
        }
    }

    pub fn matches_window(&self, w: &WindowInfo) -> bool {
        match self {
            Self::WindowClass(c) => w.class.eq_ignore_ascii_case(c),
            Self::WindowTitle(t) => w.title.to_lowercase().contains(&t.to_lowercase()),
            _ => false,
        }
    }
}

impl TryFrom<String> for AppPattern {
    type Error = PolicyError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::parse(&s)
    }
}

impl From<AppPattern> for String {
    fn from(p: AppPattern) -> Self {
        p.to_string()
    }
}

impl std::fmt::Display for AppPattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Exe(v) => write!(f, "exe:{v}"),
            Self::Flatpak(v) => write!(f, "flatpak:{v}"),
            Self::WindowClass(v) => write!(f, "class:{v}"),
            Self::WindowTitle(v) => write!(f, "title:{v}"),
            Self::Steam => f.write_str("steam"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_(comm: &str, exe: Option<&str>, flatpak: Option<&str>) -> ProcInfo {
        ProcInfo {
            pid: 42,
            uid: 1000,
            comm: comm.into(),
            exe: exe.map(Into::into),
            argv0: exe.map(Into::into),
            flatpak_id: flatpak.map(Into::into),
        }
    }

    #[test]
    fn exe_by_name_and_path() {
        let p = proc_("firefox", Some("/usr/lib/firefox/firefox"), None);
        assert!(AppPattern::parse("exe:firefox").is_ok_and(|a| a.matches_process(&p)));
        assert!(
            AppPattern::parse("exe:/usr/lib/firefox/firefox").is_ok_and(|a| a.matches_process(&p))
        );
        assert!(!AppPattern::parse("exe:/usr/bin/firefox").map_or(true, |a| a.matches_process(&p)));
    }

    #[test]
    fn truncated_comm() {
        let p = proc_("gnome-calculato", None, None);
        assert!(AppPattern::parse("exe:gnome-calculator").is_ok_and(|a| a.matches_process(&p)));
    }

    #[test]
    fn flatpak_and_steam() {
        let d = proc_(
            "Discord",
            Some("/app/discord/Discord"),
            Some("com.discordapp.Discord"),
        );
        assert!(
            AppPattern::parse("flatpak:com.discordapp.Discord")
                .is_ok_and(|a| a.matches_process(&d))
        );
        let g = proc_(
            "game",
            Some("/home/u/.steam/steam/steamapps/common/Game/game"),
            None,
        );
        assert!(AppPattern::Steam.matches_process(&g));
        assert!(AppPattern::parse("flatpak:discord").is_err());
    }

    #[test]
    fn roundtrip_text() {
        for s in [
            "exe:firefox",
            "flatpak:org.telegram.desktop",
            "class:Discord",
            "title:Netflix",
            "steam",
        ] {
            assert_eq!(
                AppPattern::parse(s).map(|a| a.to_string()).ok().as_deref(),
                Some(s)
            );
        }
    }
}
