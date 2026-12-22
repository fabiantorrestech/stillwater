"""Stillwater's window and panel icon."""

from __future__ import annotations

import json
import os
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, Gio, GLib, Gtk, Pango  # noqa: E402

try:
    gi.require_version("XApp", "1.0")
    from gi.repository import XApp  # noqa: E402
except (ValueError, ImportError):  # not on Cinnamon/MATE/Xfce
    XApp = None

from . import dialogs, model  # noqa: E402
from .client import PROTECTION, Client, DaemonError, item_target  # noqa: E402

APP_ID = "org.stillwater.Stillwater"
DATA_DIRS = [Path(os.environ.get("STILLWATER_DATA", "/usr/local/share/stillwater")), Path(__file__).resolve().parents[2] / "data"]
REFRESH_SECS = 2

CSS = b"""
.sw-status-blocking { color: #c0392b; font-weight: bold; }
.sw-status-allowed { color: #b9770e; font-weight: bold; }
.sw-status-idle { color: alpha(currentColor, 0.6); }
.sw-title { font-weight: bold; font-size: 110%; }
.sw-big { font-size: 140%; font-weight: bold; }
.sw-nav, .sw-nav row { background: transparent; }
.sw-side { border-right: none; border-left: none; } /* MiniPlayer draws the edge */
.sw-noise-play { border-radius: 999px; min-width: 50px; min-height: 50px; padding: 0;
  background: @theme_selected_bg_color; color: @theme_selected_fg_color; border-color: transparent; }
.sw-noise-play:hover { background: shade(@theme_selected_bg_color, 1.12); }
.sw-noise-play:active { background: shade(@theme_selected_bg_color, 0.88); }
.sw-brand { font-size: 125%; font-weight: bold; }
"""


def data_dir(sub: str) -> Path:
    for d in DATA_DIRS:
        if (d / sub).is_dir():
            return d / sub
    return DATA_DIRS[0] / sub


def now() -> datetime:
    return datetime.now(timezone.utc)


def section(title: str) -> Gtk.Label:
    lab = Gtk.Label(xalign=0, margin_top=12)
    lab.set_markup(f"<b>{GLib.markup_escape_text(title)}</b>")
    return lab


def dim(text: str) -> Gtk.Label:
    lab = Gtk.Label(label=text, xalign=0, wrap=True, max_width_chars=70)
    lab.get_style_context().add_class("dim-label")
    return lab


class ItemRow(Gtk.ListBoxRow):
    def __init__(self, win: MainWindow, view: dict[str, Any]) -> None:
        super().__init__(activatable=False, selectable=False)
        self.win = win
        self.view = view
        item = view["item"]
        self.item_id = item["id"]
        outer = Gtk.Box(spacing=12, margin=10)
        self.add(outer)
        text = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2, hexpand=True)
        outer.pack_start(text, True, True, 0)
        top = Gtk.Box(spacing=8)
        title = Gtk.Label(label=item["name"], xalign=0, ellipsize=3)
        title.get_style_context().add_class("sw-title")
        top.add(title)
        if item.get("kind") == "focus":
            top.add(dim("monk mode"))
        self.status = Gtk.Label(xalign=0)
        top.pack_end(self.status, False, False, 0)
        text.add(top)
        text.add(dim(model.summary(item)))
        extra = " · ".join(x for x in (model.schedule_text(item), model.places_text(view), model.lock_text(item.get("lock")) + (" (closed)" if view["locked"] else "")) if x)
        self.extra = dim(extra)
        text.add(self.extra)
        self.phase = dim("")
        text.add(self.phase)

        buttons = Gtk.Box(spacing=4, valign=Gtk.Align.CENTER)
        outer.pack_end(buttons, False, False, 0)
        self.switch = Gtk.Switch(active=item.get("enabled", True), valign=Gtk.Align.CENTER, tooltip_text="On / off")
        self.switch.connect("state-set", self._toggle)
        buttons.add(self.switch)
        self.start_round = Gtk.Button(label="Start", tooltip_text="Start the next focus round")
        self.start_round.get_style_context().add_class("suggested-action")
        self.start_round.connect("clicked", self._start_round)
        self.start_round.set_no_show_all(True)
        buttons.add(self.start_round)
        self.brk = Gtk.Button(label="Break", tooltip_text="Take a short break (allowed even while locked)")
        self.brk.connect("clicked", self._break)
        self.brk.set_no_show_all(True)
        buttons.add(self.brk)
        for icon, tip, cb in (
            ("document-edit-symbolic", "Edit", self._edit),
            ("media-playback-pause-symbolic", "Pause", self._pause),
            ("changes-allow-symbolic", "Open its lock", self._unlock),
            ("user-trash-symbolic", "Delete", self._delete),
        ):
            b = Gtk.Button.new_from_icon_name(icon, Gtk.IconSize.BUTTON)
            b.set_tooltip_text(tip)
            b.set_relief(Gtk.ReliefStyle.NONE)
            b.connect("clicked", cb)
            if cb == self._unlock and not item.get("lock"):
                b.set_sensitive(False)
            buttons.add(b)
        self.update(view)

    def update(self, view: dict[str, Any]) -> None:
        self.view = view
        st = view["status"]
        text = model.status_text(st, now())
        pf = view["item"].get("pause_from")
        if pf and model.parse_time(pf) > now() and st["type"] != "paused":
            secs = int((model.parse_time(pf) - now()).total_seconds())
            text += f" — pause starts in {model.fmt_secs(max(1, secs))}"
        self.status.set_text(text)
        ctx = self.status.get_style_context()
        for c in ("sw-status-blocking", "sw-status-allowed", "sw-status-idle"):
            ctx.remove_class(c)
        ctx.add_class({"blocking": "sw-status-blocking", "gated": "sw-status-blocking", "allowed": "sw-status-allowed", "unlimited": "sw-status-allowed", "elsewhere": "sw-status-idle"}.get(st["type"], "sw-status-idle"))
        cycle = view.get("cycle")
        self.start_round.set_visible(bool(cycle and cycle["phase"] == "waiting"))
        self.brk.set_visible(bool(view["item"].get("breaks")) and st["type"] in ("blocking", "gated"))
        phase = model.cycle_text(cycle) or model.elapsed_text(view["item"], now()) or ""
        self.phase.set_text(phase)
        self.phase.set_visible(bool(phase))

    # actions ---------------------------------------------------------------

    def _target(self) -> dict[str, Any]:
        return item_target(self.item_id)

    def _start_round(self, _b: Gtk.Button) -> None:
        try:
            self.win.client.start_round(self.item_id)
        except DaemonError as e:
            dialogs.error(self.win, e)
        self.win.refresh(True)

    def _break(self, _b: Gtk.Button) -> None:
        dialogs.take_break(self.win, self.win.client, self.view["item"])
        self.win.refresh(True)

    def _toggle(self, _sw: Gtk.Switch, state: bool) -> bool:
        item = dict(self.view["item"])
        item["enabled"] = state
        ok = dialogs.with_unlock(self.win, self.win.client, self._target(), lambda: self.win.client.update_item(item))
        if not ok:
            GLib.idle_add(self.win.refresh, True)
        else:
            self.win.refresh(True)
        return True

    def _edit(self, _b: Gtk.Button) -> None:
        self.win.edit_item(self.view["item"])

    def _pause(self, _b: Gtk.Button) -> None:
        menu = Gtk.Menu()
        for m in (5, 15, 30, 60):
            mi = Gtk.MenuItem(label=f"Pause for {model.fmt_minutes(m)}")
            mi.connect("activate", lambda _w, m=m: self._do_pause(m))
            menu.append(mi)
        menu.show_all()
        menu.popup_at_pointer(None)

    def _do_pause(self, minutes: int) -> None:
        dialogs.with_unlock(self.win, self.win.client, self._target(), lambda: self.win.client.pause(self.item_id, minutes))
        self.win.refresh(True)

    def _unlock(self, _b: Gtk.Button) -> None:
        if dialogs.run_unlock(self.win, self.win.client, self._target()):
            dialogs.message(self.win, "Unlocked for 5 minutes", "You can loosen or delete this rule now. It locks again by itself.")
        self.win.refresh(True)

    def _delete(self, _b: Gtk.Button) -> None:
        if not dialogs.confirm(self.win, f"Delete “{self.view['item']['name']}”?", "This removes the rule and its settings.", "Delete"):
            return
        dialogs.with_unlock(self.win, self.win.client, self._target(), lambda: self.win.client.delete_item(self.item_id))
        self.win.refresh(True)


class MainWindow(Gtk.ApplicationWindow):
    def __init__(self, app: Gtk.Application, client: Client) -> None:
        super().__init__(application=app, title="Stillwater")
        self.client = client
        self.set_default_size(820, 600)
        self.set_icon_name("stillwater")
        self.connect("delete-event", self._on_close)
        self._last_items: str | None = None
        self._week_key: str | None = None
        self._views: list[dict[str, Any]] = []
        self.rows: dict[int, ItemRow] = {}
        self.presets: list[str] = sorted(p.stem for p in data_dir("presets").glob("*.txt"))
        self.templates = model.load_templates(data_dir("templates"))
        model.WEEK_START = int(model.load_prefs().get("week_start", 0)) % 7

        hb = Gtk.HeaderBar(show_close_button=True, title="Stillwater")
        self.set_titlebar(hb)
        new = Gtk.Button.new_from_icon_name("list-add-symbolic", Gtk.IconSize.BUTTON)
        new.set_tooltip_text("New rule")
        new.connect("clicked", lambda _b: self.edit_item(None))
        hb.pack_start(new)
        tmpl = Gtk.MenuButton(label="From template")
        menu = Gtk.Menu()
        for t in self.templates:
            mi = Gtk.MenuItem(label=t["name"])
            mi.set_tooltip_text(t.get("description", ""))
            mi.connect("activate", lambda _w, t=t: self.from_template(t))
            menu.append(mi)
        menu.show_all()
        tmpl.set_popup(menu)
        hb.pack_start(tmpl)

        self.banner = Gtk.InfoBar(message_type=Gtk.MessageType.WARNING, show_close_button=False)
        self.banner_label = Gtk.Label(wrap=True, xalign=0)
        self.banner.get_content_area().add(self.banner_label)
        self.banner.set_no_show_all(True)

        stack = Gtk.Stack(transition_type=Gtk.StackTransitionType.CROSSFADE, hexpand=True)
        self.stack = stack
        side = self._sidebar()
        body = Gtk.Box()
        body.pack_start(side, False, False, 0)
        # Clear of the curve round the play button, which reaches this far in.
        stack.set_margin_start(22)
        body.pack_start(stack, True, True, 0)
        outer = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        outer.pack_start(self.banner, False, False, 0)
        over = Gtk.Overlay()
        over.add(body)
        self.mini.float_play(over, side)
        outer.pack_start(over, True, True, 0)
        self.add(outer)

        stack.add_titled(self._writer_page(), "writer", "Writer")
        stack.add_titled(self._blocks_page(), "blocks", "Rules")
        stack.add_titled(self._focus_page(), "focus", "Focus")
        from .noisepage import NoisePage

        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        scroll.add(NoisePage(app.noise))
        stack.add_titled(scroll, "noise", "Noise")
        from .stats import StatsPage

        self.stats_page = StatsPage(self, self.client)
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        scroll.add(self.stats_page)
        stack.add_titled(scroll, "stats", "Stats")
        stack.add_titled(self._browsers_page(), "browsers", "Browsers")
        stack.add_titled(self._settings_page(), "settings", "Settings")
        self.show_all()
        self._show_writer_nav(bool(model.load_prefs().get("writer_in_sidebar", True)))
        self.show_page("blocks")
        self.refresh(True)
        GLib.timeout_add_seconds(REFRESH_SECS, self.refresh)

    def _on_close(self, *_a: Any) -> bool:
        # Keep running in the panel when there is one.
        if XApp is not None:
            self.hide()
            return True
        return False

    # navigation ------------------------------------------------------------

    def _sidebar(self) -> Gtk.Widget:
        """Pages with icons; Settings stays pinned to the bottom."""
        self.nav_rows: dict[str, tuple[Gtk.ListBox, Gtk.ListBoxRow]] = {}
        self._nav_busy = False

        def nav_list(pages: tuple[tuple[str, str, str], ...]) -> Gtk.ListBox:
            lb = Gtk.ListBox(selection_mode=Gtk.SelectionMode.SINGLE)
            lb.get_style_context().add_class("sw-nav")
            for name, icon, title in pages:
                row = Gtk.ListBoxRow()
                row.page = name  # type: ignore[attr-defined]
                box = Gtk.Box(spacing=10, margin_start=12, margin_end=12, margin_top=9, margin_bottom=9)
                box.add(Gtk.Image.new_from_icon_name(icon, Gtk.IconSize.MENU))
                box.add(Gtk.Label(label=title, xalign=0))
                row.add(box)
                lb.add(row)
                self.nav_rows[name] = (lb, row)
            lb.connect("row-selected", self._nav_selected)
            return lb

        top = nav_list(
            (
                ("writer", "accessories-text-editor-symbolic", "Writer"),
                ("blocks", "action-unavailable-symbolic", "Rules"),
                ("focus", "alarm-symbolic", "Focus"),
                ("noise", "audio-volume-high-symbolic", "Noise"),
                ("stats", "utilities-system-monitor-symbolic", "Stats"),
                ("browsers", "web-browser-symbolic", "Browsers"),
            )
        )
        bottom = nav_list((("settings", "emblem-system-symbolic", "Settings"),))
        side = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        side.set_size_request(170, -1)
        side.get_style_context().add_class("sidebar")
        side.get_style_context().add_class("sw-side")
        brand = Gtk.Box(spacing=10, margin_start=12, margin_end=12, margin_top=14, margin_bottom=12)
        logo = Gtk.Image.new_from_icon_name("stillwater", Gtk.IconSize.DIALOG)
        logo.set_pixel_size(36)
        brand.add(logo)
        name = Gtk.Label(label="Stillwater", xalign=0)
        name.get_style_context().add_class("sw-brand")
        brand.add(name)
        side.pack_start(brand, False, False, 0)
        side.pack_start(top, True, True, 0)
        side.pack_end(bottom, False, False, 0)
        from .noisepage import MiniPlayer

        self.mini = MiniPlayer(self.get_application().noise)
        side.pack_end(self.mini, False, False, 0)
        # Writer's row is shown or hidden from Settings.
        self.nav_rows["writer"][1].set_no_show_all(True)
        return side

    def _set_week_start(self, n: int) -> None:
        model.save_prefs(week_start=n)
        model.WEEK_START = n
        self.week.offset = 0
        self.week.area.queue_draw()

    def _show_writer_nav(self, on: bool) -> None:
        row = self.nav_rows["writer"][1]
        row.set_visible(on)
        if on:
            model.reveal(row)
        self.focus_writer.set_visible(not on)
        if not on:
            model.reveal(self.focus_writer)
        if not on and self.stack.get_visible_child_name() == "writer":
            self.show_page("focus")

    def _writer_page(self) -> Gtk.Widget:
        from .writer import DOCS_DIR

        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin=16)
        scroll.add(box)
        box.add(section("Writer"))
        box.add(dim(
            "Full-screen writing you can't leave until you reach a word, character or time goal. "
            "Every website is blocked and other apps are minimised until then. A word or character "
            "goal ends after its time limit at the latest."
        ))
        row = Gtk.Box(spacing=8)
        start = Gtk.Button(label="Start writing…")
        start.get_style_context().add_class("suggested-action")
        start.connect("clicked", lambda _b: launch_writer())
        row.add(start)
        folder = Gtk.Button(label="Open the documents folder")
        folder.connect("clicked", lambda _b: self._open_writer_folder(DOCS_DIR))
        row.add(folder)
        box.add(row)
        box.add(section("Recent writing"))
        self.writer_docs = Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE)
        self.writer_docs.get_style_context().add_class("frame")
        box.add(self.writer_docs)
        self._fill_writer_docs(DOCS_DIR)
        return scroll

    def _open_writer_folder(self, path: Path) -> None:
        path.mkdir(parents=True, exist_ok=True)
        Gio.AppInfo.launch_default_for_uri(path.as_uri(), None)

    def _fill_writer_docs(self, path: Path) -> None:
        for r in self.writer_docs.get_children():
            r.destroy()
        try:
            docs = sorted(path.glob("*.txt"), key=lambda p: p.stat().st_mtime, reverse=True)[:15]
        except OSError:
            docs = []
        if not docs:
            empty = dim("Nothing yet. What you write is saved here as plain text.")
            empty.set_margin_top(10)
            empty.set_margin_bottom(10)
            empty.set_margin_start(10)
            self.writer_docs.add(empty)
        for d in docs:
            r = Gtk.Box(spacing=8, margin=8)
            r.add(Gtk.Label(label=d.stem, xalign=0, hexpand=True, ellipsize=Pango.EllipsizeMode.END))
            try:
                words = len(d.read_text(errors="replace").split())
            except OSError:
                words = 0
            r.add(dim(f"{words:,} words"))
            b = Gtk.Button(label="Open")
            b.connect("clicked", lambda _b, d=d: Gio.AppInfo.launch_default_for_uri(d.as_uri(), None))
            r.add(b)
            self.writer_docs.add(r)
        self.writer_docs.show_all()

    def _nav_selected(self, lb: Gtk.ListBox, row: Gtk.ListBoxRow | None) -> None:
        if row is None or self._nav_busy:
            return
        self.show_page(row.page)  # type: ignore[attr-defined]

    def show_page(self, name: str) -> None:
        self._nav_busy = True
        for lb, row in self.nav_rows.values():
            if self.nav_rows[name][0] is lb:
                lb.select_row(self.nav_rows[name][1])
            else:
                lb.unselect_all()
        self._nav_busy = False
        self.stack.set_visible_child_name(name)
        if name == "stats":
            self.stats_page.load()
        if name == "writer":
            from .writer import DOCS_DIR

            self._fill_writer_docs(DOCS_DIR)

    # pages -----------------------------------------------------------------

    def _show_view(self) -> None:
        week = self.view_week.get_active()
        self.week.set_visible(week)
        if week:
            model.reveal(self.week)
        self.list.set_visible(not week and bool(self._views))
        self.empty.set_visible(not self._views)

    def _blocks_page(self) -> Gtk.Widget:
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin=16)
        scroll.add(box)
        bar = Gtk.Box(spacing=0, halign=Gtk.Align.END)
        bar.get_style_context().add_class("linked")
        self.view_list = Gtk.RadioButton.new_with_label(None, "List")
        self.view_week = Gtk.RadioButton.new_with_label_from_widget(self.view_list, "Week")
        for b, icon in ((self.view_list, "view-list-symbolic"), (self.view_week, "x-office-calendar-symbolic")):
            b.set_mode(False)
            b.set_image(Gtk.Image.new_from_icon_name(icon, Gtk.IconSize.BUTTON))
            b.set_always_show_image(True)
            bar.add(b)
        self.view_week.set_tooltip_text("See when each rule is in force this week")
        box.add(bar)
        self.list = Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE)
        self.list.get_style_context().add_class("frame")
        self.empty = dim("No rules yet. Use + or a template, or start a focus session.")
        box.add(self.empty)
        from .week import WeekView

        self.week = WeekView(on_edit=self.edit_item)
        self.week.set_no_show_all(True)
        self.view_week.connect("toggled", lambda _b: self._show_view())
        box.add(self.week)
        box.add(self.list)
        self.footer = dim("")
        box.add(self.footer)
        return scroll

    def _focus_page(self) -> Gtk.Widget:
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin=16)
        box.add(section("What to block"))
        box.add(dim("Tick as many as you like; they are stacked into one session."))
        self.f_lists: dict[int, Gtk.CheckButton] = {}
        lists = Gtk.FlowBox(selection_mode=Gtk.SelectionMode.NONE, max_children_per_line=3, column_spacing=12, homogeneous=True)
        for i, t in enumerate(self.templates):
            label = f"{t['name']} (Monk mode: only its sites)" if t.get("focus") else t["name"]
            cb = Gtk.CheckButton(label=label, active=t["name"] == "Social media")
            cb.connect("toggled", lambda _w: self._focus_lists_changed())
            self.f_lists[i] = cb
            lists.add(cb)
        box.add(lists)
        self.f_rules_label = Gtk.Label(xalign=0)
        self.f_rules_label.set_markup("<b>Your rules</b>")
        box.add(self.f_rules_label)
        self.f_rules_box = Gtk.FlowBox(selection_mode=Gtk.SelectionMode.NONE, max_children_per_line=3, column_spacing=12, homogeneous=True)
        self.f_rules: dict[int, Gtk.CheckButton] = {}
        box.add(self.f_rules_box)
        row = Gtk.Box(spacing=8)
        self.f_also = Gtk.Label(label="Also block:")
        row.add(self.f_also)
        self.f_targets = Gtk.Entry(placeholder_text="reddit.com, youtube.com, exe:steam …", hexpand=True)
        row.add(self.f_targets)
        box.add(row)
        self.f_lock = Gtk.CheckButton(label="Lock it until the session ends (no way to stop early)", active=True)
        box.add(self.f_lock)
        self.f_dnd = Gtk.CheckButton(label="Do Not Disturb while I focus (notifications are held back)", active=True)
        box.add(self.f_dnd)

        box.add(section("Block for a while"))
        row = Gtk.Box(spacing=8)
        self.f_minutes = Gtk.SpinButton.new_with_range(5, 24 * 60, 5)
        self.f_minutes.set_value(60)
        row.add(self.f_minutes)
        row.add(Gtk.Label(label="minutes"))
        for m in (25, 60, 120, 240):
            b = Gtk.Button(label=model.fmt_minutes(m))
            b.connect("clicked", lambda _b, m=m: self.f_minutes.set_value(m))
            row.add(b)
        start = Gtk.Button(label="Start")
        start.get_style_context().add_class("suggested-action")
        start.connect("clicked", lambda _b: self.start_session("timer"))
        row.pack_end(start, False, False, 0)
        box.add(row)

        box.add(section("Pomodoro"))
        row = Gtk.Box(spacing=8)
        self.p_work = Gtk.SpinButton.new_with_range(1, 600, 5)
        self.p_work.set_value(25)
        self.p_break = Gtk.SpinButton.new_with_range(0, 600, 1)
        self.p_break.set_value(5)
        self.p_rounds = Gtk.SpinButton.new_with_range(1, 48, 1)
        self.p_rounds.set_value(4)
        for w in (self.p_work, Gtk.Label(label="min focus,"), self.p_break, Gtk.Label(label="min break, ×"), self.p_rounds):
            row.add(w)
        b = Gtk.Button(label="Start")
        b.connect("clicked", lambda _b: self.start_session("pomodoro"))
        row.pack_end(b, False, False, 0)
        box.add(row)
        row = Gtk.Box(spacing=8)
        self.p_long_on = Gtk.CheckButton(label="Long break of")
        self.p_long = Gtk.SpinButton.new_with_range(1, 600, 5)
        self.p_long.set_value(15)
        self.p_every = Gtk.SpinButton.new_with_range(2, 48, 1)
        self.p_every.set_value(4)
        for w in (self.p_long_on, self.p_long, Gtk.Label(label="min after every"), self.p_every, Gtk.Label(label="rounds")):
            row.add(w)
        box.add(row)
        self.p_manual = Gtk.CheckButton(label="I start each focus round myself (breaks last until I press Start)")
        box.add(self.p_manual)
        prefs = model.load_prefs()
        self.p_sounds = Gtk.CheckButton(label="Play a sound at each change", active=bool(prefs.get("sounds", True)))
        self.p_sounds.connect("toggled", lambda w: model.save_prefs(sounds=w.get_active()))
        box.add(self.p_sounds)
        box.add(dim("Blocked while you focus, open during breaks. You get a notification at each change."))

        # Writer lives here too when it is not in the sidebar.
        self.focus_writer = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        self.focus_writer.add(section("Writer"))
        row = Gtk.Box(spacing=8)
        row.add(dim("Full-screen writing you can't leave until you reach a word, character or time goal."))
        b = Gtk.Button(label="Open Stillwater Writer…")
        b.connect("clicked", lambda _b: launch_writer())
        row.pack_end(b, False, False, 0)
        self.focus_writer.add(row)
        self.focus_writer.set_no_show_all(True)
        box.add(self.focus_writer)

        box.add(section("Saved sessions"))
        row = Gtk.Box(spacing=8)
        self.saved_combo = Gtk.ComboBoxText(hexpand=True)
        row.add(self.saved_combo)
        for label, cb in (("Load", self._load_saved), ("Save as…", self._save_session), ("Delete", self._delete_saved)):
            b = Gtk.Button(label=label)
            b.connect("clicked", lambda _b, cb=cb: cb())
            row.add(b)
        box.add(row)
        box.add(dim("Keep what to block and your timer or Pomodoro settings, to fill this page in again later."))
        self._fill_saved()

        box.add(section("Stopwatch"))
        row = Gtk.Box(spacing=8)
        row.add(dim("Block until you stop it, and see how long you kept going (no lock)."))
        b = Gtk.Button(label="Start")
        b.connect("clicked", lambda _b: self.start_session("stopwatch"))
        row.pack_end(b, False, False, 0)
        box.add(row)
        return box

    # saved focus sessions -------------------------------------------------

    def _session_form(self) -> dict[str, Any]:
        return {
            "lists": [self.templates[i]["name"] for i, cb in self.f_lists.items() if cb.get_active()],
            "rules": [rid for rid, cb in self.f_rules.items() if cb.get_active()],
            "targets": self.f_targets.get_text(),
            "lock": self.f_lock.get_active(),
            "minutes": int(self.f_minutes.get_value()),
            "work": int(self.p_work.get_value()),
            "break": int(self.p_break.get_value()),
            "rounds": int(self.p_rounds.get_value()),
            "long_on": self.p_long_on.get_active(),
            "long": int(self.p_long.get_value()),
            "every": int(self.p_every.get_value()),
            "manual": self.p_manual.get_active(),
            "dnd": self.f_dnd.get_active(),
        }

    def _fill_saved(self, select: str | None = None) -> None:
        self.saved_combo.remove_all()
        for s in model.load_prefs().get("saved_sessions", []):
            self.saved_combo.append(s["name"], s["name"])
        if select:
            self.saved_combo.set_active_id(select)
        else:
            self.saved_combo.set_active(0)

    def _save_session(self) -> None:
        name = dialogs.ask_text(self, "Save session", "A name for these settings:", self.saved_combo.get_active_id() or "")
        if not name:
            return
        saved = [s for s in model.load_prefs().get("saved_sessions", []) if s["name"] != name]
        saved.append({"name": name, **self._session_form()})
        model.save_prefs(saved_sessions=sorted(saved, key=lambda s: s["name"].lower()))
        self._fill_saved(name)

    def _load_saved(self) -> None:
        name = self.saved_combo.get_active_id()
        s = next((s for s in model.load_prefs().get("saved_sessions", []) if s["name"] == name), None)
        if not s:
            return
        lists = s.get("lists")
        if lists is None:  # saved before lists could be stacked
            tid = s.get("template", "custom")
            lists = [self.templates[int(tid)]["name"]] if tid.isdigit() and int(tid) < len(self.templates) else []
        for i, cb in self.f_lists.items():
            cb.set_active(self.templates[i]["name"] in lists)
        for rid, cb in self.f_rules.items():
            cb.set_active(rid in s.get("rules", []))
        self.f_targets.set_text(s.get("targets", ""))
        self.f_lock.set_active(bool(s.get("lock", True)))
        self.f_minutes.set_value(s.get("minutes", 60))
        self.p_work.set_value(s.get("work", 25))
        self.p_break.set_value(s.get("break", 5))
        self.p_rounds.set_value(s.get("rounds", 4))
        self.p_long_on.set_active(bool(s.get("long_on")))
        self.p_long.set_value(s.get("long", 15))
        self.p_every.set_value(s.get("every", 4))
        self.p_manual.set_active(bool(s.get("manual")))
        self.f_dnd.set_active(bool(s.get("dnd", True)))

    def _delete_saved(self) -> None:
        name = self.saved_combo.get_active_id()
        if not name:
            return
        model.save_prefs(saved_sessions=[s for s in model.load_prefs().get("saved_sessions", []) if s["name"] != name])
        self._fill_saved()

    def _browsers_page(self) -> Gtk.Widget:
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin=16)
        box.add(section("Browser extensions"))
        self.ext_label = Gtk.Label(xalign=0, wrap=True, selectable=True)
        box.add(self.ext_label)
        box.add(section("Finishing setup"))
        box.add(
            dim(
                "Brave: restart it once after installing; Stillwater's extension is installed by policy (see brave://policy). "
                "Then open brave://extensions → Stillwater → Details and turn on “Allow in Incognito” "
                "(only needed if private windows are allowed in Settings)."
            )
        )
        box.add(
            dim(
                "Firefox: the extension must be signed by Mozilla before Firefox accepts it (scripts/sign-firefox.sh). "
                "Until then websites are still blocked through the hosts file. Private windows: about:addons → Stillwater → Run in Private Windows."
            )
        )
        box.add(
            dim(
                "With “Close browsers without the extension” on, a browser whose extension is off, missing or not allowed "
                "in private windows gets a 15-second warning and is then closed. Browsers Stillwater does not support are closed too."
            )
        )
        return box

    def _settings_page(self) -> Gtk.Widget:
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin=16)
        scroll.add(box)
        self.s_widgets: dict[str, Gtk.Widget] = {}
        box.add(section("Display"))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Time format:"))
        self.s_clock = Gtk.ComboBoxText()
        self.s_clock.append("12", "12-hour (1:30 PM)")
        self.s_clock.append("24", "24-hour (13:30)")
        self.s_clock.set_active_id("12")
        self.s_clock.connect("changed", lambda w: self._apply_setting("clock_24h", w.get_active_id() == "24"))
        row.add(self.s_clock)
        box.add(row)
        box.add(dim("Used here, in the panel, on the block page, in notifications and by stillwaterctl."))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="First day of the week:"))
        first = Gtk.ComboBoxText()
        for n, name in enumerate(("Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday")):
            first.append(str(n), name)
        first.set_active_id(str(model.WEEK_START))
        first.connect("changed", lambda w: self._set_week_start(int(w.get_active_id() or 0)))
        row.add(first)
        box.add(row)
        box.add(dim("Used by the week views and the day lists in the rule editor."))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Weekly allowances renew on:"))
        self.s_renew = Gtk.ComboBoxText()
        for n, name in enumerate(model.WEEKDAY_NAMES):
            self.s_renew.append(str(n), name)
        self.s_renew.set_active_id("0")
        self.s_renew.connect("changed", lambda w: self._apply_setting("week_starts_on", int(w.get_active_id() or 0)))
        row.add(self.s_renew)
        box.add(row)
        self.s_renew_note = dim(
            "When “10 hours a week” and other weekly allowances start again; shown in the week views as an orange line. "
            "A change never renews early: the current week runs on to the new day. It counts as loosening (settings lock)."
        )
        box.add(self.s_renew_note)
        ws = Gtk.CheckButton(label="Show Writer in the sidebar", active=bool(model.load_prefs().get("writer_in_sidebar", True)))
        ws.connect("toggled", lambda w: (model.save_prefs(writer_in_sidebar=w.get_active()), self._show_writer_nav(w.get_active())))
        box.add(ws)
        box.add(dim("Off: Writer is on the Focus page instead."))
        sw = Gtk.CheckButton(label="On-screen readout of allowance time used and left, and why you came in")
        sw.connect("toggled", self._setting_toggled, "usage_hud")
        self.s_widgets["usage_hud"] = sw
        box.add(sw)
        box.add(dim("A small see-through panel that clicks through to what is under it. It shows only during a visit you "
                    "let yourself in for, or while a site or app with a time limit is in front, in the top-right corner of "
                    "the window you are using. Hold Ctrl+Shift and drag it to keep it somewhere else instead."))
        exp = Gtk.Expander(label="Readout appearance")
        exp.add(self._hud_style_box())
        box.add(exp)
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Gentle prompts: the reason you type must be at least"))
        mi = Gtk.SpinButton.new_with_range(1, 200, 5)
        mi.connect("value-changed", lambda w: self._apply_setting("min_intent_chars", int(w.get_value())))
        self.s_widgets["min_intent_chars"] = mi
        row.add(mi)
        row.add(Gtk.Label(label="characters"))
        box.add(row)
        box.add(dim("Lowering it needs the settings lock open."))

        box.add(section("Pauses"))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="At most"))
        pl = Gtk.SpinButton.new_with_range(0, 50, 1)
        pl.connect("value-changed", lambda w: self._apply_setting("pause_limit_per_day", int(w.get_value())))
        self.s_widgets["pause_limit_per_day"] = pl
        row.add(pl)
        row.add(Gtk.Label(label="pauses a day (0 = no limit)"))
        box.add(row)
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="A pause starts"))
        pd = Gtk.SpinButton.new_with_range(0, 60, 1)
        pd.connect("value-changed", lambda w: self._apply_setting("pause_delay_secs", int(w.get_value()) * 60))
        self.s_widgets["pause_delay_secs"] = pd
        row.add(pd)
        row.add(Gtk.Label(label="minutes after you ask for it"))
        box.add(row)
        box.add(dim("Fewer pauses or a longer delay can be set any time; the other way needs the settings lock open."))

        box.add(section("Statistics"))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Keep usage statistics for"))
        sk = Gtk.SpinButton.new_with_range(0, 365, 30)
        sk.connect("value-changed", lambda w: self._apply_setting("stats_keep_days", int(w.get_value())))
        self.s_widgets["stats_keep_days"] = sk
        row.add(sk)
        row.add(Gtk.Label(label="days (0 = don't record)"))
        box.add(row)
        sp = Gtk.CheckButton(label="Count tabs in private windows too")
        sp.connect("toggled", self._setting_toggled, "stats_private")
        self.s_widgets["stats_private"] = sp
        box.add(sp)

        box.add(section("Protection"))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Level:"))
        self.s_level = Gtk.ComboBoxText()
        for k, t in (
            ("none", "None"),
            ("basic", "Basic: browsers need the extension"),
            ("standard", "Standard: + local files, tamper tools, warn about web apps"),
            ("maximum", "Maximum: + family DNS, SafeSearch, close web apps"),
            ("custom", "Custom"),
        ):
            self.s_level.append(k, t)
        self.s_level.connect("changed", self._level_changed)
        row.add(self.s_level)
        box.add(row)
        for key, text in (
            ("extension_enforcement", "Close browsers without the Stillwater extension"),
            ("safe_search", "Force SafeSearch and YouTube Restricted Mode"),
            ("family_dns", "Family-safe DNS (Cloudflare for Families) and block other DNS servers"),
            ("block_file_urls", "Block opening local files in the browser while blocking"),
            ("friend_is_master", "The friend password opens every lock"),
            ("block_tamper_tools", "While a lock is closed, close tools that could undo rules (Date & Time, Users, Timeshift, System Monitor)"),
        ):
            sw = Gtk.CheckButton(label=text)
            sw.connect("toggled", self._setting_toggled, key)
            self.s_widgets[key] = sw
            box.add(sw)
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Private windows:"))
        pw = Gtk.ComboBoxText()
        pw.append("disabled", "Turned off in browsers")
        pw.append("with_extension", "Allowed, with the extension running in them")
        pw.connect("changed", self._setting_changed, "private_windows")
        self.s_widgets["private_windows"] = pw
        row.add(pw)
        box.add(row)
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Other apps that can browse the web:"))
        wa = Gtk.ComboBoxText()
        wa.append("allow", "Leave them alone")
        wa.append("warn", "Warn me")
        wa.append("close", "Close them")
        wa.connect("changed", self._setting_changed, "web_apps")
        self.s_widgets["web_apps"] = wa
        row.add(wa)
        box.add(row)
        self.s_web_exc = Gtk.Entry(placeholder_text="steam, thunderbird …", hexpand=True)
        self.s_web_exc.connect("activate", lambda w: self._apply_setting("web_app_exceptions", model.parse_name_list(w.get_text())))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Fine to keep (program names, Enter to save):"))
        row.add(self.s_web_exc)
        box.add(row)
        self.s_web_seen = dim("")
        box.add(self.s_web_seen)
        self.s_browsers = Gtk.Entry(placeholder_text="all supported browsers", hexpand=True)
        self.s_browsers.connect("activate", lambda w: self._apply_setting("allowed_browsers", model.parse_name_list(w.get_text())))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Browsers you may use (e.g. brave firefox; Enter to save):"))
        row.add(self.s_browsers)
        box.add(row)
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Warn before a scheduled rule starts:"))
        warn = Gtk.SpinButton.new_with_range(0, 60, 1)
        warn.connect("value-changed", self._setting_changed, "warn_before_block_minutes")
        self.s_widgets["warn_before_block_minutes"] = warn
        row.add(warn)
        row.add(Gtk.Label(label="minutes"))
        box.add(row)
        box.add(dim("Turning protection off counts as loosening: it needs the settings lock open."))

        box.add(section("Doom-scroll protection"))
        box.add(dim("Hides endless feeds and short videos on these sites while keeping the rest usable. Turning one off needs the settings lock open."))
        self.pack_checks: dict[str, Gtk.CheckButton] = {}
        for p in sorted(data_dir("packs").glob("*.json")):
            try:
                pack = json.loads(p.read_text())
            except (OSError, json.JSONDecodeError):
                continue
            cb = Gtk.CheckButton(label=pack.get("name", pack.get("id", p.stem)))
            cb.set_tooltip_text(pack.get("description", ""))
            cb.connect("toggled", self._pack_toggled, pack.get("id", p.stem))
            self.pack_checks[pack.get("id", p.stem)] = cb
            box.add(cb)

        box.add(section("AI image blur"))
        box.add(
            dim(
                "Blurs explicit images in web pages. “On this computer” uses a small model (about 0.2 s of CPU per new image, "
                "paused on battery by default). Cloud options use your own API key and send downsized images to that provider; "
                "OpenAI's moderation endpoint is free with an OpenAI key."
            )
        )
        self.if_enabled = Gtk.CheckButton(label="Blur explicit images")
        self.if_enabled.connect("toggled", lambda w: self._apply_filter(enabled=w.get_active()))
        box.add(self.if_enabled)
        self.if_scope = Gtk.ComboBoxText()
        self.if_scope.append("always", "All the time")
        self.if_scope.append("blocks", "Only while a block with “Blur images” is in force")
        self.if_scope.connect("changed", lambda w: self._apply_filter(only_with_blocks=w.get_active_id() == "blocks"))
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="When:"))
        row.add(self.if_scope)
        box.add(row)
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Classify with:"))
        self.if_backend = Gtk.ComboBoxText()
        for k, t in (
            ("local", "This computer (private, uses CPU)"),
            ("openai_moderation", "OpenAI moderation (free with a key)"),
            ("anthropic", "Anthropic Claude"),
            ("openai", "OpenAI GPT"),
            ("gemini", "Google Gemini"),
            ("openrouter", "OpenRouter (any vision model)"),
        ):
            self.if_backend.append(k, t)
        self.if_backend.connect("changed", lambda w: self._apply_filter(backend=w.get_active_id()))
        row.add(self.if_backend)
        box.add(row)
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Model (optional):"))
        self.if_model = Gtk.Entry(placeholder_text="default for the provider", width_chars=32)
        self.if_model.connect("activate", lambda w: self._apply_filter(model=w.get_text().strip()))
        row.add(self.if_model)
        row.add(Gtk.Label(label="Strictness:"))
        self.if_threshold = Gtk.SpinButton.new_with_range(1, 100, 5)
        self.if_threshold.set_tooltip_text("Blur when the model is at least this sure (%). Lower blurs more.")
        self.if_threshold.connect("value-changed", lambda w: self._apply_filter(threshold=int(w.get_value())))
        row.add(self.if_threshold)
        row.add(Gtk.Label(label="%"))
        box.add(row)
        self.if_battery = Gtk.CheckButton(label="Pause on battery (images are shown while paused)")
        self.if_battery.connect("toggled", lambda w: self._apply_filter(pause_on_battery=w.get_active()))
        box.add(self.if_battery)
        row = Gtk.Box(spacing=8)
        self.if_key_label = dim("")
        row.add(self.if_key_label)
        b = Gtk.Button(label="Set API key…")
        b.connect("clicked", self._set_vision_key)
        row.add(b)
        b = Gtk.Button(label="Remove key")
        b.connect("clicked", lambda _b: self._clear_vision_key())
        row.add(b)
        box.add(row)

        box.add(section("Blocklists from the web"))
        box.add(dim("Use these in a rule as preset:NAME. preset:adult is the everyday adult list (about 100 big sites and adult words); "
                    "preset:adult-mega is the complete, actively maintained list from StevenBlack/hosts. Every list is checked for updates weekly."))
        self.lists_label = Gtk.Label(xalign=0, wrap=True, selectable=True)
        box.add(self.lists_label)
        row = Gtk.Box(spacing=8)
        for text, cb in (("Add a list…", self._add_list), ("Remove a list…", self._remove_list), ("Update now", self._refresh_lists)):
            b = Gtk.Button(label=text)
            b.connect("clicked", cb)
            row.add(b)
        box.add(row)

        box.add(section("Saved networks"))
        box.add(dim("Networks your rules can depend on (Where, in a rule). Stillwater keeps how to recognise them, encrypted, never their passwords."))
        self.s_nets = Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE)
        self.s_nets.get_style_context().add_class("frame")
        box.add(self.s_nets)
        row = Gtk.Box(spacing=8)
        b = Gtk.Button(label="Save the network I'm on or near…")
        b.connect("clicked", lambda _b: (dialogs.save_network(self, self.client), self._fill_networks()))
        row.add(b)
        box.add(row)
        self._fill_networks()

        box.add(section("Backup & restore"))
        box.add(dim("Saves every rule and setting to a file (no passwords or keys; a lock's own password only as a hash). Restoring adds the rules; locked rules and locked settings are never loosened."))
        row = Gtk.Box(spacing=8)
        b = Gtk.Button(label="Export backup…")
        b.connect("clicked", self._export_backup)
        row.add(b)
        b = Gtk.Button(label="Restore from backup…")
        b.connect("clicked", self._import_backup)
        row.add(b)
        box.add(row)

        box.add(section("Settings lock"))
        self.s_lock_label = dim("")
        box.add(self.s_lock_label)
        row = Gtk.Box(spacing=8)
        self.s_lock_kind = Gtk.ComboBoxText()
        for k, t in (
            ("until", "Locked for a set time"),
            ("cooldown", "Cooldown (wait before unlocking)"),
            ("code", "Random code to type"),
            ("friend", "Friend password"),
            ("password", "A password of your own"),
            ("restart", "Restart the computer to unlock"),
        ):
            self.s_lock_kind.append(k, t)
        self.s_lock_kind.set_active_id("until")
        row.add(self.s_lock_kind)
        self.s_lock_time = dialogs.DurationPicker(default="1h")
        row.add(self.s_lock_time)
        self.s_lock_kind.connect("changed", lambda w: self.s_lock_time.set_visible(w.get_active_id() in ("until", "cooldown")))
        box.add(row)
        row = Gtk.Box(spacing=8)
        b = Gtk.Button(label="Lock settings")
        b.connect("clicked", self._lock_settings)
        row.add(b)
        b = Gtk.Button(label="Open settings lock")
        b.connect("clicked", lambda _b: dialogs.run_unlock(self, self.client, PROTECTION) and self.refresh(True))
        row.add(b)
        box.add(row)
        box.add(dim("Locked for a set time: nothing can be loosened until the time is up. Cooldown: unlocking starts a wait of that length. The settings lock also guards uninstalling Stillwater."))

        box.add(section("Friend password"))
        self.s_friend = dim("")
        box.add(self.s_friend)
        b = Gtk.Button(label="Set or replace…", halign=Gtk.Align.START)
        b.connect("clicked", lambda _b: (dialogs.friend_password(self, self.client), self.refresh(True)))
        box.add(b)

        box.add(section("Nuclear mode"))
        box.add(
            dim(
                "Turns off sudo, su and desktop password prompts for a while, so Stillwater cannot be switched off even with your "
                "password. It ends by itself; only the friend password ends it early. The first time is a 5-minute trial. "
                "Recovery steps: /usr/local/share/doc/stillwater/RECOVERY.md"
            )
        )
        self.n_label = Gtk.Label(xalign=0)
        box.add(self.n_label)
        row = Gtk.Box(spacing=8)
        self.n_hours = Gtk.SpinButton.new_with_range(1, 24, 1)
        self.n_hours.set_value(2)
        row.add(self.n_hours)
        row.add(Gtk.Label(label="hours"))
        self.n_boot = Gtk.CheckButton(label="Also remove recovery-mode boot entries")
        row.add(self.n_boot)
        b = Gtk.Button(label="Start nuclear mode…")
        b.get_style_context().add_class("destructive-action")
        b.connect("clicked", self._nuclear)
        row.pack_end(b, False, False, 0)
        box.add(row)
        b = Gtk.Button(label="End early with the friend password…", halign=Gtk.Align.START)
        b.connect("clicked", self._nuclear_release)
        box.add(b)

        box.add(section("Device block"))
        box.add(
            dim(
                "Keeps the screen locked, keeps you logged out, or keeps the computer off for a while (at most 24 hours). "
                "The first time is a 5-minute trial. Only the friend password ends it early — from a text console "
                "(Ctrl+Alt+F3): stillwaterctl device release."
            )
        )
        self.d_label = Gtk.Label(xalign=0)
        box.add(self.d_label)
        row = Gtk.Box(spacing=8)
        self.d_action = Gtk.ComboBoxText()
        self.d_action.append("lock_screen", "Lock the screen")
        self.d_action.append("log_out", "Log out")
        self.d_action.append("shutdown", "Shut down")
        self.d_action.set_active_id("lock_screen")
        row.add(self.d_action)
        row.add(Gtk.Label(label="for"))
        self.d_minutes = Gtk.SpinButton.new_with_range(5, 1440, 5)
        self.d_minutes.set_value(30)
        row.add(self.d_minutes)
        row.add(Gtk.Label(label="minutes"))
        b = Gtk.Button(label="Start device block…")
        b.get_style_context().add_class("destructive-action")
        b.connect("clicked", self._device)
        row.pack_end(b, False, False, 0)
        box.add(row)

        box.add(section("Emergency stop"))
        box.add(dim("Turns every rule off at once. It needs every lock open — or the friend password, if it is a master key."))
        row = Gtk.Box(spacing=8)
        b = Gtk.Button(label="Emergency stop")
        b.get_style_context().add_class("destructive-action")
        b.connect("clicked", self._emergency)
        row.add(b)
        box.add(row)
        self._settings_cache: dict[str, Any] | None = None
        self._updating_settings = False
        return scroll

    # data ------------------------------------------------------------------

    @model.keep_timer
    def refresh(self, force: bool = False) -> bool:
        try:
            st = self.client.status()
        except DaemonError as e:
            self._show_banner(model.ERROR_HINTS.get(e.code, e.message))
            return True
        self._show_banner(None)
        seen = st.get("web_apps", [])
        self.s_web_seen.set_text(("Running now with their own web engine: " + ", ".join(seen)) if seen else "")
        before = model.CLOCK_24H
        self._update_settings(st, force)
        force = force or model.CLOCK_24H != before
        views = st.get("items", [])
        key = json.dumps([v["item"] for v in views] + [[v["locked"] for v in views]], sort_keys=True)
        if force or key != self._last_items:
            self._last_items = key
            for r in self.list.get_children():
                self.list.remove(r)
            self.rows = {}
            order = sorted(views, key=lambda v: (not model.is_active(v["status"]), v["item"]["id"]))
            for v in order:
                row = ItemRow(self, v)
                self.rows[v["item"]["id"]] = row
                self.list.add(row)
            self.list.show_all()
        else:
            for v in views:
                if (r := self.rows.get(v["item"]["id"])) is not None:
                    r.update(v)
        self._views = views
        self._fill_focus_rules()
        if force or key != self._week_key:
            self._week_key = key
            self.week.set_items([v["item"] for v in views])
        self.week.area.queue_draw()
        self._show_view()
        blocking = sum(1 for v in views if v["status"]["type"] == "blocking")
        self.footer.set_text(f"{blocking} blocking now · {st.get('hosts_entries', 0)} hosts entries · version {st.get('version', '?')}")
        self._update_browsers(st)
        app = self.get_application()
        if isinstance(app, StillwaterApp):
            app.update_tray(blocking)
        return True

    def _show_banner(self, text: str | None) -> None:
        if text:
            self.banner_label.set_text(text)
            self.banner.show()
            self.banner_label.show()
        else:
            self.banner.hide()

    def _update_browsers(self, st: dict[str, Any]) -> None:
        lines = []
        if not st.get("watcher_connected"):
            lines.append("⚠ The watcher is not running, so allowances, window rules and the browser link are off.")
        exts = st.get("extensions", [])
        if not exts:
            lines.append("No browser extension is connected right now.")
        for e in exts:
            bits = [f"v{e.get('version', '?')}"]
            bits.append("installed by policy" if e.get("install_type") == "admin" else f"install: {e.get('install_type') or 'unknown'}")
            if (self._settings_cache or {}).get("private_windows", "disabled") == "disabled":
                bits.append("private windows turned off")
            else:
                bits.append("private windows ✓" if e.get("incognito_allowed") else "NOT allowed in private windows: turn on “Allow in Incognito”")
            if e.get("pid") is None:
                bits.append("unverified")
            lines.append(f"• {e.get('browser', '?').title()}: " + ", ".join(bits))
        self.ext_label.set_text("\n".join(lines))

    def _update_settings(self, st: dict[str, Any], force: bool) -> None:
        if not force and self._settings_cache is not None and not self.is_active():
            return
        try:
            s = self.client.settings()
        except DaemonError:
            return
        nu = st.get("nuclear_until")
        if nu:
            self.n_label.set_markup(f"<b>On until {GLib.markup_escape_text(model.fmt_clock(model.parse_time(nu), now()))}</b>: no admin rights.")
        else:
            self.n_label.set_text("Off." + ("" if st.get("nuclear_trial_done") else " The first start is a 5-minute trial."))
        dv = st.get("device")
        if dv:
            what = {"lock_screen": "screen locked", "log_out": "logged out", "shutdown": "computer off"}.get(dv["action"], dv["action"])
            self.d_label.set_markup(f"<b>On until {GLib.markup_escape_text(model.fmt_clock(model.parse_time(dv['until']), now()))}</b>: {what}.")
        else:
            self.d_label.set_text("Off." + ("" if st.get("device_trial_done") else " The first start is a 5-minute trial."))
        self.if_key_label.set_text("An API key is stored." if st.get("vision_key_set") else "No API key stored.")
        self.s_friend.set_text("A friend password is set." if st.get("friend_password_set") else "No friend password yet.")
        self.s_lock_label.set_text(model.lock_text(s.get("protection_lock")) if s.get("protection_lock") else "Settings are not locked.")
        try:
            lists = self.client.lists()
        except DaemonError:
            lists = []
        self.lists_label.set_text("\n".join(f"• preset:{i['preset']} — {model.list_status(i)}" for i in lists) or "No lists.")
        if s == self._settings_cache and not force:
            return
        self._settings_cache = s
        self._updating_settings = True
        model.CLOCK_24H = bool(s.get("clock_24h"))
        self.s_clock.set_active_id("24" if model.CLOCK_24H else "12")
        model.RENEW_DAY = int(s.get("week_starts_on", 0)) % 7
        self.s_renew.set_active_id(str(model.RENEW_DAY))
        tr = s.get("week_transition")
        model.RENEW_AFTER = tr["until"] if tr else None
        if not tr:
            self.s_renew_note.set_text(
                "When “10 hours a week” and other weekly allowances start again; shown in the week views as an orange line. "
                "A change never renews early: the current week runs on to the new day. It counts as loosening (settings lock)."
            )
        if tr:
            self.s_renew_note.set_text(
                f"This week runs from {model.fmt_date(tr['from'])} until {model.fmt_date(tr['until'])}, then weeks start on "
                f"{model.WEEKDAY_NAMES[model.RENEW_DAY]}."
            )
        for k, w in self.s_widgets.items():
            if isinstance(w, Gtk.CheckButton):
                w.set_active(bool(s.get(k)))
            elif isinstance(w, Gtk.ComboBoxText):
                w.set_active_id(s.get(k, "allow" if k == "web_apps" else "disabled"))
            elif isinstance(w, Gtk.SpinButton):
                if k == "pause_delay_secs":
                    w.set_value(int(s.get(k, 0)) // 60)
                elif k == "pause_limit_per_day":
                    w.set_value(int(s.get(k, 0)))
                elif k == "stats_keep_days":
                    w.set_value(int(s.get(k, 90)))
                else:
                    w.set_value(s.get(k, 40 if k == "min_intent_chars" else 5))
        self.s_level.set_active_id(model.protection_level(s))
        if not self.s_web_exc.has_focus():
            self.s_web_exc.set_text(" ".join(s.get("web_app_exceptions", [])))
        if not self.s_browsers.has_focus():
            self.s_browsers.set_text(" ".join(s.get("allowed_browsers", [])))
        for pid, cb in self.pack_checks.items():
            cb.set_active(pid in s.get("packs", []))
        f = s.get("image_filter", {})
        self.if_enabled.set_active(bool(f.get("enabled")))
        self.if_scope.set_active_id("blocks" if f.get("only_with_blocks") else "always")
        self.if_backend.set_active_id(f.get("backend", "local"))
        if not self.if_model.has_focus():
            self.if_model.set_text(f.get("model", ""))
        self.if_threshold.set_value(f.get("threshold", 70))
        self.if_battery.set_active(bool(f.get("pause_on_battery", True)))
        self._updating_settings = False

    def _apply_setting(self, key: str, value: Any) -> None:
        if self._updating_settings or self._settings_cache is None:
            return
        s = dict(self._settings_cache)
        s[key] = value
        dialogs.with_unlock(self, self.client, PROTECTION, lambda: self.client.update_settings(s))
        self._settings_cache = None
        self.refresh(True)

    def _apply_filter(self, **changes: Any) -> None:
        if self._updating_settings or self._settings_cache is None:
            return
        f = dict(self._settings_cache.get("image_filter", {}))
        if all(f.get(k) == v for k, v in changes.items()):
            return
        f.update(changes)
        self._apply_setting("image_filter", f)

    def _set_vision_key(self, _b: Gtk.Button) -> None:
        key = dialogs.ask_secret(self, "API key", "Paste the API key for the chosen provider. It is stored readable by root only and is never shown again.")
        if key:
            try:
                self.client.set_vision_key(key)
            except DaemonError as e:
                dialogs.error(self, e)
        self.refresh(True)

    def _clear_vision_key(self) -> None:
        try:
            self.client.set_vision_key(None)
        except DaemonError as e:
            dialogs.error(self, e)
        self.refresh(True)

    def _pack_toggled(self, w: Gtk.CheckButton, pack_id: str) -> None:
        if self._settings_cache is None:
            return
        packs = set(self._settings_cache.get("packs", []))
        (packs.add if w.get_active() else packs.discard)(pack_id)
        self._apply_setting("packs", sorted(packs))

    def _level_changed(self, w: Gtk.ComboBoxText) -> None:
        level = w.get_active_id()
        if self._updating_settings or self._settings_cache is None or level in (None, "custom"):
            return
        s = model.with_protection_level(self._settings_cache, level)
        if s == self._settings_cache:
            return
        dialogs.with_unlock(self, self.client, PROTECTION, lambda: self.client.update_settings(s))
        self._settings_cache = None
        self.refresh(True)

    def _setting_toggled(self, w: Gtk.CheckButton, key: str) -> None:
        self._apply_setting(key, w.get_active())

    def _setting_changed(self, w: Gtk.Widget, key: str) -> None:
        if isinstance(w, Gtk.ComboBoxText):
            self._apply_setting(key, w.get_active_id())
        elif isinstance(w, Gtk.SpinButton):
            self._apply_setting(key, int(w.get_value()))

    def _hud_style_box(self) -> Gtk.Widget:
        """Size, text and colours of the on-screen readout (saved per user)."""
        cfg = model.load_hud_config()
        g = Gtk.Grid(column_spacing=10, row_spacing=6, margin_start=12, margin_top=6)
        row = 0

        def put(text: str, w: Gtk.Widget) -> None:
            nonlocal row
            g.attach(Gtk.Label(label=text, xalign=1), 0, row, 1, 1)
            g.attach(w, 1, row, 1, 1)
            row += 1

        def spin(key: str, lo: int, hi: int, step: int = 1) -> Gtk.SpinButton:
            s = Gtk.SpinButton.new_with_range(lo, hi, step)
            s.set_value(int(cfg.get(key, model.HUD_DEFAULTS[key])))
            s.connect("value-changed", lambda w: model.save_hud_config(**{key: int(w.get_value())}))
            return s

        def colour(key: str) -> Gtk.ColorButton:
            rgba = Gdk.RGBA()
            rgba.parse(str(cfg.get(key, model.HUD_DEFAULTS[key])))
            b = Gtk.ColorButton.new_with_rgba(rgba)

            def changed(w: Gtk.ColorButton) -> None:
                c = w.get_rgba()
                model.save_hud_config(**{key: "#{:02x}{:02x}{:02x}".format(*(round(v * 255) for v in (c.red, c.green, c.blue)))})

            b.connect("color-set", changed)
            return b

        def combo(key: str, choices: tuple[tuple[str, str], ...]) -> Gtk.ComboBoxText:
            c = Gtk.ComboBoxText()
            for k, t in choices:
                c.append(k, t)
            c.set_active_id(str(cfg.get(key, model.HUD_DEFAULTS[key])))
            c.connect("changed", lambda w: model.save_hud_config(**{key: w.get_active_id()}))
            return c

        fb = Gtk.FontButton(use_font=True, show_size=False)
        fb.set_level(Gtk.FontChooserLevel.FAMILY)
        fb.set_font(f"{cfg.get('font', 'Sans')} 11")
        fb.connect("font-set", lambda w: model.save_hud_config(font=w.get_font_family().get_name() if w.get_font_family() else "Sans"))
        put("Font", fb)
        put("Text size (pt)", spin("font_size", 6, 72))
        put("Intent size (pt)", spin("intent_size", 6, 72))
        put("Intent style", combo("intent_style", (("normal", "Normal"), ("bold", "Bold"), ("italic", "Italic"), ("bold-italic", "Bold italic"))))
        put("Width (characters)", spin("width_chars", 10, 200, 2))
        put("Padding", spin("padding", 0, 60))
        put("Alignment", combo("align", (("left", "Left"), ("center", "Centre"), ("right", "Right"))))
        put("Text colour", colour("text_color"))
        put("Intent colour", colour("intent_color"))
        put("Background", colour("background"))
        put("Background opacity (%)", spin("opacity", 0, 100, 5))
        show = Gtk.Box(spacing=12)
        for key, text in (("show_usage", "Time used / left"), ("show_intent", "Your intent")):
            cb = Gtk.CheckButton(label=text, active=bool(cfg.get(key, True)))
            cb.connect("toggled", lambda w, k=key: model.save_hud_config(**{k: w.get_active()}))
            show.add(cb)
        put("Show", show)
        # The readout's text: a template with placeholders, several lines.
        tv = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, monospace=True, top_margin=6, bottom_margin=6, left_margin=6)
        tv.get_buffer().set_text(str(cfg.get("template") or model.DEFAULT_READOUT))
        tsw = Gtk.ScrolledWindow(min_content_height=110, hscrollbar_policy=Gtk.PolicyType.NEVER)
        tsw.add(tv)
        tframe = Gtk.Frame()
        tframe.add(tsw)
        tbox = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        tbox.add(tframe)
        tbtns = Gtk.Box(spacing=6)
        tsave = Gtk.Button(label="Save text")
        tdef = Gtk.Button(label="Default text")

        def save_template(_b: Gtk.Button) -> None:
            b = tv.get_buffer()
            model.save_hud_config(template=b.get_text(b.get_start_iter(), b.get_end_iter(), False))

        def default_template(_b: Gtk.Button) -> None:
            tv.get_buffer().set_text(model.DEFAULT_READOUT)
            model.save_hud_config(template=model.DEFAULT_READOUT)

        tsave.connect("clicked", save_template)
        tdef.connect("clicked", default_template)
        tbtns.add(tsave)
        tbtns.add(tdef)
        tbox.add(tbtns)
        help_ = Gtk.Expander(label="Placeholders")
        hl = Gtk.Label(
            label="\n".join(f"{{{k}}} — {v}" for k, v in model.READOUT_PLACEHOLDERS.items())
            + "\n\nA line is left out when one of its placeholders is empty, so put things that may be missing on lines of their own. "
            "Lines with {intent} use the intent style.",
            xalign=0, wrap=True, max_width_chars=60, selectable=True,
        )
        hl.set_margin_start(12)
        help_.add(hl)
        tbox.add(help_)
        put("Readout text", tbox)
        reset = Gtk.Button(label="Reset look and position", halign=Gtk.Align.START)

        def do_reset(_b: Gtk.Button) -> None:
            try:
                model.hud_config_path().unlink()
            except OSError:
                pass
            dialogs.message(self, "Readout reset", "Reopen Settings to see the default values. The readout goes back to following the window you use, top right.")
            app = self.get_application()
            if isinstance(app, StillwaterApp) and app.hud is not None:
                app.hud.placed = False
                app.hud.hide()

        reset.connect("clicked", do_reset)
        g.attach(reset, 1, row, 1, 1)
        return g

    def _add_list(self, _b: Gtk.Button) -> None:
        got = dialogs.ask_list(self)
        if not got or self._settings_cache is None:
            return
        name, url = got
        s = dict(self._settings_cache)
        s["custom_lists"] = [l for l in s.get("custom_lists", []) if l["name"] != name] + [{"name": name, "url": url}]
        if dialogs.with_unlock(self, self.client, PROTECTION, lambda: self.client.update_settings(s)):
            dialogs.message(self, "List added", f"Downloading it now. Use it in a rule as preset:custom-{name}.")
        self._settings_cache = None
        self.refresh(True)

    def _remove_list(self, _b: Gtk.Button) -> None:
        own = (self._settings_cache or {}).get("custom_lists", [])
        if not own:
            dialogs.message(self, "No lists of your own", "Only lists you added can be removed.")
            return
        d = Gtk.Dialog(title="Remove a list", transient_for=self, modal=True)
        d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Remove", Gtk.ResponseType.OK)
        combo = Gtk.ComboBoxText(margin=12)
        for l in own:
            combo.append(l["name"], f"custom-{l['name']}  ({l['url']})")
        combo.set_active(0)
        d.get_content_area().add(combo)
        d.show_all()
        name = combo.get_active_id() if d.run() == Gtk.ResponseType.OK else None
        d.destroy()
        if not name:
            return
        s = dict(self._settings_cache or {})
        s["custom_lists"] = [l for l in own if l["name"] != name]
        dialogs.with_unlock(self, self.client, PROTECTION, lambda: self.client.update_settings(s))
        self._settings_cache = None
        self.refresh(True)

    def _refresh_lists(self, _b: Gtk.Button) -> None:
        try:
            self.client.refresh_lists()
        except DaemonError as e:
            dialogs.error(self, e)
        self._settings_cache = None
        self.refresh(True)

    def _fill_networks(self) -> None:
        for r in self.s_nets.get_children():
            r.destroy()
        try:
            saved = self.client.list_networks(saved_only=True).get("saved", [])
        except DaemonError:
            saved = []
        if not saved:
            e = dim("None yet.")
            e.set_margin_top(8)
            e.set_margin_bottom(8)
            e.set_margin_start(10)
            self.s_nets.add(e)
        for n in saved:
            row = Gtk.Box(spacing=8, margin=6)
            icon = "network-wireless-symbolic" if n.get("kind") == "wifi" else "network-wired-symbolic"
            row.add(Gtk.Image.new_from_icon_name(icon, Gtk.IconSize.MENU))
            row.add(Gtk.Label(label=n.get("label") or n["id"], xalign=0, hexpand=True))
            bits = [n.get("ssid") or n.get("subnet") or ""]
            if n.get("here"):
                bits.append("here now")
            if n.get("used_by"):
                bits.append(f"used by {len(n['used_by'])} rule{'s' if len(n['used_by']) > 1 else ''}")
            row.add(dim(" · ".join(b for b in bits if b)))
            for text, cb in (("Rename…", self._rename_network), ("Forget", self._forget_network)):
                b = Gtk.Button(label=text)
                b.connect("clicked", lambda _b, n=n, cb=cb: cb(n))
                row.add(b)
            self.s_nets.add(row)
        self.s_nets.show_all()

    def _rename_network(self, n: dict[str, Any]) -> None:
        label = dialogs.ask_text(self, "Rename network", "A new name:", n.get("label", ""))
        if label:
            try:
                self.client.rename_network(n["id"], label)
            except DaemonError as e:
                dialogs.error(self, e)
        self._fill_networks()
        self.refresh(True)

    def _forget_network(self, n: dict[str, Any]) -> None:
        if not dialogs.confirm(self, f"Forget “{n.get('label')}”?", "Rules stop recognising it. A rule that applied only on this network then applies everywhere until you pick another.", "Forget"):
            return
        try:
            self.client.forget_network(n["id"])
        except DaemonError as e:
            dialogs.error(self, e)
        self._fill_networks()
        self.refresh(True)

    def _export_backup(self, _b: Gtk.Button) -> None:
        password = None
        try:
            saved = self.client.list_networks(saved_only=True).get("saved", [])
        except DaemonError:
            saved = []
        if saved:
            password = dialogs.ask_new_password(
                self,
                "Include your saved networks?",
                f"You have {len(saved)} saved network{'s' if len(saved) > 1 else ''}. To include them, choose a backup password "
                "(at least 8 characters): they are encrypted with it, and you'll need it to restore them. "
                "Leave them out and restored rules keep all their settings, but you pick their networks again.",
                min_chars=8,
                cancel="Leave them out",
            )
        try:
            backup = self.client.export(password)
        except DaemonError as e:
            dialogs.error(self, e)
            return
        fc = Gtk.FileChooserNative.new("Export backup", self, Gtk.FileChooserAction.SAVE, "Save", "Cancel")
        fc.set_do_overwrite_confirmation(True)
        fc.set_current_name(f"stillwater-backup-{datetime.now():%Y-%m-%d}.json")
        if fc.run() == Gtk.ResponseType.ACCEPT:
            try:
                Path(fc.get_filename()).write_text(json.dumps(backup, indent=2) + "\n")
                dialogs.message(self, "Backup saved", f"{len(backup.get('items', []))} rules and all settings.")
            except OSError as e:
                dialogs.message(self, "Could not save the backup", str(e), Gtk.MessageType.ERROR)
        fc.destroy()

    def _import_backup(self, _b: Gtk.Button) -> None:
        fc = Gtk.FileChooserNative.new("Restore from backup", self, Gtk.FileChooserAction.OPEN, "Open", "Cancel")
        path = fc.get_filename() if fc.run() == Gtk.ResponseType.ACCEPT else None
        fc.destroy()
        if not path:
            return
        try:
            backup = json.loads(Path(path).read_text())
            if not isinstance(backup, dict) or not isinstance(backup.get("items", []), list):
                raise ValueError("this file isn't a Stillwater backup")
        except (OSError, ValueError) as e:
            dialogs.message(self, "Not a Stillwater backup", str(e), Gtk.MessageType.ERROR)
            return
        d = Gtk.MessageDialog(transient_for=self, modal=True, message_type=Gtk.MessageType.QUESTION, text="Restore this backup?")
        d.format_secondary_text(f"It has {len(backup.get('items', []))} rules. Keep your current rules and add these, or replace the unlocked ones?")
        d.add_buttons("Cancel", Gtk.ResponseType.CANCEL, "Replace", 2, "Add", Gtk.ResponseType.OK)
        resp = d.run()
        d.destroy()
        if resp not in (Gtk.ResponseType.OK, 2):
            return
        password, skip = None, False
        while True:
            if backup.get("networks") and password is None and not skip:
                password = dialogs.ask_secret(
                    self, "Backup password",
                    "This backup includes saved networks, encrypted with a password. Type it to restore them, "
                    "or Cancel to restore without them (you'll pick the rules' networks again).",
                )
                skip = password is None
            try:
                r = self.client.import_backup(backup, replace=resp == 2, password=password, skip_networks=skip)
                break
            except DaemonError as e:
                if e.code == "wrong_proof" and password:
                    dialogs.message(self, "Wrong backup password", "Nothing was restored. Try again, or Cancel to restore without the networks.")
                    password = None
                    continue
                dialogs.error(self, e)
                return
        lines = [f"Added {len(r.get('created', []))} rules.", "Settings restored." if r.get("settings_applied") else "Settings not changed."]
        lines += [f"• {s}" for s in r.get("skipped", [])]
        dialogs.message(self, "Backup restored", "\n".join(lines))
        self._settings_cache = None
        self.refresh(True)

    def _lock_settings(self, _b: Gtk.Button) -> None:
        kind = self.s_lock_kind.get_active_id() or "cooldown"
        if self._settings_cache is None:
            return
        s = dict(self._settings_cache)
        try:
            minutes = self.s_lock_time.minutes() if kind in ("until", "cooldown") else 0
        except ValueError as e:
            dialogs.message(self, "Check the time", str(e))
            return
        if kind == "until":
            end = now() + timedelta(minutes=minutes)
            if not dialogs.confirm(
                self,
                "Lock settings?",
                f"Settings stay locked until {model.fmt_clock(end, now())} ({model.fmt_minutes(minutes)}). Nothing can open this lock early.",
                "Lock",
            ):
                return
            s["protection_lock"] = model.lock_kind("until", until=end)
        elif kind == "cooldown":
            s["protection_lock"] = model.lock_kind("cooldown", wait_minutes=minutes)
        elif kind == "password":
            pw = dialogs.ask_new_password(self)
            if not pw:
                return
            s["protection_lock"] = model.lock_kind("password", password=pw)
        else:
            s["protection_lock"] = model.lock_kind(kind)
        try:
            self.client.update_settings(s)
        except DaemonError as e:
            dialogs.error(self, e)
        self._settings_cache = None
        self.refresh(True)

    def _nuclear(self, _b: Gtk.Button) -> None:
        hours = int(self.n_hours.get_value())
        if not dialogs.confirm(
            self,
            "Turn admin rights off?",
            f"For {hours} hour(s) (5 minutes if this is your first time) you will not be able to use sudo, su or any "
            "administrator password prompt — including to install updates or fix problems. It cannot be shortened "
            "except with the friend password. Keep a live USB at hand the first time.",
            "Turn admin rights off",
        ):
            return
        try:
            r = self.client.nuclear(hours * 60, self.n_boot.get_active())
        except DaemonError as e:
            dialogs.error(self, e)
            return
        until = model.fmt_clock(model.parse_time(r["until"]), now())
        if r.get("trial"):
            dialogs.message(self, "Trial started", f"Admin rights are off until {until}. Open a terminal and check that 'sudo true' is refused, then that it works again after {until}.")
        else:
            dialogs.message(self, "Nuclear mode is on", f"Admin rights are off until {until}.")
        self.refresh(True)

    def _device(self, _b: Gtk.Button) -> None:
        action = self.d_action.get_active_id() or "lock_screen"
        minutes = int(self.d_minutes.get_value())
        what = {
            "lock_screen": "keep the screen locked",
            "log_out": "log you out now and keep you logged out (save your work first)",
            "shutdown": "shut the computer down in one minute and keep it off",
        }[action]
        if not dialogs.confirm(
            self,
            "Start a device block?",
            f"This will {what} for {minutes} minutes (5 minutes if this is your first time). It can't be shortened "
            "except with the friend password.",
            "Start",
        ):
            return
        try:
            r = self.client.device(action, minutes)
        except DaemonError as e:
            dialogs.error(self, e)
            return
        self.refresh(True)
        if r.get("trial"):
            until = model.fmt_clock(model.parse_time(r["until"]), now())
            dialogs.message(self, "Trial started", f"The device block lasts until {until}.")

    def _nuclear_release(self, _b: Gtk.Button) -> None:
        pw = dialogs.ask_secret(self, "Friend password", "Ending nuclear mode early needs the friend password.")
        if not pw:
            return
        try:
            self.client.nuclear_release(pw)
            dialogs.message(self, "Admin rights are back")
        except DaemonError as e:
            dialogs.error(self, e)
        self.refresh(True)

    def _emergency(self, _b: Gtk.Button) -> None:
        if not dialogs.confirm(self, "Turn every rule off?", "Everything stops blocking until you turn it back on.", "Stop everything"):
            return
        try:
            self.client.emergency_stop()
        except DaemonError as e:
            if e.code != "locked":
                dialogs.error(self, e)
                return
            pw = dialogs.ask_secret(self, "Friend password", f"{e.message}\n\nIf the friend password is a master key, it can stop everything:")
            if pw:
                try:
                    self.client.emergency_stop({"type": "friend", "password": pw})
                except DaemonError as e2:
                    dialogs.error(self, e2)
        self.refresh(True)

    # creating ----------------------------------------------------------------

    def edit_item(self, item: dict[str, Any] | None, preset: dict[str, Any] | None = None) -> None:
        names = set(self.presets)
        try:
            names |= {i["preset"] for i in self.client.lists()}
        except DaemonError:
            pass
        view = next((v for v in self._views if item and v["item"]["id"] == item["id"]), None)
        ed = dialogs.ItemEditor(self, item or preset, sorted(names), client=self.client, view=view, others=[v["item"] for v in self._views])
        while True:
            resp = ed.run()
            if resp != Gtk.ResponseType.OK:
                if ed.keep_open:  # chose to keep editing in "Discard your changes?"
                    ed.keep_open = False
                    continue
                break
            try:
                new = ed.result()
            except ValueError as e:
                dialogs.message(ed, "Please check", str(e))
                continue
            if item is None:
                try:
                    self.client.create_item(new)
                    break
                except DaemonError as e:
                    dialogs.error(ed, e)
                    continue
            elif dialogs.with_unlock(ed, self.client, item_target(item["id"]), lambda new=new: self.client.update_item(new)):
                break
        ed.destroy()
        self.refresh(True)

    def from_template(self, t: dict[str, Any]) -> None:
        targets = model.split_targets("\n".join(t["targets"]))
        self.edit_item(None, preset=model.new_item(t["name"], targets, focus=bool(t.get("focus"))) | {"id": 0})

    def _focus_lists_changed(self) -> None:
        # Monk mode (block everything except a list) can't be stacked with
        # block lists: while one is ticked, the others are off.
        monk = any(cb.get_active() for i, cb in self.f_lists.items() if self.templates[i].get("focus"))
        for i, cb in self.f_lists.items():
            if not self.templates[i].get("focus"):
                cb.set_sensitive(not monk)
        for cb in self.f_rules.values():
            cb.set_sensitive(not monk)
        self.f_also.set_text("Also allow:" if monk else "Also block:")

    def _fill_focus_rules(self) -> None:
        """The rules a focus session can borrow from (kept ticked across refreshes)."""
        rules = model.stackable_rules(self._views)
        ids = [r["id"] for r in rules]
        if ids == list(self.f_rules):
            for r in rules:
                self.f_rules[r["id"]].set_label(r["name"])
            return
        ticked = {i for i, cb in self.f_rules.items() if cb.get_active()}
        for c in self.f_rules_box.get_children():
            c.destroy()
        self.f_rules = {}
        for r in rules:
            cb = Gtk.CheckButton(label=r["name"], active=r["id"] in ticked)
            self.f_rules[r["id"]] = cb
            self.f_rules_box.add(cb)
        self.f_rules_box.show_all()
        self.f_rules_label.set_visible(bool(rules))
        self._focus_lists_changed()

    def _session_targets(self) -> tuple[str, model.Targets, bool]:
        names: list[str] = []
        parts: list[model.Targets] = []
        monk = [i for i, cb in self.f_lists.items() if cb.get_active() and self.templates[i].get("focus")]
        if monk:
            for i in monk:
                names.append(self.templates[i]["name"])
                parts.append(model.split_targets("\n".join(self.templates[i]["targets"])))
        else:
            for i, cb in self.f_lists.items():
                if cb.get_active():
                    names.append(self.templates[i]["name"])
                    parts.append(model.split_targets("\n".join(self.templates[i]["targets"])))
            items = {v["item"]["id"]: v["item"] for v in self._views}
            for rid, cb in self.f_rules.items():
                if cb.get_active() and rid in items:
                    names.append(items[rid]["name"])
                    parts.append(model.rule_targets(items[rid]))
        extra = model.split_targets(self.f_targets.get_text())
        parts.append(extra)
        if not names:
            names = (extra.web + extra.apps)[:3]
        return model.session_name(names), model.combine_targets(parts), bool(monk)

    def start_session(self, kind: str) -> None:
        name, targets, focus = self._session_targets()
        if not any((targets.web, targets.apps, targets.keywords, targets.presets, targets.channels)) and not focus:
            dialogs.message(self, "Nothing to block", "Tick a list or one of your rules, or type some sites or apps.")
            return
        try:
            if kind == "timer":
                item = model.quick_block(name, targets, int(self.f_minutes.get_value()), now(), focus=focus, locked=self.f_lock.get_active())
            elif kind == "pomodoro":
                item = model.pomodoro(
                    f"Pomodoro: {name}",
                    targets,
                    int(self.p_work.get_value()),
                    int(self.p_break.get_value()),
                    int(self.p_rounds.get_value()),
                    now(),
                    locked=self.f_lock.get_active(),
                    long_break=int(self.p_long.get_value()) if self.p_long_on.get_active() else 0,
                    long_every=int(self.p_every.get_value()) if self.p_long_on.get_active() else 0,
                    auto_start=not self.p_manual.get_active(),
                    focus=focus,
                )
            else:
                item = model.new_item(f"Stopwatch: {name}", targets, focus=focus)
            if self.f_dnd.get_active():
                item["dnd"] = True
            self.client.create_item(item)
        except (DaemonError, ValueError) as e:
            dialogs.error(self, e)
            return
        self.show_page("blocks")
        self.refresh(True)


def launch_writer(resume: bool = False) -> None:
    import shutil
    import subprocess

    exe = shutil.which("stillwater-writer")
    if exe:
        subprocess.Popen([exe] + (["--resume"] if resume else []), start_new_session=True)


def writer_running() -> bool:
    import pathlib

    for p in pathlib.Path("/proc").iterdir():
        if not p.name.isdigit():
            continue
        try:
            cmd = (p / "cmdline").read_bytes().split(b"\0")
        except OSError:
            continue
        if any(c.endswith(b"stillwater-writer") for c in cmd[:2]):
            return True
    return False


def _code_mtime() -> float:
    """Newest change to this program's files (to notice an update)."""
    try:
        return max(p.stat().st_mtime for p in Path(__file__).parent.glob("*.py"))
    except (OSError, ValueError):
        return 0.0


_LOADED_MTIME = _code_mtime()


def _new_code_imports() -> bool:
    """Whether the installed files load (an install may be half done)."""
    import subprocess

    here = str(Path(__file__).resolve().parent.parent)
    try:
        r = subprocess.run(
            [sys.executable, "-c", "import sys; sys.path.insert(0, sys.argv[1]); import stillwater_ui.app", here],
            capture_output=True, timeout=20,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return r.returncode == 0


def code_updated() -> bool:
    """True once a newer version was installed than the one running.
    The panel icon runs all session long, so without this it would keep
    showing the old window after `sudo ./install.sh`."""
    return _code_mtime() > _LOADED_MTIME


class StillwaterApp(Gtk.Application):
    def __init__(self) -> None:
        flags = Gio.ApplicationFlags.HANDLES_COMMAND_LINE
        if os.environ.get("STILLWATER_SOCKET"):
            # A practice copy (scripts/sandbox.sh): never hand over to the
            # real Stillwater already running in this session.
            flags |= Gio.ApplicationFlags.NON_UNIQUE
        super().__init__(application_id=APP_ID, flags=flags)
        self.client = Client()
        self.window: MainWindow | None = None
        self.tray = None
        self.hold_for_tray = False
        self.hud: Any = None
        self.noise: Any = None

    def do_startup(self) -> None:
        Gtk.Application.do_startup(self)
        provider = Gtk.CssProvider()
        provider.load_from_data(CSS)
        Gtk.StyleContext.add_provider_for_screen(Gdk.Screen.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
        from .noise import Noise

        self.noise = Noise(raise_window=self._show_noise)
        if XApp is not None:
            self.tray = XApp.StatusIcon()
            self.tray.set_icon_name("stillwater")
            self.tray.set_tooltip_text("Stillwater")
            self.tray.connect("activate", lambda *_a: self.toggle())
            menu = Gtk.Menu()
            for label, cb in (("Open Stillwater", lambda *_a: self.show_window()), ("Quit window", lambda *_a: self.quit())):
                mi = Gtk.MenuItem(label=label)
                mi.connect("activate", cb)
                menu.append(mi)
            self.noise_item = Gtk.MenuItem(label="Play noise")
            self.noise_item.connect("activate", lambda *_a: self.noise.toggle())
            menu.insert(self.noise_item, 1)
            self.noise.listeners.append(lambda: self.noise_item.set_label("Pause noise" if self.noise.playing else "Play noise"))
            menu.show_all()
            self.tray.set_secondary_menu(menu)
            self.hold()
        self.asking: set[int] = set()
        GLib.timeout_add(1000, self._check_app_prompts)
        GLib.timeout_add_seconds(20, self._check_update)
        from .helper import SessionHelper

        self.helper = SessionHelper(self.client)
        try:
            from .hud import Hud

            self.hud = Hud(self.client)
        except Exception as e:  # noqa: BLE001 — the readout is optional
            print(f"stillwater-ui: on-screen readout unavailable: {e}", file=sys.stderr)

    def do_command_line(self, cmd: Gio.ApplicationCommandLine) -> int:
        args = cmd.get_arguments()[1:]
        busy = self._busy()
        if "--tray" not in args and code_updated() and not busy and _new_code_imports():
            # Opened after an update: start the new version and show it.
            GLib.idle_add(self.restart, True)
            return 0
        if "--show" in args:
            self.show_window()
        elif "--tray" not in args or XApp is None:
            self.show_window()
        elif self.window is None:
            # Create hidden so the panel status updates.
            self.window = MainWindow(self, self.client)
            self.window.hide()
        return 0

    def do_shutdown(self) -> None:
        if self.noise is not None:
            self.noise.close()
        Gtk.Application.do_shutdown(self)

    def _busy(self) -> bool:
        """Whether a restart now would interrupt something."""
        return bool(self.asking) or self.noise.playing or any(w.is_visible() for w in self.get_windows())

    def _show_noise(self) -> None:
        self.show_window()
        self.window.show_page("noise")  # type: ignore[union-attr]

    def _check_update(self) -> bool:
        # Restart into a newly installed version while nothing is open or playing.
        busy = self._busy()
        if code_updated() and not busy and _new_code_imports():
            self.restart(False)
        return True

    def restart(self, show: bool) -> bool:
        """Replace this process with the installed version."""
        argv = [sys.executable, sys.argv[0], "--tray"] + (["--show"] if show else [])
        print("stillwater-ui: a new version was installed; restarting", file=sys.stderr)
        self.noise.close()
        os.execv(sys.executable, argv)
        return False

    def show_window(self) -> None:
        if self.window is None:
            self.window = MainWindow(self, self.client)
        self.window.show()
        self.window.present()
        self.window.refresh(True)

    def toggle(self) -> None:
        if self.window is not None and self.window.is_visible():
            self.window.hide()
        else:
            self.show_window()

    @model.keep_timer
    def _check_app_prompts(self) -> bool:
        """Ask about apps Stillwater paused behind a gentle prompt."""
        if self.asking:
            return True
        try:
            st = self.client.status()
        except DaemonError:
            return True
        views = {v["item"]["id"]: v for v in st.get("items", [])}
        # A Writer session whose window was closed by force: open it again.
        self._writer_check = getattr(self, "_writer_check", 0) + 1
        if self._writer_check % 5 == 0 and any(
            v["item"].get("writer") and model.is_active(v["status"]) for v in views.values()
        ) and not writer_running():
            launch_writer(resume=True)
        # "Take a break" pressed on a block page.
        seen = getattr(self, "_break_seen", set())
        self._break_seen = seen
        for item_id, at in st.get("break_asks", []):
            view = views.get(item_id)
            if view is None or (item_id, at) in seen:
                continue
            seen.add((item_id, at))
            self.asking.add(-item_id)
            try:
                dialogs.take_break(None, self.client, view["item"])
            finally:
                self.asking.discard(-item_id)
            return True
        for p in st.get("app_prompts", []):
            view = views.get(p["item"])
            if view is None or p["item"] in self.asking:
                continue
            self.asking.add(p["item"])
            try:
                if not dialogs.gentle_prompt(None, self.client, view, app=p["app"], pids=p.get("pids"), closed=bool(p.get("closed")), terminal=bool(p.get("terminal"))):
                    try:
                        self.client.call({"op": "dismiss_app_prompt", "id": p["item"]})
                    except DaemonError:
                        pass
            finally:
                self.asking.discard(p["item"])
            break
        return True

    def update_tray(self, blocking: int) -> None:
        if self.tray is not None:
            self.tray.set_tooltip_text(f"Stillwater — {blocking} blocking" if blocking else "Stillwater — nothing blocking")
            self.tray.set_label("")


def main() -> int:
    from . import scrollfix

    scrollfix.install()
    return StillwaterApp().run(sys.argv)


if __name__ == "__main__":
    sys.exit(main())
