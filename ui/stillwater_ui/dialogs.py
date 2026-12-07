"""Dialogs: item editor, unlock flow, friend password."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any, Callable

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, Gio, GLib, Gtk, Pango  # noqa: E402

from . import model  # noqa: E402
from .client import Client, DaemonError  # noqa: E402


def message(parent: Gtk.Window | None, title: str, text: str = "", kind: Gtk.MessageType = Gtk.MessageType.INFO) -> None:
    d = Gtk.MessageDialog(transient_for=parent, modal=True, message_type=kind, buttons=Gtk.ButtonsType.OK, text=title)
    if text:
        d.format_secondary_text(text)
    d.run()
    d.destroy()


def error(parent: Gtk.Window | None, e: Exception) -> None:
    if isinstance(e, DaemonError):
        message(parent, model.ERROR_HINTS.get(e.code, "Stillwater refused"), e.message, Gtk.MessageType.WARNING)
    else:
        message(parent, "Something went wrong", str(e), Gtk.MessageType.ERROR)


def confirm(parent: Gtk.Window | None, title: str, text: str, ok: str = "Continue") -> bool:
    d = Gtk.MessageDialog(transient_for=parent, modal=True, message_type=Gtk.MessageType.QUESTION, buttons=Gtk.ButtonsType.NONE, text=title)
    d.format_secondary_text(text)
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, ok, Gtk.ResponseType.OK)
    d.set_default_response(Gtk.ResponseType.CANCEL)
    if parent is None:
        d.set_keep_above(True)
    r = d.run()
    d.destroy()
    return r == Gtk.ResponseType.OK


def ask_text(parent: Gtk.Window | None, title: str, prompt: str, text: str = "") -> str | None:
    d = Gtk.Dialog(title=title, transient_for=parent, modal=True)
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "OK", Gtk.ResponseType.OK)
    d.set_default_response(Gtk.ResponseType.OK)
    box = d.get_content_area()
    box.set_spacing(8)
    box.set_border_width(12)
    box.add(Gtk.Label(label=prompt, xalign=0, wrap=True))
    e = Gtk.Entry(text=text, activates_default=True, width_chars=40, max_length=60)
    box.add(e)
    d.show_all()
    r = d.run()
    out = e.get_text().strip()
    d.destroy()
    return out if r == Gtk.ResponseType.OK and out else None


def ask_secret(parent: Gtk.Window | None, title: str, prompt: str) -> str | None:
    d = Gtk.Dialog(title=title, transient_for=parent, modal=True)
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "OK", Gtk.ResponseType.OK)
    d.set_default_response(Gtk.ResponseType.OK)
    box = d.get_content_area()
    box.set_spacing(8)
    box.set_border_width(12)
    box.add(Gtk.Label(label=prompt, xalign=0, wrap=True))
    e = Gtk.Entry(visibility=False, activates_default=True, width_chars=40)
    box.add(e)
    d.show_all()
    r = d.run()
    text = e.get_text()
    d.destroy()
    return text if r == Gtk.ResponseType.OK and text else None


def ask_new_password(
    parent: Gtk.Window | None,
    title: str = "Lock password",
    text: str = "Choose a password for this lock (at least 6 characters). It works best if someone else picks it and keeps it.",
    min_chars: int = 6,
    cancel: str = "Cancel",
) -> str | None:
    """A new password, typed twice."""
    d = Gtk.Dialog(title=title, transient_for=parent, modal=True)
    d.add_buttons(cancel, Gtk.ResponseType.CANCEL, "OK", Gtk.ResponseType.OK)
    d.set_default_response(Gtk.ResponseType.OK)
    box = d.get_content_area()
    box.set_spacing(8)
    box.set_border_width(12)
    box.add(Gtk.Label(label=text, xalign=0, wrap=True, max_width_chars=50))
    a = Gtk.Entry(visibility=False, width_chars=40)
    b = Gtk.Entry(visibility=False, activates_default=True, width_chars=40, placeholder_text="again")
    box.add(a)
    box.add(b)
    d.show_all()
    while True:
        r = d.run()
        if r != Gtk.ResponseType.OK:
            d.destroy()
            return None
        if len(a.get_text()) < min_chars:
            message(d, "Too short", f"Use at least {min_chars} characters.")
        elif a.get_text() != b.get_text():
            message(d, "The passwords differ", "Type the same password twice.")
        else:
            pw = a.get_text()
            d.destroy()
            return pw


# ------------------------------------------------------------------ durations


def ask_list(parent: Gtk.Window | None) -> tuple[str, str] | None:
    """Name and https address for a blocklist of the user's own."""
    d = Gtk.Dialog(title="Add a blocklist", transient_for=parent, modal=True)
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Add", Gtk.ResponseType.OK)
    d.set_default_response(Gtk.ResponseType.OK)
    g = Gtk.Grid(column_spacing=8, row_spacing=8, margin=12)
    name = Gtk.Entry(placeholder_text="e.g. my-adult-list", activates_default=True)
    url = Gtk.Entry(placeholder_text="https://…/hosts", activates_default=True, width_chars=50)
    g.attach(Gtk.Label(label="Name", xalign=1), 0, 0, 1, 1)
    g.attach(name, 1, 0, 1, 1)
    g.attach(Gtk.Label(label="Address", xalign=1), 0, 1, 1, 1)
    g.attach(url, 1, 1, 1, 1)
    hint = Gtk.Label(
        label="A plain list of domains or a hosts file (0.0.0.0 example.com), from an https:// address. "
        "Stillwater downloads it now and keeps it up to date every week. Lines starting with kw: are keywords.",
        xalign=0, wrap=True, max_width_chars=60,
    )
    hint.get_style_context().add_class("dim-label")
    g.attach(hint, 0, 2, 2, 1)
    d.get_content_area().add(g)
    d.show_all()
    out = None
    if d.run() == Gtk.ResponseType.OK:
        n = model.list_name(name.get_text())
        u = url.get_text().strip()
        if n and u:
            out = (n, u)
    d.destroy()
    return out


def app_display_name(app: str) -> str:
    """A friendly name for a process name from the daemon ("gnome-calculato",
    cut to 15 characters by the kernel, becomes "Calculator")."""
    want = app.lower()
    for info in Gio.AppInfo.get_all():
        ids = [Path(info.get_executable() or "").name.lower()]
        app_id = (info.get_id() or "").removesuffix(".desktop").lower()
        ids.append(app_id.rsplit(".", 1)[-1])
        if any(i and (i == want or (len(want) >= 15 and i.startswith(want))) for i in ids):
            return info.get_display_name() or app
    return app


def _stopped(pid: int) -> bool:
    """True if the process is stopped (how Stillwater holds an app)."""
    try:
        stat = Path(f"/proc/{pid}/stat").read_text()
    except OSError:
        return False
    return stat[stat.rfind(")") + 2 :].startswith(("T", "t"))


def _comm(pid: int) -> str:
    try:
        return Path(f"/proc/{pid}/comm").read_text().strip()
    except OSError:
        return ""


def held_windows(app: str | None = None, pids: list[int] | None = None) -> list[Any]:
    """Windows of apps Stillwater is holding behind a gentle prompt (only
    those of `pids`, or of `app`, a process name, if given)."""
    try:
        gi.require_version("Wnck", "3.0")
        from gi.repository import Wnck
    except (ImportError, ValueError):
        return []
    screen = Wnck.Screen.get_default()
    if screen is None:
        return []
    screen.force_update()
    out = []
    for w in screen.get_windows():
        pid = w.get_pid()
        if pids:
            if pid in pids:
                out.append(w)
        elif pid > 0 and _stopped(pid) and (app is None or _comm(pid) == app[:15]):
            out.append(w)
    return out


def app_window_area(app: str, pids: list[int] | None = None) -> tuple[int, int, int, int] | None:
    """(x, y, width, height) of the largest visible window of a held app,
    or None if it has no window yet (it was paused as it started)."""
    best = None
    for w in held_windows(app, pids):
        if w.is_minimized():
            continue
        x, y, width, height = w.get_geometry()
        if width > 50 and height > 50 and (best is None or width * height > best[2] * best[3]):
            best = (x, y, width, height)
    return best


def center_on(d: Gtk.Window, area: tuple[int, int, int, int] | None) -> None:
    """Put a window in the middle of `area` (the app it is about), or in
    the middle of the screen."""
    if area is None:
        d.set_position(Gtk.WindowPosition.CENTER)
        return
    x, y, w, h = area
    dw, dh = d.get_size()
    d.move(x + max(0, (w - dw) // 2), y + max(0, (h - dh) // 2))


def gentle_prompt(
    parent: Gtk.Window | None,
    client: Client,
    view: dict[str, Any],
    app: str | None = None,
    pids: list[int] | None = None,
    closed: bool = False,
    terminal: bool = False,
) -> bool:
    """Let yourself in through a block's gentle prompt. With `app`, the
    question is about an app Stillwater is holding paused. True if a
    session started."""
    item = view["item"]
    prompt = item.get("prompt") or {}
    try:
        wait = client.open_prompt(item["id"])
    except DaemonError as e:
        error(parent, e)
        return False
    proc = app
    if app:
        app = app_display_name(app)
    if app and closed:
        title = f"{app} asks first"
    else:
        title = f"{app} is paused by Stillwater" if app else f"“{item['name']}”: are you sure?"
    d = Gtk.Dialog(title=title, transient_for=parent, modal=parent is not None)
    if app:
        d.set_keep_above(True)
        d.set_urgency_hint(True)
        d.set_icon_name("stillwater")
    d.add_buttons("Never mind", Gtk.ResponseType.CANCEL, "Go in", Gtk.ResponseType.OK)
    go = d.get_widget_for_response(Gtk.ResponseType.OK)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin=14)
    if app:
        intro = Gtk.Label(xalign=0, wrap=True, max_width_chars=50)
        intro.set_markup(
            f"<b>{GLib.markup_escape_text(app)}</b> is part of “{GLib.markup_escape_text(item['name'])}”, which asks first. "
            + ("It runs in a terminal, so it was closed. Answer, then start it again in your terminal." if closed else
               "It keeps running in its terminal; that window is kept out of reach until you answer." if terminal else
               "Answer to let it carry on, or choose Never mind to close it.")
        )
        box.add(intro)
    head = Gtk.Label(xalign=0)
    box.add(head)
    try:
        min_chars = int(client.settings().get("min_intent_chars", 40)) if prompt.get("ask_intent", True) else 0
    except DaemonError:
        min_chars = 40 if prompt.get("ask_intent", True) else 0
    intent = Gtk.Entry(placeholder_text=f"What are you here to do? (at least {min_chars} characters)", activates_default=True, max_length=200, width_chars=50)
    counter = Gtk.Label(xalign=1)
    counter.get_style_context().add_class("dim-label")
    if prompt.get("ask_intent", True):
        box.add(intent)
        box.add(counter)
    cap = int(prompt.get("max_minutes", 15))
    rem = view["status"].get("remaining_secs")
    if rem is not None:
        cap = max(1, min(cap, -(-int(rem) // 60)))
    row = Gtk.Box(spacing=6)
    minutes = Gtk.SpinButton.new_with_range(1, cap, 1)
    minutes.set_value(min(10, cap))
    for w in (Gtk.Label(label="For"), minutes, Gtk.Label(label=f"minutes (up to {cap})")):
        row.add(w)
    box.add(row)
    d.get_content_area().add(box)
    d.set_default_response(Gtk.ResponseType.OK)
    end = GLib.get_monotonic_time() / 1e6 + wait

    def enough() -> bool:
        n = len(intent.get_text().strip())
        counter.set_text(f"{n} / {min_chars} characters" if min_chars else "")
        return n >= min_chars

    def tick() -> bool:
        left = int(end - GLib.get_monotonic_time() / 1e6 + 0.999)
        if left > 0:
            head.set_text(f"Take a breath. You can continue in {model.fmt_secs(left)}.")
            go.set_sensitive(False)
            return True
        head.set_text("Still want to go in?")
        go.set_sensitive(enough())
        return False

    intent.connect("changed", lambda _e: tick())

    tick()
    timer = GLib.timeout_add(250, tick)
    watch = [0]
    if app:
        # Close the question if the app was let in or closed some other way.
        def still_held() -> bool:
            try:
                held = any(p["item"] == item["id"] for p in client.status().get("app_prompts", []))
            except DaemonError:
                return True
            if not held:
                watch[0] = 0
                d.response(Gtk.ResponseType.CLOSE)
                return False
            return True

        watch[0] = GLib.timeout_add(2000, still_held)
    d.show_all()
    if proc:
        # Front and centre over the app it is about (which stays in view,
        # paused, behind it); the middle of the screen if it has no window.
        center_on(d, app_window_area(proc, pids))
    d.present()
    started = False
    while (answer := d.run()) == Gtk.ResponseType.OK:
        try:
            client.start_session(item["id"], int(minutes.get_value()), intent.get_text().strip())
            started = True
            break
        except DaemonError as e:
            error(d, e)
    if tick():
        GLib.source_remove(timer)
    if watch[0]:
        GLib.source_remove(watch[0])
    d.destroy()
    return started


class DurationPicker(Gtk.Box):
    """Ready-made lengths (10 minutes … 1 day) plus a custom amount."""

    def __init__(self, default: str = "1h") -> None:
        super().__init__(spacing=6)
        self.choice = Gtk.ComboBoxText()
        for cid, label, _m in model.LOCK_DURATIONS:
            self.choice.append(cid, label)
        self.choice.append("custom", "Custom…")
        self.amount = Gtk.SpinButton.new_with_range(1, 720, 1)
        self.amount.set_value(3)
        self.unit = Gtk.ComboBoxText()
        for u in model.UNIT_MINUTES:
            self.unit.append(u, u)
        self.unit.set_active_id("hours")
        self.custom = Gtk.Box(spacing=6)
        self.custom.add(self.amount)
        self.custom.add(self.unit)
        self.amount.show()
        self.unit.show()
        self.custom.set_no_show_all(True)
        self.add(self.choice)
        self.add(self.custom)
        self.choice.connect("changed", lambda _w: self._sync())
        self.choice.set_active_id(default)

    def _sync(self) -> None:
        self.custom.set_visible(self.choice.get_active_id() == "custom")

    def minutes(self) -> int:
        return model.duration_minutes(self.choice.get_active_id() or "1h", self.amount.get_value(), self.unit.get_active_id() or "hours")


# ------------------------------------------------------------------ unlocking


def run_unlock(parent: Gtk.Window | None, client: Client, target: dict[str, Any]) -> bool:
    """Walk the user through opening a lock. True when it is open."""
    try:
        info = client.request_unlock(target)
    except DaemonError as e:
        error(parent, e)
        return False
    if info.get("kind") == "steps":
        return _unlock_steps(parent, client, target, info)
    if info.get("kind") == "code":
        return _type_code(parent, client, target, info["code"])
    needs = info.get("needs", {})
    t = needs.get("type")
    if t == "open":
        return True
    if t == "friend":
        pw = ask_secret(parent, "Friend password", "This lock opens with the friend password. Ask the person who holds it to type it in.")
        if not pw:
            return False
        try:
            client.unlock(target, {"type": "friend", "password": pw})
            return True
        except DaemonError as e:
            error(parent, e)
            return False
    if t == "password":
        pw = ask_secret(parent, "Lock password", "This lock opens with its password.")
        if not pw:
            return False
        try:
            client.unlock(target, {"type": "password", "password": pw})
            return True
        except DaemonError as e:
            error(parent, e)
            return False
    if t == "start_cooldown":
        message(parent, "Cooldown started", f"This lock opens in {model.fmt_minutes(needs['wait_secs'] // 60)}. Come back then.")
        return False
    if t == "restart":
        message(parent, "Restart to unlock", "This lock opens after the computer has been restarted. Restart, then try again.")
        return False
    if t == "outside_schedule":
        message(parent, "Not while it is in force", "This lock only opens when the rule's schedule is not active. Try again after it ends.")
        return False
    if t == "wait":
        until = model.parse_time(needs["until"])
        message(parent, "Still cooling down", f"This lock opens at {model.fmt_clock(until, datetime.now(timezone.utc))}.")
        return False
    message(parent, "This lock cannot be opened now", str(needs))
    return False


_STEP_NAMES = {
    "code": "Type the code",
    "cooldown": "Cooldown",
    "friend": "Friend password",
    "password": "Lock password",
    "until": "Not before a set time",
    "restart": "Restart the computer",
    "outside_schedule": "Outside the rule's schedule",
}


def _unlock_steps(parent: Gtk.Window | None, client: Client, target: dict[str, Any], info: dict[str, Any]) -> bool:
    """A combined lock: every step at once. Answers you give count for
    10 minutes, so you can come back for the ones that take time."""
    now = datetime.now(timezone.utc)
    if info.get("open"):
        return True
    if info.get("held"):
        message(parent, "Not while it is in force", "This lock stays closed while the rule is in force. Try again after it ends.")
        return False
    d = Gtk.Dialog(title="Open the lock", transient_for=parent, modal=True)
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Unlock", Gtk.ResponseType.OK)
    d.set_default_response(Gtk.ResponseType.OK)
    if parent is None:
        d.set_keep_above(True)
    box = d.get_content_area()
    box.set_spacing(10)
    box.set_border_width(14)
    box.add(Gtk.Label(label="This lock opens when every step below is done. Answers you give count for 10 minutes.",
                      xalign=0, wrap=True, max_width_chars=60))
    entries: list[tuple[str, Gtk.Entry]] = []
    for st in info.get("steps", []):
        t = st["type"]
        head = Gtk.Label(xalign=0)
        done = " ✓" if st.get("done") else ""
        head.set_markup(f"<b>{GLib.markup_escape_text(_STEP_NAMES.get(t, t))}</b>{done}")
        box.add(head)
        until = model.fmt_clock(model.parse_time(st["until"]), now) if st.get("until") else None
        if st.get("done"):
            box.add(Gtk.Label(label=f"Done{f' (counts until {until})' if until and t not in ('cooldown',) else ''}.", xalign=0))
            continue
        need = st.get("needs")
        if t == "code" and st.get("code"):
            shown = Gtk.Label(selectable=False, wrap=True, max_width_chars=48, xalign=0)
            code = st["code"]
            grouped = " ".join(code[i : i + 4] for i in range(0, len(code), 4))
            shown.set_markup(f"<span font_family='monospace' size='large'>{GLib.markup_escape_text(grouped)}</span>")
            box.add(shown)
            e = Gtk.Entry(width_chars=50, placeholder_text="Type it exactly; paste is off")
            e.connect("paste-clipboard", lambda w: w.stop_emission_by_name("paste-clipboard"))
            e.connect("drag-data-received", lambda w, *a: w.stop_emission_by_name("drag-data-received"))
            box.add(e)
            entries.append(("code", e))
        elif t in ("friend", "password") and need == "proof":
            e = Gtk.Entry(visibility=False, width_chars=40, activates_default=True,
                          placeholder_text="The person who holds it types it" if t == "friend" else "The lock's password")
            box.add(e)
            entries.append((t, e))
        elif need == "wait" and until:
            box.add(Gtk.Label(label=f"Waiting until {until}. Come back then.", xalign=0))
        elif need == "restart":
            box.add(Gtk.Label(label="Needs a restart since the lock closed.", xalign=0))
        elif need == "outside_schedule":
            box.add(Gtk.Label(label="Only once the rule's schedule is over.", xalign=0))
        elif until:
            box.add(Gtk.Label(label=f"Not before {until}.", xalign=0))
    if not any(st["type"] == "friend" for st in info.get("steps", [])):
        try:
            master = bool(client.settings().get("friend_is_master"))
        except DaemonError:
            master = False
        if master:
            head = Gtk.Label(xalign=0)
            head.set_markup("<b>Or: the friend password</b> (it opens every lock on its own)")
            box.add(head)
            e = Gtk.Entry(visibility=False, width_chars=40, activates_default=True)
            box.add(e)
            entries.append(("friend", e))
    d.show_all()
    opened = False
    if d.run() == Gtk.ResponseType.OK:
        proofs = []
        for t, e in entries:
            text = e.get_text().replace(" ", "") if t == "code" else e.get_text()
            if not text:
                continue
            proofs.append({"type": t, "code": text} if t == "code" else {"type": t, "password": text})
        try:
            r = client.unlock_steps(target, proofs)
            opened = bool(r.get("open"))
            if not opened:
                left = [_STEP_NAMES.get(st["type"], st["type"]) for st in r.get("steps", []) if not st.get("done")]
                message(d, "Not open yet", "Still to do: " + ", ".join(left) + ". What you've done counts for 10 minutes.")
        except DaemonError as e:
            error(d, e)
    d.destroy()
    return opened


def _type_code(parent: Gtk.Window | None, client: Client, target: dict[str, Any], code: str) -> bool:
    return type_code(
        parent,
        code,
        "Type this code exactly to open the lock. Copy and paste are off on purpose.",
        "Unlock",
        lambda typed: client.unlock(target, {"type": "code", "code": typed}),
    )


def take_break(parent: Gtk.Window | None, client: Client, item: dict[str, Any]) -> bool:
    """Ask for a break (typing the code if the block wants one)."""
    try:
        r = client.request_break(item["id"])
    except DaemonError as e:
        error(parent, e)
        return False
    minutes = (item.get("breaks") or {}).get("minutes", 0)
    left = r.get("left_today", 0)
    if not r.get("code"):
        if not confirm(parent, f"Take a {minutes}-minute break?", f"{left} break(s) left today.", "Take a break"):
            return False
        try:
            client.take_break(item["id"], "")
            return True
        except DaemonError as e:
            error(parent, e)
            return False
    return type_code(
        parent,
        r["code"],
        f"Type this code exactly for a {minutes}-minute break from “{item['name']}” ({left} left today). Copy and paste are off on purpose.",
        "Take a break",
        lambda typed: client.take_break(item["id"], typed),
    )


def type_code(parent: Gtk.Window | None, code: str, text: str, ok_label: str, submit: Callable[[str], Any]) -> bool:
    d = Gtk.Dialog(title="Type the code", transient_for=parent, modal=True)
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, ok_label, Gtk.ResponseType.OK)
    if parent is None:
        d.set_keep_above(True)
    box = d.get_content_area()
    box.set_spacing(10)
    box.set_border_width(14)
    box.add(Gtk.Label(label=text, xalign=0, wrap=True, max_width_chars=60))
    shown = Gtk.Label(selectable=False, wrap=True, max_width_chars=48, xalign=0)
    # Spaces between groups make it readable; they are not part of the code.
    grouped = " ".join(code[i : i + 4] for i in range(0, len(code), 4))
    shown.set_markup(f"<span font_family='monospace' size='large'>{GLib.markup_escape_text(grouped)}</span>")
    box.add(shown)
    e = Gtk.Entry(activates_default=True, width_chars=50)
    # Block paste.
    e.connect("paste-clipboard", lambda w: w.stop_emission_by_name("paste-clipboard"))
    e.connect("drag-data-received", lambda w, *a: w.stop_emission_by_name("drag-data-received"))
    box.add(e)
    d.set_default_response(Gtk.ResponseType.OK)
    d.show_all()
    while True:
        r = d.run()
        if r != Gtk.ResponseType.OK:
            d.destroy()
            return False
        typed = e.get_text().replace(" ", "")
        try:
            submit(typed)
            d.destroy()
            return True
        except DaemonError as err:
            d.destroy()
            error(parent, err)
            return False


def with_unlock(parent: Gtk.Window | None, client: Client, target: dict[str, Any], action: Callable[[], Any]) -> bool:
    """Run `action`; if a lock refuses it, offer to open the lock and retry."""
    try:
        action()
        return True
    except DaemonError as e:
        if e.code != "locked":
            error(parent, e)
            return False
    if not confirm(parent, "This is locked", "This change loosens a locked rule. Open the lock to continue?", "Open lock…"):
        return False
    if not run_unlock(parent, client, target):
        return False
    try:
        action()
        return True
    except DaemonError as e:
        error(parent, e)
        return False


# ------------------------------------------------------------------ friend password


def friend_password(parent: Gtk.Window | None, client: Client) -> None:
    try:
        st = client.friend_status()
    except DaemonError as e:
        error(parent, e)
        return
    d = Gtk.Dialog(title="Friend password", transient_for=parent, modal=True)
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Save", Gtk.ResponseType.OK)
    box = d.get_content_area()
    box.set_spacing(8)
    box.set_border_width(14)
    box.add(
        Gtk.Label(
            label="Give this password to someone you trust and do not keep a copy. Friend locks open only with it.",
            xalign=0,
            wrap=True,
            max_width_chars=60,
        )
    )
    gen = Gtk.RadioButton.new_with_label(None, "Generate a random password")
    own = Gtk.RadioButton.new_with_label_from_widget(gen, "Use my own (at least 17 characters)")
    length = Gtk.ComboBoxText()
    for n in ("32", "64", "128"):
        length.append(n, f"{n} characters")
    length.set_active_id("32")
    row = Gtk.Box(spacing=8)
    row.add(gen)
    row.add(length)
    box.add(row)
    box.add(own)
    p1 = Gtk.Entry(visibility=False, placeholder_text="Password", sensitive=False)
    p2 = Gtk.Entry(visibility=False, placeholder_text="Again", sensitive=False)
    box.add(p1)
    box.add(p2)
    current = None
    cur = Gtk.Entry(visibility=False, placeholder_text="Current friend password")
    if st.get("set"):
        box.add(Gtk.Label(label="A friend password is already set. Replacing it needs the current one.", xalign=0, wrap=True))
        box.add(cur)

    def toggled(_w: Gtk.Widget) -> None:
        mine = own.get_active()
        p1.set_sensitive(mine)
        p2.set_sensitive(mine)
        length.set_sensitive(not mine)

    own.connect("toggled", toggled)
    d.show_all()
    while d.run() == Gtk.ResponseType.OK:
        current = cur.get_text() or None
        try:
            if own.get_active():
                if p1.get_text() != p2.get_text():
                    message(d, "The passwords differ")
                    continue
                if len(p1.get_text()) < 17:
                    message(d, "Too short", "Use at least 17 characters.")
                    continue
                client.set_friend_password(p1.get_text(), current)
                message(d, "Friend password set")
            else:
                pw = client.generate_friend_password(int(length.get_active_id() or "32"), current)
                show_once(d, pw)
            break
        except DaemonError as e:
            error(d, e)
    d.destroy()


def show_once(parent: Gtk.Window | None, password: str) -> None:
    d = Gtk.Dialog(title="Your friend password", transient_for=parent, modal=True)
    d.add_buttons("I have handed it over", Gtk.ResponseType.OK)
    box = d.get_content_area()
    box.set_spacing(10)
    box.set_border_width(14)
    box.add(Gtk.Label(label="This is shown once. Send it to your friend now; Stillwater keeps only a hash.", xalign=0, wrap=True, max_width_chars=60))
    lbl = Gtk.Label(selectable=True, wrap=True, max_width_chars=48, xalign=0)
    lbl.set_line_wrap_mode(Pango.WrapMode.CHAR)
    lbl.set_markup(f"<span font_family='monospace'>{GLib.markup_escape_text(password)}</span>")
    box.add(lbl)
    copy = Gtk.Button(label="Copy")
    copy.connect("clicked", lambda _b: Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).set_text(password, -1))
    box.add(copy)
    d.show_all()
    d.run()
    Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).set_text("", -1)
    d.destroy()


# ------------------------------------------------------------------ item editor


def browse_programs(parent: Gtk.Window | None) -> list[str]:
    """Choose program files (an AppImage, a script, a program outside the
    menu, or a .desktop launcher); their app patterns."""
    fc = Gtk.FileChooserNative.new("Choose a program", parent, Gtk.FileChooserAction.OPEN, "Choose", "Cancel")
    fc.set_select_multiple(True)
    for name, pats in (("Programs and launchers", ["*"]), (".desktop launchers", ["*.desktop"]), ("AppImages", ["*.AppImage", "*.appimage"])):
        f = Gtk.FileFilter()
        f.set_name(name)
        for pat in pats:
            f.add_pattern(pat)
        fc.add_filter(f)
    fc.set_current_folder("/usr/bin")
    out: list[str] = []
    if fc.run() == Gtk.ResponseType.ACCEPT:
        for path in fc.get_filenames():
            pat = model.pattern_for_file(path)
            if pat and pat not in out:
                out.append(pat)
    fc.destroy()
    return out


class AppPicker(Gtk.Dialog):
    """Choose apps from those installed or running. `result()` gives patterns."""

    def __init__(self, parent: Gtk.Window | None) -> None:
        super().__init__(title="Add apps", transient_for=parent, modal=True)
        self.set_default_size(460, 520)
        self.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Add", Gtk.ResponseType.OK)
        nb = Gtk.Notebook(vexpand=True)
        self.get_content_area().pack_start(nb, True, True, 0)
        self.lists: list[Gtk.ListBox] = []
        installed: list[tuple[str, str, Any]] = []
        seen: set[str] = set()
        for a in Gio.AppInfo.get_all():
            if not a.should_show():
                continue
            cats = (a.get_categories() or "") if isinstance(a, Gio.DesktopAppInfo) else ""
            if "Settings" in cats.split(";") or "X-Cinnamon-Settings-Panel" in cats:
                continue  # settings panels share one program
            app_id = (a.get_id() or "").removesuffix(".desktop")
            path = (a.get_filename() or "") if isinstance(a, Gio.DesktopAppInfo) else ""
            flatpak = app_id if "/flatpak/" in path and app_id.count(".") >= 2 else None
            pat = model.app_pattern_for(app_id, a.get_executable(), flatpak)
            if pat in seen:
                continue
            seen.add(pat)
            installed.append((a.get_display_name(), pat, a.get_icon()))
        installed.sort(key=lambda x: x[0].lower())
        running = [(label, pat, None) for label, pat in model.running_apps()]
        for title, rows in (("Installed", installed), ("Running now", running)):
            lb = Gtk.ListBox(selection_mode=Gtk.SelectionMode.MULTIPLE, activate_on_single_click=False)
            for label, pat, icon in rows:
                r = Gtk.ListBoxRow()
                r.pattern = pat  # type: ignore[attr-defined]
                box = Gtk.Box(spacing=8, margin=6)
                img = Gtk.Image.new_from_gicon(icon, Gtk.IconSize.LARGE_TOOLBAR) if icon else Gtk.Image.new_from_icon_name("application-x-executable", Gtk.IconSize.LARGE_TOOLBAR)
                img.set_pixel_size(24)
                box.add(img)
                box.add(Gtk.Label(label=label, xalign=0, hexpand=True))
                sub_ = Gtk.Label(label=pat, xalign=1)
                sub_.get_style_context().add_class("dim-label")
                box.add(sub_)
                r.add(box)
                lb.add(r)
            sw = Gtk.ScrolledWindow()
            sw.add(lb)
            nb.append_page(sw, Gtk.Label(label=title))
            self.lists.append(lb)
        hint = Gtk.Label(label="Select one or more (Ctrl-click), then Add.", xalign=0, margin=6)
        hint.get_style_context().add_class("dim-label")
        self.get_content_area().add(hint)
        # Or pick the program file itself (an AppImage, a script, a
        # program outside the menu, or a .desktop launcher).
        self.extra: list[str] = []
        brow = Gtk.Box(spacing=8, margin=6)
        browse = Gtk.Button(label="Browse for a program…")
        browse.connect("clicked", lambda _b: self._browse())
        brow.add(browse)
        self.extra_label = Gtk.Label(xalign=0, wrap=True, max_width_chars=50)
        self.extra_label.get_style_context().add_class("dim-label")
        brow.add(self.extra_label)
        self.get_content_area().add(brow)
        self.show_all()

    def _browse(self) -> None:
        for pat in browse_programs(self):
            if pat not in self.extra:
                self.extra.append(pat)
        self.extra_label.set_text("Also adding: " + ", ".join(self.extra) if self.extra else "")

    def result(self) -> list[str]:
        out: list[str] = list(self.extra)
        for lb in self.lists:
            for r in lb.get_selected_rows():
                if r.pattern not in out:  # type: ignore[attr-defined]
                    out.append(r.pattern)  # type: ignore[attr-defined]
        return out


def save_network(parent: Gtk.Window | None, client: Client) -> dict[str, Any] | None:
    """Pick a network you're on or near and save it under a name.
    Returns the saved network, or None."""
    try:
        nets = client.list_networks(rescan=True)
    except DaemonError as e:
        error(parent, e)
        return None
    cands = [c for c in nets.get("current", []) + nets.get("nearby", []) if c.get("can_save", True)]
    seen: set[str] = set()
    cands = [c for c in cands if not (c["key"] in seen or seen.add(c["key"]))]  # type: ignore[func-returns-value]
    if not cands:
        message(parent, "No networks found", "Connect to the network (Wi-Fi or a cable) you want this rule to know, then try again.")
        return None
    d = Gtk.Dialog(title="Save a network", transient_for=parent, modal=True)
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Save", Gtk.ResponseType.OK)
    d.set_default_response(Gtk.ResponseType.OK)
    box = d.get_content_area()
    box.set_spacing(8)
    box.set_border_width(12)
    box.add(Gtk.Label(
        label="Stillwater remembers how to recognise the network (its name and router), never its password.",
        xalign=0, wrap=True, max_width_chars=55,
    ))
    lb = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
    lb.get_style_context().add_class("frame")
    for c in cands:
        r = Gtk.ListBoxRow()
        r.cand = c  # type: ignore[attr-defined]
        row = Gtk.Box(spacing=8, margin=6)
        icon = "network-wireless-symbolic" if c["kind"] == "wifi" else "network-wired-symbolic"
        row.add(Gtk.Image.new_from_icon_name(icon, Gtk.IconSize.MENU))
        row.add(Gtk.Label(label=c["name"], xalign=0, hexpand=True))
        bits = []
        if c.get("connected"):
            bits.append("connected")
        if c.get("subnet"):
            bits.append(c["subnet"])
        if c.get("saved_as"):
            bits.append("already saved")
        info = Gtk.Label(label=" · ".join(bits), xalign=1)
        info.get_style_context().add_class("dim-label")
        row.add(info)
        r.add(row)
        lb.add(r)
    sw = Gtk.ScrolledWindow(min_content_height=180, hscrollbar_policy=Gtk.PolicyType.NEVER)
    sw.add(lb)
    box.add(sw)
    name = Gtk.Entry(placeholder_text="A name, e.g. Home or Library", activates_default=True)
    box.add(name)
    auto = [""]  # the name filled in for the selected row, until you type your own

    def picked(_l: Gtk.ListBox, r: Gtk.ListBoxRow | None) -> None:
        if r is None:
            return
        c = r.cand  # type: ignore[attr-defined]
        if name.get_text() == auto[0]:
            auto[0] = "" if c.get("partly_saved_as") else c["name"]
            name.set_text(auto[0])
        name.set_placeholder_text(
            "Adds this access point to the network you saved; its name stays" if c.get("partly_saved_as") else "A name, e.g. Home or Library"
        )

    lb.connect("row-selected", picked)
    lb.select_row(lb.get_row_at_index(0))
    d.show_all()
    out = None
    while d.run() == Gtk.ResponseType.OK:
        r = lb.get_selected_row()
        if r is None:
            continue
        c = r.cand  # type: ignore[attr-defined]
        try:
            if c.get("partly_saved_as"):
                # Another access point of a network already saved: add it
                # there, keeping that network's name.
                out = client.save_network(c["key"], "", add_to=c["partly_saved_as"])
            else:
                out = client.save_network(c["key"], name.get_text().strip() or c["name"])
            break
        except DaemonError as e:
            error(d, e)
    d.destroy()
    return out


class PlacesEditor(Gtk.Box):
    """Where a rule applies: anywhere, only on some networks, or
    everywhere except some."""

    def __init__(self, client: Client | None, places: dict[str, Any] | None, view_places: dict[str, Any] | None) -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.client = client
        places = places or {"mode": "anywhere"}
        self.needs = bool(places.get("needs_networks"))
        self.anywhere = Gtk.RadioButton.new_with_label(None, "Anywhere")
        self.only = Gtk.RadioButton.new_with_label_from_widget(self.anywhere, "Only on these networks")
        self.exceptr = Gtk.RadioButton.new_with_label_from_widget(self.anywhere, "Everywhere except these networks")
        {"only": self.only, "except": self.exceptr}.get(places.get("mode", "anywhere"), self.anywhere).set_active(True)
        for w in (self.anywhere, self.only, self.exceptr):
            self.add(w)
        self.nets = Gtk.FlowBox(selection_mode=Gtk.SelectionMode.NONE, max_children_per_line=3, column_spacing=12, margin_start=24)
        self.add(self.nets)
        self.hold = Gtk.CheckButton(
            label="Hardcore: turning Wi-Fi off or unplugging doesn't end it",
            active=bool(places.get("hold_offline")),
            margin_start=24,
        )
        self.hold.connect("toggled", lambda _w: self._sync())
        self.hold.set_no_show_all(True)
        self.add(self.hold)
        self.checks: dict[str, Gtk.CheckButton] = {}
        row = Gtk.Box(spacing=6, margin_start=24)
        self.add_btn = Gtk.Button(label="Save the network I'm on or near…")
        self.add_btn.connect("clicked", self._save)
        row.add(self.add_btn)
        self.add(row)
        self.note = Gtk.Label(xalign=0, wrap=True, max_width_chars=60, margin_start=24)
        self.note.get_style_context().add_class("dim-label")
        self.add(self.note)
        if self.needs:
            warn = Gtk.Label(xalign=0, wrap=True, max_width_chars=60, margin_start=24)
            warn.set_markup("<b>Pick the networks again.</b> This rule came from a backup without its networks, "
                            "so until you do it applies everywhere.")
            self.add(warn)
        chosen = set(places.get("networks") or [])
        known: dict[str, dict[str, Any]] = {}
        for n in (view_places or {}).get("networks") or []:
            known[n["id"]] = n
        saved = []
        if client is not None:
            try:
                saved = client.list_networks(saved_only=True).get("saved", [])
            except DaemonError:
                saved = []
        for n in saved:
            known[n["id"]] = n
        for nid in chosen:
            known.setdefault(nid, {"id": nid, "label": nid, "kind": "wifi"})
        for n in known.values():
            self._add_check(n, n["id"] in chosen)
        for w in (self.anywhere, self.only, self.exceptr):
            w.connect("toggled", lambda _w: self._sync())
        self._sync()

    def _add_check(self, n: dict[str, Any], on: bool) -> None:
        kind = "Wi-Fi" if n.get("kind") == "wifi" else "wired"
        here = " (here now)" if n.get("here") else ""
        cb = Gtk.CheckButton(label=f"{n.get('label') or n['id']} · {kind}{here}", active=on)
        self.checks[n["id"]] = cb
        self.nets.add(cb)
        cb.show()

    def _save(self, _b: Gtk.Button) -> None:
        if self.client is None:
            return
        n = save_network(self.get_toplevel(), self.client)
        if n:
            if n["id"] in self.checks:
                self.checks[n["id"]].set_active(True)
            else:
                self._add_check(n, True)
            self.nets.show_all()

    def _sync(self) -> None:
        some = not self.anywhere.get_active()
        self.nets.set_sensitive(some)
        self.add_btn.set_sensitive(some and self.client is not None)
        self.hold.set_visible(self.only.get_active())
        if self.only.get_active() and self.hold.get_active():
            self.note.set_text("In force only while the computer is on one of these. Going offline doesn't end it: "
                               "it holds on to the last network until a different one is seen.")
        elif self.only.get_active():
            self.note.set_text("In force only while the computer is on one of these. Turning Wi-Fi off or "
                               "unplugging (no known network) ends it until you're back.")
        elif self.exceptr.get_active():
            self.note.set_text("In force everywhere else, and whenever Stillwater can't tell where the computer is.")
        else:
            self.note.set_text("")

    def result(self) -> dict[str, Any] | None:
        if self.anywhere.get_active():
            return None
        ids = sorted(i for i, cb in self.checks.items() if cb.get_active())
        mode = "only" if self.only.get_active() else "except"
        extra = {"hold_offline": True} if mode == "only" and self.hold.get_active() else {}
        if not ids:
            if self.needs:
                return {"mode": mode, "needs_networks": True, **extra}
            raise ValueError("pick at least one network for “Where”, or choose Anywhere")
        return {"mode": mode, "networks": ids, **extra}


class TimePicker(Gtk.ComboBoxText):
    """A time of day in the clock style from Settings: pick one from the
    list (every half hour) or type any time ("11:59 PM", "21:30", "9pm")."""

    def __init__(self, minutes: int) -> None:
        super().__init__(has_entry=True)
        for m in range(0, 1440, 30):
            self.append_text(model.fmt_hm(m))
        entry = self.get_child()
        entry.set_width_chars(8)
        entry.connect("changed", lambda _e: self._check())
        # Show how a typed time was understood ("5" becomes "5:00 AM").
        entry.connect("focus-out-event", lambda _e, _ev: self._tidy())
        entry.connect("activate", lambda _e: self._tidy())
        self.set_minutes(minutes)

    def _tidy(self) -> bool:
        m = model.parse_time_text(self.get_child().get_text())
        if m is not None:
            self.get_child().set_text(model.fmt_hm(m))
        return False

    def _check(self) -> None:
        ok = model.parse_time_text(self.get_child().get_text()) is not None
        ctx = self.get_child().get_style_context()
        (ctx.remove_class if ok else ctx.add_class)("error")

    def set_minutes(self, minutes: int) -> None:
        self.get_child().set_text(model.fmt_hm(minutes))

    def get_minutes(self) -> int:
        text = self.get_child().get_text()
        m = model.parse_time_text(text)
        if m is None:
            raise ValueError(f"“{text}” isn't a time; write it like {model.fmt_hm(21 * 60 + 30)}")
        return m


class WeekEditor(Gtk.Grid):
    """Time slots for each day of the week; several per day."""

    def __init__(self, schedule: dict[str, Any] | None) -> None:
        super().__init__(column_spacing=10, row_spacing=6)
        self.slots: dict[str, Gtk.Box] = {}
        self.empty: dict[str, Gtk.Label] = {}
        for n, d in enumerate(model.days_in_order()):
            day = Gtk.Label(xalign=0, yalign=0, margin_top=6, width_chars=4)
            day.set_markup(f"<b>{d.title()}</b>")
            self.attach(day, 0, n, 1, 1)
            col = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4, hexpand=True)
            empty = Gtk.Label(label="Not in force", xalign=0, margin_top=6)
            empty.get_style_context().add_class("dim-label")
            empty.set_no_show_all(True)
            col.add(empty)
            self.empty[d] = empty
            self.slots[d] = col
            self.attach(col, 1, n, 1, 1)
            btns = Gtk.Box(spacing=4, valign=Gtk.Align.START)
            add = Gtk.Button(label="Add time", tooltip_text=f"Add a time slot on {model.DAY_NAMES[d]}")
            add.connect("clicked", lambda _b, d=d: self._add_default(d))
            btns.add(add)
            copy = Gtk.MenuButton(label="Copy to", tooltip_text=f"Give other days the same slots as {model.DAY_NAMES[d]}")
            menu = Gtk.Menu()
            for text, targets in (
                ("Every other day", [x for x in model.DAYS if x != d]),
                ("Weekdays (Mon–Fri)", [x for x in model.DAYS[:5] if x != d]),
                ("Weekend (Sat–Sun)", [x for x in model.DAYS[5:] if x != d]),
            ):
                mi = Gtk.MenuItem(label=text)
                mi.connect("activate", lambda _m, d=d, t=targets: self._copy(d, t))
                menu.append(mi)
            menu.show_all()
            copy.set_popup(menu)
            btns.add(copy)
            self.attach(btns, 2, n, 1, 1)
        sched = schedule or {}
        loaded = False
        if sched.get("type") == "weekly":
            for d in model.DAYS:
                for r in sched.get(d) or []:
                    try:
                        a, b = model.range_minutes(r)
                    except ValueError:
                        continue
                    self.add_slot(d, a, b)
                    loaded = True
        if not loaded and sched.get("type") != "weekly":
            for d in model.DAYS[:5]:
                self.add_slot(d, 9 * 60, 17 * 60)
        for d in model.DAYS:
            self._update_empty(d)

    def _add_default(self, d: str) -> None:
        have = self.get_slots().get(d, [])
        start = have[-1][1] % 1440 if have else 9 * 60
        self.add_slot(d, start, min(start + 60, 1440))
        self._update_empty(d)

    def add_slot(self, d: str, start: int, end: int) -> None:
        row = Gtk.Box(spacing=6)
        a, b = TimePicker(start), TimePicker(end)
        row.pickers = (a, b)  # type: ignore[attr-defined]
        row.add(a)
        row.add(Gtk.Label(label="to"))
        row.add(b)
        rm = Gtk.Button.new_from_icon_name("window-close-symbolic", Gtk.IconSize.BUTTON)
        rm.set_relief(Gtk.ReliefStyle.NONE)
        rm.set_tooltip_text("Remove this time slot")
        rm.connect("clicked", lambda _b: (row.destroy(), self._update_empty(d)))
        row.add(rm)
        self.slots[d].add(row)
        row.show_all()

    def _rows(self, d: str) -> list[Gtk.Box]:
        return [r for r in self.slots[d].get_children() if hasattr(r, "pickers")]

    def _update_empty(self, d: str) -> None:
        self.empty[d].set_visible(not self._rows(d))

    def _copy(self, src: str, targets: list[str]) -> None:
        slots = self.get_slots().get(src, [])
        for d in targets:
            for r in self._rows(d):
                r.destroy()
            for a, b in slots:
                self.add_slot(d, a, b)
            self._update_empty(d)

    def get_slots(self) -> dict[str, list[tuple[int, int]]]:
        return {d: [(r.pickers[0].get_minutes(), r.pickers[1].get_minutes()) for r in self._rows(d)] for d in model.DAYS}  # type: ignore[attr-defined]

    def schedule(self, dates: dict[str, list[tuple[int, int]]] | None = None) -> dict[str, Any]:
        return model.weekly_slots(self.get_slots(), dates)


class DatesEditor(Gtk.Box):
    """Calendar dates that differ from the weekly routine: a day off, or
    a day with its own time slots (also one-off dates)."""

    def __init__(self, schedule: dict[str, Any] | None, off_label: str = "Day off: not blocked") -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.off_label = off_label
        self.rows = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        self.add(self.rows)
        add = Gtk.Button(label="Add a date…", halign=Gtk.Align.START)
        add.connect("clicked", lambda _b: self._pick_new())
        self.add(add)
        today = datetime.now().date().isoformat()
        for day, ranges in sorted(((schedule or {}).get("dates") or {}).items()):
            slots = []
            for r in ranges:
                try:
                    slots.append(model.range_minutes(r))
                except ValueError:
                    continue
            self.add_date(day, slots, past=day < today)

    def _pick_new(self) -> None:
        d = Gtk.Dialog(title="Add a date", transient_for=self.get_toplevel(), modal=True)
        d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Add", Gtk.ResponseType.OK)
        cal = Gtk.Calendar(margin=10)
        d.get_content_area().add(cal)
        d.show_all()
        if d.run() == Gtk.ResponseType.OK:
            y, m, day = cal.get_date()
            iso = f"{y:04d}-{m + 1:02d}-{day:02d}"
            if iso < datetime.now().date().isoformat():
                message(d, "That date has passed", "Pick today or a later date.")
            elif iso in self.dates():
                message(d, "That date is already listed")
            else:
                self.add_date(iso, [])
        d.destroy()

    def add_date(self, day: str, slots: list[tuple[int, int]], past: bool = False) -> None:
        row = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        row.day = day  # type: ignore[attr-defined]
        head = Gtk.Box(spacing=8)
        lab = Gtk.Label(xalign=0, width_chars=16)
        lab.set_markup(f"<b>{GLib.markup_escape_text(model.fmt_date(day))}</b>" + (" (past)" if past else ""))
        head.add(lab)
        mode = Gtk.ComboBoxText()
        mode.append("off", self.off_label)
        mode.append("times", "Its own times:")
        mode.set_active_id("times" if slots else "off")
        head.add(mode)
        add = Gtk.Button(label="Add time")
        head.add(add)
        rm = Gtk.Button.new_from_icon_name("window-close-symbolic", Gtk.IconSize.BUTTON)
        rm.set_relief(Gtk.ReliefStyle.NONE)
        rm.set_tooltip_text("Remove this date (the routine applies again)")
        rm.connect("clicked", lambda _b: row.destroy())
        head.add(rm)
        row.add(head)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4, margin_start=24)
        row.add(box)
        row.mode, row.box = mode, box  # type: ignore[attr-defined]

        def add_slot(a: int, b: int) -> None:
            self.add_date_slot(row, a, b)

        def changed(_w: Any = None) -> None:
            times = mode.get_active_id() == "times"
            box.set_visible(times)
            add.set_visible(times)
            if times and not box.get_children():
                add_slot(9 * 60, 17 * 60)

        add.connect("clicked", lambda _b: add_slot(9 * 60, 17 * 60))
        for a, b in slots:
            add_slot(a, b)
        mode.connect("changed", changed)
        self.rows.add(row)
        row.show_all()
        # Shown or hidden by the choice only, not by the dialog's show_all.
        add.set_no_show_all(True)
        box.set_no_show_all(True)
        changed()

    def add_date_slot(self, row: Any, a: int, b: int) -> None:
        r = Gtk.Box(spacing=6)
        p1, p2 = TimePicker(a), TimePicker(b)
        r.pickers = (p1, p2)  # type: ignore[attr-defined]
        for w in (p1, Gtk.Label(label="to"), p2):
            r.add(w)
        x = Gtk.Button.new_from_icon_name("window-close-symbolic", Gtk.IconSize.BUTTON)
        x.set_relief(Gtk.ReliefStyle.NONE)
        x.connect("clicked", lambda _b: r.destroy())
        r.add(x)
        row.box.add(r)  # type: ignore[attr-defined]
        r.show_all()

    def row_for(self, day: str) -> Any:
        return next((r for r in self.rows.get_children() if r.day == day), None)  # type: ignore[attr-defined]

    def dates(self) -> dict[str, list[tuple[int, int]]]:
        out: dict[str, list[tuple[int, int]]] = {}
        for row in self.rows.get_children():
            if row.mode.get_active_id() == "off":  # type: ignore[attr-defined]
                out[row.day] = []  # type: ignore[attr-defined]
            else:
                slots = [(r.pickers[0].get_minutes(), r.pickers[1].get_minutes()) for r in row.box.get_children()]  # type: ignore[attr-defined]
                if not slots:
                    raise ValueError(f"{model.fmt_date(row.day)}: add a time, or choose “{self.off_label}”")  # type: ignore[attr-defined]
                out[row.day] = slots  # type: ignore[attr-defined]
        return out


class AllowanceTimes(Gtk.Box):
    """When the allowance applies: during all of the rule's times, only in
    some of its time slots (ticked), or at other times of your own."""

    def __init__(self, during: dict[str, Any] | None) -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=6, margin_start=24)
        self.all = Gtk.RadioButton.new_with_label(None, "in all of the rule's times")
        self.some = Gtk.RadioButton.new_with_label_from_widget(self.all, "only in these time slots:")
        self.other = Gtk.RadioButton.new_with_label_from_widget(self.all, "only at these times:")
        self.checks = Gtk.FlowBox(selection_mode=Gtk.SelectionMode.NONE, max_children_per_line=3, column_spacing=12, margin_start=24)
        self.custom = WeekEditor({"type": "weekly", **(during or {})} if during else {"type": "weekly"})
        self.custom.set_margin_start(24)
        self.custom_dates = DatesEditor(during or {}, off_label="No allowance that day: blocked")
        self.custom_dates.set_margin_start(24)
        self.none_note = Gtk.Label(label="(The rule has no time slots yet: set them under When, or use “only at these times”.)", xalign=0, margin_start=24)
        self.none_note.get_style_context().add_class("dim-label")
        for w in (self.all, self.some, self.checks, self.none_note, self.other, self.custom, self.custom_dates):
            self.add(w)
        self.boxes: dict[tuple[str, str], Gtk.CheckButton] = {}
        self._slot_key: tuple[Any, ...] = ()
        self._wanted = during
        self._loaded = False
        self._renamed: dict[tuple[str, str], tuple[str, str]] = {}
        for w in (self.all, self.some, self.other):
            w.connect("toggled", lambda _w: self._sync())
        if during:
            self.other.set_active(True)  # until the slots are known (refresh)
        self._sync()

    def refresh(self, slots: dict[str, list[str]]) -> None:
        """The rule's own time slots now: weekday or ISO date -> ranges."""
        key = tuple(sorted((d, tuple(r)) for d, r in slots.items()))
        if key == self._slot_key:
            return
        self._slot_key = key
        ticked = {self._renamed.get(k, k) for k, cb in self.boxes.items() if cb.get_active()}
        self._renamed = {}
        # A slot retimed in the form (one range of a day replaced by
        # another) keeps its tick.
        old = {k for k in self.boxes}
        new = {(d, r) for d, rs in slots.items() for r in rs}
        for d in {k[0] for k in old | new}:
            gone = [k for k in old - new if k[0] == d]
            came = [k for k in new - old if k[0] == d]
            if len(gone) == 1 and len(came) == 1 and gone[0] in ticked:
                ticked.add(came[0])
        for c in self.checks.get_children():
            c.destroy()
        self.boxes = {}
        if not self._loaded and self._wanted:
            ticked, fits = self._ticks_for(self._wanted, slots)
            if fits:
                self.some.set_active(True)
        self._loaded = True
        order = model.days_in_order()
        for d in sorted(slots, key=lambda d: (len(d) > 3, order.index(d) if d in order else 0, d)):
            for r in slots[d]:
                name = (d.title() if len(d) == 3 else model.fmt_date(d)) + " " + model.fmt_range(r)
                cb = Gtk.CheckButton(label=name, active=(d, r) in ticked)
                self.boxes[(d, r)] = cb
                self.checks.add(cb)
        self.checks.show_all()
        self._sync()

    def renamed(self, old: tuple[str, str], new: tuple[str, str]) -> None:
        """A time slot's times changed: keep its tick."""
        self._renamed[old] = new

    @staticmethod
    def _ticks_for(during: dict[str, Any], slots: dict[str, list[str]]) -> tuple[set[tuple[str, str]], bool]:
        """Which slots `during` amounts to, and whether it is exactly that."""
        ticked: set[tuple[str, str]] = set()
        for d, ranges in slots.items():
            src = (during.get("dates") or {}).get(d) if len(d) > 3 else during.get(d)
            for r in ranges:
                if src and r in src:
                    ticked.add((d, r))
        rebuilt = AllowanceTimes._during_from(ticked, slots)
        same = all(sorted(rebuilt.get(d) or []) == sorted(during.get(d) or []) for d in model.DAYS)
        same = same and (rebuilt.get("dates") or {}) == {k: v for k, v in (during.get("dates") or {}).items() if k in slots}
        # Dates of its own that aren't among the rule's slots can't be shown
        # as ticks: keep "only at these times", so nothing is lost.
        same = same and all(k in slots for k in (during.get("dates") or {}))
        return ticked, same

    @staticmethod
    def _during_from(ticked: set[tuple[str, str]], slots: dict[str, list[str]]) -> dict[str, Any]:
        out: dict[str, Any] = {d: [] for d in model.DAYS}
        dates: dict[str, list[str]] = {}
        for d, ranges in slots.items():
            chosen = [r for r in ranges if (d, r) in ticked]
            if len(d) > 3:
                dates[d] = chosen  # empty: no allowance that day
            else:
                out[d] = chosen
        if dates:
            out["dates"] = dates
        return out

    def _sync(self) -> None:
        self.checks.set_visible(self.some.get_active())
        self.none_note.set_visible(self.some.get_active() and not self.boxes)
        for w in (self.custom, self.custom_dates):
            w.set_visible(self.other.get_active())
            if self.other.get_active():
                model.reveal(w)

    def result(self) -> dict[str, Any] | None:
        if self.all.get_active():
            return None
        if self.some.get_active():
            slots = {d: [r for (dd, r) in self.boxes if dd == d] for d, _r in self.boxes}
            ticked = {k for k, cb in self.boxes.items() if cb.get_active()}
            if not ticked:
                raise ValueError("tick at least one time slot for the allowance, or choose “in all of the rule's times”")
            return self._during_from(ticked, slots)
        sched = self.custom.schedule(self.custom_dates.dates())
        sched.pop("type", None)
        return sched


class ReentryBox(Gtk.Box):
    """Waits between entries: "Prevent re-entry for X from the last entry",
    and optionally "each re-entry adds Y to the wait" until the day or the
    current time slot is over."""

    def __init__(self, reentry: dict[str, Any] | None) -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=6, margin_start=24)
        r = reentry or {}
        self.on = Gtk.CheckButton(label="Prevent re-entry for", active=bool(reentry))
        n, unit = model.split_secs(int(r.get("wait_secs", 1800)), ("sec", "min", "hours", "days"))
        self.wait = Gtk.SpinButton.new_with_range(1, model.MAX_PROMPT_WAIT_SECS, 1)
        self.wait.set_value(n)
        self.wait_unit = Gtk.ComboBoxText()
        for u in ("sec", "min", "hours", "days"):
            self.wait_unit.append(u, model.SECS_UNIT_NAMES[u])
        self.wait_unit.set_active_id(unit)
        row1 = Gtk.Box(spacing=6)
        for w in (self.on, self.wait, self.wait_unit, Gtk.Label(label="from the last entry")):
            row1.add(w)
        self.add(row1)
        self.add_on = Gtk.CheckButton(label="Until", active=bool(r.get("add_secs")))
        self.reset = Gtk.ComboBoxText()
        self.reset.append("day", "the day is")
        self.reset.append("slots", "these time slots are")
        self.reset.set_active_id(r.get("reset", "day"))
        n2, unit2 = model.split_secs(int(r.get("add_secs") or 900), ("sec", "min", "hours"))
        self.add_n = Gtk.SpinButton.new_with_range(1, 86400, 1)
        self.add_n.set_value(n2)
        self.add_unit = Gtk.ComboBoxText()
        for u in ("sec", "min", "hours"):
            self.add_unit.append(u, model.SECS_UNIT_NAMES[u])
        self.add_unit.set_active_id(unit2)
        row2 = Gtk.Box(spacing=6, margin_start=24)
        for w in (self.add_on, self.reset, Gtk.Label(label="finished, each re-entry adds"), self.add_n, self.add_unit,
                  Gtk.Label(label="to the wait")):
            row2.add(w)
        self.add(row2)
        self.row2 = row2
        hint = Gtk.Label(
            label="The wait between entries. An entry is: with a gentle prompt, each visit (the wait starts when it ends); "
            "without one, a stretch of use (it ends after a minute without using it); with Rotate, each allowed turn. "
            "With +Y, the waits grow: X, X+Y, X+2Y…",
            xalign=0, wrap=True, max_width_chars=60, margin_start=24,
        )
        hint.get_style_context().add_class("dim-label")
        self.add(hint)
        for w in (self.on, self.add_on):
            w.connect("toggled", lambda _w: self._sync())
        self._sync()

    def _sync(self) -> None:
        on = self.on.get_active()
        for w in (self.wait, self.wait_unit):
            w.set_sensitive(on)
        self.row2.set_sensitive(on)
        for w in (self.reset, self.add_n, self.add_unit):
            w.set_sensitive(on and self.add_on.get_active())

    def result(self) -> dict[str, Any] | None:
        if not self.on.get_active():
            return None
        wait = model.join_secs(int(self.wait.get_value()), self.wait_unit.get_active_id() or "min")
        if not 1 <= wait <= model.MAX_PROMPT_WAIT_SECS:
            raise ValueError("the re-entry wait can be at most 7 days")
        out: dict[str, Any] = {"wait_secs": wait, "add_secs": 0, "reset": self.reset.get_active_id() or "day"}
        if self.add_on.get_active():
            add = model.join_secs(int(self.add_n.get_value()), self.add_unit.get_active_id() or "min")
            if add > 86400:
                raise ValueError("each re-entry can add at most 24 hours")
            out["add_secs"] = add
        return out


class ReenableBox(Gtk.Box):
    """"If I switch this rule off, turn it back on" at set times."""

    def __init__(self, reenable: dict[str, Any] | None) -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        r = reenable or {"days": list(range(7)), "times": [0]}
        self.on = Gtk.CheckButton(label="If I switch this rule off, turn it back on", active=bool(reenable))
        self.add(self.on)
        self.body = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6, margin_start=24)
        days_box = Gtk.Box(spacing=0)
        days_box.get_style_context().add_class("linked")
        self.days = [Gtk.ToggleButton(label=d[:2].title(), active=n in r["days"]) for n, d in enumerate(model.DAYS)]
        for d in model.days_in_order():
            days_box.add(self.days[model.DAYS.index(d)])
        row = Gtk.Box(spacing=6)
        row.add(Gtk.Label(label="on"))
        row.add(days_box)
        row.add(Gtk.Label(label="at"))
        self.times = Gtk.Box(spacing=6)
        row.add(self.times)
        more = Gtk.Button(label="Add a time")
        more.connect("clicked", lambda _b: self._add_time(12 * 60))
        row.add(more)
        self.body.add(row)
        self.note = Gtk.Label(label="Rules that start themselves (Autostart) are off between runs, so this isn't for them.",
                              xalign=0, wrap=True, max_width_chars=60)
        self.note.get_style_context().add_class("dim-label")
        self.body.add(self.note)
        self.add(self.body)
        for t in r["times"]:
            self._add_time(int(t))
        self.on.connect("toggled", lambda _w: self.body.set_sensitive(self.on.get_active()))
        self.body.set_sensitive(self.on.get_active())

    def _add_time(self, minutes: int) -> None:
        box = Gtk.Box(spacing=2)
        p = TimePicker(minutes)
        box.picker = p  # type: ignore[attr-defined]
        box.add(p)
        x = Gtk.Button.new_from_icon_name("window-close-symbolic", Gtk.IconSize.BUTTON)
        x.set_relief(Gtk.ReliefStyle.NONE)
        x.connect("clicked", lambda _b: box.destroy() if len(self.times.get_children()) > 1 else None)
        box.add(x)
        self.times.add(box)
        box.show_all()

    def result(self) -> dict[str, Any] | None:
        if not self.on.get_active():
            return None
        days = [n for n, b in enumerate(self.days) if b.get_active()]
        if not days:
            raise ValueError("pick at least one day to turn the rule back on")
        times = sorted({b.picker.get_minutes() for b in self.times.get_children()})  # type: ignore[attr-defined]
        return {"days": days, "times": times}


class ItemEditor(Gtk.Dialog):
    """Create or edit a block. `result()` gives the item to send."""

    def __init__(
        self,
        parent: Gtk.Window | None,
        item: dict[str, Any] | None = None,
        presets: list[str] | None = None,
        client: Client | None = None,
        view: dict[str, Any] | None = None,
        others: list[dict[str, Any]] | None = None,
    ) -> None:
        # A template fills in a new rule: new rules have no id yet.
        self.is_new = not (item or {}).get("id")
        super().__init__(title="New rule" if self.is_new else "Edit rule", transient_for=parent, modal=True)
        if item:
            item = model.fold_cooldown(item)  # its old "wait after a visit" is a re-entry wait now
        self.set_default_size(560, 640)
        self.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Save", Gtk.ResponseType.OK)
        self.item = item
        self.others = [o for o in (others or []) if not item or o.get("id") != item.get("id")]
        area = self.get_content_area()
        # Top right: the week view, live, with this rule among the others.
        top = Gtk.Box(spacing=6, margin_start=16, margin_end=16, margin_top=8)
        top.pack_start(Gtk.Label(label=""), True, True, 0)
        self.preview_btn = Gtk.ToggleButton(label="Week view")
        self.preview_btn.set_image(Gtk.Image.new_from_icon_name("x-office-calendar-symbolic", Gtk.IconSize.BUTTON))
        self.preview_btn.set_always_show_image(True)
        self.preview_btn.set_tooltip_text("See, as you edit, how this rule fits the week with your other rules")
        self.preview_btn.connect("toggled", lambda _b: self._toggle_preview())
        top.pack_end(self.preview_btn, False, False, 0)
        area.pack_start(top, False, False, 0)
        body = Gtk.Box(spacing=0)
        area.pack_start(body, True, True, 0)
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER, vexpand=True, hexpand=True)
        body.pack_start(scroll, True, True, 0)
        from .week import WeekView

        self.preview = WeekView()
        self.preview.set_editable(self)
        pscroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER, min_content_width=600)
        pscroll.add(self.preview)
        self.preview.set_margin_start(12)
        self.preview.set_margin_end(12)
        self.preview_box = Gtk.Box(spacing=0)
        self.preview_box.pack_start(Gtk.Separator(orientation=Gtk.Orientation.VERTICAL), False, False, 0)
        self.preview_box.pack_start(pscroll, True, True, 0)
        self.preview_box.set_no_show_all(True)
        body.pack_start(self.preview_box, True, True, 0)
        self._preview_key = ""
        g = Gtk.Grid(column_spacing=12, row_spacing=10, margin=16)
        scroll.add(g)
        row = 0

        def label(text: str) -> Gtk.Label:
            lab = Gtk.Label(label=text, xalign=1, yalign=0)
            lab.get_style_context().add_class("dim-label")
            return lab

        def gap() -> None:
            # A clear break between groups of settings.
            nonlocal row
            g.attach(Gtk.Separator(margin_top=10, margin_bottom=10), 0, row, 2, 1)
            row += 1

        self.name = Gtk.Entry(hexpand=True, text=(item or {}).get("name", ""))
        g.attach(label("Name"), 0, row, 1, 1)
        g.attach(self.name, 1, row, 1, 1)
        row += 1

        self.focus = Gtk.CheckButton(label="Monk mode: block every website except those listed")
        self.focus.set_active((item or {}).get("kind") == "focus")
        g.attach(self.focus, 1, row, 1, 1)
        row += 1
        self.monk_apps = Gtk.CheckButton(
            label="…and minimise every app except the apps listed (the desktop, panel and browsers are left alone)*",
            active=bool((item or {}).get("monk_apps")),
        )
        self.monk_apps.set_no_show_all(True)
        g.attach(self.monk_apps, 1, row, 1, 1)
        row += 1
        self.monk_note = Gtk.Label(xalign=0, wrap=True, max_width_chars=60, margin_start=24)
        self.monk_note.set_markup("* <b>(not working with terminal program detection)</b>: it sees the terminal window, "
                                  "not the program inside it. We may find a way around this later.")
        self.monk_note.get_style_context().add_class("dim-label")
        self.monk_note.set_no_show_all(True)
        g.attach(self.monk_note, 1, row, 1, 1)
        row += 1

        self.targets = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, monospace=True, top_margin=6, bottom_margin=6, left_margin=6)
        if item:
            self.targets.get_buffer().set_text(model.join_targets(item, allowlist=item.get("kind") == "focus"))
        tf = Gtk.Frame()
        ts = Gtk.ScrolledWindow(min_content_height=150)
        ts.add(self.targets)
        tf.add(ts)
        gap()
        g.attach(label("Block these"), 0, row, 1, 1)
        tbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        tbox.add(tf)
        hint = Gtk.Label(
            label="One per line, for example:\n"
            "• reddit.com — a whole site\n"
            "• youtube.com/shorts — part of a site\n"
            "• *.example.com — every subdomain\n"
            "• kw:casino — a word in the address or page title\n"
            "• yt:@channel — a YouTube channel\n"
            "• yt+:@channel — only these YouTube channels\n"
            "• preset:NAME — a ready-made list: " + ", ".join(presets or ["social"]) + "\n"
            "• exe:steam — a program (by name)\n"
            "• exe:claude — a program in a terminal too (e.g. Claude Code)\n"
            "• flatpak:com.discordapp.Discord — a Flatpak app\n"
            "• class:Slack — windows of a class\n"
            "• title:Netflix — windows with that in their title",
            xalign=0,
            wrap=True,
            max_width_chars=60,
            selectable=True,
        )
        hint.get_style_context().add_class("dim-label")
        tbox.add(hint)
        brow = Gtk.Box(spacing=6)
        for text, cb in (("Add apps…", self._pick_apps), ("Browse for a program…", self._browse_program),
                         ("Import a list…", self._import), ("Export list…", self._export)):
            b = Gtk.Button(label=text)
            b.connect("clicked", cb)
            brow.add(b)
        tbox.add(brow)
        g.attach(tbox, 1, row, 1, 1)
        row += 1

        # Exceptions (blockers only; Monk mode's list above is an allowlist).
        self.exceptions = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, monospace=True, top_margin=6, bottom_margin=6, left_margin=6)
        if item:
            self.exceptions.get_buffer().set_text(model.exceptions_text(item))
        ef = Gtk.Frame()
        es = Gtk.ScrolledWindow(min_content_height=60)
        es.add(self.exceptions)
        ef.add(es)
        self.exc_label = label("Except")
        self.exc_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        self.exc_box.add(ef)
        eh = Gtk.Label(label="Still allowed although they match the list above, e.g. youtube.com/feed/subscriptions", xalign=0, wrap=True, max_width_chars=60)
        eh.get_style_context().add_class("dim-label")
        self.exc_box.add(eh)
        g.attach(self.exc_label, 0, row, 1, 1)
        g.attach(self.exc_box, 1, row, 1, 1)
        row += 1
        self.focus.connect("toggled", lambda _w: self._kind_changed())

        # What happens when something is blocked.
        self.web_action = Gtk.ComboBoxText()
        self.web_action.append("redirect", "Show the block page instead (strictest)")
        self.web_action.append("overlay", "Cover the page, keep the tab as it is")
        self.web_action.set_active_id((item or {}).get("web_action", "redirect"))
        self.app_action = Gtk.ComboBoxText()
        self.app_action.append("auto", "Close them (minimise title matches)")
        self.app_action.append("close", "Always close them")
        self.app_action.append("minimize", "Minimise their windows*")
        self.app_action.set_active_id((item or {}).get("app_action", "auto"))
        act = Gtk.Grid(column_spacing=8, row_spacing=6)
        act.attach(Gtk.Label(label="Websites:", xalign=0), 0, 0, 1, 1)
        act.attach(self.web_action, 1, 0, 1, 1)
        act.attach(Gtk.Label(label="Apps:", xalign=0), 0, 1, 1, 1)
        act.attach(self.app_action, 1, 1, 1, 1)
        gap()
        anote = Gtk.Label(xalign=0, wrap=True, max_width_chars=60)
        anote.set_markup("* Minimising is <b>(not working with terminal program detection)</b>: a program in a terminal "
                         "has no window of its own. We may find a way around this later.")
        anote.get_style_context().add_class("dim-label")
        act.attach(anote, 0, 2, 2, 1)
        # Programs in a terminal (Claude Code, Codex…): by default they keep
        # running and their terminal window is kept out of reach.
        self.close_term = Gtk.CheckButton(label="Close out of a terminal program if it hits a limit",
                                          active=bool((item or {}).get("close_terminal_programs")))
        act.attach(self.close_term, 0, 3, 2, 1)
        tnote = Gtk.Label(xalign=0, wrap=True, max_width_chars=60, margin_start=24)
        tnote.set_markup(
            "Off: a blocked terminal program keeps running in the background and its terminal window is kept out of "
            "reach, so no work in it is cut off.\n"
            "<b>Can be dangerous if you're running something sensitive that needs to be blocked.</b>\n"
            "Only check this if you know what you're doing and are sure."
        )
        tnote.get_style_context().add_class("dim-label")
        act.attach(tnote, 0, 4, 2, 1)
        g.attach(label("When blocked"), 0, row, 1, 1)
        g.attach(act, 1, row, 1, 1)
        row += 1

        # Schedule
        sched = (item or {}).get("schedule", {"type": "always"})
        self.always = Gtk.RadioButton.new_with_label(None, "Always")
        self.weekly = Gtk.RadioButton.new_with_label_from_widget(self.always, "Only at these times:")
        self.week = WeekEditor(sched)
        self.week.set_margin_start(24)
        if sched.get("type") == "weekly":
            self.weekly.set_active(True)
        sbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        sbox.add(self.always)
        sbox.add(self.weekly)
        sbox.add(self.week)
        dl = Gtk.Label(xalign=0, margin_start=24, margin_top=6)
        dl.set_markup("<b>Exceptions on dates</b> (holidays off, a different day, or one-off dates)")
        sbox.add(dl)
        self.dates = DatesEditor(sched)
        self.dates.set_margin_start(24)
        sbox.add(self.dates)
        wh = Gtk.Label(
            label="A slot that ends earlier than it starts runs past midnight into the next day. A day with no slots isn't blocked. "
            "On a listed date, its own setting replaces the routine for that day.",
            xalign=0, wrap=True, max_width_chars=60, margin_start=24,
        )
        wh.get_style_context().add_class("dim-label")
        sbox.add(wh)
        def weekly_on(on: bool) -> None:
            for w in (self.week, wh, dl, self.dates):
                w.set_sensitive(on)

        self.weekly.connect("toggled", lambda w: weekly_on(w.get_active()))
        weekly_on(self.weekly.get_active())
        self._cycle = sched if sched.get("type") == "cycle" else None
        if self._cycle:
            sbox.set_sensitive(False)
            sbox.add(Gtk.Label(label=model.schedule_text(item or {}), xalign=0))
        gap()
        g.attach(label("When (intervals)"), 0, row, 1, 1)
        g.attach(sbox, 1, row, 1, 1)
        row += 1

        # Where
        self.places = PlacesEditor(client, (item or {}).get("places"), (view or {}).get("places"))
        gap()
        g.attach(label("Where"), 0, row, 1, 1)
        g.attach(self.places, 1, row, 1, 1)
        row += 1

        # Allowance
        allow = (item or {}).get("allowance", {"type": "none"})
        self.a_none = Gtk.RadioButton.new_with_label(None, "Blocked the whole time")
        self.a_unlimited = Gtk.RadioButton.new_with_label_from_widget(self.a_none, "Allowed (no time limit; add a prompt below to pause before each visit)")
        self.a_daily = Gtk.RadioButton.new_with_label_from_widget(self.a_none, "Allow")
        amount, unit = model.split_minutes(allow.get("minutes", 30))
        # Wide enough for any valid allowance; impossible ones are refused
        # on Save with a reason, never cut down quietly.
        self.daily_min = Gtk.SpinButton.new_with_range(1, model.PERIOD_MINUTES["month"], 1)
        self.daily_min.set_value(amount)
        self.daily_unit = Gtk.ComboBoxText()
        self.daily_unit.append("min", "minutes")
        self.daily_unit.append("hours", "hours")
        self.daily_unit.set_active_id(unit)
        self.daily_period = Gtk.ComboBoxText()
        for k, t in (("day", "a day"), ("week", "a week"), ("month", "a month")):
            self.daily_period.append(k, t)
        rolls = [1, 2, 3, 4, 6, 8, 12, 24]
        if allow.get("type") == "rolling" and int(allow.get("hours", 0)) not in rolls:
            rolls.append(int(allow["hours"]))
        for h in rolls:
            self.daily_period.append(f"roll:{h}", f"in any {h} hour{'s' if h > 1 else ''}")
        self.daily_period.set_active_id(f"roll:{allow['hours']}" if allow.get("type") == "rolling" else allow.get("period", "day"))
        self.a_rot = Gtk.RadioButton.new_with_label_from_widget(self.a_none, "Rotate:")
        self.rot_on = Gtk.SpinButton.new_with_range(1, 1440, 5)
        self.rot_on.set_value(allow.get("allowed_minutes", 10))
        self.rot_off = Gtk.SpinButton.new_with_range(1, 1440, 5)
        self.rot_off.set_value(allow.get("blocked_minutes", 50))
        {"daily": self.a_daily, "rolling": self.a_daily, "rotate": self.a_rot, "unlimited": self.a_unlimited}.get(allow["type"], self.a_none).set_active(True)
        abox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        abox.add(self.a_none)
        abox.add(self.a_unlimited)
        r1 = Gtk.Box(spacing=6)
        for w in (self.a_daily, self.daily_min, self.daily_unit, self.daily_period, Gtk.Label(label="then block")):
            r1.add(w)
        abox.add(r1)
        r2 = Gtk.Box(spacing=6)
        for w in (self.a_rot, self.rot_on, Gtk.Label(label="min allowed, then"), self.rot_off, Gtk.Label(label="min blocked")):
            r2.add(w)
        abox.add(r2)
        self.a_times = AllowanceTimes((item or {}).get("allowance_during"))
        self.a_times.set_no_show_all(True)
        abox.add(self.a_times)
        self.reentry = ReentryBox((item or {}).get("reentry"))
        self.reentry.set_no_show_all(True)
        abox.add(self.reentry)
        self._abox = abox
        self._a_rows = {"unlimited": self.a_unlimited, "daily": r1, "rotate": r2}
        for w in (self.a_none, self.a_unlimited, self.a_daily, self.a_rot):
            w.connect("toggled", lambda _w: self._allowance_times_visible())
        gap()
        g.attach(label("Allowance"), 0, row, 1, 1)
        g.attach(abox, 1, row, 1, 1)
        row += 1

        # Gentle prompt (only in front of an allowance)
        pr = (item or {}).get("prompt")
        self.p_on = Gtk.CheckButton(label="Ask before letting me in (gentle prompt)")
        self.p_on.set_active(bool(pr))
        pr = pr or {"wait_secs": 15, "ask_intent": True, "max_minutes": 15, "per_day": 0, "cooldown_secs": 0}

        def amount(secs: int, units: tuple[str, ...], hi: int = model.MAX_PROMPT_WAIT_SECS) -> tuple[Gtk.SpinButton, Gtk.ComboBoxText]:
            n, unit = model.split_secs(int(secs), units)
            spin = Gtk.SpinButton.new_with_range(0, hi, 1)
            spin.set_value(n)
            combo = Gtk.ComboBoxText()
            for u in units:
                combo.append(u, model.SECS_UNIT_NAMES[u])
            combo.set_active_id(unit)
            return spin, combo

        self.p_wait, self.p_wait_unit = amount(pr.get("wait_secs", 15), ("sec", "min", "hours", "days"))
        self.p_max, self.p_max_unit = amount(int(pr.get("max_minutes", 15)) * 60, ("min", "hours"), 1440)
        self.p_max.set_range(1, 1440)
        self.p_day = Gtk.SpinButton.new_with_range(0, 10000, 1)
        self.p_day.set_value(pr.get("per_day", 0))
        self.p_intent = Gtk.CheckButton(label="Ask what I'm there to do (shown on screen while I'm in)")
        self.p_intent.set_active(pr.get("ask_intent", True))
        pbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        pbox.add(self.p_on)
        self.p_details = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6, margin_start=24)
        for widgets in (
            (Gtk.Label(label="Wait"), self.p_wait, self.p_wait_unit, Gtk.Label(label="then up to"), self.p_max, self.p_max_unit, Gtk.Label(label="per visit")),
            (Gtk.Label(label="At most"), self.p_day, Gtk.Label(label="visits a day (0 = no limit)")),
        ):
            r = Gtk.Box(spacing=6)
            for w in widgets:
                r.add(w)
            self.p_details.add(r)
        self.p_details.add(self.p_intent)
        ph = Gtk.Label(
            label="The page (or, for an app, a window over it) asks you to pause and say why you came, then lets you in. "
            "With a time allowance, only the time you actually spend comes out of it: use 10 minutes of a 20-minute "
            "visit and only 10 are gone.",
            xalign=0, wrap=True, max_width_chars=60,
        )
        ph.get_style_context().add_class("dim-label")
        self.p_details.add(ph)
        pbox.add(self.p_details)
        self.p_note = Gtk.Label(
            label="Prompts work in front of an allowance or “Allowed”. While this rule is set to “Blocked the whole time”, "
            "the stricter setting wins and the prompt is off.",
            xalign=0, wrap=True, max_width_chars=60,
        )
        self.p_note.get_style_context().add_class("dim-label")
        self.p_note.set_no_show_all(True)
        pbox.add(self.p_note)
        for w in (self.p_on, self.a_none, self.a_unlimited, self.a_daily, self.a_rot):
            w.connect("toggled", lambda _w: self._prompt_sensitive())
        gap()
        g.attach(label("Prompt"), 0, row, 1, 1)
        g.attach(pbox, 1, row, 1, 1)
        row += 1

        # Autostart
        rules = list((item or {}).get("autostart", []))
        signin = next((r for r in rules if r["type"] == "sign_in"), None)
        wake = next((r for r in rules if r["type"] == "wake"), None)
        daily = next((r for r in rules if r["type"] == "daily"), None)
        self._other_autostart = [r for r in rules if r is not signin and r is not daily and r is not wake]
        abox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        r1 = Gtk.Box(spacing=6)
        self.as_signin = Gtk.CheckButton(label="When I sign in, for", active=signin is not None)
        self.as_signin_min = Gtk.SpinButton.new_with_range(1, 1440, 5)
        self.as_signin_min.set_value(signin["minutes"] if signin else 60)
        for w in (self.as_signin, self.as_signin_min, Gtk.Label(label="minutes")):
            r1.add(w)
        abox.add(r1)
        rw = Gtk.Box(spacing=6)
        self.as_wake = Gtk.CheckButton(label="When the computer wakes from sleep, for", active=wake is not None)
        self.as_wake_min = Gtk.SpinButton.new_with_range(1, 1440, 5)
        self.as_wake_min.set_value(wake["minutes"] if wake else 60)
        for w in (self.as_wake, self.as_wake_min, Gtk.Label(label="minutes")):
            rw.add(w)
        abox.add(rw)
        r2 = Gtk.Box(spacing=6)
        self.as_daily = Gtk.CheckButton(label="Every", active=daily is not None)
        r2.add(self.as_daily)
        days_box = Gtk.Box(spacing=0)
        days_box.get_style_context().add_class("linked")
        on_days = set(daily["days"]) if daily else {0, 1, 2, 3, 4}
        # Indexed by weekday (0 = Monday); shown from the chosen first day.
        self.as_days = [Gtk.ToggleButton(label=d[:2].title(), active=n in on_days) for n, d in enumerate(model.DAYS)]
        for d in model.days_in_order():
            days_box.add(self.as_days[model.DAYS.index(d)])
        r2.add(days_box)
        r2.add(Gtk.Label(label="at"))
        t = daily["time"] if daily else 9 * 60
        self.as_time = TimePicker(t)
        r2.add(self.as_time)
        r2.add(Gtk.Label(label="for"))
        self.as_daily_min = Gtk.SpinButton.new_with_range(1, 1440, 15)
        self.as_daily_min.set_value(daily["minutes"] if daily else 120)
        r2.add(self.as_daily_min)
        r2.add(Gtk.Label(label="minutes"))
        abox.add(r2)
        ah = Gtk.Label(
            label="The rule turns itself on at these times and off again afterwards. Leave it switched off in the list. "
            "If the computer was off at the start time, it still turns on for what is left of the time.",
            xalign=0, wrap=True, max_width_chars=60,
        )
        ah.get_style_context().add_class("dim-label")
        abox.add(ah)
        gap()
        g.attach(label("Autostart"), 0, row, 1, 1)
        g.attach(abox, 1, row, 1, 1)
        row += 1
        self.reenable = ReenableBox((item or {}).get("reenable"))
        g.attach(label("Turn back on"), 0, row, 1, 1)
        g.attach(self.reenable, 1, row, 1, 1)
        row += 1
        for w in (self.as_signin, self.as_wake, self.as_daily):
            w.connect("toggled", lambda _w: self._reenable_allowed())

        # Lock: one kind or several together (all must be done to open it).
        lock = (item or {}).get("lock")
        self._old_lock = lock
        have = {k["type"]: k for k in model.lock_kinds(lock)}
        self._until_kind = have.get("until")  # set by focus sessions; kept as is
        if self._until_kind and model.parse_time(self._until_kind["at"]) <= datetime.now(timezone.utc):
            self._until_kind = None  # it has passed and holds nothing back
        self.lock_checks: dict[str, Gtk.CheckButton] = {}
        lbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        if self._until_kind:
            lbox.add(Gtk.Label(label=model.lock_text({"kinds": [self._until_kind]}) + " (kept)", xalign=0))
        self.code_len = Gtk.SpinButton.new_with_range(8, 512, 8)
        self.code_len.set_value(have["code"].get("length", 32) if "code" in have else 32)
        self.wait = Gtk.SpinButton.new_with_range(1, 1440, 5)
        self.wait.set_value(int(have["cooldown"]["wait_secs"]) // 60 if "cooldown" in have else 30)
        self._code_init = int(self.code_len.get_value())
        self._wait_init = int(self.wait.get_value())
        extras = {
            "code": (self.code_len, Gtk.Label(label="characters")),
            "cooldown": (self.wait, Gtk.Label(label="minutes")),
        }
        for kid, text in model.LOCK_KINDS:
            r = Gtk.Box(spacing=6)
            cb = Gtk.CheckButton(label=text, active=kid in have)
            cb.connect("toggled", lambda _w: self._lock_changed())
            self.lock_checks[kid] = cb
            r.add(cb)
            for w in extras.get(kid, ()):
                r.add(w)
            lbox.add(r)
        lnote = Gtk.Label(label="Tick one, or several together: then every one of them is needed to open it.", xalign=0, wrap=True, max_width_chars=60)
        lnote.get_style_context().add_class("dim-label")
        lbox.add(lnote)
        gap()
        g.attach(label("Lock"), 0, row, 1, 1)
        g.attach(lbox, 1, row, 1, 1)
        row += 1
        self.lock_hold = Gtk.CheckButton(label="Never unlock while this rule is in force (only between its scheduled times)")
        self.lock_hold.set_active(bool(lock and lock.get("hold_while_active")))
        g.attach(self.lock_hold, 1, row, 1, 1)
        row += 1
        lh = Gtk.Label(
            label="A lock stops you loosening this rule (removing sites, pausing, deleting) until it is opened. You can always add more.",
            xalign=0,
            wrap=True,
            max_width_chars=60,
        )
        lh.get_style_context().add_class("dim-label")
        g.attach(lh, 1, row, 1, 1)
        row += 1

        gap()
        # Reminders on the block page, one per line (they may contain ; or ,).
        self.reminders = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, top_margin=4, bottom_margin=4, left_margin=6)
        self.reminders.get_buffer().set_text("\n".join((item or {}).get("reminders", [])))
        rf = Gtk.Frame()
        rf.add(self.reminders)
        rbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        rbox.add(rf)
        rh = Gtk.Label(label="Things to do instead, one per line, e.g. “Read a chapter”. Shown on the block page.", xalign=0, wrap=True, max_width_chars=60)
        rh.get_style_context().add_class("dim-label")
        rbox.add(rh)
        g.attach(label("Block page"), 0, row, 1, 1)
        g.attach(rbox, 1, row, 1, 1)
        row += 1
        self.dnd = Gtk.CheckButton(label="Do Not Disturb while this rule is in force", active=bool((item or {}).get("dnd")))
        g.attach(self.dnd, 1, row, 1, 1)
        row += 1
        self.blur = Gtk.CheckButton(
            label="Blur images while this rule is in force (when the image filter is set to work only with rules)",
            active=bool((item or {}).get("image_blur")),
        )
        g.attach(self.blur, 1, row, 1, 1)
        row += 1
        br = (item or {}).get("breaks") or {}
        self.br_on = Gtk.CheckButton(label="Allow breaks of", active=bool(br))
        self.br_min = Gtk.SpinButton.new_with_range(1, 60, 1)
        self.br_min.set_value(br.get("minutes", 5))
        self.br_per = Gtk.SpinButton.new_with_range(0, 20, 1)
        self.br_per.set_value(br.get("per_day", 3))
        self.br_code = Gtk.SpinButton.new_with_range(0, 400, 10)
        self.br_code.set_value(br.get("code_chars", 40))
        brow = Gtk.Box(spacing=6)
        for w in (self.br_on, self.br_min, Gtk.Label(label="min,"), self.br_per, Gtk.Label(label="a day, after typing a code of"), self.br_code, Gtk.Label(label="characters")):
            brow.add(w)
        gap()
        g.attach(label("Breaks"), 0, row, 1, 1)
        g.attach(brow, 1, row, 1, 1)
        row += 1
        self.br_earn = Gtk.SpinButton.new_with_range(0, 480, 5)
        self.br_earn.set_value(br.get("earn_every", 0))
        erow = Gtk.Box(spacing=6)
        for w in (Gtk.Label(label="…plus one more break for every"), self.br_earn, Gtk.Label(label="minutes the rule is in force (0 = none)")):
            erow.add(w)
        g.attach(erow, 1, row, 1, 1)
        self.show_all()
        self._lock_changed()
        self._kind_changed()
        self._prompt_sensitive()
        # Closing without saving asks first if anything was changed.
        self._allowance_times_visible()
        self._reenable_allowed()
        self._refresh_slots()
        self._start_state = self._fingerprint()
        self.keep_open = False
        self.connect("response", self._on_response)
        self._dead = False
        self.connect("destroy", lambda _w: setattr(self, "_dead", True))
        GLib.timeout_add(600, self._refresh_preview)

    # -- unsaved changes ---------------------------------------------------

    def _fingerprint(self) -> str:
        """Everything the editor shows, to tell whether it was changed."""
        out: list[str] = []

        def walk(w: Gtk.Widget) -> None:
            if isinstance(w, Gtk.Entry):
                out.append(w.get_text())
            elif isinstance(w, Gtk.TextView):
                b = w.get_buffer()
                out.append(b.get_text(b.get_start_iter(), b.get_end_iter(), False))
            elif isinstance(w, Gtk.ToggleButton) and w is not self.preview_btn:
                out.append(str(w.get_active()))
            elif isinstance(w, Gtk.ComboBox) and not isinstance(w, TimePicker):
                out.append(str(w.get_active()))
            if isinstance(w, Gtk.Container) and w is not self.preview_box:
                out.append(f"[{len(w.get_children())}")
                for c in w.get_children():
                    walk(c)

        walk(self.get_content_area())
        return "\x1f".join(out)

    def changed(self) -> bool:
        return self._fingerprint() != self._start_state

    def _on_response(self, _d: Gtk.Dialog, response: int) -> None:
        if response in (Gtk.ResponseType.CANCEL, Gtk.ResponseType.DELETE_EVENT) and self.changed():
            if not confirm(self, "Discard your changes?", "You haven't saved this rule. Close without saving?", "Discard"):
                self.stop_emission_by_name("response")
                # Escape and the window's ✕ still end run(): the caller asks
                # this and runs the editor again.
                self.keep_open = True

    # -- live week view ----------------------------------------------------

    def _toggle_preview(self) -> None:
        on = self.preview_btn.get_active()
        self.preview_box.set_visible(on)
        if on:
            model.reveal(self.preview_box)
            w, h = self.get_size()
            self.resize(max(w, 1180), h)
            self._preview_key = ""
            self._refresh_preview()
        else:
            self.resize(560, self.get_size()[1])

    def draft(self) -> dict[str, Any]:
        """The rule as the editor shows it now, for the week view (no
        questions asked; parts that don't make sense yet are left as they
        were)."""
        d = dict(self.item or {})
        d["name"] = "✎ " + (self.name.get_text().strip() or "This rule") + " (editing)"
        d["kind"] = "focus" if self.focus.get_active() else "blocker"
        d.setdefault("enabled", True)
        try:
            if self._cycle:
                d["schedule"] = self._cycle
            elif self.weekly.get_active():
                d["schedule"] = self.week.schedule(self.dates.dates())
            else:
                d["schedule"] = {"type": "always"}
        except ValueError:
            pass
        if self.a_unlimited.get_active():
            d["allowance"] = {"type": "unlimited"}
        elif self.a_daily.get_active():
            d["allowance"] = {"type": "daily", "minutes": 1}
        elif self.a_rot.get_active():
            d["allowance"] = {"type": "rotate", "allowed_minutes": 1, "blocked_minutes": 1}
        else:
            d["allowance"] = {"type": "none"}
        if self.p_on.get_active():
            d["prompt"] = d.get("prompt") or {"wait_secs": 0}
        else:
            d.pop("prompt", None)
        try:
            during = None if self.a_none.get_active() else self.a_times.result()
        except ValueError:
            during = d.get("allowance_during")
        if during is None:
            d.pop("allowance_during", None)
        else:
            d["allowance_during"] = during
        rules = list(self._other_autostart)
        if self.as_signin.get_active():
            rules.append({"type": "sign_in", "minutes": int(self.as_signin_min.get_value())})
        if self.as_wake.get_active():
            rules.append({"type": "wake", "minutes": int(self.as_wake_min.get_value())})
        if self.as_daily.get_active():
            try:
                days = [n for n, b in enumerate(self.as_days) if b.get_active()]
                rules.append({"type": "daily", "time": self.as_time.get_minutes(), "days": days, "minutes": int(self.as_daily_min.get_value())})
            except ValueError:
                pass
        d["autostart"] = rules
        if rules and self.is_new:
            d["enabled"] = False
        return d

    def _reenable_allowed(self) -> None:
        auto = self.as_signin.get_active() or self.as_wake.get_active() or self.as_daily.get_active() or bool(self._other_autostart)
        self.reenable.set_sensitive(not auto)
        if auto:
            self.reenable.on.set_active(False)

    # -- edits made in the week view ----------------------------------------

    def _rows_of(self, key: str) -> list[Any]:
        if len(key) > 3:
            row = self.dates.row_for(key)
            return list(row.box.get_children()) if row is not None else []
        return self.week._rows(key)

    def _find_row(self, key: str, rng: str) -> Any:
        a, b = model.range_minutes(rng)
        b %= 1440
        for r in self._rows_of(key):
            try:
                if r.pickers[0].get_minutes() == a and r.pickers[1].get_minutes() % 1440 == b:
                    return r
            except ValueError:
                continue
        return None

    def _edited(self) -> None:
        self._preview_key = ""
        self._refresh_preview()

    def week_add(self, day: Any, a: int, b: int) -> None:
        if self._cycle:
            message(self, "This is a Pomodoro", "Its times come from the Pomodoro; they can't be changed here.")
            return
        if not self.weekly.get_active():
            # From "Always" to "Only at these times", starting from this slot.
            for d in model.DAYS:
                for r in self.week._rows(d):
                    r.destroy()
                self.week._update_empty(d)
            self.weekly.set_active(True)
        iso = day.isoformat()
        row = self.dates.row_for(iso)
        if row is not None:
            if row.mode.get_active_id() != "times":
                # A day off becomes a day with just this slot.
                for c in row.box.get_children():
                    c.destroy()
                self.dates.add_date_slot(row, a, b % 1440)
                row.mode.set_active_id("times")
            else:
                self.dates.add_date_slot(row, a, b % 1440)
        else:
            key = model.DAYS[day.weekday()]
            self.week.add_slot(key, a, b % 1440)
            self.week._update_empty(key)
        self._edited()

    def week_resize(self, key: str, rng: str, which: str, minute: int) -> None:
        row = self._find_row(key, rng)
        if row is None:
            return
        a, b = model.range_minutes(rng)
        overnight = b < a
        new_a, new_b = (minute, b) if which == "start" else (a, minute)
        if overnight:
            # Its end is on the next day: keep it there.
            if which == "end":
                new_b = min(minute, a - 15) if minute < 1440 else b
            new_a = min(new_a, 1440 - 15)
        elif new_a > new_b:
            new_a, new_b = new_b, new_a  # an edge dragged past the other one
        new_a = min(new_a, 1440 - 15)
        if new_a == new_b or (new_a % 1440 == new_b % 1440 and not (new_a == 0 and new_b == 1440)):
            return
        row.pickers[0].set_minutes(new_a)
        row.pickers[1].set_minutes(new_b % 1440)
        try:
            self.a_times.renamed((key, rng), (key, model.make_range(new_a % 1440, new_b % 1440)))
        except ValueError:
            pass
        self._edited()

    def week_remove(self, key: str, rng: str) -> None:
        row = self._find_row(key, rng)
        if row is not None:
            row.destroy()
            if len(key) == 3:
                self.week._update_empty(key)
            else:
                drow = self.dates.row_for(key)
                if drow is not None and not drow.box.get_children():
                    drow.mode.set_active_id("off")  # nothing left that day: not blocked
            self._edited()

    def allowance_applies(self, key: str, rng: str) -> bool | None:
        """Whether the allowance applies in a slot (None: no allowance)."""
        if self.a_none.get_active():
            return None
        if self.a_times.all.get_active():
            return True
        if self.a_times.some.get_active():
            cb = self.a_times.boxes.get((key, rng))
            return bool(cb and cb.get_active())
        return None  # "only at these times": set below

    def week_toggle_allowance(self, key: str, rng: str) -> None:
        self._refresh_slots()
        if self.a_times.other.get_active():
            message(self, "Set below", "The allowance is set to “only at these times”: change those times under Allowance.")
            return
        if self.a_times.all.get_active():
            self.a_times.some.set_active(True)
            for k, cb in self.a_times.boxes.items():
                cb.set_active(k != (key, rng))
        else:
            cb = self.a_times.boxes.get((key, rng))
            if cb is not None:
                cb.set_active(not cb.get_active())
        self._edited()

    def week_edit_times(self, key: str, rng: str) -> None:
        row = self._find_row(key, rng)
        if row is None:
            return
        d = Gtk.Dialog(title="Edit times", transient_for=self, modal=True)
        d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "OK", Gtk.ResponseType.OK)
        a, b = model.range_minutes(rng)
        p1, p2 = TimePicker(a), TimePicker(b % 1440)
        box = Gtk.Box(spacing=6, margin=12)
        for w in (p1, Gtk.Label(label="to"), p2):
            box.add(w)
        d.get_content_area().add(box)
        d.show_all()
        if d.run() == Gtk.ResponseType.OK:
            try:
                na, nb = p1.get_minutes(), p2.get_minutes()
                new_rng = model.make_range(na, nb)  # checks it first
                row.pickers[0].set_minutes(na)
                row.pickers[1].set_minutes(nb)
                self.a_times.renamed((key, rng), (key, new_rng))
                self._edited()
            except ValueError as e:
                message(d, "Please check", str(e))
        d.destroy()

    def week_copy(self, key: str, rng: str, day: Any) -> None:
        """Copy another rule's time slot into this one (same weekday, or
        the same date if it came from a date exception)."""
        a, b = model.range_minutes(rng)
        if len(key) > 3:
            self._copy_to_date(key, a, b)
        else:
            self.week_add(day, a, b)

    def _copy_to_date(self, iso: str, a: int, b: int) -> None:
        """A slot that belongs to one date: this rule gets a date exception
        for it (its usual slots that day, plus this one)."""
        from datetime import date as _date

        if self.dates.row_for(iso) is None and self.weekly.get_active():
            self.week_make_date(_date.fromisoformat(iso))
        self.week_add(_date.fromisoformat(iso), a, b)

    def week_copy_all(self, schedule: dict[str, Any]) -> None:
        """Copy all of another rule's times (routine and dates) into this one."""
        from datetime import date as _date

        if schedule.get("type") == "always":
            schedule = {"type": "weekly", **{d: ["00:00-24:00"] for d in model.DAYS}}
        have = self.week.get_slots() if self.weekly.get_active() else {d: [] for d in model.DAYS}
        ref = model.week_start(datetime.now().astimezone()).date()
        for n, d in enumerate(model.DAYS):
            day = ref + timedelta(days=(n - ref.weekday()) % 7)
            for r in schedule.get(d) or []:
                a, b = model.range_minutes(r)
                if (a, b % 1440) not in have.get(d, []):
                    self.week_add(day, a, b)
        for iso, ranges in (schedule.get("dates") or {}).items():
            for r in ranges:
                a, b = model.range_minutes(r)
                self._copy_to_date(iso, a, b)

    def week_make_date(self, day: Any) -> None:
        iso = day.isoformat()
        if self.dates.row_for(iso) is not None:
            return
        key = model.DAYS[day.weekday()]
        slots = [(r.pickers[0].get_minutes(), r.pickers[1].get_minutes()) for r in self.week._rows(key)]
        self.dates.add_date(iso, slots)
        self._edited()

    def _allowance_times_visible(self) -> None:
        """The "in…" choice and the re-entry lines sit under the selected
        allowance option, and only there."""
        on = not self.a_none.get_active()
        for w in (self.a_times, self.reentry):
            w.set_visible(on)
        if not on:
            return
        sel = "unlimited" if self.a_unlimited.get_active() else ("daily" if self.a_daily.get_active() else "rotate")
        kids = self._abox.get_children()
        at = kids.index(self._a_rows[sel]) + 1
        for n, w in enumerate((self.a_times, self.reentry)):
            self._abox.reorder_child(w, at + n)
        model.reveal(self.a_times)
        model.reveal(self.reentry)
        self.a_times._sync()
        self.reentry._sync()

    def _refresh_slots(self) -> None:
        """Keep the allowance's slot list in step with When."""
        slots: dict[str, list[str]] = {}
        if self.weekly.get_active() and not self._cycle:
            try:
                s = self.week.schedule(self.dates.dates())
            except ValueError:
                return
            for d in model.DAYS:
                if s.get(d):
                    slots[d] = list(s[d])
            for day, ranges in (s.get("dates") or {}).items():
                if ranges:
                    slots[day] = list(ranges)
        self.a_times.refresh(slots)

    def _refresh_preview(self) -> bool:
        if self._dead:
            return False
        self._refresh_slots()
        if not self.preview_btn.get_active():
            return True
        import json as _json

        items = [self.draft()] + self.others
        key = _json.dumps(items, sort_keys=True, default=str)
        if key != self._preview_key:
            self._preview_key = key
            self.preview.set_items(items)
        return True

    def _prompt_sensitive(self) -> None:
        flat = self.a_none.get_active()
        self.p_on.set_sensitive(not flat)
        self.p_details.set_sensitive(self.p_on.get_active() and not flat)
        self.p_note.set_visible(flat and self.p_on.get_active())

    def _kind_changed(self) -> None:
        self.monk_apps.set_visible(self.focus.get_active())
        self.monk_note.set_visible(self.focus.get_active())
        on = not self.focus.get_active()
        self.exc_label.set_visible(on)
        self.exc_box.set_visible(on)

    def _pick_apps(self, _b: Gtk.Button) -> None:
        d = AppPicker(self)
        if d.run() == Gtk.ResponseType.OK:
            picked = d.result()
            buf = self.targets.get_buffer()
            text = buf.get_text(buf.get_start_iter(), buf.get_end_iter(), False)
            have = set(model.split_lines(text))
            new = [p for p in picked if p not in have]
            if new:
                buf.insert(buf.get_end_iter(), ("\n" if text.strip() else "") + "\n".join(new))
        d.destroy()

    def _browse_program(self, _b: Gtk.Button) -> None:
        picked = browse_programs(self)
        if picked:
            buf = self.targets.get_buffer()
            text = buf.get_text(buf.get_start_iter(), buf.get_end_iter(), False)
            have = set(model.split_lines(text))
            new = [p for p in picked if p not in have]
            if new:
                buf.insert(buf.get_end_iter(), ("\n" if text.strip() else "") + "\n".join(new))

    def _export(self, _b: Gtk.Button) -> None:
        buf = self.targets.get_buffer()
        text = buf.get_text(buf.get_start_iter(), buf.get_end_iter(), False).strip()
        fc = Gtk.FileChooserNative.new("Export this list", self, Gtk.FileChooserAction.SAVE, "Save", "Cancel")
        fc.set_do_overwrite_confirmation(True)
        fc.set_current_name(f"{self.name.get_text().strip() or 'blocklist'}.txt")
        if fc.run() == Gtk.ResponseType.ACCEPT:
            try:
                Path(fc.get_filename()).write_text(text + "\n")
            except OSError as e:
                message(self, "Could not save the file", str(e), Gtk.MessageType.ERROR)
        fc.destroy()

    def _lock_changed(self) -> None:
        on = {k for k, cb in self.lock_checks.items() if cb.get_active()}
        self.code_len.set_sensitive("code" in on)
        self.wait.set_sensitive("cooldown" in on)
        if hasattr(self, "lock_hold"):
            self.lock_hold.set_sensitive(bool(on - {"outside_schedule"}) or bool(self._until_kind))

    def _import(self, _b: Gtk.Button) -> None:
        fc = Gtk.FileChooserNative.new("Import a blocklist", self, Gtk.FileChooserAction.OPEN, "Import", "Cancel")
        if fc.run() == Gtk.ResponseType.ACCEPT:
            try:
                text = Path(fc.get_filename()).read_text(errors="replace")
            except OSError as e:
                message(self, "Could not read the file", str(e), Gtk.MessageType.ERROR)
                return
            domains = model.read_blocklist(text)
            buf = self.targets.get_buffer()
            buf.insert(buf.get_end_iter(), ("\n" if buf.get_char_count() else "") + "\n".join(domains))
            message(self, f"Imported {len(domains)} domains")
        fc.destroy()

    def result(self) -> dict[str, Any]:
        buf = self.targets.get_buffer()
        text = buf.get_text(buf.get_start_iter(), buf.get_end_iter(), False)
        targets = model.split_targets(text)
        name = self.name.get_text().strip() or (", ".join((targets.web + targets.presets)[:3]) or "Rule")
        new = model.new_item(name, targets, focus=self.focus.get_active())
        if self.item:
            # Keep fields this editor does not show.
            base = dict(self.item)
            base.update({k: new[k] for k in ("name", "kind", "web", "apps")})
            new = base
        if not self.focus.get_active():
            eb = self.exceptions.get_buffer()
            new["web"]["allow"] = model.split_lines(eb.get_text(eb.get_start_iter(), eb.get_end_iter(), False))
        new["web_action"] = self.web_action.get_active_id() or "redirect"
        new["app_action"] = self.app_action.get_active_id() or "auto"
        if self._cycle:
            new["schedule"] = self._cycle
        elif self.weekly.get_active():
            new["schedule"] = self.week.schedule(self.dates.dates())
        else:
            new["schedule"] = {"type": "always"}
        places = self.places.result()
        if places is None:
            new.pop("places", None)
        else:
            new["places"] = places
        if self.a_daily.get_active():
            minutes = model.join_minutes(int(self.daily_min.get_value()), self.daily_unit.get_active_id() or "min")
            period = self.daily_period.get_active_id() or "day"
            if period.startswith("roll:"):
                new["allowance"] = {"type": "rolling", "minutes": minutes, "hours": int(period[5:])}
            else:
                new["allowance"] = {"type": "daily", "minutes": minutes, "period": period}
        elif self.a_rot.get_active():
            new["allowance"] = {"type": "rotate", "allowed_minutes": int(self.rot_on.get_value()), "blocked_minutes": int(self.rot_off.get_value())}
        elif self.a_unlimited.get_active():
            new["allowance"] = {"type": "unlimited"}
        else:
            new["allowance"] = {"type": "none"}
        model.check_allowance(new["allowance"])
        during = None if self.a_none.get_active() else self.a_times.result()
        if during is None:
            new.pop("allowance_during", None)
        else:
            new["allowance_during"] = during
        reentry = None if self.a_none.get_active() else self.reentry.result()
        if reentry is None:
            new.pop("reentry", None)
        else:
            new["reentry"] = reentry
        if self.p_on.get_active():
            new["prompt"] = {
                "wait_secs": model.join_secs(int(self.p_wait.get_value()), self.p_wait_unit.get_active_id() or "sec"),
                "ask_intent": self.p_intent.get_active(),
                "max_minutes": max(1, model.join_secs(int(self.p_max.get_value()), self.p_max_unit.get_active_id() or "min") // 60),
                "per_day": int(self.p_day.get_value()),
                "cooldown_secs": 0,  # the wait between visits is the re-entry wait now
            }
            model.check_prompt(new["prompt"])
        else:
            new.pop("prompt", None)
        kinds: list[dict[str, Any]] = []
        if self._until_kind:
            kinds.append(self._until_kind)
        old_kinds = {k["type"]: k for k in model.lock_kinds(self._old_lock)}
        for kid, cb in self.lock_checks.items():
            if not cb.get_active():
                continue
            if kid == "password":
                if "password" in old_kinds:
                    kinds.append(old_kinds["password"])  # the daemon keeps its password
                    continue
                pw = ask_new_password(self)
                if not pw:
                    raise ValueError("no lock password was set")
                kinds.append({"type": "password", "new_password": pw})
            elif kid == "code":
                old_k = old_kinds.get("code")
                if old_k and int(self.code_len.get_value()) == self._code_init:
                    kinds.append(old_k)  # unchanged: keep it exactly
                else:
                    kinds.append({"type": "code", "length": int(self.code_len.get_value())})
            elif kid == "cooldown" and old_kinds.get("cooldown") and int(self.wait.get_value()) == self._wait_init:
                kinds.append(old_kinds["cooldown"])  # unchanged: keep it exactly (seconds, days)
            elif kid == "cooldown":
                k = {"type": "cooldown", "wait_secs": int(self.wait.get_value()) * 60}
                old_c = old_kinds.get("cooldown")
                k["relock_secs"] = old_c.get("relock_secs", 3600) if old_c else 3600
                kinds.append(k)
            else:
                kinds.append({"type": kid})
        if kinds:
            lk: dict[str, Any] = {"kinds": kinds}
            only_schedule = {k["type"] for k in kinds} == {"outside_schedule"}
            lk["hold_while_active"] = self.lock_hold.get_active() and not only_schedule
            if self._old_lock and model.lock_kinds(self._old_lock) == kinds and "state" in self._old_lock:
                lk["state"] = self._old_lock["state"]
            new["lock"] = lk
        else:
            new.pop("lock", None)
        rb = self.reminders.get_buffer()
        new["reminders"] = [r.strip() for r in rb.get_text(rb.get_start_iter(), rb.get_end_iter(), False).split("\n") if r.strip()]
        if self.dnd.get_active():
            new["dnd"] = True
        else:
            new.pop("dnd", None)
        if self.br_on.get_active():
            new["breaks"] = {
                "minutes": int(self.br_min.get_value()),
                "per_day": int(self.br_per.get_value()),
                "code_chars": int(self.br_code.get_value()),
            }
            earn = int(self.br_earn.get_value())
            if earn:
                if earn < 5:
                    raise ValueError("earned breaks: at least 5 minutes in force per break")
                new["breaks"]["earn_every"] = earn
            elif not new["breaks"]["per_day"]:
                raise ValueError("breaks: allow at least one a day, or earn them")
        else:
            new.pop("breaks", None)
        if self.blur.get_active():
            new["image_blur"] = True
        else:
            new.pop("image_blur", None)
        if self.close_term.get_active():
            new["close_terminal_programs"] = True
        else:
            new.pop("close_terminal_programs", None)
        if self.focus.get_active() and self.monk_apps.get_active():
            new["monk_apps"] = True
        else:
            new.pop("monk_apps", None)
        rules = list(self._other_autostart)
        if self.as_signin.get_active():
            rules.append({"type": "sign_in", "minutes": int(self.as_signin_min.get_value())})
        if self.as_wake.get_active():
            rules.append({"type": "wake", "minutes": int(self.as_wake_min.get_value())})
        if self.as_daily.get_active():
            days = [n for n, b in enumerate(self.as_days) if b.get_active()]
            hm = self.as_time.get_minutes()
            if not days:
                raise ValueError("pick at least one day for the autostart")
            rules.append({"type": "daily", "time": hm, "days": days, "minutes": int(self.as_daily_min.get_value())})
        reenable = self.reenable.result()
        if reenable is None:
            new.pop("reenable", None)
        else:
            new["reenable"] = reenable
        if rules:
            new["autostart"] = rules
            if self.is_new:
                new["enabled"] = False
        else:
            new.pop("autostart", None)
        return new
