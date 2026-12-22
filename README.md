# Stillwater

A free, open-source focus blocker for Linux Mint (Cinnamon, X11), in the spirit of Cold Turkey and DigitalZen. All of it runs on your computer: no account, no cloud, no subscription.

You set up **rules**: what to block, when, where and how strictly. The enforcement runs as a root service. While a rule is locked, the account you use every day cannot turn it off by killing a process, editing a file or changing the clock. **Nuclear mode** goes further and removes your admin rights until the rule ends.

## What it does

- **Websites:** domains, wildcards (`*.example.com`), path prefixes (`youtube.com/shorts`), regular expressions (`re:…`), keywords in the address or title (`kw:casino`), YouTube channels (`yt:@handle`) and preset lists (`preset:social`, `preset:gambling` and others).
- **Adult content, two strengths:** `preset:adult` is the everyday list (about 100 of the biggest adult sites plus adult words in addresses, searches and titles); `preset:adult-mega` is everything in [StevenBlack/hosts' porn list](https://github.com/StevenBlack/hosts/blob/master/alternates/porn/readme.md) (tens of thousands of domains), downloaded by the daemon and refreshed weekly, plus the everyday list.
- **Allowances and gentle prompts:** allow a rule's sites and apps for so many minutes or hours a day, week or month (`--daily 2h --per week`). Put a gentle prompt in front of an allowance (`--daily 1h --prompt 30s/15m/3/2h`): the block page makes you wait (seconds to days; leave and come back, the wait keeps running), asks what you came to do (at least 40 characters by default, changeable in Settings), lets you in for up to the visit length, a set number of times a day, with a wait between visits. Only time actually on the site uses the allowance. A rule set to "blocked the whole time" ignores its prompt: the stricter setting wins. You answer the prompt where you meet the block, never in the Stillwater window: a site shows the block page instead of loading, and an app is paused the moment it opens while the prompt pops up in the middle of its window; answer (after the wait) and it carries on, or choose Never mind and it closes. (This needs the Stillwater tray running; waits over 5 minutes close the app and tell you how long is left.)
- **Week view:** Rules → Week shows when every rule is in force this week (days across, hours down, like Cold Turkey; blocked, allowance, behind a prompt), with a line for now.
- **On-screen readout:** a see-through, click-through panel with time used and left and the intent you typed. It sits in the top-right corner of the window you are using and follows it; hold Ctrl+Shift to drag it somewhere else (it then stays there); font, sizes, colours, width and alignment are in Settings → Readout appearance.
- **Your own blocklists:** add any https list of domains or hosts file (`stillwaterctl lists add NAME URL`, or Settings → Blocklists from the web) and use it as `preset:custom-NAME`. It is kept up to date weekly; removing one needs the settings lock open.
  - Rules hold through the hosts file even with no browser extension.
  - The extension adds path, keyword and title rules, and shows a block page.
- **Monk mode:** blocks every website except the ones you list. With "minimise every app except those listed" (`--focus --monk-apps`), apps not on the list are minimised too (the desktop, panel and browsers are left alone).
- **YouTube:** block channels (`yt:@name`), or allow only some (`yt+:@name`: any other channel's videos are blocked). Packs hide recommendations, Shorts, comments and live chat, or the sidebars.
- **Reddit:** packs hide the home feed, or NSFW posts and 18+ subreddits.
- **Image blur per rule:** set the AI image filter to work "only while a rule with Blur images is in force", and tick Blur images on, say, your adult-content rule (`--blur`).
- **Breaks:** a rule can allow a few short breaks a day that work even while it is locked, each after typing a random code (`--breaks 5/3:40`: 5 minutes, 3 a day, a 40-character code; `stillwaterctl break ID`, the Break button on the rule, or "Take a break" on its block page). Breaks can also be earned: `--breaks 5/0:40+25` gives one per 25 minutes the rule has been in force today.
- **Rolling allowances:** "30 minutes in any 3 hours" instead of per calendar day (`--daily 30m --per 3h`, or "in any N hours" in the editor).
- **Allowed (unlimited):** no time budget, only the gentle prompt (`--daily unlimited --prompt 30s/15m/3/1h`): every visit makes you wait and say why, lasts up to the visit length, and the visits-a-day limit and wait between visits still apply. Without a prompt such a rule blocks nothing. Changing a locked rule to Allowed counts as loosening it.
- **Stillwater Writer** (Writer in the sidebar, or the menu; Settings → Display can move it to the Focus page): full-screen writing with a goal in words, characters or minutes. Until it's met, every website is blocked, other apps are minimised and the window can't be closed or left full-screen; if it is killed, the tray opens it again with your text. A word or character goal has a time limit (2 hours by default) after which you're free anyway. Optional "no backspace" mode. Text is saved every 10 seconds to `~/Documents/Stillwater Writer/`. The daemon can't count your words, so it trusts the Writer app to say the goal is met; it only holds every session for at least its first 5 minutes.
- **Device blocks** (Focus page, or `stillwaterctl device start lock|logout|shutdown 30m`): keep the screen locked, keep you logged out, or keep the computer off for a while, at most 24 hours. The first one is a 5-minute trial; after that a friend password must be set (it is the only way to end one early); it can be extended but not shortened; only the friend password ends it early (`stillwaterctl device release` works from a text console, Ctrl+Alt+F3, which is never touched). A shutdown block waits a minute (two after a boot) with a notice.
- **Protection levels** (Settings → Protection): None, Basic, Standard, Maximum set a group of protections at once. Extra options:
  - *Tamper tools:* while any lock is closed, Date & Time and Users settings, Timeshift and System Monitor are closed (`block_tamper_tools`).
  - *Other apps that can browse the web:* apps with their own web engine (Qt WebEngine, CEF, WebKitGTK, Gecko) that aren't a supported browser can be left alone, warned about or closed, with a list of exceptions (`web_apps`, `web_app_exceptions`).
  - *Browser allowlist:* only the browsers you name may run (`allowed_browsers`, e.g. `stillwaterctl settings set allowed_browsers '["brave"]'`).
- **Apps:**

  | Matched by | What happens |
  |---|---|
  | Executable, Flatpak id, window class | The app is closed |
  | Window title | The window is minimised |

  `steam` covers Steam and the games it starts.
- **When a rule applies:** always; at set times on each day of the week (up to 48 time slots a day, e.g. Saturday 12–2 AM, 5–5:30 AM and 10:30–11:59 PM), with exceptions on calendar dates (a day off for a holiday, other times on one day, or a one-off date); with a daily allowance ("30 minutes a day, then block"); or rotating ("10 minutes on, 50 off").
  - Allowance is only counted while you are actually using the site or app.
  - It is not counted while you are idle, unless audio is playing.
- **Where a rule applies:** anywhere; only on some networks; or everywhere except some (`--only-on NET`, `--except-on NET`, `stillwaterctl where`). A network is a Wi-Fi network (its name and router) or a wired one (its router and address range), saved under Settings → Saved networks or with `stillwaterctl networks save`. Network passwords are never kept; what identifies a network is stored encrypted. By default, turning Wi-Fi off or unplugging ends an "only on" rule until you're back on that network; tick *Hardcore* (`--hold-offline`) and going offline doesn't end it: it holds until a different network is seen. Backups include saved networks only with a backup password you choose (they are encrypted with it); without one, restored rules keep everything else and you pick their networks again.
- **Autostart:** a rule can turn itself on at sign-in, when the computer wakes from sleep, or every chosen weekday at a set time, for a set length (`--autostart signin/30m --autostart wake/30m --autostart mon-fri@09:00/2h`). If the computer was off at the start time, it still turns on for what is left.
- **Statistics:** time per site and app, per day (Stats page, or `stillwaterctl stats --days 30`). Counted only while it is in front and you are not idle; private windows only if you allow it. Kept on this computer for 90 days by default (Settings → Statistics; 0 turns it off). Export to JSON or delete it all.
- **Pause limits:** Settings → Pauses caps pauses per day and can make a pause start only after a delay.
- **Focus sessions:** block for N minutes, Pomodoro (blocked while you work, open during breaks), and a stopwatch. Tick several ready-made lists and any of your own rules, plus extra sites; they are stacked into one session. You get a warning before a scheduled rule starts.
  - Pomodoro long breaks (`--pomodoro 25/5x8/15@4`), and rounds you start yourself (`+manual`; the break lasts until you press Start).
  - A sound at each change, and Do Not Disturb while you focus (`--dnd`, or per rule in the editor).
  - Save the Focus page's settings as named sessions and load them again.
  - The on-screen readout shows countdowns: the Pomodoro phase, time left on timed rules, and rules about to start.
- **Focus noise** (Noise in the sidebar, or the panel icon's menu): loops a sound from a folder of yours (`Music/Noise` by default) without a gap, at its own volume; with no files there it generates white, pink or brown noise. It has its own shortcuts for play/pause, volume (5% a press, changeable) and next/previous sound that work in any window, and small controls at the bottom of the sidebar on every page. Tick the sounds that next and previous go through; the "i" by each says what that colour of noise is best for and what research has found. Optionally the system's play/pause and other media keys, headset buttons and the sound applet control it too; whatever started playing last gets the keys, as on Windows. Off by default, so they stay with your music.
- **Locks:**

  | Lock | How it opens |
  |---|---|
  | Random code | You type it back; pasting is off |
  | Cooldown | After a wait you choose |
  | Until | Not before a set time |
  | Friend password | Someone you trust types it in |
  | Your own password | A password set for this lock (`--lock password`); only its Argon2 hash is kept |
  | Restart | Only after the computer has been restarted |
  | Outside schedule | Only while the rule's schedule is not active |

  - Any lock can also be set to never open while its rule is in force (`--lock code:32+hold`).
  - Combine several (`--lock friend,cooldown:30m,code:64`): the lock opens only when all of them are done at the same time. What you type counts for 10 minutes while you finish the rest.

  - The friend password is either your own (17 characters or more) or a generated one of 32, 64 or 128 characters, shown once.
  - The friend password can optionally open every lock, combined ones included.
  - While a rule is locked you can make it stricter but not looser. That holds between a recurring rule's runs too.
  - While a lock, device block or nuclear mode depends on the friend password, it can only be changed by typing the current one. The daemon enforces this, not the window.
- **Protection settings:**
  - Close any browser that runs without the Stillwater extension, or whose extension is not allowed in private windows. You get a 15-second warning first.
  - Turn private windows off.
  - Force SafeSearch and YouTube Restricted Mode.
  - Family-safe DNS: Cloudflare for Families, with every other DNS and DNS-over-HTTPS server blocked by the firewall.
  - All of these are guarded by a settings lock, which also guards uninstalling.
- **Doom-scroll protection:**
  - Hides Shorts, Reels, home feeds and recommendations on YouTube, Instagram, Facebook, Reddit, X, LinkedIn and TikTok.
  - The rest of each site keeps working.
- **AI image blur:**
  - Blurs explicit images in web pages, either with a small on-device model or with your own API key for OpenAI (the moderation endpoint is free), Anthropic, Google Gemini or OpenRouter.
  - Paused on battery by default.
- **Nuclear mode:**
  - `sudo`, `su` and desktop password prompts are refused until a set time (at most 24 h).
  - The first time is a 5-minute trial.
  - Admin rights come back on time even if Stillwater itself is broken.
  - See [docs/RECOVERY.md](docs/RECOVERY.md).
- **Time format:** 12-hour (1:30 PM) by default, or 24-hour. Set it in Settings → Display or with `stillwaterctl settings set clock_24h true`. It applies to the window (including the time pickers in the rule editor), the block page, notifications and the CLI.
- **Scrolling:** the mouse wheel always scrolls the page; it never changes a dropdown or number box you happen to scroll over.
- **Emergency stop:** turns everything off at once. It needs every lock open, or the friend password if that is a master key.

## Install

You need Rust (`curl https://sh.rustup.rs -sSf | sh`) and these packages:

```sh
sudo apt install git python3-pytest pamtester python3-xlib gir1.2-gstreamer-1.0 gstreamer1.0-plugins-good
cargo build --release        # as your normal user
sudo ./install.sh            # installs, starts the services, packs the extension
```

Then open **Stillwater** from the menu. A panel icon starts with your session. Or use the command line:

```sh
stillwaterctl block reddit.com youtube.com/shorts kw:casino --for 2h
stillwaterctl block preset:social --schedule "mon-fri 09:00-17:00" --lock cooldown:30m
stillwaterctl block reddit.com --schedule "mon-fri 09:00-17:00" --off 2026-12-25 --on 2026-12-31@09:00-12:00
stillwaterctl day 3 2027-01-01 off
stillwaterctl block x.com --pomodoro 25/5x4
stillwaterctl status
```

### Browsers

- **Brave** (the Flatpak):
  1. Restart it once after installing. Stillwater's extension is installed by policy; check `brave://policy`.
  2. If you allow private windows, open `brave://extensions` → Stillwater → Details → turn on **Allow in Incognito**.
  3. If the extension does not appear, turn on developer mode and *Load unpacked* `/usr/local/share/stillwater/extension-unpacked`, then reinstall with `sudo ./install.sh --dev`.
- **Firefox:** Mozilla must sign the extension before Firefox accepts it.
  1. Get an API key at <https://addons.mozilla.org/developers/addon/api/key/>.
  2. Run `scripts/sign-firefox.sh`, then `sudo ./install.sh` again.

  Until it is signed, Firefox is still covered by hosts-file blocking.

### Trying things safely

`scripts/sandbox.sh` starts a practice copy of Stillwater in a temporary folder, loaded with a bank of test rules covering every setting (`testing/rules-bank.json`), and opens its window. It never touches your real setup, changes nothing on the system, never closes your apps, and deletes everything when you close it. `cd ui && python3 -m pytest` checks every test rule against the editor and a practice daemon (after `cargo build`).

## Uninstall

```sh
sudo ./uninstall.sh          # refused while locked rules or the settings lock are in force
```

## Limits (honest ones)

- Without nuclear mode, anyone with your password and `sudo` can undo everything. That is how Linux works.
- A live USB stick always gets around it. It is also the recovery path.
- Nuclear mode cannot stop someone editing the GRUB command line at boot (`e` in the boot menu). It removes the easy recovery-mode entries only.

## Layout

| Path | What it is |
|---|---|
| `crates/core` | The rules engine. Pure logic, unit and property tests. |
| `crates/daemon` | `stillwaterd`, the only authority (root) |
| `crates/watch` | Windows, idle time and the browser link (`stillwater` user) |
| `crates/vision` | The image classifier (`stillwater` user) |
| `crates/ctl` | The CLI |
| `crates/proto` | The wire formats |
| `crates/sys` | OS access behind traits, with fakes for tests |
| `ui/` | The GTK window and panel icon (Python) |
| `extension/` | The browser extension (Brave MV3, Firefox MV2) |
| `data/` | Preset lists, templates and doom-scroll packs |
| `docs/` | [Architecture](docs/ARCHITECTURE.md), [protocol](docs/PROTOCOL.md), [threat model](docs/THREAT_MODEL.md), [recovery](docs/RECOVERY.md) |

Licence: GPL-3.0-or-later.
