"""Week view: when each block is in force this week (like Cold Turkey's
schedule overview). Days down the side, hours across, one lane per block."""

from __future__ import annotations

import math
from datetime import datetime, timedelta
from typing import Any

import cairo
import gi

gi.require_version("Gtk", "3.0")
gi.require_version("PangoCairo", "1.0")
from gi.repository import Gtk, Pango, PangoCairo  # noqa: E402

from . import model  # noqa: E402

# Distinguishable colours (light and dark themes).
PALETTE = ["#4e9a8a", "#d08c3a", "#7a6fd0", "#c4556b", "#4f8fd1", "#8aa53a", "#b0679e", "#5aa6a0", "#c9a227", "#8b6d5c"]
LABEL_W = 90
HEADER_H = 26
LANE_H = 16
DAY_PAD = 6


def _rgb(hex_: str) -> tuple[float, float, float]:
    return tuple(int(hex_[i : i + 2], 16) / 255 for i in (1, 3, 5))  # type: ignore[return-value]


class WeekView(Gtk.Box):
    def __init__(self) -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        nav = Gtk.Box(spacing=6)
        self.prev = Gtk.Button.new_from_icon_name("go-previous-symbolic", Gtk.IconSize.BUTTON)
        self.next = Gtk.Button.new_from_icon_name("go-next-symbolic", Gtk.IconSize.BUTTON)
        self.today = Gtk.Button(label="This week")
        self.title = Gtk.Label(xalign=0)
        self.prev.connect("clicked", lambda _b: self._shift(-1))
        self.next.connect("clicked", lambda _b: self._shift(1))
        self.today.connect("clicked", lambda _b: self._shift(0))
        for w in (self.prev, self.today, self.next, self.title):
            nav.add(w)
        self.add(nav)
        self.area = Gtk.DrawingArea(hexpand=True)
        self.area.connect("draw", self._draw)
        self.add(self.area)
        self.legend = Gtk.FlowBox(selection_mode=Gtk.SelectionMode.NONE, max_children_per_line=3, column_spacing=12)
        self.add(self.legend)
        note = Gtk.Label(
            label="Solid: blocked. Striped: allowance (blocks once the time is used up). Dotted outline: behind a gentle prompt. "
            "Allow-list blocks (Monk mode) are shown as blocked. Turned-off blocks are not shown.",
            xalign=0, wrap=True,
        )
        note.get_style_context().add_class("dim-label")
        self.add(note)
        self.offset = 0
        self.items: list[dict[str, Any]] = []

    def set_items(self, items: list[dict[str, Any]]) -> None:
        self.items = [i for i in items if i.get("enabled", True)]
        for c in self.legend.get_children():
            self.legend.remove(c)
        for n, item in enumerate(self.items):
            box = Gtk.Box(spacing=6)
            swatch = Gtk.DrawingArea()
            swatch.set_size_request(14, 14)
            colour = PALETTE[n % len(PALETTE)]
            swatch.connect("draw", lambda _w, cr, c=colour: (cr.set_source_rgb(*_rgb(c)), cr.paint()))
            box.add(swatch)
            box.add(Gtk.Label(label=f"{item['name']} ({model.week_kind(item)})", xalign=0, ellipsize=Pango.EllipsizeMode.END))
            self.legend.add(box)
        self.legend.show_all()
        self._resize()
        self.area.queue_draw()

    def _shift(self, weeks: int) -> None:
        self.offset = 0 if weeks == 0 else self.offset + weeks
        self.area.queue_draw()

    def _lanes(self) -> int:
        return max(1, len(self.items))

    def _resize(self) -> None:
        day_h = self._lanes() * LANE_H + DAY_PAD * 2
        self.area.set_size_request(560, HEADER_H + 7 * day_h + 4)

    def _draw(self, w: Gtk.DrawingArea, cr: cairo.Context) -> bool:
        ctx = w.get_style_context()
        fg = ctx.get_color(Gtk.StateFlags.NORMAL)
        width = w.get_allocated_width()
        grid_w = width - LABEL_W - 8
        day_h = self._lanes() * LANE_H + DAY_PAD * 2
        now = datetime.now().astimezone()
        start = model.week_start(now) + timedelta(weeks=self.offset)
        end = start + timedelta(days=6)
        self.title.set_markup(f"<b>{start:%d %b} – {end:%d %b %Y}</b>")
        layout = PangoCairo.create_layout(cr)
        layout.set_font_description(Pango.FontDescription("Sans 8"))

        def text(x: float, y: float, s: str, alpha: float = 0.8) -> None:
            layout.set_text(s, -1)
            cr.set_source_rgba(fg.red, fg.green, fg.blue, alpha)
            cr.move_to(x, y)
            PangoCairo.show_layout(cr, layout)

        # Hour grid.
        for h in range(0, 25, 3):
            x = LABEL_W + grid_w * h / 24
            cr.set_source_rgba(fg.red, fg.green, fg.blue, 0.15)
            cr.set_line_width(1)
            cr.move_to(int(x) + 0.5, HEADER_H - 4)
            cr.line_to(int(x) + 0.5, HEADER_H + 7 * day_h)
            cr.stroke()
            if h < 24:
                label = model.fmt_time_of_day(datetime(2000, 1, 1, h), model.CLOCK_24H) if h else ("0:00" if model.CLOCK_24H else "12 AM")
                text(x + 3, 4, label.replace(":00", "") if not model.CLOCK_24H else label, 0.6)
        # Days.
        for d in range(7):
            y = HEADER_H + d * day_h
            day = start + timedelta(days=d)
            is_today = day.date() == now.date()
            if d % 2 == 0 or is_today:
                cr.set_source_rgba(fg.red, fg.green, fg.blue, 0.08 if is_today else 0.03)
                cr.rectangle(0, y, width, day_h)
                cr.fill()
            text(6, y + day_h / 2 - 7, f"{day:%a %d}", 1.0 if is_today else 0.75)
        # Blocks.
        for lane, item in enumerate(self.items):
            colour = _rgb(PALETTE[lane % len(PALETTE)])
            kind = model.week_kind(item)
            for d, a, b in model.week_intervals(item, start):
                x0 = LABEL_W + grid_w * a / 1440
                x1 = LABEL_W + grid_w * b / 1440
                y = HEADER_H + d * day_h + DAY_PAD + lane * LANE_H + 2
                hgt = LANE_H - 4
                cr.rectangle(x0, y, max(2, x1 - x0), hgt)
                if kind.startswith("allowance"):
                    cr.set_source_rgba(*colour, 0.25)
                    cr.fill_preserve()
                    cr.save()
                    cr.clip()
                    cr.set_source_rgba(*colour, 0.9)
                    cr.set_line_width(2)
                    for sx in range(int(x0) - hgt, int(x1) + hgt, 7):
                        cr.move_to(sx, y + hgt)
                        cr.line_to(sx + hgt, y)
                    cr.stroke()
                    cr.restore()
                    cr.new_path()
                else:
                    cr.set_source_rgba(*colour, 0.9)
                    cr.fill()
                if "prompt" in kind:
                    cr.set_dash([2, 2])
                    cr.set_source_rgba(*colour, 1)
                    cr.set_line_width(1)
                    cr.rectangle(x0 + 0.5, y + 0.5, max(2, x1 - x0) - 1, hgt - 1)
                    cr.stroke()
                    cr.set_dash([])
        # Now.
        if self.offset == 0:
            mins = (now - start).total_seconds() / 60
            d, m = int(mins // 1440), mins % 1440
            x = LABEL_W + grid_w * m / 1440
            y = HEADER_H + d * day_h
            cr.set_source_rgba(0.85, 0.2, 0.2, 0.95)
            cr.set_line_width(2)
            cr.move_to(x, y)
            cr.line_to(x, y + day_h)
            cr.stroke()
            cr.arc(x, y, 3, 0, 2 * math.pi)
            cr.fill()
        return False
