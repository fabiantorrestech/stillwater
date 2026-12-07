# Architecture

The logged-in user is treated as the adversary during a locked block. Nothing the user can kill or edit holds authority.

```
 GTK window / stillwaterctl ──ctl.sock (JSON lines, SO_PEERCRED)──▶ stillwaterd (root)
                                                                     │  state, clock, locks, authorisation
                                                                     │  /etc/hosts, /proc app scan, kills
                                                                     │  browser policies, nft table, resolved
                                                                     │  extension enforcement, nuclear gate
                                                   watch.sock ◀──────┘
                                                        │
                       stillwater-watch (user "stillwater")
                        X11 windows + idle, allowance counting,
                        ws://127.0.0.1:47600 ◀──▶ browser extensions
                                │ vision.sock
                       stillwater-vision (user "stillwater")
                        image classifier: local ONNX model or cloud API
```

## Processes

- **`stillwaterd`** (root, systemd, `Restart=always`). The only process with authority. It never parses web pages, X11 data or images. Each second it:
  - evaluates every item: schedules, allowances, pauses and end times;
  - keeps the managed section of `/etc/hosts` in place, cached on the policy revision and the file's fingerprint;
  - closes blocked apps (SIGTERM, then SIGKILL after 3 s), matching by executable, Flatpak id from `.flatpak-info` read as root, or window class reported by the watcher;
  - pushes a policy snapshot to the watcher when something changed.

  Every 5 s it also restores the browser policy files, the `inet stillwater` nftables table and the resolver drop-in if any of them drifted. Every 2 s it runs extension enforcement.

  While any item has places ("Where" rules), it also checks which network the computer is on (`stillwater_sys::netid`): a cheap fingerprint of `/proc/net/route` and the Wi-Fi link state each second, and a full check when that changes or every 15 s (30 s after a failure). The full check reads the default gateway's MAC and subnet from `/proc/net/route` and `/proc/net/arp`, and asks NetworkManager (`nmcli -t … dev wifi list --rescan no`, C locale, 3 s timeout) for the connected SSID and access point, only when a Wi-Fi interface is up. Saved networks live encrypted in `networks.enc`; see the threat model for the exact rule.
- **`stillwater-watch`** (system user `stillwater`). Reads the active window, the window list and idle time from X11, using a copy of the session's X cookie that the daemon hands it. Serves the extensions over a localhost WebSocket. Counts allowance seconds and reports them every 5 s. It can only *ask* the daemon to close a process, and the daemon re-checks the request.
- **`stillwater-vision`** (`stillwater`). Classifies downsized images, sitting behind its own socket so a model crash cannot stop anything else.
  - Local backend: Marqo `nsfw-image-detection-384` (ViT-tiny, 22 MB, Apache-2.0), run by `tract` on the CPU. It takes about 180 ms per image on an i7-10610U; results are cached by content hash and kept across restarts. A MobileNetV4 candidate was rejected because its published ONNX file has a malformed input.
  - Cloud backends: the user's own key, passed in by systemd `LoadCredential=` from a root-only file.
- **`stillwater-ui`** (the user). GTK3 window plus an `XApp.StatusIcon` panel icon. A pure client.
- **The extension.** It holds no rules of its own: it asks the watcher about every navigation and title change, and installs the network rules the watcher sends. Those rules survive a watcher restart. If the link is down for more than 60 s while enforcement is on, it blocks every page.

## Core rules (`crates/core`)

Pure functions with an injected clock:

- `engine::evaluate` gives each item a status.
- `page_verdict`, `process_verdict` and `window_verdict` decide single cases.
- `authz::classify_item_update` and `classify_settings_update` classify every change as *tighten*, *neutral* or *loosen*. A loosening needs the lock open. A property test checks that a change classed as tightening never unblocks a page that was blocked.
- `TrustedClock` combines the wall clock, `CLOCK_BOOTTIME` and a saved high-water mark. Setting the clock back cannot end a block. Forward jumps are only believed when NTP is synchronised.

## Browser integration

- **Policies** (`/etc/brave/policies/managed`, `/etc/opt/chrome/…`, `/etc/chromium/…`, `/etc/firefox/policies/policies.json`):
  - force-install the extension (Brave from a signed CRX through a `file://` update manifest; the Flatpak reads host `/etc` under `/run/host/etc`);
  - turn DNS-over-HTTPS off;
  - optionally turn private windows off, force SafeSearch and block developer mode.
  - Firefox's own earlier policies are merged in and restored on uninstall.
- **Peer attestation:** for each WebSocket connection the daemon maps the local port to its owning process (`/proc/net/tcp` and the fd scan) and identifies the browser itself. An extension report only counts if that process is a real browser of that name.
- **Enforcement** (when the setting is on): a supported browser needs a fresh, attested extension within 20 s of starting. If private windows are allowed, the extension must be allowed in them too. When Stillwater packed the CRX, Brave must report the extension as policy-installed. Otherwise the user gets a notification, and the browser is closed 15 s later. Unsupported browsers, and browsers started with flags that switch extensions off or open remote debugging, are closed the same way.

## Nuclear mode

`admin-gate` is a small shell script called from `/etc/pam.d/{sudo,sudo-i,su,su-l,polkit-1}` with `auth requisite pam_exec.so`.

- **When it denies:** only while `/var/lib/stillwater-gate/until` holds a future time, and the request comes from or is for the owner (`PAM_RUSER` or `PAM_USER`).
- **Safety:**
  - A time more than 24.5 h ahead is ignored.
  - No daemon is involved, and `stillwater-failsafe.timer` removes stale files.
  - The first session is forced to a 5-minute trial.
- **On start:** cached `sudo` timestamps are deleted, and root shells and `sudo`/`su` processes in the owner's login session are killed.
- **Optional:** a GRUB drop-in sets `GRUB_DISABLE_RECOVERY=true`.
