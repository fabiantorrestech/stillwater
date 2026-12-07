# Threat model

**Who:** the person using the computer, in a moment of weakness, who knows their own password and has `sudo`.

**Goal:** make undoing a locked rule slower and more deliberate than waiting it out.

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
| Give a locked rule a day off (a whitelisted date), or cut time from a listed date | A schedule change is a tightening only if every moment ahead stays covered; checked against the routine and every listed date, including overnight ranges running into the next day | Dates in the past don't count. "Only outside its schedule" locks and "never while in force" do open on a day off that was set while the lock was open |
| Brute-force the friend password | Argon2id hash; backoff that persists across restarts | |
| Set a new friend password, then use it to end a device block, nuclear mode or a friend lock | While anything depends on the friend password, changing it needs the current one; a first one can't be set while any of them runs | Works from a text console too. A combined lock with a friend step counts as a friend lock |
| Open a combined lock one step at a time (type the code today, wait out the cooldown tomorrow) | Every step must hold at the same moment: a given proof counts for 10 minutes, time steps are checked when it opens | The friend password as a master key still opens it on its own |
| Weaken a combined lock while it is closed | Kinds compare as a set: dropping or replacing one is a loosening; adding one, or making a kept one stronger, is not | Property tests: a change classed as stronger never opens a lock in any situation where the old one stayed shut |
| Wait for a recurring locked rule's run to end, then edit or delete it | Rules that start again (sign-in, wake, weekly, a future one-off) stay locked between runs and are never cleaned up | One-off rules are removed a day after they end |
| `kill -CONT` an app paused behind a gentle prompt | Held apps are checked every second: paused again, and closed the second time | Process start time is checked, so a reused pid is never signalled |
| Empty one of your own web lists that a locked rule uses | Removing or re-pointing it is refused; entries dropped upstream are kept until the lock opens | |
| Restart the daemon (or the computer) to cut a re-entry wait short | Entries are saved in `runtime.json`: a finished entry at once, a stretch's last use with every usage report (5 s); the wait is worked out again from them after a restart, never from scratch | Killing the watcher only stops use being counted; it can't end an entry early. A stretch ends a minute after the last use, so its wait counts from that use |
| Change the clock to end a re-entry wait | Trusted clock, as for every other time | |
| Loosen a locked rule's re-entry wait, or stop a switched-off rule from coming back on | Classified like any other change: shorter, smaller, per slot instead of per day, or fewer turn-on times loosen | Turning back on only ever adds a way back on; switching a locked rule off was already guarded |
| Keep a rule switched off by staying off past its turn-on time | A missed time counts: the rule is turned on at the first tick after it | The moment it was switched off is kept across restarts |
| Move the first day of the week to renew a weekly allowance early | A change is a loosening (settings lock, and every locked rule with a weekly allowance); even when allowed, the week running then lasts until the new day comes after its old end, keeping its used time | Never a week shorter than seven days |
| `sudo systemctl stop stillwaterd` | **Nothing, without nuclear mode** | Linux gives root everything |
| `sudo` during nuclear mode | PAM gate on sudo, su and polkit | |
| Edit the kernel command line at boot | **Nothing** | Recovery entries can be removed; a GRUB password is not set because it risks blocking normal boot |
| Boot a live USB | **Nothing** | This is also the recovery path |
| Code injected into the browser forges heartbeats | Not defended | Requires local code execution as the user in the browser process |
| Turn Wi-Fi off or pull the cable to leave an "only on" network | **Nothing by default** (the owner's choice); in hardcore mode (`hold_offline`) the item holds on to the last confirmed network | Turning hardcore off on a locked item is refused. See "Where rules" below |
| Detection fails, or NetworkManager is stopped | "except" items stay in force; hardcore "only" items hold the last confirmed network | Default "only" items are not in force while the network is unknown |
| A hotspot renamed to an excepted Wi-Fi's name | Wi-Fi matches need the SSID **and** a saved access point MAC | An unknown access point of a saved name counts as "not sure", not as that network |
| Spoof the access point MAC too (hostapd, a configurable router) | **Nothing** | Possible with some effort; use `only`/`anywhere` instead of `except` for what matters most |
| Join a different network (phone tether) to leave an "only on" item | **Nothing**, by design | `only` means "only there"; a confirmed different network releases it |
| Loosen places on a locked item, or forget its network | Classified like any other change | Only "in force in more places" passes while locked |
| Turn on "the friend password opens every lock" while a lock is closed | Refused while any rule's lock or the settings lock is closed | |
| Send a password lock with a costly hash to stall the daemon | Only hashes Stillwater makes (default Argon2id cost) are accepted | |
| Start a blocked program through a link called `sudo`, `sshd`, `login`… | Protected names count only when the program really is that one, from a system folder | |
| A fake extension client hides the real tab from allowance counting | Only connections the daemon attested as the browser count | |
| Serve the prompt's wait during a visit or before it ends | The wait only runs while the rule is behind its prompt, and must start after the last visit ended | |
| Delete a locked rule that is switched off | Refused like any locked rule | |
| End a Writer session early with a raw `writer_done` | **Partly**: honoured after its first 5 minutes | The daemon can't count words; the Writer window says when the goal is met |
| Keep a counted site in a window that isn't focused, or idle, to use it uncounted | **Not counted** | Allowance time counts for the window in front while you're active (or a tab playing sound) |
| Restore a backup without its password | Items come back needing networks: in force everywhere | Picking networks again on a locked item waits for the lock |
| Delete or damage the encrypted networks file or its key | Items whose networks vanish need networks again: in force everywhere | Needs root |

Not goals: protecting against other users, malware, or anyone with physical access and a USB stick.

## Where rules (network-dependent items)

An item may be in force `anywhere` (default), `only` on listed networks, or `except` on listed networks. Places add to the schedule and allowance; they never replace them.

**What the daemon knows.** Each check gives the saved networks positively recognised (`matched`) and whether the situation is **confirmed**: there is at least one connection, detection worked, and every connection was identified (a saved network, or an identified network that is not saved). Disconnected, a failed check, a Wi-Fi link NetworkManager does not describe, a wired gateway whose MAC is unknown, and a saved Wi-Fi name through an unsaved access point (or a saved gateway on another subnet) are all **not confirmed**. The matched set of the last confirmed check is kept (encrypted, across restarts) as `last_confirmed`.

**The rule** (`stillwater_core::place::place_verdict`):

1. `anywhere`, or an item that needs its networks picked again: in force.
2. `except N`: in force unless a network in `N` is in `matched`. Unknown is never "on an excepted network".
3. `only N`: in force if a network in `N` is in `matched`. Otherwise:
   - confirmed: not in force (the computer is somewhere else, positively identified);
   - not confirmed, the item set to hardcore (`hold_offline`), and `last_confirmed` contains a network in `N`: **in force** ("held") until a different network is confirmed;
   - otherwise: not in force.

So in hardcore mode, switching Wi-Fi off, pulling the cable, stopping NetworkManager or breaking detection while at a listed place keeps an `only` item in force, also across a daemon restart; what releases it is a confirmed, different network. By default (not hardcore) an `only` item follows the network directly and going offline ends it: the owner chose that, and on a locked item hardcore can be turned on but not off.

**Locks.** Places never open a lock: "only outside its schedule" locks and "never while in force" look at the schedule only, so being elsewhere does not open them. Changes to places on a locked item follow "can only tighten": `only` may gain networks, `except` may lose networks, anything may become `anywhere`; everything else (including switching between `only` and `except`, which is not provably stricter when two networks are matched at once) needs the lock open. Adding access points to a saved Wi-Fi network used by a locked `except` item, and forgetting a network a locked `only` item lists, are refused the same way. A property test checks that no change classed as tightening takes an item out of force in any situation.

**Privacy.** No Wi-Fi password or other credential is read or stored. Network identifiers (SSID, access point MACs, gateway MAC, IP and subnet) are kept in `networks.enc` in the state directory, encrypted with XChaCha20-Poly1305 under a random key in `secrets/networks.key` (0600, root). The key is on the same machine: this keeps identifiers out of casual reads and copies of `state.json`, not away from root. Items reference networks by opaque ids, and only those ids reach the watcher. Backups carry networks only when a backup password is given (Argon2id, then XChaCha20-Poly1305).
