# Threat model

**Who:** the person using the computer, in a moment of weakness, who knows their own password and has `sudo`.

**Goal:** make undoing a locked block slower and more deliberate than waiting it out.

| Attack | Stops it | Notes |
|---|---|---|
| Kill the app or the panel icon | Authority is in `stillwaterd` (root) | The UI and watcher hold none |
| Kill the watcher | systemd restarts it | Extensions fail closed after 60 s; enforcement closes browsers whose extension stops reporting |
| Edit `/etc/hosts` | Root-owned; restored on the next tick | |
| Change the clock | Trusted clock (boot time plus a high-water mark) | Changing the clock needs admin anyway |
| Disable or remove the extension | Force-installed by policy; enforcement closes the browser | |
| Private window | Turned off by policy, or the extension is required in it | |
| Another browser | Unknown browsers are closed (enforcement); hosts and DNS cover everything else | |
| Start a browser with `--disable-extensions` or remote debugging | Flags are detected; the browser is closed | |
| Another DNS server or DNS-over-HTTPS | DoH off by policy; nft rejects other resolvers and the known DoH IPs | Only when family DNS is on |
| A fake extension client on port 47600 | Port-to-process attestation; the daemon re-identifies the process | |
| Loosen a locked item over the socket | Every change is classified by the daemon; loosening needs the lock open | |
| Brute-force the friend password | Argon2id hash; backoff that persists across restarts | |
| `sudo systemctl stop stillwaterd` | **Nothing, without nuclear mode** | Linux gives root everything |
| `sudo` during nuclear mode | PAM gate on sudo, su and polkit | |
| Edit the kernel command line at boot | **Nothing** | Recovery entries can be removed; a GRUB password is not set because it risks blocking normal boot |
| Boot a live USB | **Nothing** | This is also the recovery path |
| Code injected into the browser forges heartbeats | Not defended | Requires local code execution as the user in the browser process |

Not goals: protecting against other users, malware, or anyone with physical access and a USB stick.
