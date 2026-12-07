//! System configuration Stillwater manages: browser policy files, the
//! `inet stillwater` nftables table and the systemd-resolved drop-in.
//!
//! Rendering is pure (tested below); applying writes files under a root
//! prefix (`/` in production, a temp dir in tests) and runs commands through
//! [`Runner`].

use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::fsutil::{atomic_write, ensure_dir};

pub const FIREFOX_EXTENSION_ID: &str = "stillwater@stillwater.local";
/// Where install.sh puts the packed extension (host view).
pub const EXTENSION_DIR: &str = "etc/stillwater/extension";

/// Cloudflare for Families (malware + adult content).
pub const FAMILY_DNS4: &[&str] = &["1.1.1.3", "1.0.0.3"];
pub const FAMILY_DNS6: &[&str] = &["2606:4700:4700::1113", "2606:4700:4700::1003"];

/// Well-known public DNS-over-HTTPS endpoints, blocked on port 443 while
/// family DNS is on so no app can resolve around it.
pub const DOH4: &[&str] = &[
    "1.1.1.1",
    "1.0.0.1",
    "1.1.1.2",
    "1.0.0.2",
    "8.8.8.8",
    "8.8.4.4",
    "9.9.9.9",
    "149.112.112.112",
    "9.9.9.11",
    "94.140.14.14",
    "94.140.15.15",
    "94.140.14.140",
    "208.67.222.222",
    "208.67.220.220",
    "45.90.28.0",
    "45.90.30.0",
    "185.228.168.9",
    "185.228.169.9",
    "76.76.2.0",
    "76.76.10.0",
    "194.242.2.2",
    "193.19.108.2",
];
pub const DOH6: &[&str] = &[
    "2606:4700:4700::1111",
    "2606:4700:4700::1001",
    "2001:4860:4860::8888",
    "2001:4860:4860::8844",
    "2620:fe::fe",
    "2620:fe::9",
    "2a10:50c0::ad1:ff",
    "2a10:50c0::ad2:ff",
    "2620:119:35::35",
    "2620:119:53::53",
];

/// Inputs that decide the browser policies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserPolicyInputs {
    /// Chromium extension id, once the extension has been packed.
    pub chromium_ext_id: Option<String>,
    /// Firefox: a Mozilla-signed XPI is installed.
    pub firefox_signed: bool,
    pub private_windows_disabled: bool,
    pub safe_search: bool,
    pub enforcement: bool,
    /// Developer mode: leave unpacked-extension loading available.
    pub dev_mode: bool,
}

/// Policy JSON for a Chromium-family browser. `update_url` must be a path
/// the browser can read (Flatpak browsers see host `/etc` under `/run/host`).
pub fn chromium_policy(i: &BrowserPolicyInputs, update_url: &str) -> Value {
    let mut p = json!({
        "DnsOverHttpsMode": "off",
        "BrowserGuestModeEnabled": false,
    });
    if let Some(id) = &i.chromium_ext_id {
        p["ExtensionInstallForcelist"] = json!([format!("{id};{update_url}")]);
        p["ExtensionSettings"] = json!({
            id: { "installation_mode": "force_installed", "update_url": update_url, "override_update_url": true, "toolbar_pin": "force_pinned" }
        });
    }
    if i.private_windows_disabled {
        p["IncognitoModeAvailability"] = json!(1);
        p["TorDisabled"] = json!(true);
    }
    if i.safe_search {
        p["ForceGoogleSafeSearch"] = json!(true);
        p["ForceYouTubeRestrict"] = json!(2);
        p["ForceBingSafeSearch"] = json!(2);
    }
    if i.enforcement {
        p["BrowserAddPersonEnabled"] = json!(false);
        if !i.dev_mode {
            p["ExtensionDeveloperModeSettings"] = json!(1);
        }
    }
    p
}

/// `policies.json` for Firefox, merged over any policies the machine had
/// before Stillwater (ours win).
pub fn firefox_policy(i: &BrowserPolicyInputs, xpi_url: &str, previous: Option<&Value>) -> Value {
    let mut pol = previous
        .and_then(|v| v.get("policies"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    pol["DNSOverHTTPS"] = json!({ "Enabled": false, "Locked": true });
    if i.firefox_signed {
        let mut ext = pol
            .get("ExtensionSettings")
            .cloned()
            .unwrap_or_else(|| json!({}));
        ext[FIREFOX_EXTENSION_ID] = json!({ "installation_mode": "force_installed", "install_url": xpi_url, "private_browsing": true });
        pol["ExtensionSettings"] = ext;
    }
    if i.private_windows_disabled {
        pol["PrivateBrowsingModeAvailability"] = json!(1);
    }
    if i.enforcement && !i.dev_mode {
        pol["BlockAboutProfiles"] = json!(true);
    }
    json!({ "policies": pol })
}

/// The `inet stillwater` table, or `None` when nothing needs filtering.
pub fn nft_ruleset(family_dns: bool) -> Option<String> {
    if !family_dns {
        return None;
    }
    let set = |v: &[&str]| v.join(", ");
    Some(format!(
        "table inet stillwater {{\n\
         \tset family4 {{ type ipv4_addr; elements = {{ {f4} }}; }}\n\
         \tset family6 {{ type ipv6_addr; elements = {{ {f6} }}; }}\n\
         \tset doh4 {{ type ipv4_addr; elements = {{ {d4} }}; }}\n\
         \tset doh6 {{ type ipv6_addr; elements = {{ {d6} }}; }}\n\
         \tchain output {{\n\
         \t\ttype filter hook output priority -10; policy accept;\n\
         \t\tip daddr 127.0.0.0/8 accept\n\
         \t\tip6 daddr ::1 accept\n\
         \t\tmeta l4proto {{ tcp, udp }} th dport {{ 53, 853 }} ip daddr @family4 accept\n\
         \t\tmeta l4proto {{ tcp, udp }} th dport {{ 53, 853 }} ip6 daddr @family6 accept\n\
         \t\tmeta l4proto {{ tcp, udp }} th dport {{ 53, 853 }} reject\n\
         \t\tmeta l4proto {{ tcp, udp }} th dport 443 ip daddr @doh4 reject\n\
         \t\tmeta l4proto {{ tcp, udp }} th dport 443 ip6 daddr @doh6 reject\n\
         \t}}\n\
         }}\n",
        f4 = set(FAMILY_DNS4),
        f6 = set(FAMILY_DNS6),
        d4 = set(DOH4),
        d6 = set(DOH6),
    ))
}

/// The resolved drop-in, or `None` when family DNS is off.
pub fn resolved_dropin(family_dns: bool) -> Option<String> {
    family_dns.then(|| {
        let servers: Vec<String> = FAMILY_DNS4
            .iter()
            .chain(FAMILY_DNS6)
            .map(|s| format!("{s}#family.cloudflare-dns.com"))
            .collect();
        format!(
            "# Managed by Stillwater (family-safe DNS). Removed when the setting is off.\n[Resolve]\nDNS={}\nDomains=~.\nDNSOverTLS=opportunistic\n",
            servers.join(" ")
        )
    })
}

/// Runs external commands (`nft`, `systemctl`); faked in tests.
pub trait Runner: Send {
    fn run(&mut self, program: &str, args: &[&str], stdin: Option<&str>) -> io::Result<String>;
}

#[derive(Debug, Default)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&mut self, program: &str, args: &[&str], stdin: Option<&str>) -> io::Result<String> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new(program)
            .args(args)
            .stdin(if stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let (Some(input), Some(mut si)) = (stdin, child.stdin.take()) {
            si.write_all(input.as_bytes())?;
        }
        let out = child.wait_with_output()?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(io::Error::other(format!(
                "{program} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )))
        }
    }
}

/// Records commands instead of running them.
#[derive(Debug, Default)]
pub struct FakeRunner {
    pub calls: Vec<String>,
}

impl Runner for FakeRunner {
    fn run(&mut self, program: &str, args: &[&str], _stdin: Option<&str>) -> io::Result<String> {
        self.calls.push(format!("{program} {}", args.join(" ")));
        Ok(String::new())
    }
}

/// Writes managed files under `root` and remembers what it wrote.
#[derive(Debug)]
pub struct Applier {
    pub root: PathBuf,
}

impl Applier {
    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// Make `rel` contain exactly `content` (or not exist, for `None`).
    /// Returns true if anything changed.
    pub fn ensure_file(&self, rel: &str, content: Option<&str>, mode: u32) -> io::Result<bool> {
        let p = self.path(rel);
        let current = std::fs::read_to_string(&p).ok();
        match content {
            Some(c) if current.as_deref() == Some(c) => Ok(false),
            Some(c) => {
                if let Some(dir) = p.parent() {
                    ensure_dir(dir, 0o755)?;
                }
                atomic_write(&p, c.as_bytes(), mode)?;
                Ok(true)
            }
            None if current.is_some() => {
                std::fs::remove_file(&p)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub fn exists(&self, rel: &str) -> bool {
        self.path(rel).exists()
    }

    pub fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.path(rel)).ok()
    }
}

/// Whether Brave is installed as a Flatpak (system or for any user).
pub fn brave_is_flatpak(root: &Path) -> bool {
    root.join("var/lib/flatpak/app/com.brave.Browser").exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromium_policy_contents() {
        let i = BrowserPolicyInputs {
            chromium_ext_id: Some("abc".into()),
            private_windows_disabled: true,
            safe_search: true,
            ..Default::default()
        };
        let p = chromium_policy(
            &i,
            "file:///run/host/etc/stillwater/extension/updates-flatpak.xml",
        );
        assert_eq!(
            p["ExtensionInstallForcelist"][0],
            "abc;file:///run/host/etc/stillwater/extension/updates-flatpak.xml"
        );
        assert_eq!(p["DnsOverHttpsMode"], "off");
        assert_eq!(p["IncognitoModeAvailability"], 1);
        assert_eq!(p["ForceYouTubeRestrict"], 2);
        assert!(p.get("ExtensionDeveloperModeSettings").is_none());
    }

    #[test]
    fn firefox_keeps_previous_policies() {
        let prev = json!({ "policies": { "DisableTelemetry": true, "ExtensionSettings": { "other@x": { "installation_mode": "allowed" } } } });
        let i = BrowserPolicyInputs {
            firefox_signed: true,
            ..Default::default()
        };
        let p = firefox_policy(
            &i,
            "file:///etc/stillwater/extension/stillwater-firefox.xpi",
            Some(&prev),
        );
        assert_eq!(p["policies"]["DisableTelemetry"], true);
        assert_eq!(
            p["policies"]["ExtensionSettings"]["other@x"]["installation_mode"],
            "allowed"
        );
        assert_eq!(
            p["policies"]["ExtensionSettings"][FIREFOX_EXTENSION_ID]["private_browsing"],
            true
        );
        assert_eq!(p["policies"]["DNSOverHTTPS"]["Locked"], true);
    }

    #[test]
    fn nft_and_resolved() {
        assert!(nft_ruleset(false).is_none());
        let r = nft_ruleset(true).unwrap_or_default();
        assert!(r.contains("type filter hook output priority -10"));
        assert!(r.contains("1.1.1.3, 1.0.0.3"));
        assert!(
            resolved_dropin(true)
                .unwrap_or_default()
                .contains("Domains=~.")
        );
    }

    #[test]
    fn ensure_file_is_idempotent() -> io::Result<()> {
        let d = tempfile::tempdir()?;
        let a = Applier {
            root: d.path().to_owned(),
        };
        assert!(a.ensure_file("etc/brave/policies/managed/x.json", Some("{}"), 0o644)?);
        assert!(!a.ensure_file("etc/brave/policies/managed/x.json", Some("{}"), 0o644)?);
        assert!(a.ensure_file("etc/brave/policies/managed/x.json", None, 0o644)?);
        Ok(())
    }
}
