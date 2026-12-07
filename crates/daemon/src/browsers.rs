//! Recognising browser processes.

use stillwater_core::ProcInfo;

/// (name, Flatpak ids, executable base names)
const BROWSERS: &[(&str, &[&str], &[&str])] = &[
    (
        "firefox",
        &["org.mozilla.firefox"],
        &["firefox", "firefox-bin", "firefox-esr"],
    ),
    ("brave", &["com.brave.Browser"], &["brave", "brave-browser"]),
    (
        "chrome",
        &["com.google.Chrome"],
        &["chrome", "google-chrome"],
    ),
    (
        "chromium",
        &["org.chromium.Chromium"],
        &["chromium", "chromium-browser"],
    ),
    (
        "vivaldi",
        &["com.vivaldi.Vivaldi"],
        &["vivaldi-bin", "vivaldi"],
    ),
    ("opera", &["com.opera.Opera"], &["opera"]),
    ("edge", &["com.microsoft.Edge"], &["msedge"]),
    (
        "librewolf",
        &["io.gitlab.librewolf-community"],
        &["librewolf"],
    ),
    ("waterfox", &["net.waterfox.waterfox"], &["waterfox"]),
    (
        "tor-browser",
        &["org.torproject.torbrowser-launcher"],
        &["tor-browser"],
    ),
    ("epiphany", &["org.gnome.Epiphany"], &["epiphany"]),
    ("midori", &["org.midori_browser.Midori"], &["midori"]),
    ("falkon", &["org.kde.falkon"], &["falkon"]),
    ("zen", &["app.zen_browser.zen"], &["zen", "zen-bin"]),
    ("floorp", &["one.ablaze.floorp"], &["floorp"]),
];

/// Which browser, if any, this process belongs to.
pub fn identify(p: &ProcInfo) -> Option<&'static str> {
    if let Some(id) = &p.flatpak_id {
        return BROWSERS
            .iter()
            .find(|(_, ids, _)| ids.contains(&id.as_str()))
            .map(|(n, _, _)| *n);
    }
    let base = p.exe.as_deref().map(|e| {
        e.rsplit('/')
            .next()
            .unwrap_or(e)
            .trim_end_matches(" (deleted)")
    });
    let names = [base, Some(p.comm.as_str())];
    BROWSERS
        .iter()
        .find(|(_, _, exes)| names.iter().flatten().any(|n| exes.contains(n)))
        .map(|(n, _, _)| *n)
}

/// Browsers the Stillwater extension supports. Others are closed while
/// extension enforcement is on.
pub const SUPPORTED: &[&str] = &["brave", "chrome", "chromium", "firefox"];

/// Command-line flags that turn off extensions or let another program
/// drive the browser (and so switch the extension off). Private-window
/// and profile flags are not here: browser policies cover every profile
/// and decide about private windows.
pub const FORBIDDEN_FLAGS: &[&str] = &[
    "--disable-extensions",
    "--disable-extensions-except",
    "--disable-extensions-file-access-check",
    "--remote-debugging-port",
    "--remote-debugging-pipe",
    "--remote-debugging-address",
    "--remote-allow-hosts",
    "--remote-allow-origins",
    "--marionette",
    "-marionette",
    "--safe-mode",
    "-safe-mode",
    "--headless",
    "-headless",
];

/// One browser process as the guard sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserProc {
    pub pid: i32,
    pub name: &'static str,
    /// The top-level browser process (not a renderer, zygote, crash
    /// handler or sandbox wrapper).
    pub main: bool,
    pub forbidden_flag: Option<String>,
}

fn base(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .unwrap_or(path)
        .trim_end_matches(" (deleted)")
}

pub fn classify(p: &ProcInfo, cmdline: Option<&[String]>) -> Option<BrowserProc> {
    let name = identify(p)?;
    let args = cmdline.unwrap_or_default();
    let exes = BROWSERS
        .iter()
        .find(|(n, _, _)| *n == name)
        .map(|(_, _, e)| *e)
        .unwrap_or_default();
    let is_browser_binary = p
        .exe
        .as_deref()
        .map(base)
        .is_some_and(|b| exes.contains(&b))
        || args
            .first()
            .map(|a| base(a))
            .is_some_and(|b| exes.contains(&b));
    let is_child = args
        .iter()
        .skip(1)
        .any(|a| a.starts_with("--type=") || a == "-contentproc");
    let forbidden_flag = args
        .iter()
        .skip(1)
        .find(|a| {
            FORBIDDEN_FLAGS
                .iter()
                .any(|f| a.as_str() == *f || a.strip_prefix(f).is_some_and(|r| r.starts_with('=')))
        })
        .cloned();
    Some(BrowserProc {
        pid: p.pid,
        name,
        main: is_browser_binary && !is_child,
        forbidden_flag,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_(pid: i32, exe: &str, flatpak: Option<&str>) -> ProcInfo {
        ProcInfo {
            pid,
            uid: 1000,
            comm: base(exe).chars().take(15).collect(),
            exe: Some(exe.into()),
            argv0: None,
            flatpak_id: flatpak.map(Into::into),
        }
    }
    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn brave_flatpak_processes() {
        let main = classify(
            &proc_(1, "/app/brave/brave", Some("com.brave.Browser")),
            Some(&args(&["/app/brave/brave", "--no-default-browser-check"])),
        );
        assert_eq!(main.map(|b| (b.name, b.main)), Some(("brave", true)));
        let zygote = classify(
            &proc_(2, "/app/brave/brave", Some("com.brave.Browser")),
            Some(&args(&["/app/brave/brave", "--type=zygote"])),
        );
        assert_eq!(zygote.map(|b| b.main), Some(false));
        let wrapper = classify(
            &proc_(3, "/usr/bin/bwrap", Some("com.brave.Browser")),
            Some(&args(&["bwrap", "--args", "42", "--", "brave"])),
        );
        assert_eq!(wrapper.map(|b| b.main), Some(false));
    }

    #[test]
    fn firefox_and_flags() {
        let ff = classify(
            &proc_(1, "/usr/lib/firefox/firefox", None),
            Some(&args(&["/usr/lib/firefox/firefox", "--marionette"])),
        );
        assert_eq!(ff.as_ref().map(|b| b.main), Some(true));
        assert_eq!(
            ff.and_then(|b| b.forbidden_flag).as_deref(),
            Some("--marionette")
        );
        let child = classify(
            &proc_(2, "/usr/lib/firefox/firefox", None),
            Some(&args(&[
                "/usr/lib/firefox/firefox",
                "-contentproc",
                "-isForBrowser",
            ])),
        );
        assert_eq!(child.map(|b| b.main), Some(false));
        let dbg = classify(
            &proc_(3, "/opt/google/chrome/chrome", None),
            Some(&args(&["chrome", "--remote-debugging-port=9222"])),
        );
        assert_eq!(
            dbg.and_then(|b| b.forbidden_flag).as_deref(),
            Some("--remote-debugging-port=9222")
        );
        let fine = classify(
            &proc_(4, "/opt/google/chrome/chrome", None),
            Some(&args(&["chrome", "--disable-extensions-foo"])),
        );
        assert_eq!(fine.and_then(|b| b.forbidden_flag), None);
        assert!(classify(&proc_(5, "/usr/bin/gedit", None), None).is_none());
    }
}
