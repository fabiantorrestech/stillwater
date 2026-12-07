"""Stats page: time per site and app, and per day (Cold Turkey's statistics)."""

from __future__ import annotations

import json
from typing import Any

import cairo
import gi

gi.require_version("Gtk", "3.0")
gi.require_version("PangoCairo", "1.0")
from gi.repository import Gtk, Pango, PangoCairo  # noqa: E402

from . import model  # noqa: E402
from .client import Client, DaemonError  # noqa: E402

BAR = "#4e9a8a"
APP = "#7a6fd0"


def totals(days: list[dict[str, Any]]) -> list[tuple[str, int]]:
    """(key, seconds) summed over `days`, largest first."""
    out: dict[str, int] = {}
    for d in days:
        for k, v in d.get("secs", {}).items():
            out[k] = out.get(k, 0) + int(v)
    return sorted(out.items(), key=lambda kv: (-kv[1], kv[0]))


def label(key: str) -> str:
    kind, _, name = key.partition(":")
    return f"{name} (app)" if kind == "app" else name


def fmt_hm(secs: int) -> str:
    h, m = secs // 3600, secs % 3600 // 60
    return f"{h}h {m:02d}m" if h else f"{m}m"


def _rgb(hex_: str) -> tuple[float, float, float]:
    return tuple(int(hex_[i : i + 2], 16) / 255 for i in (1, 3, 5))  # type: ignore[return-value]


class StatsPage(Gtk.Box):
    TOP = 12

    def __init__(self, win: Gtk.Window, client: Client) -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=10, margin=16)
        self.win, self.client = win, client
        self.days: list[dict[str, Any]] = []
        bar = Gtk.Box(spacing=0)
        bar.get_style_context().add_class("linked")
        self.range_btns: dict[int, Gtk.RadioButton] = {}
        first = None
        for n, text in ((1, "Today"), (7, "7 days"), (30, "30 days")):
            b = Gtk.RadioButton.new_with_label_from_widget(first, text)
            b.set_mode(False)
            first = first or b
            bar.add(b)
            self.range_btns[n] = b
        self.range_btns[7].set_active(True)
        for n, b in self.range_btns.items():
            b.connect("toggled", lambda w, n=n: w.get_active() and self.load(n))
        head = Gtk.Box(spacing=8)
        head.add(bar)
        self.total = Gtk.Label(xalign=0)
        head.add(self.total)
        self.add(head)

        self.top_area = Gtk.DrawingArea(hexpand=True)
        self.top_area.connect("draw", self._draw_top)
        self.add(self.top_area)
        self.days_area = Gtk.DrawingArea(hexpand=True)
        self.days_area.set_size_request(400, 120)
        self.days_area.connect("draw", self._draw_days)
        self.add(self.days_area)
        note = Gtk.Label(
            label="Counted while a site or app is in front and you are not idle (or a tab plays sound). Kept on this computer only.",
            xalign=0, wrap=True,
        )
        note.get_style_context().add_class("dim-label")
        self.add(note)
        row = Gtk.Box(spacing=8)
        exp = Gtk.Button(label="Export…")
        exp.connect("clicked", self._export)
        clear = Gtk.Button(label="Delete all statistics")
        clear.get_style_context().add_class("destructive-action")
        clear.connect("clicked", self._clear)
        row.add(exp)
        row.add(clear)
        self.add(row)
        self.n = 7

    def load(self, n: int | None = None) -> None:
        self.n = n or self.n
        try:
            self.days = self.client.call({"op": "stats", "days": self.n}).get("days", [])
        except DaemonError as e:
            self.days = []
            self.total.set_text(str(e))
            return
        t = sum(v for _, v in totals(self.days))
        self.total.set_markup(f"  <b>{fmt_hm(t)}</b> in total")
        rows = min(self.TOP, len(totals(self.days))) or 1
        self.top_area.set_size_request(400, rows * 24 + 8)
        self.top_area.queue_draw()
        self.days_area.set_visible(self.n > 1)
        self.days_area.queue_draw()

    def _text(self, cr: cairo.Context, w: Gtk.Widget, x: float, y: float, s: str, alpha: float = 0.85) -> int:
        fg = w.get_style_context().get_color(Gtk.StateFlags.NORMAL)
        layout = PangoCairo.create_layout(cr)
        layout.set_font_description(Pango.FontDescription("Sans 9"))
        layout.set_text(s, -1)
        cr.set_source_rgba(fg.red, fg.green, fg.blue, alpha)
        cr.move_to(x, y)
        PangoCairo.show_layout(cr, layout)
        return layout.get_pixel_size()[0]

    def _draw_top(self, w: Gtk.DrawingArea, cr: cairo.Context) -> bool:
        rows = totals(self.days)[: self.TOP]
        if not rows:
            self._text(cr, w, 0, 4, "Nothing recorded yet.", 0.6)
            return False
        width = w.get_allocated_width()
        name_w, time_w = 220, 70
        bar_w = max(40, width - name_w - time_w - 10)
        biggest = rows[0][1] or 1
        for i, (k, v) in enumerate(rows):
            y = i * 24 + 4
            self._text(cr, w, 0, y, label(k)[:34])
            cr.set_source_rgb(*_rgb(APP if k.startswith("app:") else BAR))
            cr.rectangle(name_w, y + 3, max(2, bar_w * v / biggest), 13)
            cr.fill()
            self._text(cr, w, name_w + bar_w + 8, y, fmt_hm(v), 0.7)
        return False

    def _draw_days(self, w: Gtk.DrawingArea, cr: cairo.Context) -> bool:
        if not self.days:
            return False
        width, height = w.get_allocated_width(), w.get_allocated_height()
        sums = [sum(d.get("secs", {}).values()) for d in self.days]
        biggest = max(sums) or 1
        n = len(sums)
        slot = width / n
        for i, (d, s) in enumerate(zip(self.days, sums)):
            h = (height - 34) * s / biggest
            cr.set_source_rgba(*_rgb(BAR), 0.85)
            cr.rectangle(i * slot + slot * 0.15, height - 20 - h, slot * 0.7, h)
            cr.fill()
            if n <= 10 or i % max(1, n // 10) == 0:
                self._text(cr, w, i * slot + 2, height - 16, d["date"][5:], 0.6)
        return False

    def _export(self, _b: Gtk.Button) -> None:
        fc = Gtk.FileChooserNative.new("Export statistics", self.win, Gtk.FileChooserAction.SAVE, "Save", "Cancel")
        fc.set_current_name("stillwater-stats.json")
        fc.set_do_overwrite_confirmation(True)
        if fc.run() == Gtk.ResponseType.ACCEPT:
            try:
                with open(fc.get_filename(), "w") as f:
                    json.dump(self.days, f, indent=1)
            except OSError as e:
                from . import dialogs

                dialogs.error(self.win, e)
        fc.destroy()

    def _clear(self, _b: Gtk.Button) -> None:
        from . import dialogs

        if not dialogs.confirm(self.win, "Delete all statistics?", "Every day recorded so far is removed. This cannot be undone.", "Delete"):
            return
        try:
            self.client.call({"op": "clear_stats"})
        except DaemonError as e:
            dialogs.error(self.win, e)
        self.load()


__all__ = ["StatsPage", "totals", "label", "fmt_hm", "model"]
