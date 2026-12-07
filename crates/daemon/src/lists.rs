//! Blocklists downloaded from the web and kept up to date: the large adult
//! list (`preset:adult-mega`) and the user's own lists
//! (`preset:custom-NAME`). Each is fetched in the background, checked, and
//! written to the lists directory, which overrides the copies shipped with
//! Stillwater.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use stillwater_core::engine::Preset;
use stillwater_core::item::Settings;
use stillwater_proto::ListInfo;
use tracing::{info, warn};

/// StevenBlack/hosts "porn-only" alternate (MIT licence), updated upstream
/// several times a month.
pub const ADULT_MEGA_URL: &str =
    "https://raw.githubusercontent.com/StevenBlack/hosts/master/alternates/porn-only/hosts";

/// Lists are refreshed once they are this old.
const REFRESH_AFTER: SignedDuration = SignedDuration::from_hours(24 * 7);
/// After a failed download, wait this long before trying again.
const RETRY_AFTER: SignedDuration = SignedDuration::from_hours(6);
/// A new or changed list is first tried straight away, then not more than
/// this often.
const FIRST_RETRY_AFTER: SignedDuration = SignedDuration::from_mins(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListSource {
    pub preset: String,
    pub url: String,
    pub builtin: bool,
    /// Fewer entries than this means the download is broken.
    pub min_entries: usize,
    /// Another preset merged into this one (`include:` line).
    pub include: Option<&'static str>,
    /// A locked block uses this list: a download may add entries but
    /// never drop ones already saved.
    pub grow_only: bool,
}

/// Every list that should exist for these settings.
pub fn sources(settings: &Settings) -> Vec<ListSource> {
    let mut v = vec![ListSource {
        preset: "adult-mega".into(),
        url: ADULT_MEGA_URL.into(),
        builtin: true,
        min_entries: 1000,
        include: Some("adult"),
        grow_only: false,
    }];
    v.extend(settings.custom_lists.iter().map(|l| ListSource {
        preset: l.preset(),
        url: l.url.clone(),
        builtin: false,
        min_entries: 1,
        include: None,
        grow_only: false,
    }));
    v
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Meta {
    url: String,
    updated_at: Option<Timestamp>,
    attempted_at: Option<Timestamp>,
    entries: usize,
    error: Option<String>,
}

/// Downloads a list's text. Real one: `curl`, https only, size and time
/// limits.
pub type Fetcher = Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>;

pub fn curl_fetcher() -> Fetcher {
    Arc::new(|url: &str| {
        let out = std::process::Command::new("curl")
            .args([
                "-fsSL",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-time",
                "180",
                "--max-filesize",
                "67108864",
                "--",
                url,
            ])
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("could not run curl: {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(if err.is_empty() {
                format!("download failed ({})", out.status)
            } else {
                err
            });
        }
        String::from_utf8(out.stdout).map_err(|_| "the list is not text".into())
    })
}

struct Done {
    preset: String,
    url: String,
    outcome: Result<usize, String>,
    at: Timestamp,
}

impl std::fmt::Debug for Lists {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lists")
            .field("dir", &self.dir)
            .field("running", &self.running)
            .finish_non_exhaustive()
    }
}

pub struct Lists {
    dir: Option<PathBuf>,
    fetch: Fetcher,
    running: HashSet<String>,
    done: Arc<Mutex<Vec<Done>>>,
    /// Check every list on the next tick (settings changed, refresh asked).
    pub check_now: bool,
    /// Refresh even lists that are not due yet.
    force: bool,
}

impl Lists {
    /// No directory: lists are never downloaded (tests, unprivileged runs).
    pub fn disabled() -> Self {
        Self::new(None, Arc::new(|_: &str| Err("downloads are off".into())))
    }

    pub fn new(dir: Option<PathBuf>, fetch: Fetcher) -> Self {
        Self {
            dir,
            fetch,
            running: HashSet::new(),
            done: Arc::default(),
            check_now: true,
            force: false,
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn refresh_all(&mut self) {
        self.force = true;
        self.check_now = true;
    }

    fn meta_path(dir: &Path, preset: &str) -> PathBuf {
        dir.join(format!(".{preset}.json"))
    }

    fn meta(&self, preset: &str) -> Meta {
        self.dir
            .as_ref()
            .and_then(|d| std::fs::read(Self::meta_path(d, preset)).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_meta(&self, preset: &str, m: &Meta) {
        if let (Some(d), Ok(b)) = (&self.dir, serde_json::to_vec(m)) {
            let _ = stillwater_sys::fsutil::atomic_write(&Self::meta_path(d, preset), &b, 0o644);
        }
    }

    fn due(&self, src: &ListSource, now: Timestamp) -> bool {
        if self.running.contains(&src.preset) {
            return false;
        }
        let m = self.meta(&src.preset);
        let since = |t: Option<Timestamp>| t.map(|t| now.duration_since(t));
        let tried_recently = |gap: SignedDuration| since(m.attempted_at).is_some_and(|d| d < gap);
        if m.url != src.url || m.updated_at.is_none() {
            return self.force || !tried_recently(FIRST_RETRY_AFTER);
        }
        if self.force {
            return true;
        }
        since(m.updated_at).is_some_and(|d| d >= REFRESH_AFTER) && !tried_recently(RETRY_AFTER)
    }

    /// Start downloads that are due. Called from the daemon's tick.
    /// `pinned`: presets used by locked blocks, which may only grow.
    pub fn check(&mut self, settings: &Settings, pinned: &BTreeSet<String>, now: Timestamp) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        self.check_now = false;
        let mut wanted = sources(settings);
        for src in &mut wanted {
            src.grow_only = pinned.contains(&src.preset);
        }
        for src in &wanted {
            if self.due(src, now) {
                self.start(&dir, src.clone(), now);
            }
        }
        self.force = false;
        Self::remove_unused(&dir, &wanted);
    }

    fn start(&mut self, dir: &Path, src: ListSource, now: Timestamp) {
        let mut m = self.meta(&src.preset);
        m.attempted_at = Some(now);
        self.save_meta(&src.preset, &m);
        self.running.insert(src.preset.clone());
        info!(list = %src.preset, url = %src.url, "downloading list");
        let fetch = Arc::clone(&self.fetch);
        let done = Arc::clone(&self.done);
        let dir = dir.to_owned();
        std::thread::spawn(move || {
            let outcome = fetch(&src.url).and_then(|text| store(&dir, &src, &text, now));
            if let Ok(mut d) = done.lock() {
                d.push(Done {
                    preset: src.preset,
                    url: src.url,
                    outcome,
                    at: now,
                });
            }
        });
    }

    /// Finished downloads since the last call. True when a list changed on
    /// disk (presets must be reloaded).
    pub fn poll(&mut self) -> bool {
        let finished: Vec<Done> = self
            .done
            .lock()
            .map(|mut d| std::mem::take(&mut *d))
            .unwrap_or_default();
        let mut changed = false;
        for d in finished {
            self.running.remove(&d.preset);
            let mut m = self.meta(&d.preset);
            m.url = d.url;
            match d.outcome {
                Ok(n) => {
                    info!(list = %d.preset, entries = n, "list updated");
                    m.updated_at = Some(d.at);
                    m.entries = n;
                    m.error = None;
                    changed = true;
                }
                Err(e) => {
                    warn!(list = %d.preset, error = %e, "list download failed");
                    m.error = Some(e);
                }
            }
            self.save_meta(&d.preset, &m);
        }
        changed
    }

    fn remove_unused(dir: &Path, wanted: &[ListSource]) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let preset = name
                .strip_suffix(".txt")
                .or_else(|| name.strip_prefix('.').and_then(|n| n.strip_suffix(".json")));
            if let Some(p) = preset
                && p.starts_with("custom-")
                && !wanted.iter().any(|w| w.preset == p)
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    pub fn info(&self, settings: &Settings) -> Vec<ListInfo> {
        sources(settings)
            .into_iter()
            .map(|s| {
                let m = self.meta(&s.preset);
                let current = m.url == s.url;
                ListInfo {
                    downloading: self.running.contains(&s.preset),
                    entries: if current { m.entries } else { 0 },
                    updated_at: m.updated_at.filter(|_| current),
                    error: m.error.filter(|_| current),
                    preset: s.preset,
                    url: s.url,
                    builtin: s.builtin,
                }
            })
            .collect()
    }
}

/// Check a downloaded list and write it as a preset file. Returns the
/// number of entries.
fn store(dir: &Path, src: &ListSource, text: &str, now: Timestamp) -> Result<usize, String> {
    let path = dir.join(format!("{}.txt", src.preset));
    let mut preset = Preset::from_lines(text);
    let fetched = preset.domains.len() + preset.keywords.len();
    if fetched < src.min_entries {
        return Err(format!(
            "only {fetched} entries (expected at least {}); keeping the old copy",
            src.min_entries
        ));
    }
    // A locked block uses this list: entries dropped upstream stay until
    // its lock opens.
    if src.grow_only
        && let Ok(old) = std::fs::read_to_string(&path)
    {
        let old = Preset::from_lines(&old);
        preset.domains.extend(old.domains);
        for k in old.keywords {
            if !preset.keywords.contains(&k) {
                preset.keywords.push(k);
            }
        }
    }
    let mut domains: Vec<&String> = preset.domains.iter().collect();
    domains.sort();
    let n = domains.len() + preset.keywords.len();
    let mut out = format!("# Downloaded from {} at {now}\n", src.url);
    if let Some(inc) = src.include {
        out.push_str("include:");
        out.push_str(inc);
        out.push('\n');
    }
    for k in &preset.keywords {
        out.push_str("kw:");
        out.push_str(k);
        out.push('\n');
    }
    for d in domains {
        out.push_str(d);
        out.push('\n');
    }
    stillwater_sys::fsutil::atomic_write(&path, out.as_bytes(), 0o644)
        .map_err(|e| format!("could not save the list: {e}"))?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stillwater_core::item::CustomList;

    fn wait(l: &mut Lists) -> bool {
        for _ in 0..200 {
            if l.running.is_empty() {
                break;
            }
            if l.poll() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        l.poll()
    }

    #[test]
    fn downloads_checks_and_refreshes() -> std::io::Result<()> {
        let d = tempfile::tempdir()?;
        let calls = Arc::new(Mutex::new(0));
        let c2 = Arc::clone(&calls);
        let fetch: Fetcher = Arc::new(move |url: &str| {
            *c2.lock().map_err(|_| "poisoned")? += 1;
            if url.contains("broken") {
                return Ok("# nothing\n".into());
            }
            Ok((0..1500).fold(String::new(), |mut s, i| {
                s.push_str("0.0.0.0 site");
                s.push_str(&i.to_string());
                s.push_str(".example\n");
                s
            }))
        });
        let mut l = Lists::new(Some(d.path().to_owned()), fetch);
        let mut s = Settings::default();
        s.custom_lists.insert(CustomList {
            name: "mine".into(),
            url: "https://broken.example/l".into(),
        });
        let now = Timestamp::from_second(1_800_000_000).unwrap_or(Timestamp::UNIX_EPOCH);
        l.check(&s, &BTreeSet::new(), now);
        assert!(wait(&mut l));
        let mega = std::fs::read_to_string(d.path().join("adult-mega.txt"))?;
        assert!(mega.contains("include:adult\n") && mega.contains("site42.example"));
        let info = l.info(&s);
        assert_eq!(info[0].entries, 1500);
        assert!(
            info[1]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("only 0"))
        );
        assert!(!d.path().join("custom-mine.txt").exists());

        // Not due again soon; due after a week.
        let before = *calls
            .lock()
            .map_err(|_| std::io::Error::other("poisoned"))?;
        l.check(
            &s,
            &BTreeSet::new(),
            now.checked_add(SignedDuration::from_mins(1)).unwrap_or(now),
        );
        assert_eq!(
            *calls
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?,
            before
        );
        l.check(
            &s,
            &BTreeSet::new(),
            now.checked_add(SignedDuration::from_hours(24 * 8))
                .unwrap_or(now),
        );
        wait(&mut l);
        assert!(
            *calls
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?
                > before
        );

        // A removed custom list's files go away.
        std::fs::write(d.path().join("custom-old.txt"), "x.example\n")?;
        l.check(&Settings::default(), &BTreeSet::new(), now);
        assert!(!d.path().join("custom-old.txt").exists());
        Ok(())
    }

    #[test]
    fn a_list_a_locked_block_uses_only_grows() -> std::io::Result<()> {
        let d = tempfile::tempdir()?;
        let body = Arc::new(Mutex::new(String::from(
            "a.example\nb.example\nkw:casino\n",
        )));
        let b2 = Arc::clone(&body);
        let fetch: Fetcher = Arc::new(move |url: &str| {
            if url.contains("raw.githubusercontent.com") {
                return Err("not this one".into());
            }
            b2.lock().map(|b| b.clone()).map_err(|_| "poisoned".into())
        });
        let mut l = Lists::new(Some(d.path().to_owned()), fetch);
        let mut s = Settings::default();
        s.custom_lists.insert(CustomList {
            name: "mine".into(),
            url: "https://lists.example/mine".into(),
        });
        let now = Timestamp::from_second(1_800_000_000).unwrap_or(Timestamp::UNIX_EPOCH);
        let pinned: BTreeSet<String> = ["custom-mine".to_owned()].into();
        l.check(&s, &pinned, now);
        wait(&mut l);
        let file = d.path().join("custom-mine.txt");
        assert!(std::fs::read_to_string(&file)?.contains("b.example"));

        // The list owner empties it upstream: while pinned, nothing is lost.
        if let Ok(mut b) = body.lock() {
            "a.example\nc.example\n".clone_into(&mut b);
        }
        l.refresh_all();
        l.check(&s, &pinned, now);
        wait(&mut l);
        let text = std::fs::read_to_string(&file)?;
        for want in ["a.example", "b.example", "c.example", "kw:casino"] {
            assert!(text.contains(want), "{want} missing:\n{text}");
        }

        // Not pinned any more: the list follows upstream again.
        l.refresh_all();
        l.check(&s, &BTreeSet::new(), now);
        wait(&mut l);
        let text = std::fs::read_to_string(&file)?;
        assert!(text.contains("c.example") && !text.contains("b.example"));
        Ok(())
    }
}
