"""Pure helpers: turning form input into protocol objects and protocol
objects into text. No GTK here, so it is unit-tested directly."""

from __future__ import annotations

import ipaddress
import json
import re
from dataclasses import dataclass, field
from datetime import date as date_type
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any

DAYS = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"]
# First day of the week for display (0 = Monday … 6 = Sunday), from
# Settings > Display.
WEEK_START = 0
# The day weekly allowances renew (the daemon's `week_starts_on`).
RENEW_DAY = 0
# While the renewal day is being changed: the stretched week's last day
# (ISO), before which no renewal happens.
RENEW_AFTER: str | None = None
WEEKDAY_NAMES = ("Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday")


def days_in_order() -> list[str]:
    """DAYS starting on the chosen first day of the week."""
    return DAYS[WEEK_START:] + DAYS[:WEEK_START]


def reveal(widget: Any) -> None:
    """Show a widget and everything in it. GTK's show_all() does nothing on
    a widget marked no_show_all (the ones shown only on demand), so it is
    lifted for the call and put back."""
    widget.set_no_show_all(False)
    widget.show_all()
    widget.set_no_show_all(True)


def keep_timer(fn: Any) -> Any:
    """For GLib timer callbacks: an unexpected error is printed and the
    timer keeps running (GLib drops a timer whose callback raises)."""
    import functools
    import sys
    import traceback

    @functools.wraps(fn)
    def run(*args: Any, **kwargs: Any) -> Any:
        try:
            return fn(*args, **kwargs)
        except Exception:  # noqa: BLE001
            traceback.print_exc(file=sys.stderr)
            return True

    return run


def parse_hhmm(text: str) -> int | None:
    """"09:30" -> 570 minutes after midnight; None if not a time."""
    try:
        h, m = text.strip().split(":")
        hh, mm = int(h), int(m)
    except ValueError:
        return None
    return hh * 60 + mm if 0 <= hh < 24 and 0 <= mm < 60 else None
APP_PREFIXES = ("exe:", "app:", "flatpak:", "class:", "title:")


# ------------------------------------------------------------------ targets


@dataclass
class Targets:
    """Lines from the editor sorted into the item's fields."""

    web: list[str] = field(default_factory=list)
    apps: list[str] = field(default_factory=list)
    keywords: list[str] = field(default_factory=list)
    presets: list[str] = field(default_factory=list)
    channels: list[str] = field(default_factory=list)
    channels_allow: list[str] = field(default_factory=list)


_NO_COMMA_SPLIT = ("kw:", "title:", "re:", "class:")


def _target_lines(text: str) -> list[str]:
    """One target per line; a line may also list several with commas,
    except for kinds whose values can contain commas (keywords, titles,
    regular expressions, window classes): those take the whole line."""
    out: list[str] = []
    for line in text.split("\n"):
        s = line.strip()
        if not s:
            continue
        if not s.lower().startswith(_NO_COMMA_SPLIT):
            out.extend(p.strip() for p in s.split(",") if p.strip())
        else:
            out.append(s)
    return out


def split_targets(text: str) -> Targets:
    """One target per line (or comma-separated). Same prefixes as the CLI:
    kw:, preset:, yt:, exe:/flatpak:/class:/title:/steam; anything else is a
    website pattern. The daemon validates each one."""
    t = Targets()
    for raw in _target_lines(text):
        s = raw.strip()
        if not s or s.startswith("#"):
            continue
        low = s.lower()
        if low.startswith("kw:"):
            t.keywords.append(s[3:].strip())
        elif low.startswith("preset:"):
            t.presets.append(s[7:].strip())
        elif low.startswith("yt+:"):
            t.channels_allow.append(s[4:].strip())
        elif low.startswith("yt:"):
            t.channels.append(s[3:].strip())
        elif low == "steam" or low.startswith(APP_PREFIXES):
            t.apps.append(s)
        else:
            t.web.append(s)
    return t


def join_targets(item: dict[str, Any], allowlist: bool = False) -> str:
    """The inverse of :func:`split_targets`, for editing an item."""
    w = item.get("web", {})
    # Monk mode keeps its allowed sites in web.allow; everything else
    # (keywords, presets, channels, apps) is the same as for a blocker.
    lines = list(w.get("allow", [])) if allowlist else list(w.get("block", []))
    lines += [f"kw:{k}" for k in w.get("keywords", [])]
    lines += [f"preset:{p}" for p in w.get("presets", [])]
    lines += [f"yt:{c}" for c in w.get("youtube_channels", [])]
    lines += [f"yt+:{c}" for c in w.get("youtube_allow", [])]
    lines += list(item.get("apps", []))
    return "\n".join(lines)


def combine_targets(parts: list[Targets]) -> Targets:
    """Several lists stacked into one, each entry once, in order."""
    out = Targets()
    for t in parts:
        for name in ("web", "apps", "keywords", "presets", "channels", "channels_allow"):
            have = getattr(out, name)
            have.extend(x for x in getattr(t, name) if x not in have)
    return out


def session_name(names: list[str], limit: int = 120) -> str:
    """A focus session's name from what it stacks, kept short:
    "Social media + Gaming + 3 more"."""
    if not names:
        return "Focus session"
    out = names[0][:limit]
    for n, name in enumerate(names[1:], 1):
        more = f" + {len(names) - n} more"
        if len(out) + 3 + len(name) + (len(more) if n < len(names) - 1 else 0) > limit:
            return out + more
        out += f" + {name}"
    return out


def stackable_rules(views: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Your own rules whose sites and apps a focus session can borrow:
    blockers you made, not Monk mode, Writer or one-off sessions."""
    return [
        v["item"]
        for v in views
        if v["item"].get("kind", "blocker") == "blocker" and not v["item"].get("writer") and not v["item"].get("ends_at")
    ]


def rule_targets(item: dict[str, Any]) -> Targets:
    """The sites, apps and lists a rule blocks."""
    return split_targets(join_targets(item))


def exceptions_text(item: dict[str, Any]) -> str:
    """A blocker's exceptions (``web.allow``), one per line."""
    if item.get("kind") == "focus":
        return ""
    return "\n".join(item.get("web", {}).get("allow", []))


def split_lines(text: str) -> list[str]:
    return [s for s in _target_lines(text) if not s.startswith("#")]


# Background processes that are never worth blocking (running-app picker).
_NOISE = re.compile(
    r"^(bash|sh|zsh|fish|sudo|ssh|ssh-agent|systemd.*|dbus.*|at-spi.*|gvfs.*|xdg-.*|pipewire.*|wireplumber|pulseaudio|"
    r"cinnamon.*|csd-.*|nemo-desktop|mintUpdate|mintreport.*|applet\.py|python3?|ibus.*|gnome-keyring.*|"
    r"evolution-.*|goa-.*|polkit.*|xapp.*|Xorg|xbrlapi|bwrap|flatpak.*|stillwater.*|node|cat|sleep|tail|less|"
    r"speech-dispatch.*|sd_.*|blueman-.*|nm-applet|redshift.*|\(.*\))$"
)

# Interpreters: block the script by its process name, never the interpreter.
_INTERPRETERS = re.compile(r"^(python[0-9.]*|perl|ruby|node|java|bash|sh|gjs|mono)$")


def app_pattern_for(comm: str, exe: str | None, flatpak_id: str | None) -> str:
    """The pattern the editor adds for a picked app."""
    if flatpak_id:
        return f"flatpak:{flatpak_id}"
    name = Path(exe).name if exe else comm
    if _INTERPRETERS.match(name):
        name = comm
    return f"exe:{name}"


def pattern_for_file(path: str) -> str | None:
    """The app pattern for a program file chosen by browsing: a .desktop
    launcher gives its program (or Flatpak id); anything else is matched
    by its file name, like a running program."""
    p = Path(path)
    if p.suffix == ".desktop":
        try:
            import configparser

            cp = configparser.ConfigParser(interpolation=None, strict=False)
            cp.read(p, encoding="utf-8")
            entry = cp["Desktop Entry"]
        except (KeyError, OSError, configparser.Error):
            return None
        import shlex

        try:
            words = shlex.split(entry.get("Exec", ""))
        except ValueError:
            words = entry.get("Exec", "").split()
        # Skip `env VAR=value …` and the %u-style field codes.
        words = [w for w in words if not w.startswith("%")]
        while words and (Path(words[0]).name == "env" or ("=" in words[0] and not words[0].startswith("/"))):
            words.pop(0)
        exec_ = words
        flatpak = None
        if exec_ and Path(exec_[0]).name == "flatpak":
            flatpak = next((a for a in exec_[1:] if a.count(".") >= 2 and not a.startswith("-")), None)
        exe = exec_[0] if exec_ else None
        if flatpak:
            return f"flatpak:{flatpak}"
        return app_pattern_for(p.stem, exe, None) if exe else None
    if not p.name:
        return None
    return f"exe:{p.name}"


def running_apps(proc: Path = Path("/proc"), uid: int | None = None) -> list[tuple[str, str]]:
    """(label, pattern) for this user's running programs, most useful first."""
    import os

    uid = os.getuid() if uid is None else uid
    seen: dict[str, str] = {}
    for d in proc.iterdir():
        if not d.name.isdigit():
            continue
        try:
            if d.stat().st_uid != uid:
                continue
            comm = (d / "comm").read_text().strip()
            if not comm or _NOISE.match(comm):
                continue
            try:
                exe = os.readlink(d / "exe")
            except OSError:
                exe = None
            if exe and exe.startswith(("/usr/lib", "/usr/libexec", "/lib")):
                continue
            cgroup = (d / "cgroup").read_text(errors="replace")
        except OSError:
            continue
        m = re.search(r"app-flatpak-([A-Za-z0-9._-]+)-\d+\.scope", cgroup)
        pattern = app_pattern_for(comm, exe, m.group(1) if m else None)
        seen.setdefault(pattern, m.group(1) if m else comm)
    return sorted(((label, pat) for pat, label in seen.items()), key=lambda x: x[0].lower())


def read_blocklist(text: str) -> list[str]:
    """Domains from a plain or hosts-format list (comments, IPs and
    localhost names skipped). Mirrors ``stillwaterctl import``."""
    out: set[str] = set()
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        words = line.split()
        if not words:
            continue
        cands = words[1:] if _is_ip(words[0]) else words[:1]
        for d in cands:
            d = d.removeprefix("*.").rstrip(".").lower()
            if "." in d and not d.startswith("localhost") and "/" not in d and not _is_ip(d):
                out.add(d)
    return sorted(out)


def _is_ip(s: str) -> bool:
    try:
        ipaddress.ip_address(s)
    except ValueError:
        return False
    return True


# ------------------------------------------------------------------ schedules and locks


def weekly(days: list[str], ranges: list[str]) -> dict[str, Any]:
    """A weekly schedule: the same time ranges on each chosen day."""
    for r in ranges:
        if not re.fullmatch(r"\d\d:\d\d-\d\d:\d\d", r):
            raise ValueError(f"time ranges look like 09:00-17:00, not {r!r}")
    return {"type": "weekly", **{d: (list(ranges) if d in days else []) for d in DAYS}}


DAY_NAMES = {"mon": "Monday", "tue": "Tuesday", "wed": "Wednesday", "thu": "Thursday", "fri": "Friday", "sat": "Saturday", "sun": "Sunday"}


def range_minutes(r: str) -> tuple[int, int]:
    """"09:00-17:30" -> (540, 1050). The end may be 24:00 (1440)."""
    a, b = r.split("-")
    start, end = parse_hhmm(a), (1440 if b.strip() == "24:00" else parse_hhmm(b))
    if start is None or end is None:
        raise ValueError(f"{r!r} is not a time range")
    return start, end


def make_range(start: int, end: int) -> str:
    """A range for the daemon from minutes after midnight. An end of
    midnight (0 or 1440) runs to the end of the day; an end earlier than
    the start runs past midnight into the next day."""
    if not (0 <= start < 1440 and 0 <= end <= 1440):
        raise ValueError("times must be within the day")
    if end == 0 or (start == 0 and end == 1440):
        end = 1440
    if start == end:
        raise ValueError("a time slot can't start and end at the same time")
    return f"{start // 60:02d}:{start % 60:02d}-{end // 60:02d}:{end % 60:02d}"


def weekly_slots(slots: dict[str, list[tuple[int, int]]], dates: dict[str, list[tuple[int, int]]] | None = None) -> dict[str, Any]:
    """A weekly schedule with its own time slots on each day, and
    calendar dates (ISO "2026-12-25") whose own slots replace the routine
    that day; no slots means a day off."""
    out: dict[str, Any] = {"type": "weekly"}
    for d in DAYS:
        ranges = [make_range(a, b) for a, b in sorted(slots.get(d, []))]
        if len(set(ranges)) != len(ranges):
            raise ValueError(f"{DAY_NAMES[d]} has the same time slot twice")
        out[d] = ranges
    if dates:
        out["dates"] = {}
        for day in sorted(dates):
            ranges = [make_range(a, b) for a, b in sorted(dates[day])]
            if len(set(ranges)) != len(ranges):
                raise ValueError(f"{fmt_date(day)} has the same time slot twice")
            out["dates"][day] = ranges
    if not any(out[d] for d in DAYS) and not any((out.get("dates") or {}).values()):
        raise ValueError("add at least one time slot or date, or choose “Always”")
    return out


def fmt_date(iso_day: str) -> str:
    """"2026-12-25" -> "Fri 25 Dec 2026"."""
    try:
        return datetime.strptime(iso_day, "%Y-%m-%d").strftime("%a %-d %b %Y")
    except ValueError:
        return iso_day


def fmt_hm(minutes: int, clock_24h: bool | None = None) -> str:
    """Minutes after midnight as a time of day in the chosen clock style."""
    h, m = divmod(int(minutes) % 1440, 60)
    h24 = CLOCK_24H if clock_24h is None else clock_24h
    if h24:
        return f"{h:02d}:{m:02d}"
    return f"{h % 12 or 12}:{m:02d} {'AM' if h < 12 else 'PM'}"


def fmt_range(r: str, clock_24h: bool | None = None) -> str:
    """"09:00-17:00" -> "9:00 AM–5:00 PM" (or "09:00–17:00")."""
    try:
        a, b = range_minutes(r)
    except ValueError:
        return r
    if a == 0 and b == 1440:
        return "all day"
    return f"{fmt_hm(a, clock_24h)}–{fmt_hm(b, clock_24h)}"


def parse_time_text(text: str) -> int | None:
    """What someone types for a time: "9", "9:30", "9pm", "9:30 PM",
    "21:30", "noon", "midnight". Minutes after midnight, or None."""
    t = text.strip().lower().replace(".", "")
    if t in ("noon", "midday"):
        return 720
    if t == "midnight":
        return 0
    m = re.fullmatch(r"(\d{1,2})(?::?(\d{2}))?\s*(am|pm|a|p)?", t)
    if not m:
        return None
    h, mm, ap = int(m.group(1)), int(m.group(2) or 0), m.group(3)
    if mm > 59:
        return None
    if ap:
        if not 1 <= h <= 12:
            return None
        h = h % 12 + (12 if ap.startswith("p") else 0)
    elif h > 23:
        return None
    return h * 60 + mm


def iso(t: datetime) -> str:
    return t.astimezone(timezone.utc).isoformat().replace("+00:00", "Z")


def parse_time(s: str) -> datetime:
    # Python < 3.11 cannot parse "Z" and >6 fractional digits.
    s = s.replace("Z", "+00:00")
    s = re.sub(r"\.(\d{6})\d+", r".\1", s)
    return datetime.fromisoformat(s)


def lock_kind(
    kind: str,
    *,
    length: int = 32,
    wait_minutes: int = 30,
    relock_minutes: int = 60,
    until: datetime | None = None,
    password: str | None = None,
) -> dict[str, Any] | None:
    if kind == "none":
        return None
    if kind == "password":
        if not password:
            raise ValueError("a password lock needs a password")
        return {"kind": {"type": "password", "new_password": password}}
    if kind == "code":
        return {"kind": {"type": "code", "length": length}}
    if kind == "cooldown":
        return {"kind": {"type": "cooldown", "wait_secs": wait_minutes * 60, "relock_secs": relock_minutes * 60}}
    if kind == "until":
        if until is None:
            raise ValueError("a lock-until needs an end time")
        return {"kind": {"type": "until", "at": iso(until)}}
    if kind == "friend":
        return {"kind": {"type": "friend"}}
    if kind in ("restart", "outside_schedule"):
        return {"kind": {"type": kind}}
    raise ValueError(f"unknown lock {kind!r}")


def new_item(name: str, targets: Targets, *, focus: bool = False, allow: list[str] | None = None) -> dict[str, Any]:
    return {
        "id": 0,
        "name": name,
        "kind": "focus" if focus else "blocker",
        "enabled": True,
        "web": {
            "block": [] if focus else targets.web,
            "allow": (targets.web if focus else (allow or [])),
            "keywords": targets.keywords,
            "presets": targets.presets,
            "youtube_channels": targets.channels,
            "youtube_allow": targets.channels_allow,
        },
        "apps": targets.apps,
        "schedule": {"type": "always"},
        "allowance": {"type": "none"},
        "reminders": [],
    }


def quick_block(name: str, targets: Targets, minutes: int, now: datetime, *, focus: bool = False, locked: bool = True) -> dict[str, Any]:
    item = new_item(name, targets, focus=focus)
    end = now + timedelta(minutes=minutes)
    item["ends_at"] = iso(end)
    if locked:
        item["lock"] = lock_kind("until", until=end)
    return item


def pomodoro(
    name: str,
    targets: Targets,
    work: int,
    brk: int,
    rounds: int,
    now: datetime,
    *,
    locked: bool = True,
    long_break: int = 0,
    long_every: int = 0,
    auto_start: bool = True,
    focus: bool = False,
) -> dict[str, Any]:
    if not (1 <= work <= 600 and 0 <= brk <= 600 and 1 <= rounds <= 48 and 0 <= long_break <= 600):
        raise ValueError("work 1–600 min, break 0–600 min, 1–48 rounds")
    item = new_item(name, targets, focus=focus)
    total = 0
    for r in range(rounds):
        total += work
        if r + 1 < rounds:
            total += long_break if long_every and long_break and (r + 1) % long_every == 0 else brk
    end = now + timedelta(minutes=total)
    item["schedule"] = {"type": "cycle", "start": iso(now), "work_minutes": work, "break_minutes": brk, "rounds": rounds}
    if long_every and long_break:
        item["schedule"] |= {"long_break_minutes": long_break, "long_every": long_every}
    if not auto_start:
        item["schedule"] |= {"auto_start": False, "started_rounds": 1}
    item["ends_at"] = iso(end)
    if locked:
        item["lock"] = lock_kind("until", until=end)
    return item


# ------------------------------------------------------------------ display


# Ready-made lock lengths: (id, label, minutes).
LOCK_DURATIONS: list[tuple[str, str, int]] = [
    ("10m", "10 minutes", 10),
    ("30m", "30 minutes", 30),
    ("1h", "1 hour", 60),
    ("2h", "2 hours", 120),
    ("4h", "4 hours", 240),
    ("8h", "8 hours", 480),
    ("12h", "12 hours", 720),
    ("1d", "1 day", 1440),
]
UNIT_MINUTES = {"minutes": 1, "hours": 60, "days": 1440}
# Longest custom lock: 30 days.
MAX_LOCK_MINUTES = 30 * 1440


def duration_minutes(choice: str, amount: float = 0, unit: str = "hours") -> int:
    """Minutes for a preset id, or for "custom" with an amount and unit."""
    for cid, _label, minutes in LOCK_DURATIONS:
        if cid == choice:
            return minutes
    if choice != "custom":
        raise ValueError(f"unknown duration {choice!r}")
    if unit not in UNIT_MINUTES:
        raise ValueError(f"unknown unit {unit!r}")
    minutes = round(amount * UNIT_MINUTES[unit])
    if not 1 <= minutes <= MAX_LOCK_MINUTES:
        raise ValueError("a lock must last between 1 minute and 30 days")
    return minutes


def fmt_minutes(m: int) -> str:
    if m < 60:
        return f"{m}m"
    if m >= 1440 and m % 60 == 0:
        d, h = divmod(m // 60, 24)
        return f"{d}d" if h == 0 else f"{d}d {h}h"
    return f"{m // 60}h" if m % 60 == 0 else f"{m // 60}h {m % 60:02d}m"


# Display style, set from the daemon's settings (12-hour by default).
CLOCK_24H = False


def fmt_time_of_day(t: datetime, clock_24h: bool | None = None) -> str:
    h24 = CLOCK_24H if clock_24h is None else clock_24h
    if h24:
        return t.strftime("%H:%M")
    return f"{t.hour % 12 or 12}:{t.minute:02d} {'AM' if t.hour < 12 else 'PM'}"


def fmt_clock(t: datetime, now: datetime, clock_24h: bool | None = None) -> str:
    local = t.astimezone()
    tod = fmt_time_of_day(local, clock_24h)
    return tod if local.date() == now.astimezone().date() else f"{local.strftime('%a %d %b')} {tod}"


def status_text(status: dict[str, Any], now: datetime) -> str:
    kind = status.get("type")
    if kind == "disabled":
        return "Off"
    if kind == "finished":
        return "Finished"
    if kind == "paused":
        return f"Paused until {fmt_clock(parse_time(status['until']), now)}"
    if kind == "scheduled":
        m = status.get("starts_in_minutes")
        return f"Starts in {fmt_minutes(m)}" if m is not None else "Not scheduled"
    if kind == "unlimited":
        return "Allowed — no time limit"
    if kind == "elsewhere":
        return "Not here — another network"
    if kind == "allowed":
        if status.get("remaining_secs") is None:
            return "Allowed"
        return f"Allowed — {fmt_minutes(int(status['remaining_secs']) // 60)} left"
    if kind == "gated":
        bits = ["Behind a prompt"]
        if status.get("remaining_secs") is not None:
            bits.append(f"{fmt_minutes(int(status['remaining_secs']) // 60)} allowed")
        if status.get("sessions_left") is not None:
            bits.append(f"{status['sessions_left']} visits left today")
        return " — ".join(bits[:1]) + (" — " + ", ".join(bits[1:]) if bits[1:] else "")
    if kind == "blocking":
        until = status.get("until")
        if until:
            left = parse_time(until) - now
            return f"Blocking — {fmt_minutes(max(0, int(left.total_seconds() // 60)))} left"
        return "Blocking"
    return str(kind)


def is_active(status: dict[str, Any]) -> bool:
    return status.get("type") in ("blocking", "allowed", "gated")


def summary(item: dict[str, Any]) -> str:
    w = item.get("web", {})
    parts: list[str] = []
    if item.get("kind") == "focus":
        allow = w.get("allow", [])
        parts.append("Every website except " + (", ".join(allow) if allow else "none"))
    else:
        parts += w.get("block", [])
    parts += [f"preset {p}" for p in w.get("presets", [])]
    parts += [f"“{k}”" for k in w.get("keywords", [])]
    parts += [f"YouTube {c}" for c in w.get("youtube_channels", [])]
    if w.get("youtube_allow"):
        parts.append("YouTube except " + ", ".join(w["youtube_allow"]))
    parts += [a.split(":", 1)[-1] for a in item.get("apps", [])]
    text = ", ".join(parts) or "nothing yet"
    return text if len(text) <= 120 else text[:117] + "…"


def schedule_text(item: dict[str, Any]) -> str:
    s = item.get("schedule", {"type": "always"})
    a = item.get("allowance", {"type": "none"})
    out = []
    if s["type"] == "weekly":
        out.extend(week_text(s))
    elif s["type"] == "cycle":
        out.append(f"Pomodoro {s['work_minutes']}/{s['break_minutes']} × {s['rounds']}")
    if a["type"] == "unlimited":
        out.append("allowed")
    elif a["type"] == "daily":
        out.append(f"{fmt_minutes(a['minutes'])} a {a.get('period', 'day')}")
    elif a["type"] == "rolling":
        out.append(f"{fmt_minutes(a['minutes'])} in any {a['hours']} h")
    if item.get("allowance_during") and a["type"] != "none":
        out.append("allowance only " + ", ".join(week_text(item["allowance_during"])))
    if item.get("prompt"):
        out.append("gentle prompt")
    elif a["type"] == "rotate":
        out.append(f"{a['allowed_minutes']} on / {a['blocked_minutes']} off")
    return " · ".join(out)


def week_text(s: dict[str, Any], clock_24h: bool | None = None) -> list[str]:
    """A weekly schedule in a few words: days with the same slots are
    grouped ("Mon–Fri 9:00 AM–5:00 PM", "Sat 12:00 AM–2:00 AM, …")."""
    groups: list[tuple[list[str], tuple[str, ...]]] = []
    for d in DAYS:
        ranges = tuple(sorted(s.get(d) or [], key=lambda r: range_minutes(r) if re.fullmatch(r"\d\d:\d\d-\d\d:\d\d", r) else (0, 0)))
        if not ranges:
            continue
        for g in groups:
            if g[1] == ranges:
                g[0].append(d)
                break
        else:
            groups.append(([d], ranges))
    out = [f"{_day_span(days)} {', '.join(fmt_range(r, clock_24h) for r in ranges)}" for days, ranges in groups]
    today = datetime.now().date().isoformat()
    upcoming = sorted(d for d in (s.get("dates") or {}) if d >= today)
    for d in upcoming[:3]:
        ranges = s["dates"][d]
        out.append(f"{fmt_date(d)} " + (", ".join(fmt_range(r, clock_24h) for r in ranges) if ranges else "off"))
    if len(upcoming) > 3:
        out.append(f"{len(upcoming) - 3} more dates")
    return out


def places_text(view: dict[str, Any]) -> str:
    """Where a rule applies, in a few words ("only on Home, Library")."""
    p = view.get("places") or {}
    mode = (view["item"].get("places") or {}).get("mode", p.get("mode", "anywhere"))
    if mode == "anywhere":
        return ""
    if p.get("needs_networks") or (view["item"].get("places") or {}).get("needs_networks"):
        return "networks to pick again (applies everywhere until then)"
    names = ", ".join(n.get("label") or n["id"] for n in p.get("networks") or []) or "chosen networks"
    if mode == "only":
        hard = (view["item"].get("places") or {}).get("hold_offline")
        return f"only on {names}" + (" (hardcore)" if hard else "")
    return f"everywhere except {names}"


def _day_span(days: list[str]) -> str:
    idx = [DAYS.index(d) for d in days]
    if idx == list(range(idx[0], idx[-1] + 1)) and len(idx) > 2:
        return f"{days[0].title()}–{days[-1].title()}"
    return " ".join(d.title() for d in days)


LOCK_KINDS: list[tuple[str, str]] = [
    ("code", "Random code to type"),
    ("cooldown", "Cooldown (wait before unlocking)"),
    ("friend", "Friend password"),
    ("password", "A password of your own"),
    ("restart", "Restart the computer to unlock"),
    ("outside_schedule", "Only unlocks outside its schedule"),
]


def lock_kinds(lock: dict[str, Any] | None) -> list[dict[str, Any]]:
    """The kinds a lock combines (older locks have a single `kind`)."""
    if not lock:
        return []
    return list(lock.get("kinds") or ([lock["kind"]] if lock.get("kind") else []))


def _kind_text(k: dict[str, Any]) -> str:
    t = k["type"]
    if t == "code":
        return f"random code ({k.get('length', 32)} characters)"
    if t == "cooldown":
        return f"cooldown ({fmt_minutes(int(k['wait_secs']) // 60)} wait)"
    if t == "until":
        return f"locked until {fmt_clock(parse_time(k['at']), datetime.now(timezone.utc))}"
    return {"friend": "friend password", "restart": "restart the computer", "outside_schedule": "only outside its schedule",
            "password": "your password"}.get(t, t)


def lock_text(lock: dict[str, Any] | None) -> str:
    kinds = lock_kinds(lock)
    if not kinds:
        return "No lock"
    text = " + ".join(_kind_text(k) for k in kinds)
    text = text[0].upper() + text[1:]
    if len(kinds) > 1:
        text = "All of: " + text[0].lower() + text[1:]
    return text + (", never while in force" if lock and lock.get("hold_while_active") else "")


def cycle_text(cycle: dict[str, Any] | None) -> str | None:
    """'Round 2 of 4 — focus, 12m left' from the daemon's cycle view."""
    if not cycle:
        return None
    r, n, left = cycle["round"], cycle["rounds"], int(cycle["left_secs"])
    if cycle["phase"] == "waiting":
        return f"Break over — round {r} of {n} starts when you press Start"
    what = "focus" if cycle["phase"] == "work" else "break"
    return f"Round {r} of {n} — {what}, {fmt_minutes((left + 59) // 60)} left"


def cycle_phase(item: dict[str, Any], now: datetime) -> str | None:
    """'Round 2 of 4 — work, 12m left' for Pomodoro items."""
    s = item.get("schedule", {})
    if s.get("type") != "cycle":
        return None
    start = parse_time(s["start"])
    work, brk, rounds = s["work_minutes"] * 60, s["break_minutes"] * 60, s["rounds"]
    off = int((now - start).total_seconds())
    period = work + brk
    if off < 0 or period == 0 or off // period >= rounds:
        return None
    into = off % period
    r = off // period + 1
    if into < work:
        return f"Round {r} of {rounds} — focus, {fmt_minutes((work - into + 59) // 60)} left"
    return f"Round {r} of {rounds} — break, {fmt_minutes((period - into + 59) // 60)} left"


def elapsed_text(item: dict[str, Any], now: datetime) -> str | None:
    """Stopwatch: how long an open-ended item has been running."""
    if item.get("ends_at") or not item.get("created_at"):
        return None
    secs = int((now - parse_time(item["created_at"])).total_seconds())
    return f"Running for {fmt_minutes(max(0, secs) // 60)}"


ERROR_HINTS = {
    "locked": "This would loosen a locked rule. Open its lock first.",
    "wrong_proof": "That was not right.",
    "rate_limited": "Too many wrong attempts. Try again later.",
    "not_running": "Stillwater's service is not running. Run: sudo systemctl start stillwaterd",
}


# ------------------------------------------------------------------ templates


def load_templates(directory: Path) -> list[dict[str, Any]]:
    out = []
    for p in sorted(directory.glob("*.json")):
        try:
            t = json.loads(p.read_text())
        except (OSError, json.JSONDecodeError):
            continue
        if isinstance(t, dict) and "name" in t and "targets" in t:
            out.append(t)
    return out


def list_name(text: str) -> str:
    """A custom list name from what the user typed: lowercase, dashes."""
    out = re.sub(r"[^a-z0-9]+", "-", text.strip().lower()).strip("-")
    return out[:40]


def list_status(info: dict[str, Any]) -> str:
    """One line about a downloaded list."""
    if info.get("downloading"):
        return "downloading…"
    if info.get("updated_at"):
        when = parse_time(info["updated_at"]).astimezone().strftime("%Y-%m-%d")
        text = f"{info.get('entries', 0):,} entries, updated {when}"
    else:
        text = "not downloaded yet"
    if info.get("error"):
        text += f" — last try failed: {info['error']}"
    return text


# Longest allowance for each period, in minutes.
PERIOD_MINUTES = {"day": 1440, "week": 7 * 1440, "month": 31 * 1440}
PERIOD_WORDS = {"day": "24 hours a day", "week": "168 hours a week", "month": "744 hours a month"}
# Longest gentle-prompt wait or cooldown (the daemon's limit): 7 days.
MAX_PROMPT_WAIT_SECS = 7 * 86400


def check_allowance(a: dict[str, Any]) -> None:
    """Raise ValueError (in plain words) if an allowance can't work."""
    t = a.get("type")
    if t == "daily":
        period = a.get("period", "day")
        if a["minutes"] < 1:
            raise ValueError("an allowance needs at least 1 minute")
        if a["minutes"] > PERIOD_MINUTES[period]:
            raise ValueError(f"an allowance can't be more than {PERIOD_WORDS[period]}")
    elif t == "rolling":
        if not 1 <= a["minutes"] <= a["hours"] * 60:
            raise ValueError(f"an allowance can't be more than the {a['hours']} hours it is counted over")
    elif t == "rotate":
        if a["allowed_minutes"] < 1 or a["blocked_minutes"] < 1:
            raise ValueError("rotating needs at least 1 minute allowed and 1 minute blocked")
        if a["allowed_minutes"] + a["blocked_minutes"] > 1440:
            raise ValueError("rotating: allowed and blocked together can be at most 24 hours")


def fold_cooldown(item: dict[str, Any]) -> dict[str, Any]:
    """The prompt's old "after a visit, wait" (cooldown_secs) is now part
    of the re-entry wait: the same wait, or a stricter one. Returns a copy."""
    p = item.get("prompt") or {}
    cool = int(p.get("cooldown_secs") or 0)
    if not cool:
        return item
    out = dict(item)
    out["prompt"] = dict(p, cooldown_secs=0)
    if (item.get("allowance") or {"type": "none"})["type"] != "none":
        r = dict(item.get("reentry") or {"wait_secs": 0, "add_secs": 0, "reset": "day"})
        r["wait_secs"] = max(int(r.get("wait_secs", 0)), cool)
        out["reentry"] = r
    return out


def check_prompt(p: dict[str, Any]) -> None:
    """Raise ValueError (in plain words) if a gentle prompt can't work."""
    if p["wait_secs"] > MAX_PROMPT_WAIT_SECS:
        raise ValueError("the prompt's wait can be at most 7 days")
    if not 1 <= p["max_minutes"] <= 1440:
        raise ValueError("a visit can last from 1 minute to 24 hours")


def split_minutes(minutes: int) -> tuple[int, str]:
    """30 → (30, "min"); 120 → (2, "hours")."""
    if minutes >= 60 and minutes % 60 == 0:
        return minutes // 60, "hours"
    return minutes, "min"


def join_minutes(amount: int, unit: str) -> int:
    return amount * 60 if unit == "hours" else amount


# What the readout says, one rule at a time. Placeholders are filled from
# the rule; a line with an empty placeholder is left out. Lines with
# {intent} are drawn in the intent style.
READOUT_PLACEHOLDERS: dict[str, str] = {
    "rule": "the rule's name",
    "intent": "what you said you came to do",
    "visit_left": "time left in this visit (m:ss)",
    "used": "time used this period",
    "left": "time left this period (or this turn of Rotate)",
    "period": "today / this week / this month / in the last N hours",
    "interval_left": "time left in this allowed interval",
    "visits_left": "visits left today",
    "entries_today": "entries so far today (re-entry)",
    "next_wait": "the wait after this entry (re-entry)",
    "back_at": "when you can come back in (re-entry)",
}
DEFAULT_READOUT = (
    "{rule}: {visit_left} left in this visit\n"
    "→ {intent}\n"
    "{used} used · {left} left {period}\n"
    "{interval_left} left in this interval\n"
    "{visits_left} visits left today"
)
_INTENT_MARK = "\x01"


def _timed(item: dict[str, Any]) -> bool:
    a = (item.get("allowance") or {"type": "none"})["type"]
    return a in ("daily", "rolling", "rotate") or (a == "unlimited" and bool(item.get("reentry")))


def readout_shows(view: dict[str, Any], now: datetime) -> bool:
    """Only while a prompt visit is open, or while a site or app with a
    time limit is in front (the daemon's `in_use`)."""
    s = view.get("session")
    if s and parse_time(s["until"]) > now:
        return True
    return bool(view.get("in_use")) and _timed(view["item"])


def _left(secs: float) -> str:
    secs = max(0, int(secs))
    return fmt_minutes(secs // 60) if secs >= 60 else f"{secs}s"


def readout_values(view: dict[str, Any], now: datetime) -> dict[str, str]:
    item, st = view["item"], view.get("status") or {}
    a = item.get("allowance") or {"type": "none"}
    v = {k: "" for k in READOUT_PLACEHOLDERS}
    v["rule"] = item.get("name", "")
    s = view.get("session")
    if s and parse_time(s["until"]) > now:
        left = int((parse_time(s["until"]) - now).total_seconds())
        v["visit_left"] = f"{left // 60}:{left % 60:02d}"
        v["intent"] = s.get("intent") or ""
    used = int(view.get("used_secs") or 0)
    if a["type"] in ("daily", "rolling"):
        v["used"] = _left(used)
        v["left"] = _left(int(a["minutes"]) * 60 - used)
        v["period"] = (
            f"in the last {a['hours']} h" if a["type"] == "rolling"
            else {"day": "today", "week": "this week", "month": "this month"}.get(a.get("period", "day"), "")
        )
    elif a["type"] == "rotate":
        v["used"] = _left(used)
        if st.get("type") == "allowed" and st.get("remaining_secs") is not None:
            v["left"] = _left(int(st["remaining_secs"]))
        v["period"] = "this turn"
    if view.get("interval_ends"):
        v["interval_left"] = _left((parse_time(view["interval_ends"]) - now).total_seconds())
    visits = view.get("sessions_left", st.get("sessions_left"))
    if visits is not None:
        v["visits_left"] = str(visits)
    r = view.get("reentry") or {}
    if r:
        v["entries_today"] = str(r.get("entries_today", 0))
        if r.get("next_wait_secs") is not None:
            v["next_wait"] = _left(int(r["next_wait_secs"]))
        if r.get("blocked_until"):
            v["back_at"] = fmt_clock(parse_time(r["blocked_until"]), now)
    return v


def render_readout(view: dict[str, Any], template: str, now: datetime) -> list[str]:
    """The readout's lines for one rule (intent lines are marked)."""
    import string

    vals = readout_values(view, now)
    out: list[str] = []
    for line in (template or DEFAULT_READOUT).split("\n"):
        try:
            names = [f for _t, f, _s, _c in string.Formatter().parse(line) if f]
        except ValueError:  # a stray { or }: show the line as typed
            if line.strip():
                out.append(line)
            continue
        # A line is shown only when all its placeholders have something
        # ({rule} always does).
        data = [n for n in names if n in vals and n != "rule"]
        if data and not all(vals[n] for n in data):
            continue
        try:
            text = line.format_map({**{n: "{" + n + "}" for n in names}, **vals})
        except Exception:  # noqa: BLE001 - {rule.name} and the like: show the line as typed
            text = line
        if not text.strip():
            continue
        out.append((_INTENT_MARK if "intent" in names else "") + text)
    return out


def hud_rows(view: dict[str, Any], now: datetime, template: str | None = None) -> list[str]:
    """What the on-screen readout shows for one rule (empty: nothing)."""
    if not readout_shows(view, now):
        return []
    return render_readout(view, template or DEFAULT_READOUT, now)


def countdown_rows(views: list[dict[str, Any]], now: datetime, lead_minutes: int = 15) -> list[str]:
    """Countdowns for the readout while a Pomodoro or a timed focus
    session runs (they get their own overlay later). `lead_minutes` is
    unused now: rules about to start no longer show here."""
    lines: list[str] = []
    for v in views:
        item, st = v["item"], v["status"]
        c = v.get("cycle")
        if c:
            left = int(c["left_secs"])
            if c["phase"] == "waiting":
                lines.append(f"{item['name']}: break over — press Start")
            else:
                what = "focus" if c["phase"] == "work" else "break"
                lines.append(f"{item['name']}: {what} {left // 60}:{left % 60:02d} (round {c['round']}/{c['rounds']})")
        elif st.get("type") == "blocking" and item.get("ends_at") and not item.get("autostart"):
            # A timed focus session (quick block): until it ends.
            left = max(0, int((parse_time(item["ends_at"]) - now).total_seconds()))
            lines.append(f"{item['name']}: {left // 3600}:{left % 3600 // 60:02d}:{left % 60:02d} to go")
    return lines


# Your own preferences (user-side; ~/.config/stillwater/prefs.json).
PREFS_DEFAULTS: dict[str, Any] = {
    "sounds": True,  # a sound at each Pomodoro change
    "countdowns": True,  # countdowns in the on-screen readout
    "saved_sessions": [],
    "dnd_saved": None,  # the notification setting to restore after Do Not Disturb
    "writer_in_sidebar": True,  # Writer as its own page in the sidebar
    "week_start": 0,  # first day of the week: 0 = Monday … 6 = Sunday
    "noise": {},  # the focus noise player (see noise.DEFAULTS)
}


def prefs_path() -> Path:
    return hud_config_path().with_name("prefs.json")


def load_prefs() -> dict[str, Any]:
    p = dict(PREFS_DEFAULTS)
    try:
        saved = json.loads(prefs_path().read_text())
        if isinstance(saved, dict):
            p.update({k: v for k, v in saved.items() if k in PREFS_DEFAULTS})
    except (OSError, ValueError):
        pass
    return p


def save_prefs(**changes: Any) -> None:
    p = load_prefs()
    p.update(changes)
    path = prefs_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(p, indent=1))


# On-screen readout appearance (user-side; ~/.config/stillwater/hud.json).
HUD_DEFAULTS: dict[str, Any] = {
    "font": "Sans",
    "font_size": 10,
    "intent_size": 12,
    "intent_style": "bold",  # normal | bold | italic | bold-italic
    "width_chars": 48,
    "opacity": 62,  # background, percent
    "text_color": "#e6ece9",
    "intent_color": "#7cc4ae",
    "background": "#141917",
    "align": "left",  # left | center | right
    "padding": 10,
    "show_usage": True,
    "show_intent": True,
    "template": DEFAULT_READOUT,
}


def hud_config_path() -> Path:
    import os

    base = os.environ.get("XDG_CONFIG_HOME") or str(Path.home() / ".config")
    return Path(base) / "stillwater" / "hud.json"


def load_hud_config() -> dict[str, Any]:
    cfg = dict(HUD_DEFAULTS)
    try:
        saved = json.loads(hud_config_path().read_text())
        if isinstance(saved, dict):
            cfg.update({k: v for k, v in saved.items() if k in HUD_DEFAULTS or k in ("x", "y")})
    except (OSError, ValueError):
        pass
    return cfg


def save_hud_config(**changes: Any) -> None:
    p = hud_config_path()
    try:
        saved = json.loads(p.read_text())
        if not isinstance(saved, dict):
            saved = {}
    except (OSError, ValueError):
        saved = {}
    saved.update(changes)
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(json.dumps(saved, indent=1))


def _hex(c: Any, fallback: str) -> str:
    return c if isinstance(c, str) and re.fullmatch(r"#[0-9a-fA-F]{6}", c) else fallback


def hud_markup(rows: list[str], cfg: dict[str, Any]) -> str:
    """Pango markup for the readout's lines ("→ " lines are the intent)."""
    from html import escape

    font = escape(str(cfg.get("font") or "Sans"), quote=True)
    out = []
    for r in rows:
        intent = r.startswith(_INTENT_MARK) or r.startswith("→ ")
        r = r.lstrip(_INTENT_MARK)
        if intent and not cfg.get("show_intent", True):
            continue
        if not intent and not cfg.get("show_usage", True):
            continue
        size = int(cfg.get("intent_size" if intent else "font_size", 10))
        attrs = [f'font_family="{font}"', f'size="{max(6, min(size, 72)) * 1024}"']
        if intent:
            style = str(cfg.get("intent_style", "bold"))
            attrs.append(f'foreground="{_hex(cfg.get("intent_color"), "#7cc4ae")}"')
            if "bold" in style:
                attrs.append('weight="bold"')
            if "italic" in style:
                attrs.append('style="italic"')
        else:
            attrs.append(f'foreground="{_hex(cfg.get("text_color"), "#e6ece9")}"')
        out.append(f"<span {' '.join(attrs)}>{escape(r, quote=False)}</span>")
    return "\n".join(out)


SECS_UNITS = {"sec": 1, "min": 60, "hours": 3600, "days": 86400}
SECS_UNIT_NAMES = {"sec": "seconds", "min": "minutes", "hours": "hours", "days": "days"}


def split_secs(secs: int, units: tuple[str, ...] = ("sec", "min", "hours", "days")) -> tuple[int, str]:
    """The largest of `units` that divides `secs` evenly: 7200 → (2, "hours")."""
    for u in sorted(units, key=lambda u: -SECS_UNITS[u]):
        if secs >= SECS_UNITS[u] and secs % SECS_UNITS[u] == 0:
            return secs // SECS_UNITS[u], u
    smallest = min(units, key=lambda u: SECS_UNITS[u])
    return secs // SECS_UNITS[smallest], smallest


def join_secs(amount: int, unit: str) -> int:
    return amount * SECS_UNITS.get(unit, 1)


def fmt_secs(s: int) -> str:
    d, rem = divmod(max(0, int(s)), 86400)
    h, rem = divmod(rem, 3600)
    m, sec = divmod(rem, 60)
    if d:
        return f"{d} d {h} h" if h else f"{d} d"
    if h:
        return f"{h} h {m:02d} min" if m else f"{h} h"
    if m:
        return f"{m} min {sec:02d} s" if sec else f"{m} min"
    return f"{sec} s"


def _hhmm(t: str) -> int:
    h, m = t.split(":")
    return int(h) * 60 + int(m)


def week_start(now: datetime) -> datetime:
    """Local midnight on the first day (Settings > Display) of `now`'s week."""
    local = now.astimezone()
    first = local - timedelta(days=(local.weekday() - WEEK_START) % 7)
    return first.replace(hour=0, minute=0, second=0, microsecond=0)


def week_intervals(item: dict[str, Any], start: datetime) -> list[tuple[int, int, int]]:
    """When `item` is in force during the week beginning `start` (local
    Monday midnight): (day 0–6, start minute, end minute) pieces, split at
    midnight. Turned-off and finished items are only in force during their
    autostart times."""
    week_end = start + timedelta(days=7)
    on: list[tuple[datetime, datetime]] = []
    if item.get("enabled", True):
        lo, hi = start, week_end
        if item.get("ends_at"):
            hi = min(hi, parse_time(item["ends_at"]).astimezone())
            if item.get("created_at"):
                lo = max(lo, parse_time(item["created_at"]).astimezone())
        on.append((lo, hi))
    for r in item.get("autostart", []):
        if r.get("type") == "daily":
            for d in range(-1, 7):
                day = start + timedelta(days=d)
                if day.weekday() in r.get("days", []):
                    t0 = day + timedelta(minutes=int(r["time"]))
                    on.append((t0, t0 + timedelta(minutes=int(r["minutes"]))))
        elif r.get("type") == "once":
            t0 = parse_time(r["at"]).astimezone()
            on.append((t0, t0 + timedelta(minutes=int(r["minutes"]))))
    if not on:
        return []
    raw: list[tuple[datetime, datetime]] = []
    s = item.get("schedule", {"type": "always"})
    if s.get("type") == "weekly":
        for d in range(-1, 7):  # the day before, for ranges past midnight
            day = start + timedelta(days=d)
            listed = (s.get("dates") or {}).get(day.date().isoformat())
            for r in (listed if listed is not None else s.get(DAYS[day.weekday()], [])):
                a, b = (_hhmm(x) for x in r.split("-"))
                t0 = day + timedelta(minutes=a)
                t1 = day + timedelta(minutes=b if b > a else b + 1440)
                raw.append((t0, t1))
    elif s.get("type") == "cycle":
        t = parse_time(s["start"]).astimezone()
        work, brk = timedelta(minutes=s["work_minutes"]), timedelta(minutes=s["break_minutes"])
        for _ in range(int(s.get("rounds", 1))):
            raw.append((t, t + work))
            t += work + brk
    else:
        raw.append((start, week_end))
    pieces = [(max(a, lo, start), min(b, hi, week_end)) for a, b in raw for lo, hi in on]
    out: list[tuple[int, int, int]] = []
    for t0, t1 in pieces:
        while t0 < t1:
            day = (t0 - start).days
            midnight = start + timedelta(days=day + 1)
            piece_end = min(t1, midnight)
            day_start = start + timedelta(days=day)
            a = int((t0 - day_start).total_seconds() // 60)
            b = int((piece_end - day_start).total_seconds() // 60)
            if 0 <= day < 7 and b > a:
                out.append((day, a, b))
            t0 = piece_end
    return sorted(set(out))


# Week view colours (by what happens in an interval).
WEEK_COLOURS = {
    "blocked": "#3fb6a8",  # teal, as the logo: blocked the whole time
    "allowance": "#c47a5a",  # terracotta: allowed for a while, with limits
    "prompt": "#cdb05c",  # muted yellow: allowed behind a gentle prompt
    "open": "#8a8f94",  # grey outline: allowed, nothing blocked
}
WEEK_KIND_TEXT = {
    "blocked": "Blocked",
    "allowance": "Time limit (blocked once it's used up)",
    "prompt": "Allowed behind a prompt (no time limit)",
    "open": "Allowed, nothing blocked",
}


def _piece_kind(item: dict[str, Any]) -> str:
    # The strictest part decides: any time limit (with or without a
    # prompt) is a time limit; a prompt alone is yellow.
    a = item.get("allowance", {"type": "none"})
    if item.get("kind") == "focus" or a["type"] == "none":
        return "blocked"
    if a["type"] == "unlimited":
        return "prompt" if item.get("prompt") else "open"
    return "allowance"


def week_pieces(item: dict[str, Any], start: datetime) -> list[tuple[int, int, int, str]]:
    """Like :func:`week_intervals`, with what happens in each piece
    ("blocked", "allowance", "prompt", "open"). An allowance limited to
    some times (`allowance_during`) is blocked the rest of the time."""
    pieces = week_intervals(item, start)
    kind = _piece_kind(item)
    during = item.get("allowance_during")
    if kind == "blocked" or not during:
        return [(d, a, b, kind) for d, a, b in pieces]
    allowed_at = week_intervals({"enabled": True, "schedule": {"type": "weekly", **during}}, start)
    out: list[tuple[int, int, int, str]] = []
    for d, a, b in pieces:
        cuts = sorted((max(a, x), min(b, y)) for dd, x, y in allowed_at if dd == d and x < b and y > a)
        t = a
        for x, y in cuts:
            if x > t:
                out.append((d, t, x, "blocked"))
            out.append((d, x, y, kind))
            t = max(t, y)
        if t < b:
            out.append((d, t, b, "blocked"))
    return out


def _day_ranges(schedule: dict[str, Any], day: date_type) -> tuple[str, list[str]]:
    """The source key (ISO date if listed, else weekday) and ranges that
    start on `day` in a weekly schedule."""
    iso = day.isoformat()
    dates = schedule.get("dates") or {}
    if iso in dates:
        return iso, list(dates[iso])
    key = DAYS[day.weekday()]
    return key, list(schedule.get(key) or [])


def day_coverage(schedule: dict[str, Any], day: date_type) -> list[tuple[int, int, str, str]]:
    """What a weekly schedule covers on one date: (start, end, source key,
    range) in minutes of that date, including the part of an overnight
    range that started the day before."""
    out: list[tuple[int, int, str, str]] = []
    key, ranges = _day_ranges(schedule, day)
    for r in ranges:
        try:
            a, b = range_minutes(r)
        except ValueError:
            continue
        out.append((a, b if b > a else 1440, key, r))
    pkey, pranges = _day_ranges(schedule, day - timedelta(days=1))
    for r in pranges:
        try:
            a, b = range_minutes(r)
        except ValueError:
            continue
        if b < a and b > 0:
            out.append((0, b, pkey, r))
    return sorted(out)


def source_at(schedule: dict[str, Any], day: date_type, minute: int) -> tuple[str, str] | None:
    """The (source key, range) of the time slot covering `minute` of `day`."""
    for a, b, key, r in day_coverage(schedule, day):
        if a <= minute < b:
            return key, r
    return None


def gap_at(schedule: dict[str, Any], day: date_type, minute: int) -> tuple[int, int] | None:
    """The free stretch around `minute` of `day` (None if it is covered)."""
    if source_at(schedule, day, minute) is not None:
        return None
    lo, hi = 0, 1440
    for a, b, _k, _r in day_coverage(schedule, day):
        if b <= minute:
            lo = max(lo, b)
        elif a > minute:
            hi = min(hi, a)
    return lo, hi


def week_kind(item: dict[str, Any]) -> str:
    """How an item blocks, for the week view's legend."""
    a = item.get("allowance", {"type": "none"})
    if item.get("kind") == "focus":
        kind = "allow-list"
    elif a["type"] == "none":
        kind = "blocked"
    elif item.get("prompt"):
        kind = "allowance + prompt"
    else:
        kind = "allowance"
    return kind


# Protection levels: each sets a group of settings (the higher ones include
# the lower ones). Anything else shows as "custom".
PROTECTION_LEVELS: dict[str, dict[str, Any]] = {
    "none": {
        "extension_enforcement": False,
        "block_file_urls": False,
        "block_tamper_tools": False,
        "web_apps": "allow",
        "family_dns": False,
        "safe_search": False,
    },
    "basic": {
        "extension_enforcement": True,
        "block_file_urls": False,
        "block_tamper_tools": False,
        "web_apps": "allow",
        "family_dns": False,
        "safe_search": False,
    },
    "standard": {
        "extension_enforcement": True,
        "block_file_urls": True,
        "block_tamper_tools": True,
        "web_apps": "warn",
        "family_dns": False,
        "safe_search": False,
    },
    "maximum": {
        "extension_enforcement": True,
        "block_file_urls": True,
        "block_tamper_tools": True,
        "web_apps": "close",
        "family_dns": True,
        "safe_search": True,
    },
}


def protection_level(settings: dict[str, Any]) -> str:
    """The level these settings match, or "custom"."""
    for name, group in PROTECTION_LEVELS.items():
        if all(settings.get(k, "allow" if k == "web_apps" else False) == v for k, v in group.items()):
            return name
    return "custom"


def with_protection_level(settings: dict[str, Any], level: str) -> dict[str, Any]:
    out = dict(settings)
    out.update(PROTECTION_LEVELS[level])
    return out


def parse_name_list(text: str) -> list[str]:
    """Comma or space separated names, lower-cased, without duplicates."""
    seen: list[str] = []
    for part in text.replace(",", " ").split():
        p = part.strip().lower()
        if p and p not in seen:
            seen.append(p)
    return seen
