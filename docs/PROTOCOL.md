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
| `request_unlock` | `target` |
| `unlock` | `target`, `proof` |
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

- `target` is `{"type":"item","id":3}` or `{"type":"protection"}`.
- `proof` is `{"type":"code","code":"…"}` or `{"type":"friend","password":"…"}`.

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
 "ends_at":"2026-12-07T11:30:00Z",
 "lock":{"kind":{"type":"code","length":32}} | until{at} | cooldown{wait_secs,relock_secs} | friend,
 "reminders":["Go for a walk"]}
```

Allowances:

- `daily`: `minutes` is 1 to the length of the `period` (1440 a day, 10080 a week, 44640 a month); anything else is refused with `bad_request` ("an allowance can't be more than 24 hours a day").
- `unlimited`: allowed with no time budget while the block is in force. With a `prompt`, every visit goes through the prompt and ends after its `max_minutes`, with `per_day` and `cooldown_secs` honoured; it is never used up. Without a prompt the block blocks nothing. It is the loosest allowance: changing a locked block to it is a loosening.

**Item status** (`status` in item views, tagged by `type`): `disabled`, `finished`, `paused {until}`, `scheduled {starts_in_minutes}`, `allowed {remaining_secs}`, `unlimited`, `blocking {until}`, `gated {remaining_secs, sessions_left, wait_started?}`.

- `unlimited`: in force with an unlimited allowance and no prompt; nothing is blocked or counted.
- With an unlimited allowance and a prompt, the status is `gated` with `remaining_secs: null` until a visit starts, then `allowed` with `remaining_secs` = seconds left in the visit.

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

## Vision socket: `/run/stillwater-vision/vision.sock`

The peer must have the same uid.

| Direction | Messages |
|---|---|
| Watcher → vision | `configure {config}`, `classify {id,data}` |
| Vision → watcher | `result {id,verdict,score,cached}` |

`verdict` is one of `blur`, `show`, `skip` or `retry`.
