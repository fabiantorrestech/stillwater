//! Website patterns.
//!
//! Users type patterns as plain text; they are stored as that text so the
//! state file stays readable. Accepted forms:
//!
//! - `reddit.com` — the domain and every subdomain
//! - `*.reddit.com`, `*reddit*` — `*` matches any run of characters in the host
//! - `youtube.com/shorts` — a domain plus a path prefix (`*` allowed in the path)
//! - `re:<regex>` — a regular expression over the address without the scheme
//!   (`host/path?query`), case-insensitive

use regex::Regex;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::PolicyError;

/// A page being visited.
#[derive(Debug, Clone)]
pub struct Page {
    pub url: Url,
    pub title: Option<String>,
    /// YouTube channel handle (`@name`) or id (`UC…`) of the page, when the
    /// extension could tell.
    pub channel: Option<String>,
}

impl Page {
    pub fn parse(url: &str, title: Option<&str>) -> Option<Self> {
        Url::parse(url).ok().map(|url| Self {
            url,
            title: title.map(str::to_owned),
            channel: None,
        })
    }

    #[must_use]
    pub fn with_channel(mut self, channel: Option<String>) -> Self {
        self.channel = channel.filter(|c| !c.is_empty());
        self
    }

    /// The channel of a YouTube page, from the extension or the address
    /// (`youtube.com/@name/...`, `youtube.com/channel/UC...`).
    pub fn youtube_channel(&self) -> Option<String> {
        if !domain_covers("youtube.com", &self.host()) {
            return None;
        }
        if let Some(c) = &self.channel {
            return Some(c.to_lowercase());
        }
        let mut segs = self.url.path_segments()?;
        match segs.next()? {
            s if s.starts_with('@') => Some(s.to_lowercase()),
            "channel" | "c" | "user" => segs.next().map(str::to_lowercase),
            _ => None,
        }
    }

    /// Lower-case host without a trailing dot, or empty for host-less URLs.
    pub fn host(&self) -> String {
        self.url
            .host_str()
            .unwrap_or("")
            .trim_end_matches('.')
            .to_ascii_lowercase()
    }

    /// Path plus `?query`, lower-cased.
    pub fn path_and_query(&self) -> String {
        let mut s = self.url.path().to_ascii_lowercase();
        if let Some(q) = self.url.query() {
            s.push('?');
            s.push_str(&q.to_ascii_lowercase());
        }
        s
    }
}

#[derive(Debug, Clone)]
enum HostMatch {
    Domain(String),
    Glob(Regex),
}

#[derive(Debug, Clone)]
enum Compiled {
    Host {
        host: HostMatch,
        path: Option<PathMatch>,
    },
    Regex(Regex),
}

#[derive(Debug, Clone)]
enum PathMatch {
    Prefix(String),
    Glob(Regex),
}

/// A parsed website pattern; see the module docs for the syntax.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WebPattern {
    source: String,
    compiled: Compiled,
}

impl PartialEq for WebPattern {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}
impl Eq for WebPattern {}
impl PartialOrd for WebPattern {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for WebPattern {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.source.cmp(&other.source)
    }
}
impl std::hash::Hash for WebPattern {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.source.hash(state);
    }
}

fn glob_to_regex(glob: &str) -> String {
    let mut out = String::with_capacity(glob.len() + 8);
    for part in glob.split('*') {
        if !out.is_empty() || glob.starts_with('*') {
            out.push_str(".*");
        }
        out.push_str(&regex::escape(part));
    }
    // `split` yields a leading empty part for a leading '*', which we already
    // handled; avoid a doubled ".*".
    out.replace(".*.*", ".*")
}

fn err(src: &str, why: &str) -> PolicyError {
    PolicyError::WebPattern(src.to_owned(), why.to_owned())
}

fn normalise_host(host: &str, src: &str) -> Result<String, PolicyError> {
    if host.is_empty() {
        return Err(err(src, "missing domain"));
    }
    if host.contains('*') {
        if !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '*' | '_'))
        {
            return Err(err(src, "unexpected character in domain"));
        }
        return Ok(host.to_ascii_lowercase());
    }
    let url = Url::parse(&format!("http://{host}/")).map_err(|_| err(src, "not a valid domain"))?;
    let h = url
        .host_str()
        .ok_or_else(|| err(src, "not a valid domain"))?;
    Ok(h.trim_end_matches('.').to_ascii_lowercase())
}

impl WebPattern {
    pub fn parse(input: &str) -> Result<Self, PolicyError> {
        let src = input.trim();
        if src.is_empty() {
            return Err(err(input, "empty pattern"));
        }
        if let Some(re) = src.strip_prefix("re:") {
            let compiled = regex::RegexBuilder::new(re)
                .case_insensitive(true)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| err(src, &e.to_string()))?;
            return Ok(Self {
                source: src.to_owned(),
                compiled: Compiled::Regex(compiled),
            });
        }
        let lower = src.to_ascii_lowercase();
        let rest = lower
            .strip_prefix("https://")
            .or_else(|| lower.strip_prefix("http://"))
            .unwrap_or(&lower);
        let (host_part, path_part) = match rest.find(['/', '?']) {
            Some(i) => (&rest[..i], Some(&rest[i..])),
            None => (rest, None),
        };
        let host_part = host_part.split(':').next().unwrap_or("");
        let host = normalise_host(host_part, src)?;
        let host_match = if host.contains('*') {
            let re = format!("^{}$", glob_to_regex(&host));
            HostMatch::Glob(Regex::new(&re).map_err(|e| err(src, &e.to_string()))?)
        } else {
            HostMatch::Domain(host.clone())
        };
        let path = match path_part {
            None | Some("/") => None,
            Some(p) if p.contains('*') => {
                let re = format!("^{}", glob_to_regex(p));
                Some(PathMatch::Glob(
                    Regex::new(&re).map_err(|e| err(src, &e.to_string()))?,
                ))
            }
            Some(p) => Some(PathMatch::Prefix(p.to_owned())),
        };
        let source = match path_part {
            None | Some("/") => host,
            Some(p) => format!("{host}{p}"),
        };
        Ok(Self {
            source,
            compiled: Compiled::Host {
                host: host_match,
                path,
            },
        })
    }

    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// The plain domain this pattern blocks entirely, if it is that simple.
    /// Only such patterns can be enforced through `/etc/hosts`.
    pub fn whole_domain(&self) -> Option<&str> {
        match &self.compiled {
            Compiled::Host {
                host: HostMatch::Domain(d),
                path: None,
            } => Some(d),
            _ => None,
        }
    }

    /// Conservative check: could this pattern match some address on `host`?
    pub fn could_match_host(&self, host: &str) -> bool {
        match &self.compiled {
            Compiled::Regex(_) => true,
            Compiled::Host { host: hm, .. } => host_matches(hm, host),
        }
    }

    pub fn matches(&self, page: &Page) -> bool {
        let host = page.host();
        match &self.compiled {
            Compiled::Regex(re) => {
                let mut s = host;
                s.push_str(&page.path_and_query());
                re.is_match(&s)
            }
            Compiled::Host { host: hm, path } => {
                host_matches(hm, &host)
                    && match path {
                        None => true,
                        Some(PathMatch::Prefix(p)) => page.path_and_query().starts_with(p.as_str()),
                        Some(PathMatch::Glob(re)) => re.is_match(&page.path_and_query()),
                    }
            }
        }
    }
}

fn host_matches(hm: &HostMatch, host: &str) -> bool {
    match hm {
        HostMatch::Domain(d) => domain_covers(d, host),
        HostMatch::Glob(re) => re.is_match(host),
    }
}

/// True if `host` is `domain` or one of its subdomains.
pub fn domain_covers(domain: &str, host: &str) -> bool {
    host == domain
        || (host.len() > domain.len()
            && host.ends_with(domain)
            && host.as_bytes()[host.len() - domain.len() - 1] == b'.')
}

impl TryFrom<String> for WebPattern {
    type Error = PolicyError;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::parse(&s)
    }
}

impl From<WebPattern> for String {
    fn from(p: WebPattern) -> Self {
        p.source
    }
}

impl std::fmt::Display for WebPattern {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.source)
    }
}

/// Minimum keyword length, to avoid blocking half the web by accident.
pub const MIN_KEYWORD_LEN: usize = 3;

/// Case-insensitive keyword match against the address and the page title.
pub fn keyword_matches(keyword: &str, page: &Page) -> bool {
    let k = keyword.trim().to_lowercase();
    if k.chars().count() < MIN_KEYWORD_LEN {
        return false;
    }
    let mut addr = page.host();
    addr.push_str(&page.path_and_query());
    addr.contains(&k)
        || page
            .title
            .as_deref()
            .is_some_and(|t| t.to_lowercase().contains(&k))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> WebPattern {
        WebPattern::parse(s).unwrap_or_else(|e| unreachable!("{e}"))
    }
    fn page(u: &str) -> Page {
        Page::parse(u, None).unwrap_or_else(|| unreachable!("bad url"))
    }

    #[test]
    fn domain_covers_subdomains_only_on_label_boundary() {
        let d = p("reddit.com");
        assert!(d.matches(&page("https://reddit.com/")));
        assert!(d.matches(&page("https://old.reddit.com/r/rust")));
        assert!(!d.matches(&page("https://notreddit.com/")));
        assert!(!d.matches(&page("https://reddit.com.evil.org/")));
        assert_eq!(d.whole_domain(), Some("reddit.com"));
    }

    #[test]
    fn scheme_and_case_are_normalised() {
        assert_eq!(p("HTTPS://Www.YouTube.com/").as_str(), "www.youtube.com");
    }

    #[test]
    fn path_prefix() {
        let s = p("youtube.com/shorts");
        assert!(s.matches(&page("https://www.youtube.com/shorts/abc")));
        assert!(!s.matches(&page("https://www.youtube.com/watch?v=1")));
        assert_eq!(s.whole_domain(), None);
    }

    #[test]
    fn globs() {
        let g = p("*.reddit.com");
        assert!(g.matches(&page("https://old.reddit.com/")));
        assert!(!g.matches(&page("https://reddit.com/")));
        let g = p("*bet*");
        assert!(g.matches(&page("https://www.superbets.io/")));
        let gp = p("youtube.com/*/videos");
        assert!(gp.matches(&page("https://youtube.com/@chan/videos")));
    }

    #[test]
    fn regex_patterns() {
        let r = p("re:^(www\\.)?news\\.");
        assert!(r.matches(&page("https://news.ycombinator.com/")));
        assert!(!r.matches(&page("https://hn.algolia.com/?q=news")));
        assert!(WebPattern::parse("re:(").is_err());
    }

    #[test]
    fn keywords_match_title_and_address() {
        let pg = Page::parse("https://example.com/casino-games", Some("Best Poker"))
            .unwrap_or_else(|| unreachable!());
        assert!(keyword_matches("casino", &pg));
        assert!(keyword_matches("poker", &pg));
        assert!(!keyword_matches("no", &pg)); // too short
    }

    #[test]
    fn serde_roundtrip_keeps_text() {
        let json = serde_json::to_string(&p("youtube.com/shorts")).unwrap_or_default();
        assert_eq!(json, "\"youtube.com/shorts\"");
        let back: WebPattern = serde_json::from_str(&json).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(back, p("youtube.com/shorts"));
    }
}
