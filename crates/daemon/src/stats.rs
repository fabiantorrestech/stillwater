//! Usage statistics: seconds per site (`site:HOST`) and app (`app:CLASS`)
//! per local day, one small JSON file a day in `<state>/stats/`.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use jiff::civil::Date;

/// Longest key kept (anything longer is cut).
const MAX_KEY: usize = 200;
/// Most keys kept per day.
const MAX_KEYS_PER_DAY: usize = 5000;

pub struct Stats {
    dir: PathBuf,
}

pub type Day = BTreeMap<String, u64>;

impl Stats {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            dir: state_dir.join("stats"),
        }
    }

    fn path(&self, date: Date) -> PathBuf {
        self.dir.join(format!("{date}.json"))
    }

    pub fn day(&self, date: Date) -> Day {
        std::fs::read(self.path(date))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn add(&self, date: Date, entries: &[(String, u64)]) -> io::Result<()> {
        let mut day = self.day(date);
        for (k, secs) in entries {
            let key: String = k.chars().take(MAX_KEY).collect();
            if day.len() >= MAX_KEYS_PER_DAY && !day.contains_key(&key) {
                continue;
            }
            let v = day.entry(key).or_default();
            *v = v.saturating_add((*secs).min(24 * 3600));
        }
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(".tmp");
        std::fs::write(&tmp, serde_json::to_vec(&day).map_err(io::Error::other)?)?;
        std::fs::rename(tmp, self.path(date))
    }

    /// Days from `from` to `to` (inclusive), oldest first; days without
    /// data are included empty.
    pub fn range(&self, from: Date, to: Date) -> Vec<(Date, Day)> {
        let mut out = Vec::new();
        let mut d = from;
        while d <= to && out.len() < 400 {
            out.push((d, self.day(d)));
            match d.tomorrow() {
                Ok(n) => d = n,
                Err(_) => break,
            }
        }
        out
    }

    /// Delete days older than `keep_days` (all of them with 0).
    pub fn prune(&self, keep_days: u32, today: Date) {
        let Ok(rd) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let oldest = today
            .checked_sub(jiff::Span::new().days(i64::from(keep_days)))
            .unwrap_or(today);
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            if keep_days == 0 || stem.parse::<Date>().is_ok_and(|d| d < oldest) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    pub fn clear(&self) {
        self.prune(0, Date::constant(2000, 1, 1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_range_prune() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let s = Stats::new(dir.path());
        let d = Date::constant(2027, 1, 15);
        assert!(
            s.add(d, &[("site:a.com".into(), 5), ("app:x".into(), 3)])
                .is_ok()
        );
        assert!(s.add(d, &[("site:a.com".into(), 5)]).is_ok());
        assert_eq!(s.day(d).get("site:a.com"), Some(&10));
        let r = s.range(Date::constant(2027, 1, 14), d);
        assert_eq!(r.len(), 2);
        assert!(r[0].1.is_empty());
        s.prune(30, Date::constant(2027, 3, 1));
        assert!(s.day(d).is_empty());
    }
}
