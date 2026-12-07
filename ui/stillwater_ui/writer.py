"""Stillwater Writer: full-screen writing you can't leave until a goal is met.

While a session runs, Stillwater blocks every website and minimises every
other app (a Monk-mode focus block with a time limit and a lock). The
window can't be closed until the goal is met; if it is killed, the tray
opens it again with the text saved so far.
"""

from __future__ import annotations

import json
import os
import re
import sys
import time
from dataclasses import asdict, dataclass
from datetime import datetime
from pathlib import Path
from typing import Any

APP_CLASS = "stillwater-writer"
SESSION_FILE = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "stillwater" / "writer-session.json"
DOCS_DIR = Path.home() / "Documents" / "Stillwater Writer"


@dataclass
class Session:
    item_id: int
    goal_kind: str  # words | characters | minutes
    goal: int
    file: str
    started: float
    no_backspace: bool = False

    def save(self) -> None:
        SESSION_FILE.parent.mkdir(parents=True, exist_ok=True)
        SESSION_FILE.write_text(json.dumps(asdict(self)))

    @staticmethod
    def load() -> Session | None:
        try:
            return Session(**json.loads(SESSION_FILE.read_text()))
        except (OSError, ValueError, TypeError):
            return None

    @staticmethod
    def clear() -> None:
        SESSION_FILE.unlink(missing_ok=True)


def count_words(text: str) -> int:
    return len(re.findall(r"\S+", text))


def progress(goal_kind: str, goal: int, text: str, elapsed_secs: float) -> tuple[float, str]:
    """(fraction done 0–1, label)."""
    if goal_kind == "minutes":
        done = elapsed_secs / 60
        left = max(0, goal * 60 - int(elapsed_secs))
        label = f"{count_words(text)} words · {left // 60}:{left % 60:02d} left of {goal} min"
    elif goal_kind == "characters":
        done = len(text)
        label = f"{done} / {goal} characters"
    else:
        done = count_words(text)
        label = f"{done} / {goal} words"
    return (min(1.0, done / goal) if goal else 1.0), label


def file_name(title: str, at: datetime) -> str:
    safe = re.sub(r"[^\w \-]+", "", title).strip()[:60] or "Untitled"
    return f"{at:%Y-%m-%d %H%M} {safe}.txt"


def writer_item(goal_kind: str, goal: int, cap_minutes: int, now: datetime) -> dict[str, Any]:
    """The focus block behind a Writer session: Monk mode for sites and
    apps (only this window), locked until its time limit."""
    from .model import Targets, quick_block

    minutes = goal if goal_kind == "minutes" else cap_minutes
    item = quick_block("Writer", Targets(), minutes, now, focus=True, locked=True)
    item["apps"] = [f"class:{APP_CLASS}"]
    item["monk_apps"] = True
    item["writer"] = True
    return item


# ---------------------------------------------------------------- GTK part

def _gtk():  # imported lazily so the helpers above can be tested headless
    import gi

    gi.require_version("Gtk", "3.0")
    gi.require_version("Gdk", "3.0")
    from gi.repository import Gdk, GLib, Gtk

    return Gdk, GLib, Gtk


def start_dialog(Gtk: Any) -> dict[str, Any] | None:
    d = Gtk.Dialog(title="Stillwater Writer")
    d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Start writing", Gtk.ResponseType.OK)
    d.set_default_response(Gtk.ResponseType.OK)
    g = Gtk.Grid(column_spacing=10, row_spacing=8, margin=14)
    title = Gtk.Entry(placeholder_text="Title (optional)", activates_default=True)
    kind = Gtk.ComboBoxText()
    for k, t in (("words", "words"), ("characters", "characters"), ("minutes", "minutes of writing")):
        kind.append(k, t)
    kind.set_active_id("words")
    goal = Gtk.SpinButton.new_with_range(1, 100000, 50)
    goal.set_value(500)
    cap = Gtk.SpinButton.new_with_range(10, 600, 10)
    cap.set_value(120)
    nob = Gtk.CheckButton(label="No backspace or delete: keep going forward")
    g.attach(Gtk.Label(label="Title", xalign=1), 0, 0, 1, 1)
    g.attach(title, 1, 0, 2, 1)
    g.attach(Gtk.Label(label="Goal", xalign=1), 0, 1, 1, 1)
    g.attach(goal, 1, 1, 1, 1)
    g.attach(kind, 2, 1, 1, 1)
    cap_label = Gtk.Label(label="At most (minutes)", xalign=1)
    g.attach(cap_label, 0, 2, 1, 1)
    g.attach(cap, 1, 2, 1, 1)
    g.attach(nob, 1, 3, 2, 1)
    note = Gtk.Label(
        label="Until the goal is met, every website is blocked, other apps are minimised and this window can't be "
        "closed. A word or character goal ends after the time limit at the latest.",
        wrap=True,
        max_width_chars=50,
        xalign=0,
    )
    g.attach(note, 0, 4, 3, 1)
    kind.connect("changed", lambda w: (cap.set_sensitive(w.get_active_id() != "minutes"), cap_label.set_sensitive(w.get_active_id() != "minutes")))
    d.get_content_area().add(g)
    d.show_all()
    r = d.run()
    out = None
    if r == Gtk.ResponseType.OK:
        out = {
            "title": title.get_text(),
            "goal_kind": kind.get_active_id(),
            "goal": int(goal.get_value()),
            "cap": int(cap.get_value()),
            "no_backspace": nob.get_active(),
        }
    d.destroy()
    return out


class WriterWindow:
    def __init__(self, session: Session, client: Any) -> None:
        Gdk, GLib, Gtk = _gtk()
        self.Gdk, self.GLib, self.Gtk = Gdk, GLib, Gtk
        self.s = session
        self.client = client
        self.done = False
        self.goal_reached = False
        self.dirty = False
        self.ticks = 0
        self.win = Gtk.Window(title="Stillwater Writer")
        self.win.set_wmclass(APP_CLASS, "Stillwater-writer")
        self.win.set_keep_above(True)
        self.win.connect("delete-event", self._on_delete)
        self.win.connect("key-press-event", self._on_key)
        self.win.connect("window-state-event", self._on_state)
        css = Gtk.CssProvider()
        css.load_from_data(
            b"""
            .writer, .writer text { background: #fbfaf6; color: #222; }
            .writer { font: 15pt serif; }
            .bar { background: #f0eee8; padding: 6px 18px; }
            """
        )
        Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        sw = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER, vexpand=True)
        self.view = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, left_margin=0, right_margin=0, top_margin=60, bottom_margin=60, pixels_inside_wrap=4, pixels_below_lines=10)
        self.view.get_style_context().add_class("writer")
        self.view.set_halign(Gtk.Align.CENTER)
        self.view.set_size_request(760, -1)
        sw.add(self.view)
        box.pack_start(sw, True, True, 0)
        bar = Gtk.Box(spacing=12)
        bar.get_style_context().add_class("bar")
        self.prog = Gtk.ProgressBar(hexpand=True, valign=Gtk.Align.CENTER)
        self.label = Gtk.Label(xalign=0)
        self.saved = Gtk.Label(xalign=1)
        self.finish = Gtk.Button(label="Finish")
        self.finish.set_sensitive(False)
        self.finish.connect("clicked", lambda _b: self._quit())
        bar.pack_start(self.label, False, False, 0)
        bar.pack_start(self.prog, True, True, 0)
        bar.pack_start(self.saved, False, False, 0)
        bar.pack_start(self.finish, False, False, 0)
        box.pack_start(bar, False, False, 0)
        self.win.add(box)
        buf = self.view.get_buffer()
        try:
            buf.set_text(Path(self.s.file).read_text())
        except OSError:
            pass
        buf.place_cursor(buf.get_end_iter())
        buf.connect("changed", self._on_changed)
        self.win.show_all()
        self.win.fullscreen()
        self.view.grab_focus()
        self._tick()
        GLib.timeout_add_seconds(1, self._tick)
        GLib.timeout_add_seconds(10, self._autosave)

    def text(self) -> str:
        buf = self.view.get_buffer()
        return buf.get_text(buf.get_start_iter(), buf.get_end_iter(), False)

    def _on_changed(self, _b: Any) -> None:
        self.dirty = True
        self._tick()

    def _on_key(self, _w: Any, ev: Any) -> bool:
        Gdk = self.Gdk
        if self.done:
            return False
        if self.s.no_backspace and ev.keyval in (Gdk.KEY_BackSpace, Gdk.KEY_Delete, Gdk.KEY_KP_Delete):
            return True
        ctrl = ev.state & Gdk.ModifierType.CONTROL_MASK
        if self.s.no_backspace and ctrl and ev.keyval in (Gdk.KEY_x, Gdk.KEY_z, Gdk.KEY_X, Gdk.KEY_Z):
            return True
        if ev.keyval == Gdk.KEY_F11 or (ev.keyval == Gdk.KEY_Escape):
            return True
        if ctrl and ev.keyval in (Gdk.KEY_s, Gdk.KEY_S):
            self._autosave()
            return True
        return False

    def _on_state(self, _w: Any, ev: Any) -> bool:
        Gdk = self.Gdk
        if not self.done and not (ev.new_window_state & Gdk.WindowState.FULLSCREEN):
            self.GLib.idle_add(self.win.fullscreen)
        if not self.done and ev.new_window_state & Gdk.WindowState.ICONIFIED:
            self.GLib.idle_add(self.win.deiconify)
        return False

    def _on_delete(self, *_a: Any) -> bool:
        self._autosave()
        return not self.done  # stay open until the goal is met

    def _tick(self) -> bool:
        frac, label = progress(self.s.goal_kind, self.s.goal, self.text(), time.time() - self.s.started)
        self.ticks += 1
        just_reached = frac >= 1.0 and not self.goal_reached
        if just_reached:
            self.goal_reached = True
            self._autosave()
        if self.goal_reached and not self.done and (just_reached or self.ticks % 5 == 0):
            self._try_end()
        if not self.done and self.ticks % 15 == 0 and session_alive(self.client, self.s.item_id) is False:
            # The time limit ran out (or the block was removed): free to go.
            self._ended()
        self.prog.set_fraction(frac)
        prefix = "<b>Goal met.</b> " if self.done else ("<b>Goal met</b> — ending the session… " if self.goal_reached else "")
        self.label.set_markup(prefix + GLib_escape(label))
        return True

    def _try_end(self) -> None:
        """Ask Stillwater to end the session; it holds it for its first minutes."""
        try:
            self.client.call({"op": "writer_done", "id": self.s.item_id})
        except Exception as e:  # noqa: BLE001 - tried again in a few seconds
            if session_alive(self.client, self.s.item_id) is not False:
                print(f"writer: session not ended yet: {e}", file=sys.stderr)
                return
        self._ended()

    def _ended(self) -> None:
        self.done = True
        self._autosave()
        Session.clear()
        self.win.set_keep_above(False)
        self.finish.set_sensitive(True)

    def _autosave(self) -> bool:
        if self.dirty:
            p = Path(self.s.file)
            p.parent.mkdir(parents=True, exist_ok=True)
            tmp = p.with_suffix(".tmp")
            tmp.write_text(self.text())
            tmp.replace(p)
            self.dirty = False
            from . import model

            self.saved.set_text(f"Saved {model.fmt_time_of_day(datetime.now())}")
        return True

    def _quit(self) -> None:
        self._autosave()
        self.Gtk.main_quit()


def GLib_escape(s: str) -> str:  # noqa: N802
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def session_alive(client: Any, item_id: int) -> bool | None:
    """Whether the session's block is still holding you; None if
    Stillwater did not answer. A block whose time limit has run out is
    kept for a while as "finished": that session is over."""
    try:
        st = client.status()
    except Exception:  # noqa: BLE001
        return None
    for v in st.get("items", []):
        item = v["item"]
        if item["id"] != item_id or not item.get("writer"):
            continue
        if (v.get("status") or {}).get("type") in ("finished", "disabled"):
            return False
        ends = item.get("ends_at")
        if ends and st.get("now"):
            from .model import parse_time

            # Stillwater's own (trusted) clock: changing the computer's
            # clock must not end a session early.
            if parse_time(ends) <= parse_time(st["now"]):
                return False
        return True
    return False


def main(argv: list[str] | None = None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    Gdk, GLib, Gtk = _gtk()
    GLib.set_prgname(APP_CLASS)
    from . import model, scrollfix

    scrollfix.install()
    from .client import Client, DaemonError

    client = Client()
    try:
        model.CLOCK_24H = bool(client.settings().get("clock_24h"))
    except (DaemonError, OSError):
        pass  # keep the default clock style
    s = Session.load()
    if s and session_alive(client, s.item_id) is False:
        Session.clear()
        s = None
    if s is None:
        if "--resume" in argv:
            return 0
        opts = start_dialog(Gtk)
        if not opts:
            return 0
        now = datetime.now().astimezone()
        item = writer_item(opts["goal_kind"], opts["goal"], opts["cap"], now)
        try:
            item_id = client.create_item(item)
        except DaemonError as e:
            md = Gtk.MessageDialog(message_type=Gtk.MessageType.ERROR, buttons=Gtk.ButtonsType.OK, text="Could not start the session")
            md.format_secondary_text(str(e))
            md.run()
            return 1
        s = Session(
            item_id=item_id,
            goal_kind=opts["goal_kind"],
            goal=opts["goal"],
            file=str(DOCS_DIR / file_name(opts["title"], now)),
            started=time.time(),
            no_backspace=opts["no_backspace"],
        )
        s.save()
    WriterWindow(s, client)
    Gtk.main()
    return 0
