"""On-screen readout: allowance time used and left, and the intent of an
open gentle-prompt session.

A small translucent window that stays on top and lets clicks through to
whatever is under it. By default it sits in the top-right corner of the
window you are using (the app or browser you let yourself into) and
follows it; with no such window, the top-right corner of the screen.
Holding Ctrl+Shift makes it grabbable so it can be dragged (not Alt: the
window manager uses Alt+drag itself); a dragged position is remembered
and then kept, until "Reset look and position" in Settings.
"""

from __future__ import annotations

from datetime import datetime, timezone
from typing import Any

import cairo
import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, GLib, Gtk, Pango  # noqa: E402

from . import model  # noqa: E402
from .client import Client, DaemonError  # noqa: E402

GRAB = Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK


class Hud(Gtk.Window):
    def __init__(self, client: Client) -> None:
        super().__init__(type=Gtk.WindowType.TOPLEVEL, title="Stillwater readout")
        self.client = client
        self.set_decorated(False)
        self.set_keep_above(True)
        self.set_skip_taskbar_hint(True)
        self.set_skip_pager_hint(True)
        self.set_accept_focus(False)
        self.set_focus_on_map(False)
        self.set_resizable(False)
        self.set_type_hint(Gdk.WindowTypeHint.UTILITY)
        self.stick()
        screen = self.get_screen()
        visual = screen.get_rgba_visual()
        self.translucent = visual is not None and screen.is_composited()
        if visual is not None:
            self.set_visual(visual)
        self.set_app_paintable(True)
        self.connect("draw", self._draw)
        self.label = Gtk.Label(xalign=0, margin=10)
        self.label.set_line_wrap(True)
        self.label.set_max_width_chars(48)
        self.cfg = model.load_hud_config()
        self.cfg_mtime = 0.0
        self.label.set_ellipsize(Pango.EllipsizeMode.NONE)
        self.add(self.label)
        self.grabbable = False
        # Dragging follows the pointer by polling, which works whatever the
        # window manager does with clicks on an unfocusable window.
        self.drag: tuple[int, int] | None = None
        self.connect("realize", lambda _w: self._set_click_through(True))
        self.placed = False
        self.rows: list[str] = []
        self.enabled = True
        # Modifier state is read from the pointer query, which reports the
        # keyboard globally (the keymap only sees keys when focused).
        self.root = Gdk.get_default_root_window()
        self.pointer = Gdk.Display.get_default().get_default_seat().get_pointer()
        GLib.timeout_add(1000, self._tick)
        GLib.timeout_add(40, self._watch_keys)
        GLib.timeout_add(250, self._follow)
        self._tick()

    # drawing ---------------------------------------------------------------

    def _draw(self, _w: Gtk.Widget, cr: cairo.Context) -> bool:
        w, h = self.get_allocated_width(), self.get_allocated_height()
        cr.set_operator(cairo.OPERATOR_SOURCE)
        cr.set_source_rgba(0, 0, 0, 0)
        cr.paint()
        cr.set_operator(cairo.OPERATOR_OVER)
        r = 10
        cr.new_sub_path()
        cr.arc(w - r, r, r, -1.5708, 0)
        cr.arc(w - r, h - r, r, 0, 1.5708)
        cr.arc(r, h - r, r, 1.5708, 3.1416)
        cr.arc(r, r, r, 3.1416, 4.7124)
        cr.close_path()
        bg = Gdk.RGBA()
        if not bg.parse(str(self.cfg.get("background", "#141917"))):
            bg.parse("#141917")
        alpha = max(0, min(int(self.cfg.get("opacity", 62)), 100)) / 100
        cr.set_source_rgba(bg.red, bg.green, bg.blue, alpha if self.translucent else 1.0)
        cr.fill_preserve()
        if self.grabbable:
            cr.set_source_rgba(0.49, 0.77, 0.68, 0.95)
            cr.set_line_width(2)
            cr.stroke()
        else:
            cr.new_path()
        return False

    # input -----------------------------------------------------------------

    def _set_click_through(self, on: bool) -> None:
        gw = self.get_window()
        if gw is None:
            return
        # An empty input shape lets every click fall through to the window
        # below; the whole window takes input again while grabbable.
        if on:
            region = cairo.Region()
        else:
            region = cairo.Region(cairo.RectangleInt(0, 0, gw.get_width(), gw.get_height()))
        gw.input_shape_combine_region(region, 0, 0)

    def _watch_keys(self) -> bool:
        if not self.get_visible():
            return True
        _win, px, py, mask = self.root.get_device_position(self.pointer)
        held = (mask & GRAB) == GRAB
        if held != self.grabbable:
            self.grabbable = held
            self._set_click_through(not held)
            self.queue_draw()
        button = bool(mask & Gdk.ModifierType.BUTTON1_MASK)
        x, y = self.get_position()
        w, h = self.get_size()
        if held and button:
            if self.drag is None and x <= px < x + w and y <= py < y + h:
                self.drag = (px - x, py - y)
            if self.drag is not None:
                self.move(px - self.drag[0], py - self.drag[1])
        elif self.drag is not None:
            self.drag = None
            self._save_position()
        return True

    # position --------------------------------------------------------------

    def _save_position(self) -> None:
        x, y = self.get_position()
        self.cfg["x"], self.cfg["y"] = x, y  # stay here from now on
        p = model.hud_config_path()
        try:
            p.parent.mkdir(parents=True, exist_ok=True)
            model.save_hud_config(x=x, y=y)
        except OSError:
            pass

    def _place(self) -> None:
        if not self._pinned():
            self._follow()
        else:
            try:
                self.move(int(self.cfg["x"]), int(self.cfg["y"]))
            except (KeyError, ValueError, TypeError):
                pass
        self.placed = True

    def _pinned(self) -> bool:
        """Whether you dragged the readout somewhere (then it stays there)."""
        return "x" in self.cfg and "y" in self.cfg

    def _follow(self) -> bool:
        """Keep to the top-right corner of the window in use."""
        if not self.get_visible() or self.drag is not None or self.grabbable or self._pinned():
            return True
        w, h = self.get_size()
        area = _active_window_area()
        if area is None:
            mon = Gdk.Display.get_default().get_primary_monitor() or Gdk.Display.get_default().get_monitor(0)
            wa = mon.get_workarea()
            area = (wa.x, wa.y, wa.width, wa.height)
        x, y, aw, _ah = area
        target = (x + aw - w - 16, y + 16)
        if self.get_position() != target:
            self.move(*target)
        return True

        # content ---------------------------------------------------------------

    def _reload_config(self) -> bool:
        """Pick up appearance changes made in Settings. True if changed."""
        try:
            m = model.hud_config_path().stat().st_mtime
        except OSError:
            m = 0.0
        if m == self.cfg_mtime:
            return False
        self.cfg_mtime = m
        self.cfg = model.load_hud_config()
        align = {"center": (Gtk.Justification.CENTER, 0.5), "right": (Gtk.Justification.RIGHT, 1.0)}.get(
            str(self.cfg.get("align")), (Gtk.Justification.LEFT, 0.0)
        )
        self.label.set_justify(align[0])
        self.label.set_xalign(align[1])
        self.label.set_max_width_chars(max(10, min(int(self.cfg.get("width_chars", 48)), 200)))
        pad = max(0, min(int(self.cfg.get("padding", 10)), 60))
        self.label.set_margin_top(pad)
        self.label.set_margin_bottom(pad)
        self.label.set_margin_start(pad + 2)
        self.label.set_margin_end(pad + 2)
        self.queue_draw()
        return True

    @model.keep_timer
    def _tick(self) -> bool:
        try:
            st = self.client.status()
            settings = self.client.settings()
        except DaemonError:
            self.hide()
            return True
        model.CLOCK_24H = bool(settings.get("clock_24h"))
        now = datetime.now(timezone.utc)
        rows: list[str] = []
        if settings.get("usage_hud", True):
            for v in st.get("items", []):
                rows += model.hud_rows(v, now, str(self.cfg.get("template") or model.DEFAULT_READOUT))
            if model.load_prefs().get("countdowns", True):
                lead = int(settings.get("warn_before_block_minutes", 5) or 5)
                rows += model.countdown_rows(st.get("items", []), now, lead)
        if not rows:
            self.hide()
            return True
        restyled = self._reload_config()
        markup = model.hud_markup(rows, self.cfg)
        if not markup:
            self.hide()
            return True
        if rows != self.rows or restyled:
            self.rows = rows
            self.label.set_markup(markup)
            self.resize(1, 1)
        if not self.get_visible():
            self.show_all()
            if not self.placed:
                self._place()
            self._set_click_through(not self.grabbable)
        return True


def _active_window_area() -> tuple[int, int, int, int] | None:
    """(x, y, width, height) of the window you are using, unless it is the
    desktop, a panel, or one of Stillwater's own windows."""
    import os

    try:
        gi.require_version("Wnck", "3.0")
        from gi.repository import Wnck
    except (ImportError, ValueError):
        return None
    screen = Wnck.Screen.get_default()
    if screen is None:
        return None
    screen.force_update()
    win = screen.get_active_window()
    if win is None or win.get_pid() == os.getpid() or win.is_minimized():
        return None
    if win.get_window_type() not in (Wnck.WindowType.NORMAL, Wnck.WindowType.DIALOG):
        return None
    if (win.get_class_group_name() or "").lower().startswith("stillwater"):
        return None
    x, y, w, h = win.get_client_window_geometry()
    return (x, y, w, h) if w > 100 and h > 60 else None
