# Protocol

All sockets carry one JSON object per line. Shapes are defined in `crates/proto/src/lib.rs`, which is the reference; this page summarises it.

## Control socket: `/run/stillwater/ctl.sock`

Only root and the owner uid may connect (`SO_PEERCRED`).

**Request** (tagged by `op`):

| `op` | Fields |
|---|---|
| `ping`, `status` | none |
| `get_item` | `id` |
| `create_item`, `update_item` | `item` |
| `delete_item` | `id` |
| `pause` | `id`, `minutes` |
| `request_unlock` | `target`, `steps?` |
| `unlock` | `target`, `proof?`, `proofs?` |
| `relock` | `target` |
| `get_settings` | none |
| `update_settings` | `settings` |
| `emergency_stop` | `proof?` |
| `set_friend_password` | `password`, `current?` |
| `generate_friend_password` | `length`, `current?` |
| `friend_status`, `can_uninstall` | none |
| `set_vision_api_key` | `key?` |
| `nuclear` | `minutes`, `harden_boot` |
| `nuclear_release` | `password` |
| `export` | `password?` (includes saved networks, encrypted) |
| `import` | `backup`, `replace?`, `password?`, `skip_networks?` |
| `list_networks` | `rescan?` |
| `save_network` | `key`, `label`, `add_to?` |
| `rename_network` | `id`, `label` |
| `forget_network` | `id` |
| `list_networks` | `rescan`, `saved_only` (skip asking NetworkManager; only saved networks) |
| `device` / `device_release` | `action`, `minutes` / `password` (device blocks) |
| `writer_done` | `id` (a Writer session's goal is met; held for its first 5 minutes) |
| `request_break` / `take_break` | `id` / `id`, `code` |
| `open_prompt` | `id` (starts the prompt's wait; only while the rule is behind its prompt) |
| `start_session` / `end_session` | `id`, `minutes`, `intent` / `id` |
| `start_round` | `id` (a Pomodoro round you start yourself) |
| `dismiss_app_prompt` | `id` |
| `lists` / `refresh_lists` | — (downloaded lists and their state / download again) |
| `stats` / `clear_stats` | `days` / — |

- `target` is `{"type":"item","id":3}` or `{"type":"protection"}`.
- `proof` is `{"type":"code","code":"…"}`, `{"type":"friend","password":"…"}` or `{"type":"password","password":"…"}`. See [Locks](#locks) for locks with several kinds.

**Response:**

- `{"result":"ok","reply":{"reply":"<kind>", …}}`
- `{"result":"error","code":"<code>","message":"…"}`, where `code` is one of `bad_request`, `not_found`, `locked`, `wrong_proof`, `rate_limited`, `permission_denied`, `internal`.

**Item JSON:**

```json
{"id":1,"name":"Study","kind":"blocker","enabled":true,
 "web":{"block":["reddit.com"],"allow":[],"keywords":["casino"],"presets":["social"],"youtube_channels":["@x"]},
 "apps":["exe:steam","flatpak:com.discordapp.Discord","class:Slack","title:Netflix"],
 "schedule":{"type":"weekly","mon":["09:00-17:00"],…} | {"type":"always"} | {"type":"cycle","start":"…","work_minutes":25,"break_minutes":5,"rounds":4},
 "allowance":{"type":"none"} | {"type":"unlimited"} | {"type":"daily","minutes":30,"period":"day"|"week"|"month"} | {"type":"rolling","minutes":30,"hours":3} | {"type":"rotate","allowed_minutes":10,"blocked_minutes":50},
 "allowance_during":{"mon":["13:00-17:00"],…,"dates":{…}},
 "ends_at":"2026-12-07T11:30:00Z",
 "lock":{"kinds":[{"type":"code","length":32}],"kind":{"type":"code","length":32}},
 "reminders":["Go for a walk"],
 "prompt":{"wait_secs":30,"ask_intent":true,"max_minutes":15,"per_day":3,"cooldown_secs":0},
 "places":{"mode":"only","networks":["net-ba45f97d26849cfe"]},
 "reentry":{"wait_secs":1800,"add_secs":900,"reset":"day"},
 "reenable":{"days":[0,1,2,3,4,5,6],"times":[0]}}
```

Allowances:

- `daily`: `minutes` is 1 to the length of the `period` (1440 a day, 10080 a week, 44640 a month); anything else is refused with `bad_request` ("an allowance can't be more than 24 hours a day"). A `week` starts on the settings' `week_starts_on` (below; Monday by default), a `month` on the 1st, a `day` at local midnight.
- `unlimited`: allowed with no time budget while the block is in force. With a `prompt`, every visit goes through the prompt and ends after its `max_minutes`, with `per_day` honoured and the re-entry wait (if any) between visits; it is never used up. Without a prompt the block blocks nothing. It is the loosest allowance: changing a locked block to it is a loosening.

Gentle prompt (`prompt`, optional; only does something with an allowance other than `none`):

- `wait_secs`: seconds to wait before continuing (at most 7 days); `ask_intent` (default true): ask what you are here to do; `max_minutes`: the longest visit one pass opens (1 to 1440); `per_day`: visits a day (0 = no limit).
- `cooldown_secs` (the wait after a visit before the next) is accepted for compatibility but is no longer a setting of its own: the daemon folds it into the rule's re-entry wait (below) when a rule is created, updated or imported, and when it loads an older `state.json` (saved back at once). The fold: `reentry.wait_secs` becomes the longer of the existing wait and the cooldown (a rule without a wait gets `{"wait_secs":cooldown,"add_secs":0,"reset":"day"}`); with an allowance of `none` the cooldown did nothing and is just dropped. It is never looser than before: with a prompt every visit is an entry, the last one included. Read back, `cooldown_secs` is always 0.
- On a locked rule the update is judged after folding both sides, so an older client re-sending the same cooldown is no change, a shorter one is a loosening (`locked`) and a longer one tightens.

Allowance at some times only ("Allow 20 minutes a day, only 13:00–17:00"):

```json
"allowance":{"type":"daily","minutes":20,"period":"day"},
"allowance_during":{"mon":["13:00-17:00"],"tue":["13:00-17:00"],"wed":["13:00-17:00"],"thu":["13:00-17:00"],"fri":["13:00-17:00"],
                    "dates":{"2026-12-24":[]}}
```

- `allowance_during` (optional; left out = during all of the rule's times, as before) has the shape of a weekly schedule without `type`: weekday keys `mon` … `sun` (missing = `[]`), `"HH:MM-HH:MM"` ranges with overnight ranges, and optional `dates` whose ranges replace that weekday's on that date. Coverage is read exactly like a weekly schedule (below), on the local wall clock.
- When the rule is in force at a moment `allowance_during` does not cover, it behaves as if its allowance were `none`: blocked the whole time (hosts file, network rules, apps closed); a prompt or an open prompt session does not let anyone in. Where it is covered, the allowance and prompt apply as usual.
- Time allowances (`daily`, `rolling`) count only time actually allowed, so one budget is shared across all the covered times of the period ("20 minutes a day" = 20 minutes in total across that day's covered times). `rotate` runs its cycle inside the covered times only: outside them it is blocked; inside them it rotates as usual (a blocked phase is wall-clock time and keeps running across a gap).
- Status: outside the covered times `blocking {until}`, with `until` = when the covered times start again or the rule stops being in force (its schedule or `ends_at`), whichever is first (the covered times are looked for within a week; past that only `ends_at` counts, else `null`). Inside, `gated`/`allowed`/`unlimited` as usual, except that `allowed.remaining_secs` is also capped at the time left until the covered times end while the rule is still in force (it is not capped when the rule itself ends then). `gated.remaining_secs` stays the allowance left. `used_secs` in item views is the period's use, as before.
- Needs an `allowance` other than `none` and at least one range (in the weekdays or a date); otherwise `bad_request`. At most 48 ranges a day and 366 dates. Dates older than yesterday are dropped like a schedule's.
- On a locked rule only fewer covered times are allowed (the new times within the old, judged like a schedule but the other way round, date-aware from now on): adding `allowance_during` where there was none, taking times or dates away, or listing a date as `[]` (no allowance that day) tighten; removing it (= all times), adding times, or giving a date more time loosen (`locked`). This comes on top of the allowance's own rule: both must not loosen. When either side's allowance is `none`, only the allowance change counts.

Re-entry wait ("Prevent re-entry for 30 min from the last entry window; until the day is finished, each re-entry adds 15 min to the wait"):

```json
"allowance":{"type":"unlimited"},
"reentry":{"wait_secs":1800,"add_secs":900,"reset":"day"}
```

- `reentry` (optional, left out when off): `wait_secs` 1 s to 7 days (604800); `add_secs` 0 (none) to 24 h (86400), default 0; `reset` `"day"` (default) or `"slots"`. Needs an `allowance` other than `none` (else `bad_request`, like `allowance_during`).
- **An entry** is, with a `prompt`: one prompt session (from start to its end, early or on time). Without a prompt and a `rotate` allowance: one allowed phase, ending when its allowed minutes are used up. Otherwise: a stretch of counted use (time actually on a matching page or app, as for allowances; with `unlimited` and no prompt, use is counted only for this). A stretch starts with the first counted use and ends after 60 s without any (`STRETCH_IDLE_SECS`); its end is the last use. So without a prompt a wait shorter than a minute changes nothing: coming back within the minute continues the same stretch.
- **The wait.** After an entry ends at `E`, the rule blocks until `E + wait_secs + n × add_secs`, `n` = the entries that ended before it in the same reset period (first wait `wait_secs`, second `wait_secs + add_secs`, …). The block is a full one (hosts file, network rules, apps closed), status `blocking {until}`. A wait running past the end of its period keeps its end; only the count starts again. Waits are judged with the rule's current settings, so making them stricter applies at once.
- **Reset period.** `day`: the local calendar day. `slots`: the in-force stretch of the rule's schedule the entry ended in (a contiguous run of covered time, or a Pomodoro work phase), also cut at local midnight so a slot count is never more than the day's; an `always` schedule counts per day; an entry that ended while the rule was out of force counts 0.
- **With a prompt**, the wait between visits is the re-entry wait (a prompt's `cooldown_secs` is folded into it; see "Gentle prompt"); `blocking.until` is its end. An open session is never cut short. If the allowance is also used up, `until` is the later of the wait's end and the allowance's renewal.
- With `allowance_during`, outside those times the rule blocks anyway; inside them the wait applies as above. Out of the rule's schedule (or paused, elsewhere, switched off) nothing blocks.
- **Persistence.** Entries are kept in `runtime.json` (`usage.reentry`, by item id: `ends` (recent entry ends, two days), `open` (a stretch's first and last use), `session_seen`); a stretch's last use is saved with each usage report (every 5 s while in use), so a restart can't shorten a wait. Entries count from when the wait was added (a prompt session that already ended counts too).
- **Locked rules.** Adding a wait, a longer `wait_secs`, a bigger `add_secs`, or `slots` → `day` tighten; removing it, shorter, smaller, `day` → `slots` loosen (`locked`); a mix loosens. Only judged when both sides have an allowance (dropping the allowance to `none` tightens, wait or not).

Item views (`get_item`, `status`) carry, for rules with a wait:

```json
"reentry":{"entries_today":2,"next_wait_secs":3600,"blocked_until":"2027-01-15T10:31:00Z","entry_open":false}
```

- `entries_today`: entries ended in the current reset period (the day, or the current slot; 0 while out of force with `slots`).
- `next_wait_secs`: the wait after the next entry ends (`wait_secs + entries_today × add_secs`).
- `blocked_until`: present while the wait holds the rule back (the same time as `blocking.until`, unless a used-up allowance ends later).
- `entry_open`: a prompt session or a stretch of use is under way.

Item views also carry these readouts (each left out when absent or false, so older clients are unaffected):

```json
"in_use":true,"interval_ends":"2027-01-15T17:00:00Z","sessions_left":2
```

- `in_use`: use of the rule was counted (a matching page or app in use, as reported by the watcher every 5 s) within the last 10 s (`IN_USE_SECS`). Kept in memory only: false after a daemon restart until the next report.
- `interval_ends`: while the rule is in force and its allowance (other than `none`) applies at this moment (status `allowed`, `unlimited`, `gated`, or `blocking` while it applies: used up, a re-entry wait, no visits left today), when that stretch ends: the earliest of the end of the current `allowance_during` times, the end of the schedule's current run (the first minute not in force, date-aware on the local wall clock; a Pomodoro's current work phase) and `ends_at`. Absent when the allowance doesn't apply now (out of schedule, paused, elsewhere, switched off, outside `allowance_during`), and when nothing ends within 7 days (e.g. an `always` rule without `allowance_during` or `ends_at`).
- `sessions_left`: for a rule whose `prompt` has `per_day` > 0, the visits left today (`per_day` − visits started today, never below 0). Present also while a visit is open, unlike `gated.sessions_left`.

Turning a switched-off rule back on at set times (the UI's default: every day at midnight):

```json
"reenable":{"days":[0,1,2,3,4,5,6],"times":[0]}
```

- `reenable` (optional, left out when off): `days` 0 = Monday … 6 = Sunday (1 to 7 of them), `times` minutes after local midnight (1 to 48 of them, 0–1439). The daemon stores both sorted, without repeats.
- When the rule is switched off (`enabled` false), it is turned on again (`enabled` true; logged, and a notification "“name” was turned back on.") at the first listed day and time after the moment it was switched off. Times are on the local wall clock: a time skipped by a clock change counts as the moment right after the gap, a repeated one as its first occurrence. A time missed while the computer was off or asleep counts: the rule is turned on at the first tick after it. When it was switched off is kept in `runtime.json` (`switched_off`); a rule found off without a record (just created off, `reenable` added later, or the file lost) counts from then.
- A pause is not switching off; finished rules (past `ends_at`) are not turned on.
- Not with `autostart` (`bad_request`: such a rule is off between its runs by design).
- Locked rules: adding it, or more days and times (a superset of both), tighten; removing it, fewer, or any other change loosen. Switching a locked rule off is guarded by its lock as before.
- Export and import keep `reentry` and `reenable` like any other field.

The first day of the week (settings, `get_settings` / `update_settings`):

```json
"week_starts_on":6,
"week_transition":{"from":"2027-01-11","until":"2027-01-24"}
```

- `week_starts_on`: 0 = Monday (default; older state loads as Monday) … 6 = Sunday; anything else is `bad_request`. It decides when `"period":"week"` allowances renew (their used time, `allowed.remaining_secs`, and `blocking.until` when used up). Nothing else uses it (re-entry `day` resets, schedules and `allowance_during` are per calendar day).
- `week_transition` is daemon-owned (ignored when sent, absent when none): when `week_starts_on` changes, the week running then (from `from`) goes on until `until`, the first new start day on or after the old week's end. That week is 8 to 13 days long (longer if the day is changed again meanwhile), never shorter than a week, and its used time is kept, so moving the day can't renew a weekly allowance early or reset a week's use. After `until` weeks start on the new day.
- Changing it is a loosening: refused with `locked` while the settings lock is closed, or while any rule with a weekly allowance (`"type":"daily","period":"week"`) has a closed lock.
- `stillwaterctl settings set week_starts_on 6` (or `sun`).

Weekly schedules:

```json
"schedule":{"type":"weekly",
 "mon":["09:00-17:00"],"tue":["09:00-17:00"],"wed":[],"thu":[],"fri":["22:00-02:00"],"sat":[],"sun":[],
 "dates":{"2026-12-25":[],"2026-12-31":["09:00-12:00","22:00-02:00"]}}
```

- Each weekday (`mon` … `sun`, missing = `[]`) lists `"HH:MM-HH:MM"` ranges, the routine. A range ending before it starts runs past midnight into the next day; `"00:00-24:00"` is the whole day. At most 48 ranges a day.
- `dates` (optional, left out when empty) lists local calendar dates, `YYYY-MM-DD`, at most 366. On a listed date its ranges **replace** that weekday's routine: `[]` is a day off (the rule is not in force that day), and a date with ranges on a rule whose routine is empty is a one-off.
- Overnight spill-over belongs to the day a range starts on. The early hours of a date are covered by that date's own ranges plus the overnight ranges of the day before, taken from that day's own entry if it is listed, otherwise from its routine. So with Friday `22:00-02:00`, a Saturday listed as `[]` is still covered 00:00–02:00; listing the Friday itself as `[]` removes both.
- Dates and times are on the computer's local wall clock (a clock change shifts nothing). The daemon drops dates older than yesterday when a rule is saved and in its housekeeping.
- On a locked rule a schedule change must keep everything ahead covered: the routine must cover at least what it did on every weekday, and every date listed before or after the change (and the day after it) at least as much from now on. Adding a day off or removing time from a date is a loosening (`locked`); adding a date with extra time, or removing a day off, is a tightening.
- `scheduled {starts_in_minutes}` counts the dates too (within the next 7 days; `null` if nothing is due by then).

**Item status** (`status` in item views, tagged by `type`): `disabled`, `finished`, `paused {until}`, `scheduled {starts_in_minutes}`, `allowed {remaining_secs}`, `unlimited`, `elsewhere`, `blocking {until}`, `gated {remaining_secs, sessions_left, wait_started?}`.

- `unlimited`: in force with an unlimited allowance and no prompt; nothing is blocked or counted.
- With an unlimited allowance and a prompt, the status is `gated` with `remaining_secs: null` until a visit starts, then `allowed` with `remaining_secs` = seconds left in the visit.
- During a re-entry wait (which includes a prompt's former cooldown): `blocking {until}` with its end (see "Re-entry wait").

### Locks

A lock (an item's `lock`, or the settings' `protection_lock`) has one or several kinds. With several, it opens only when **all** of them are satisfied at the same moment.

```json
"lock":{"kinds":[{"type":"friend"},
                 {"type":"cooldown","wait_secs":1800,"relock_secs":3600},
                 {"type":"code","length":64}],
        "kind":{"type":"friend"},
        "hold_while_active":false,
        "state":{…daemon-owned…}}
```

Kinds (`type`): `code {length}` (8–512), `cooldown {wait_secs, relock_secs}` (wait 1 s to 30 days; `relock_secs` defaults to 3600), `until {at}`, `friend`, `restart`, `outside_schedule` (not on the settings lock), `password {new_password}` (sent once, at least 6 characters; the daemon stores an Argon2 `phc` and shows it as `"hidden"`; echo `"hidden"` back to keep it).

- Send `kinds`: 1 to 7, each type at most once (else `bad_request`). The daemon writes `kinds` and also `kind` (= the first) for older readers.
- Older clients sending only `kind` still work (a one-kind lock). If both are sent, `kind` must equal `kinds[0]`, else `bad_request` ("send only `kinds`").
- `state` is daemon-owned and ignored on input. It is kept while the kinds stay the same (in any order); any change to the kinds starts a closed lock again.
- `hold_while_active`: the whole lock never opens while its rule is in force.

**Strictness on a locked rule** (a loosening needs the lock open): kinds compare as a set. Adding a kind tightens. Removing a kind loosens. A kind kept follows its own rule: a longer code, a longer cooldown wait with an equal or shorter `relock_secs`, a later `until`, the same password are tighter; anything else, including replacing one kind by another, loosens. Turning `hold_while_active` off loosens. No lock at all is the loosest.

**One-kind locks** work exactly as before: `request_unlock` answers `{"kind":"needs","needs":{…}}` or `{"kind":"code","code":"…","expires":"…"}`, and `unlock` with one `proof` answers `{"reply":"done"}`.

**Steps.** A combined lock, or any lock when the client asks with `"steps":true`, answers `request_unlock` with every step:

```json
{"op":"request_unlock","target":{"type":"item","id":3},"steps":true}
```

```json
{"result":"ok","reply":{"reply":"unlock","kind":"steps","open":false,"steps":[
  {"type":"friend","done":false,"needs":"proof"},
  {"type":"cooldown","done":false,"needs":"wait","until":"2026-12-07T12:30:00Z","wait_secs":1800},
  {"type":"code","done":false,"needs":"proof","length":64,"code":"…64 characters…","expires":"2026-12-07T12:10:00Z"}]}}
```

- `open` (bool); `open_until` when open and it closes by itself (absent: open until relocked); `held` (true, absent otherwise) when the rule is in force and the lock can't open now (`hold_while_active` or an `outside_schedule` step). While held nothing is started, no code is issued and `unlock` answers `locked`.
- Each step: `type`; `done`; `needs` when not done: `proof` (code, friend, password), `start` (a cooldown not started or run out), `wait` (until `until`), `restart`, `outside_schedule`; `until`: for `wait` when it ends, for a done proof until when it still counts, for a done cooldown when its open period ends; `length` (code); `wait_secs` (cooldown); `code`, `expires` (a code step, only in the reply that issued it).
- `request_unlock` on a closed, not held lock: starts the cooldown if it is not running (a running wait is never restarted), issues a fresh code for a code step not yet done (each request issues a new one, valid 10 minutes; a wrong code burns it), and opens the lock if every step is done.

`unlock` takes one proof or several:

```json
{"op":"unlock","target":{"type":"item","id":3},"proof":{"type":"friend","password":"…"}}
{"op":"unlock","target":{"type":"item","id":3},"proofs":[{"type":"friend","password":"…"},{"type":"code","code":"…"}]}
{"op":"unlock","target":{"type":"item","id":3},"proofs":[]}
```

- Each accepted proof satisfies its step for **10 minutes** (or until `relock`). Time steps (`until`, `restart`, `outside_schedule`, a finished cooldown) are checked at the moment of opening. When every step is done at once the lock opens for 5 minutes, or until the cooldown's open period ends if that is sooner; the proofs are then used up. `"proofs":[]` means "open now if everything is done" (e.g. after the cooldown ended).
- A combined lock made only of time steps (e.g. `until` + `restart`) is simply open while they all hold.
- Answer: the same `steps` reply (`open` true or false) for a combined lock or whenever `proofs` is present; `{"reply":"done"}` for a one-kind lock opened by a single `proof`.
- Errors: `bad_request` (a proof the lock doesn't take: "this lock does not take a code", "the friend password does not open this lock"; the same kind of proof twice; no code requested or it expired; no proof for a one-kind lock; waiting after a wrong lock password), `wrong_proof` (wrong code, friend or lock password), `rate_limited` (friend password locked out), `locked` (held while the rule is in force). Proofs are checked in order; one that fails stops there, and those accepted before it still count.
- The friend password as a master key (`friend_is_master`) opens any lock on its own, combined or not, whatever its other steps.
- Anything that depends on the friend password treats a lock with a `friend` step as a friend lock: replacing the friend password needs the current one, and a first one can't be set while such a lock is closed.

### Where: items that depend on the network

`places` is optional; without it (or with `{"mode":"anywhere"}`) the item is in force everywhere, as before. It comes on top of the schedule and allowance.

```json
"places":{"mode":"only","networks":["net-ba45f97d26849cfe","net-03c1e8a77f2d9b40"]}
"places":{"mode":"except","networks":["net-ba45f97d26849cfe"]}
"places":{"mode":"only","needs_networks":true}
```

- `only`: in force only on a listed network. `except`: in force everywhere except on the listed networks.
- `networks` are ids of saved networks (`save_network`). Unknown ids are refused. `only`/`except` need at least one network.
- `hold_offline` (`only` items, default false; hardcore): when the network can't be identified (Wi-Fi off, cable out, detection failing) and the last confirmed network was listed, the item stays in force until a different network is confirmed. Without it, an unknown network means not in force. Turning it on is a tightening; turning it off on a locked item is refused.
- `needs_networks` is set by the daemon when an item lost its networks (a backup restored without its password, or a network forgotten). Such an item is in force **everywhere** until networks are picked again; sending `networks` clears it. On a locked item, picking networks again is a loosening and waits for the lock.
- On a locked item, only changes that put it in force in more places are allowed: `only` gaining networks, `except` losing networks, anything to `anywhere`. Switching between `only` and `except`, `only` losing networks and `except` gaining networks are refused.

An item not in force because of where the computer is has the status `{"type":"elsewhere"}`. Item views (`get_item`, `status`) carry `places` with labels and the reason:

```json
{"result":"ok","reply":{"reply":"item",
 "item":{"id":1,"name":"work","kind":"blocker","enabled":true,…,"places":{"mode":"except","networks":["net-ba45f97d26849cfe"]}},
 "status":{"type":"elsewhere"},"locked":true,"used_secs":0,
 "places":{"mode":"except",
   "networks":[{"id":"net-ba45f97d26849cfe","label":"Home","kind":"wifi","name":"Home"}],
   "needs_networks":false,"in_force_here":false,"reason":"on_excepted"}}}
```

- `networks[].kind` is `wifi` or `wired`; `name` is the SSID, or the subnet (`10.0.0.0/24`) for wired.
- `reason`: `anywhere`, `needs_networks`, `on_listed`, `not_on_listed`, `held_last_network` (`only` with `hold_offline`, network unknown, last confirmed network was listed), `unknown` (`only`, network unknown), `on_excepted`, `not_on_excepted`. `in_force_here` is false for `not_on_listed`, `unknown` and `on_excepted`.

`status` has a `network` field (also in `list_networks`):

```json
"network":{"checked":true,"confirmed":true,
 "connections":[
   {"kind":"wifi","device":"wlan0","name":"Home","saved":{"id":"net-ba45f97d26849cfe","label":"Home","kind":"wifi","name":"Home"}},
   {"kind":"wired","device":"eth0","name":"10.0.0.0/24"}],
 "here":[{"id":"net-ba45f97d26849cfe","label":"Home","kind":"wifi","name":"Home"}],
 "last_confirmed":[{"id":"net-ba45f97d26849cfe","label":"Home","kind":"wifi","name":"Home"}],
 "checked_at":"2027-01-15T08:00:01Z"}
```

- `checked` is false while no item uses places (the network is then not looked at).
- `confirmed`: every connection was identified. False when disconnected, when detection failed (`error` says why), or when a connection could not be identified.
- A connection's `kind` is `null` when it could not be identified (e.g. Wi-Fi up but NetworkManager not saying which access point). `unknown_access_point_of` (a `NetworkRef`) appears when a saved Wi-Fi name is seen through an access point that is not saved (or a saved wired gateway on another subnet): not a match; offer `save_network` with `add_to`.
- `last_confirmed`: the saved networks at the last confirmed moment.

**Listing networks:** `{"op":"list_networks","rescan":false}` (with `"rescan":true` NetworkManager starts a scan; list again a few seconds later):

```json
{"result":"ok","reply":{"reply":"networks",
 "status":{…as above…},
 "current":[
   {"key":"wifi:486f6d65","kind":"wifi","name":"Home","connected":true,"ssid":"Home",
    "bssids":["aa:aa:aa:aa:aa:01","aa:aa:aa:aa:aa:02"],"signal":60,"device":"wlan0",
    "saved_as":"net-ba45f97d26849cfe","can_save":true},
   {"key":"wired:eth0","kind":"wired","name":"Wired (eth0)","connected":true,"device":"eth0",
    "gateway_ip":"10.0.0.1","subnet":"10.0.0.0/24","can_save":true}],
 "nearby":[
   {"key":"wifi:43616665","kind":"wifi","name":"Cafe","connected":false,"ssid":"Cafe",
    "bssids":["cc:cc:cc:cc:cc:01"],"signal":60,"device":"wlan0","can_save":true}],
 "saved":[
   {"id":"net-ba45f97d26849cfe","label":"Home","kind":"wifi","ssid":"Home",
    "bssids":["aa:aa:aa:aa:aa:01","aa:aa:aa:aa:aa:02"],"saved_at":"2027-01-15T08:00:00Z",
    "here":true,"used_by":[1]},
   {"id":"net-03c1e8a77f2d9b40","label":"Office","kind":"wired","gateway_ip":"10.0.0.1",
    "subnet":"10.0.0.0/24","saved_at":"2027-01-15T08:00:00Z","here":false,"used_by":[]}]}}
```

- `key` is `wifi:` + the SSID's bytes in hex, or `wired:` + the device. A Wi-Fi candidate lists every access point seen with that name; `signal` is the strongest (0–100).
- `saved_as`: already saved (all its access points). `partly_saved_as`: a saved network with this name lacks some of these access points.
- `can_save` is false for a wired connection whose gateway MAC is not known yet.
- Saved networks never include the gateway MAC, and nothing anywhere includes Wi-Fi passwords.

**Saving:** `{"op":"save_network","key":"wifi:486f6d65","label":"Home"}`. The daemon looks again and saves what it sees now: for Wi-Fi the SSID and all access points (BSSIDs) seen with it; for wired the default gateway's MAC, its IP and the subnet. Saving an already saved network returns it unchanged.

```json
{"result":"ok","reply":{"reply":"network_saved","network":{"id":"net-ba45f97d26849cfe","label":"Home","kind":"wifi","ssid":"Home","bssids":["aa:aa:aa:aa:aa:01","aa:aa:aa:aa:aa:02"],"saved_at":"2027-01-15T08:00:00Z","here":true,"used_by":[]}}}
```

- Add another access point of the same Wi-Fi (another room's router): `{"op":"save_network","key":"wifi:486f6d65","label":"","add_to":"net-ba45f97d26849cfe"}`. Refused with `locked` if a locked `except` item lists that network (it would match in more places).
- Labels are 1–60 characters. Errors: `bad_request` (not in range any more, cannot be identified yet, bad label, at most 64 networks).

**Renaming:** `{"op":"rename_network","id":"net-ba45f97d26849cfe","label":"Flat"}` → `{"reply":"done"}`.

**Forgetting:** `{"op":"forget_network","id":"net-ba45f97d26849cfe"}` → `{"reply":"done"}`. The network is removed from every item; an item left without networks gets `needs_networks` (in force everywhere). Refused with `locked` if a locked item lists it under `only` together with other networks (it would then be in force in fewer places); if it was that item's only network, the item becomes in force everywhere, which is allowed. `not_found` for an unknown id. While the saved networks can't be read (an I/O error; items that use networks are then in force everywhere), saving, renaming and forgetting are refused.

### Backups

`{"op":"export"}` → `{"reply":"backup","backup":{"format":"stillwater-backup","version":1,"exported_at":"…","settings":{…},"items":[…]}}`. Without a password, saved networks are left out and items that used them come back as `"places":{"mode":"except","needs_networks":true}`.

`{"op":"export","password":"at least 8 chars"}` adds the saved networks, encrypted:

```json
"networks":{"kdf":"argon2id","m_cost":65536,"t_cost":3,"p_cost":1,
 "salt":"7632a98b8874d5f107902a8a3aa9c03f",
 "cipher":"xchacha20poly1305",
 "nonce":"c197be51e8ef2d042a674f27f3122da7706239ea2e3e3b67",
 "data":"53598b5a…"}
```

- key = Argon2id(password as UTF-8, salt, m_cost KiB, t_cost, p_cost) → 32 bytes; `data` = XChaCha20-Poly1305(key, nonce, plaintext, associated data `stillwater backup networks v1`), all hex.
- The plaintext is the saved networks as JSON: `[{"id":"net-…","label":"Home","kind":"wifi","ssid":"Home","bssids":["aa:…"],"saved_at":"…"},{"id":"net-…","label":"Office","kind":"wired","gateway_mac":"02:00:00:00:00:01","gateway_ip":"10.0.0.1","subnet":"10.0.0.0/24","saved_at":"…"}]`. Items keep their `places` with these ids.

`{"op":"import","backup":{…},"replace":false,"password":"…"}`:

- A backup with `networks` needs `password`. Without it: `bad_request`; with a wrong one: `wrong_proof` ("wrong backup password; nothing was imported"). Either way nothing is imported.
- `"skip_networks":true` restores without them: items keep their mode and other settings and get `needs_networks`.
- Networks are added before the items; one already saved (same identifiers) is reused, existing ones are never changed. `skipped` in the `imported` reply gets a line such as `saved networks: 2 added, 0 already saved`.
- Everything else follows the usual rules: items are added as new; `replace` only deletes unlocked items; locked settings are not loosened.

## Watcher socket: `/run/stillwater/watch.sock`

The peer must be the `stillwater` user.

| Direction | Messages |
|---|---|
| Daemon → watcher | `snapshot` (state and status), `display` / `no_display`, `port_owner` |
| Watcher → daemon | `usage`, `close`, `extensions`, `who_owns_port` |

## Extension WebSocket: `ws://127.0.0.1:47600`

The `Origin` must be `chrome-extension://…` or `moz-extension://…`.

| Direction | Messages |
|---|---|
| Extension → watcher | `hello`, `check {req,url,title,channel}`, `active {url,title,audible,focused,incognito_allowed}`, `image {req,data}`, `pong` |
| Watcher → extension | `verdict {req,block,page}`, `rules {rev,rules,fail_closed}`, `recheck`, `features {safe_search,block_file_urls,packs,image_filter}`, `image_verdict {req,verdict}`, `ping {nonce}` |

The block page (`page` in `verdict`): `{item, name, reminders, until, overlay, prompt?, break_minutes?, reason?}`. `until` (RFC 3339 or null) is when the block ends, if known. `reason` is `"reentry"` while a re-entry wait holds the rule back (then `until` is when you may come back) and absent otherwise; older extensions ignore it. Since extension 0.2.11 the block page shows it ("You can come back at 10:31 (re-entry wait) — 12m 05s left"); the extension passes it to the page as `why`, because the page's `reason` parameter marks a block the extension made itself (re-checked by the extension, never asked of the service). The daemon's snapshot to the watcher carries `reentry` (item id → until) for this.

## Vision socket: `/run/stillwater-vision/vision.sock`

The peer must have the same uid.

| Direction | Messages |
|---|---|
| Watcher → vision | `configure {config}`, `classify {id,data}` |
| Vision → watcher | `result {id,verdict,score,cached}` |

`verdict` is one of `blur`, `show`, `skip` or `retry`.

## Block pages and the extension (0.2.12)

- A block page reached through the browser's network rules carries the blocked address in its fragment (`block.html?…#https://…`); one opened by the extension carries it as `url=`. The page asks the extension (`still-blocked`) every 10 s, when a countdown ends and when the watcher sends `recheck`; the answer includes the current page details and a fresh block-page address, and the page replaces itself when the rule's state changed (e.g. from a re-entry wait to its gentle prompt).
- `leave` (from the prompt's "Never mind") sends the tab to the last page in it that wasn't blocked, else a new tab page.

## Programs in a terminal

- A process with a controlling terminal (Claude Code, Codex, any CLI) that a blocking rule matches keeps running by default: the watcher minimises the terminal window whose tab runs it in the foreground (and the program's own window, if it has one) while the rule blocks it. Behind a gentle prompt it is asked about without being paused (`app_prompts[].terminal: true`); its window comes back within reach once you're let in.
- Item field `close_terminal_programs: true` closes such programs instead (behind a prompt: closed and asked, `app_prompts[].closed: true`; start it again after answering). Turning it on is a tightening; off, a loosening.
- Allowance time counts for the foreground programs of a terminal window in front.
