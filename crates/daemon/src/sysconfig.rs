//! Keeps the system configuration Stillwater owns in place: browser policy
//! files, the `inet stillwater` nftables table and the resolved drop-in.
//! Checked every few seconds; anything removed or edited is put back.

use serde_json::Value;
use stillwater_core::item::{PrivateWindows, Settings};
use stillwater_sys::sysconf::{self, Applier, BrowserPolicyInputs, EXTENSION_DIR, Runner};
use tracing::{info, warn};

/// Browser policy files (relative to the root) and the update manifest
/// each browser can read.
const CHROMIUM_POLICIES: &[(&str, &str, &str)] = &[
    // (policy file, install marker that must exist, update manifest)
    (
        "etc/brave/policies/managed/stillwater.json",
        "",
        "updates-host.xml",
    ),
    (
        "etc/opt/chrome/policies/managed/stillwater.json",
        "opt/google/chrome",
        "updates-host.xml",
    ),
    (
        "etc/chromium/policies/managed/stillwater.json",
        "usr/bin/chromium",
        "updates-host.xml",
    ),
];
const FIREFOX_POLICY: &str = "etc/firefox/policies/policies.json";
/// The machine's own Firefox policies from before Stillwater, kept so they
/// are merged and restored on uninstall.
const FIREFOX_ORIGINAL: &str = "etc/firefox/policies/policies.json.stillwater-orig";
const MARKER: &str = "__stillwater";
const RESOLVED_DROPIN: &str = "etc/systemd/resolved.conf.d/stillwater.conf";
/// Exists when installed with `install.sh --dev` (developer mode stays on).
const DEV_MODE_FLAG: &str = "etc/stillwater/dev-mode";
/// Passed to stillwater-vision with systemd's `LoadCredential=`.
const VISION_KEY: &str = "etc/stillwater/vision-api-key";

/// What was last applied: `None` until the first successful apply.
type Applied<T> = Option<T>;

pub struct SystemConfig {
    pub files: Applier,
    pub runner: Box<dyn Runner>,
    /// Desired nft ruleset at the last successful apply.
    nft_applied: Applied<Option<String>>,
    resolved_applied: Option<bool>,
}

impl std::fmt::Debug for SystemConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemConfig")
            .field("root", &self.files.root)
            .finish_non_exhaustive()
    }
}

impl SystemConfig {
    pub fn new(root: std::path::PathBuf, runner: Box<dyn Runner>) -> Self {
        Self {
            files: Applier { root },
            runner,
            nft_applied: None,
            resolved_applied: None,
        }
    }

    /// Chromium browsers must show the extension as policy-installed:
    /// true once the extension is packed and not in developer mode.
    pub fn expects_policy_install(&self) -> bool {
        let i = self.inputs(&Settings::default());
        i.chromium_ext_id.is_some() && !i.dev_mode
    }

    fn inputs(&self, s: &Settings) -> BrowserPolicyInputs {
        let ext = |f: &str| format!("{EXTENSION_DIR}/{f}");
        BrowserPolicyInputs {
            chromium_ext_id: self
                .files
                .read(&ext("extension-id"))
                .map(|s| s.trim().to_owned())
                .filter(|s| s.len() == 32),
            firefox_signed: self.files.exists(&ext("stillwater-firefox-signed.xpi")),
            private_windows_disabled: s.private_windows == PrivateWindows::Disabled,
            safe_search: s.safe_search,
            enforcement: s.extension_enforcement,
            dev_mode: self.files.exists(DEV_MODE_FLAG),
        }
    }

    /// Bring everything in line with `settings`. Cheap when nothing drifted.
    pub fn sync(&mut self, settings: &Settings) {
        let i = self.inputs(settings);
        self.sync_browsers(&i);
        self.sync_dns(settings.family_dns);
    }

    fn sync_browsers(&mut self, i: &BrowserPolicyInputs) {
        let brave_flatpak = sysconf::brave_is_flatpak(&self.files.root);
        for (file, marker, manifest) in CHROMIUM_POLICIES {
            let installed = marker.is_empty() || self.files.exists(marker);
            let content = installed.then(|| {
                // Flatpak Brave sees the host's /etc under /run/host.
                let flatpak = file.starts_with("etc/brave") && brave_flatpak;
                let url = if flatpak {
                    format!("file:///run/host/{EXTENSION_DIR}/updates-flatpak.xml")
                } else {
                    format!("file:///{EXTENSION_DIR}/{manifest}")
                };
                pretty(&sysconf::chromium_policy(i, &url))
            });
            self.write(file, content.as_deref());
        }
        if self.files.exists("usr/lib/firefox") || self.files.exists("etc/firefox") {
            // Keep a copy of a policy file that is not ours before replacing it.
            let current = self.files.read(FIREFOX_POLICY);
            if let Some(c) = &current
                && !c.contains(MARKER)
                && !self.files.exists(FIREFOX_ORIGINAL)
            {
                self.write(FIREFOX_ORIGINAL, Some(c));
            }
            let previous: Option<Value> = self
                .files
                .read(FIREFOX_ORIGINAL)
                .and_then(|s| serde_json::from_str(&s).ok());
            let xpi = format!("file:///{EXTENSION_DIR}/stillwater-firefox-signed.xpi");
            let mut p = sysconf::firefox_policy(i, &xpi, previous.as_ref());
            p[MARKER] = Value::String("managed by Stillwater; your own policies are kept in policies.json.stillwater-orig".into());
            self.write(FIREFOX_POLICY, Some(&pretty(&p)));
        }
    }

    fn sync_dns(&mut self, family: bool) {
        // nft: reapply when the wanted rules changed or the table is gone
        // (for example after `nft flush ruleset`).
        let want = sysconf::nft_ruleset(family);
        let present = self
            .runner
            .run("nft", &["list", "table", "inet", "stillwater"], None)
            .is_ok();
        let stale = self.nft_applied.as_ref() != Some(&want);
        if stale || present != want.is_some() {
            // Creating then deleting first makes the replace atomic and
            // works whether or not the table exists.
            let script = match &want {
                Some(rules) => {
                    format!("table inet stillwater\ndelete table inet stillwater\n{rules}")
                }
                None => "table inet stillwater\ndelete table inet stillwater\n".to_owned(),
            };
            match self.runner.run("nft", &["-f", "-"], Some(&script)) {
                Ok(_) => {
                    if want.is_some() {
                        info!("firewall table applied");
                    } else if present {
                        info!("firewall table removed");
                    }
                    self.nft_applied = Some(want);
                }
                Err(e) => {
                    warn!(error = %e, "could not apply the firewall table");
                    self.nft_applied = None;
                }
            }
        }
        let changed = match self.files.ensure_file(
            RESOLVED_DROPIN,
            sysconf::resolved_dropin(family).as_deref(),
            0o644,
        ) {
            Ok(c) => c,
            Err(e) => {
                warn!(error = %e, "could not write the resolver drop-in");
                false
            }
        };
        if changed || self.resolved_applied != Some(family) {
            match self.runner.run(
                "systemctl",
                &["try-reload-or-restart", "systemd-resolved.service"],
                None,
            ) {
                Ok(_) => self.resolved_applied = Some(family),
                Err(e) => warn!(error = %e, "could not reload systemd-resolved"),
            }
        }
    }

    fn write(&self, rel: &str, content: Option<&str>) {
        match self.files.ensure_file(rel, content, 0o644) {
            Ok(true) => info!(
                file = rel,
                removed = content.is_none(),
                "restored managed file"
            ),
            Ok(false) => {}
            Err(e) => warn!(file = rel, error = %e, "could not write managed file"),
        }
    }

    pub fn vision_key_set(&self) -> bool {
        self.files
            .read(VISION_KEY)
            .is_some_and(|k| !k.trim().is_empty())
    }

    /// The file always exists (empty when there is no key) because
    /// `LoadCredential=` refuses to start the service without it.
    pub fn set_vision_key(&mut self, key: Option<&str>) -> std::io::Result<()> {
        let content = key.map(|k| format!("{k}\n")).unwrap_or_default();
        self.files.ensure_file(VISION_KEY, Some(&content), 0o600)?;
        // The service reads credentials at start.
        if let Err(e) = self.runner.run(
            "systemctl",
            &["try-restart", "stillwater-vision.service"],
            None,
        ) {
            warn!(error = %e, "could not restart stillwater-vision");
        }
        Ok(())
    }

    /// Undo everything (used by uninstall).
    pub fn remove_all(&mut self) {
        for (file, _, _) in CHROMIUM_POLICIES {
            self.write(file, None);
        }
        match self.files.read(FIREFOX_ORIGINAL) {
            Some(orig) => {
                self.write(FIREFOX_POLICY, Some(&orig));
                self.write(FIREFOX_ORIGINAL, None);
            }
            None if self
                .files
                .read(FIREFOX_POLICY)
                .is_some_and(|c| c.contains(MARKER)) =>
            {
                self.write(FIREFOX_POLICY, None);
            }
            None => {}
        }
        self.sync_dns(false);
        self.write(RESOLVED_DROPIN, None);
        if let Err(e) = crate::nuclear::uninstall_pam(&self.files) {
            warn!(error = %e, "could not remove the admin gate from PAM");
        }
        let _ = crate::nuclear::set_until(&self.files, None);
        let _ = crate::nuclear::set_clock_style(&self.files, false);
        if let Err(e) = crate::nuclear::unharden_boot(&self.files, self.runner.as_mut()) {
            warn!(error = %e, "could not restore GRUB recovery entries");
        }
    }
}

fn pretty(v: &Value) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap_or_default();
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use stillwater_sys::sysconf::FakeRunner;

    #[derive(Clone, Default)]
    struct Rec(Arc<Mutex<FakeRunner>>, Arc<Mutex<bool>>);
    impl Runner for Rec {
        fn run(&mut self, p: &str, a: &[&str], stdin: Option<&str>) -> std::io::Result<String> {
            let mut table = self
                .1
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?;
            if a.first() == Some(&"list") {
                return if *table {
                    Ok(String::new())
                } else {
                    Err(std::io::Error::other("no table"))
                };
            }
            if p == "nft" {
                *table = stdin.is_some_and(|s| s.contains("chain output"));
            }
            self.0
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?
                .run(p, a, stdin)
        }
    }

    #[test]
    fn writes_restores_and_removes() -> std::io::Result<()> {
        let d = tempfile::tempdir()?;
        let root = d.path();
        std::fs::create_dir_all(root.join("etc/firefox/policies"))?;
        std::fs::write(
            root.join(FIREFOX_POLICY),
            r#"{"policies":{"DisableTelemetry":true}}"#,
        )?;
        std::fs::create_dir_all(root.join(EXTENSION_DIR))?;
        std::fs::write(
            root.join(EXTENSION_DIR).join("extension-id"),
            "a".repeat(32),
        )?;
        let rec = Rec::default();
        let mut sc = SystemConfig::new(root.to_owned(), Box::new(rec.clone()));
        let mut s = Settings {
            family_dns: true,
            ..Settings::default()
        };
        sc.sync(&s);

        let brave =
            std::fs::read_to_string(root.join("etc/brave/policies/managed/stillwater.json"))?;
        assert!(brave.contains(&"a".repeat(32)));
        assert!(
            !root
                .join("etc/opt/chrome/policies/managed/stillwater.json")
                .exists()
        );
        let ff = std::fs::read_to_string(root.join(FIREFOX_POLICY))?;
        assert!(ff.contains("DisableTelemetry") && ff.contains("DNSOverHTTPS"));
        assert!(root.join(RESOLVED_DROPIN).exists());
        assert!(*rec.1.lock().map_err(|_| std::io::Error::other("p"))?);

        // Self-heal: a deleted policy file and a flushed table come back.
        std::fs::remove_file(root.join("etc/brave/policies/managed/stillwater.json"))?;
        *rec.1.lock().map_err(|_| std::io::Error::other("p"))? = false;
        sc.sync(&s);
        assert!(
            root.join("etc/brave/policies/managed/stillwater.json")
                .exists()
        );
        assert!(*rec.1.lock().map_err(|_| std::io::Error::other("p"))?);

        // Turning family DNS off removes the table and drop-in.
        s.family_dns = false;
        sc.sync(&s);
        assert!(!*rec.1.lock().map_err(|_| std::io::Error::other("p"))?);
        assert!(!root.join(RESOLVED_DROPIN).exists());

        sc.remove_all();
        assert!(
            !root
                .join("etc/brave/policies/managed/stillwater.json")
                .exists()
        );
        assert_eq!(
            std::fs::read_to_string(root.join(FIREFOX_POLICY))?,
            r#"{"policies":{"DisableTelemetry":true}}"#
        );
        Ok(())
    }
}
