//! Extra protection: tools that could undo blocks, apps with their own web
//! engine, and browsers you did not allow.

use stillwater_core::ProcInfo;

/// (program, arguments of which one must be present (empty: any), what it is)
const TAMPER: &[(&str, &[&str], &str)] = &[
    (
        "cinnamon-settings",
        &["datetime", "calendar", "users", "user"],
        "Date & Time or Users settings",
    ),
    (
        "gnome-control-center",
        &["datetime", "date-time", "users", "user-accounts"],
        "Date & Time or Users settings",
    ),
    ("timeshift-gtk", &[], "Timeshift"),
    ("timeshift-launcher", &[], "Timeshift"),
    ("gnome-system-monitor", &[], "System Monitor"),
    ("mate-system-monitor", &[], "System Monitor"),
    ("xfce4-taskmanager", &[], "Task Manager"),
    ("ksysguard", &[], "System Monitor"),
];

fn base(s: &str) -> &str {
    let b = s.rsplit('/').next().unwrap_or(s);
    let b = b.trim_end_matches(" (deleted)");
    b.strip_suffix(".py").unwrap_or(b)
}

/// The tool this process is, if it is one that could undo blocks.
pub fn tamper_tool(p: &ProcInfo, args: &[String]) -> Option<&'static str> {
    let mut names = vec![base(&p.comm)];
    if let Some(e) = &p.exe {
        names.push(base(e));
    }
    // Interpreted tools: `python3 /usr/share/cinnamon/cinnamon-settings/cinnamon-settings.py datetime`.
    names.extend(args.iter().take(2).map(|a| base(a)));
    TAMPER.iter().find_map(|(prog, want, what)| {
        let named = names.iter().any(|n| n == prog);
        let wanted = want.is_empty() || args.iter().skip(1).any(|a| want.contains(&a.as_str()));
        (named && wanted).then_some(*what)
    })
}

/// The web engine a process has loaded, if any.
pub fn web_engine(libs: &[String]) -> Option<&'static str> {
    libs.iter().find_map(|l| {
        let l = l.as_str();
        if l.starts_with("libxul.so") {
            Some("Gecko")
        } else if l.starts_with("libcef.so") {
            Some("Chromium Embedded")
        } else if l.starts_with("libQt5WebEngineCore") || l.starts_with("libQt6WebEngineCore") {
            Some("Qt WebEngine")
        } else if l.starts_with("libwebkit2gtk") || l.starts_with("libwebkitgtk-6") {
            Some("WebKitGTK")
        } else {
            None
        }
    })
}

/// Background helpers that load a web engine only to show mail, help or
/// account pages: never counted as browsers.
const ENGINE_SAFE: &[&str] = &[
    "evolution",
    "goa-daemon",
    "gnome-online-accounts",
    "yelp",
    "geary",
    "thunderbird",
    "gnome-initial-setup",
];

/// This process is a system helper, not an app you could browse with.
pub fn engine_safe(p: &ProcInfo) -> bool {
    let exe = p.exe.as_deref().unwrap_or("");
    exe.starts_with("/usr/libexec/") || exe.starts_with("/usr/lib/") || {
        let name = app_name(p, &[]);
        ENGINE_SAFE
            .iter()
            .any(|s| name == *s || name.starts_with(&format!("{s}-")))
    }
}

const INTERPRETERS: &[&str] = &["python", "python3", "perl", "ruby", "node", "gjs", "java"];

/// A short name for the app: the executable, or for interpreters
/// (`python3 /usr/bin/foo`) the script.
pub fn app_name(p: &ProcInfo, args: &[String]) -> String {
    let exe = p
        .exe
        .as_deref()
        .map(base)
        .filter(|b| !b.is_empty())
        .unwrap_or(&p.comm);
    let interp = INTERPRETERS.iter().any(|i| {
        exe == *i
            || exe.strip_prefix(i).is_some_and(|r| {
                r.starts_with('.') || r.chars().all(|c| c.is_ascii_digit() || c == '.')
            })
    });
    if interp && let Some(script) = args.iter().skip(1).find(|a| !a.starts_with('-')) {
        return base(script).to_owned();
    }
    exe.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc_(comm: &str, exe: &str) -> ProcInfo {
        ProcInfo {
            pid: 10,
            uid: 1000,
            comm: comm.into(),
            exe: Some(exe.into()),
            argv0: None,
            flatpak_id: None,
        }
    }

    #[test]
    fn tamper_tools() {
        let args = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let py = proc_("cinnamon-settin", "/usr/bin/python3.12");
        assert_eq!(
            tamper_tool(
                &py,
                &args(&[
                    "/usr/bin/python3",
                    "/usr/share/cinnamon/cinnamon-settings/cinnamon-settings.py",
                    "datetime"
                ])
            ),
            Some("Date & Time or Users settings")
        );
        assert_eq!(
            tamper_tool(
                &py,
                &args(&[
                    "/usr/bin/python3",
                    "/usr/share/cinnamon/cinnamon-settings/cinnamon-settings.py",
                    "sound"
                ])
            ),
            None
        );
        let sm = proc_("gnome-system-mo", "/usr/bin/gnome-system-monitor");
        assert_eq!(
            tamper_tool(&sm, &args(&["gnome-system-monitor"])),
            Some("System Monitor")
        );
        assert_eq!(
            tamper_tool(&proc_("bash", "/usr/bin/bash"), &args(&["bash"])),
            None
        );
    }

    #[test]
    fn engines() {
        let l = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            web_engine(&l(&["libc.so.6", "libQt6WebEngineCore.so.6"])),
            Some("Qt WebEngine")
        );
        assert_eq!(
            web_engine(&l(&["libwebkit2gtk-4.1.so.0"])),
            Some("WebKitGTK")
        );
        assert_eq!(web_engine(&l(&["libc.so.6"])), None);
        assert!(engine_safe(&proc_(
            "evolution-alarm",
            "/usr/libexec/evolution-data-server/evolution-alarm-notify"
        )));
        assert!(!engine_safe(&proc_("whatsie", "/app/bin/whatsie")));
        let py = proc_("foo", "/usr/bin/python3.12");
        let args: Vec<String> = ["python3", "-s", "/usr/bin/foo-viewer"]
            .map(String::from)
            .to_vec();
        assert_eq!(app_name(&py, &args), "foo-viewer");
        assert_eq!(
            app_name(&proc_("whatsie", "/app/bin/whatsie"), &[]),
            "whatsie"
        );
    }
}
