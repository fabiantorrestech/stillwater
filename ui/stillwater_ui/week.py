"""Week view: when each block is in force this week (like Cold Turkey's
schedule overview). Days across, hours down, one lane per block in each
day's column."""

from __future__ import annotations

import math
from datetime import datetime, timedelta
from typing import Any

import cairo
import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
gi.require_version("PangoCairo", "1.0")
from gi.repository import Gdk, GLib, Gtk, Pango, PangoCairo  # noqa: E402

from . import model  # noqa: E402

LABEL_W = 56
HEADER_H = 34
HOUR_H = 22
DAY_PAD = 4


def _rgb(hex_: str) -> tuple[float, float, float]:
    return tuple(int(hex_[i : i + 2], 16) / 255 for i in (1, 3, 5))  # type: ignore[return-value]


class WeekView(Gtk.Box):
    def __init__(self, on_edit: Any = None) -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        self.on_edit = on_edit  # called with an item to edit it, if given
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
        self.area.add_events(
            Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.BUTTON_RELEASE_MASK | Gdk.EventMask.POINTER_MOTION_MASK
        )
        self.area.connect("button-press-event", self._pressed)
        self.area.connect("button-release-event", self._released)
        self.area.connect("motion-notify-event", self._moved)
        self.area.set_has_tooltip(True)
        self.area.connect("query-tooltip", self._tooltip)
        self.add(self.area)
        key = Gtk.FlowBox(selection_mode=Gtk.SelectionMode.NONE, max_children_per_line=5, column_spacing=14)
        renew = Gtk.Box(spacing=6)
        rl = Gtk.DrawingArea()
        rl.set_size_request(4, 14)
        rl.connect("draw", lambda _w, cr: (cr.set_source_rgb(0.88, 0.55, 0.2), cr.paint()))
        renew.add(rl)
        renew.add(Gtk.Label(label="Weekly allowances renew", xalign=0))
        for k in ("blocked", "allowance", "prompt", "open"):
            box = Gtk.Box(spacing=6)
            sw = Gtk.DrawingArea()
            sw.set_size_request(14, 14)
            sw.connect("draw", lambda _w, cr, c=model.WEEK_COLOURS[k]: (cr.set_source_rgb(*_rgb(c)), cr.paint()))
            box.add(sw)
            box.add(Gtk.Label(label=model.WEEK_KIND_TEXT[k], xalign=0))
            key.add(box)
        key.add(renew)
        self.add(key)
        self.legend = Gtk.FlowBox(selection_mode=Gtk.SelectionMode.NONE, max_children_per_line=2, column_spacing=12)
        self.add(self.legend)
        note = Gtk.Label(
            label="Each rule has its own lane in every day, in the order listed. Click (or point at) an interval to see "
            "which rule it is and its times. Turned-off rules only show their autostart times.",
            xalign=0, wrap=True,
        )
        note.get_style_context().add_class("dim-label")
        self.add(note)
        self.note = note
        self.offset = 0
        self.items: list[dict[str, Any]] = []
        # Editing (the rule editor's preview): the lane of the rule being
        # edited and an object with the edit callbacks (see ItemEditor).
        self.editable: int | None = None
        self.editor: Any = None
        self._geo: tuple[float, float, float] | None = None  # col_w, lane_w, grid_h
        self._drag: dict[str, Any] | None = None
        self._hits: list[tuple[float, float, float, float, dict[str, Any], int, int, int, str]] = []

    def set_editable(self, editor: Any) -> None:
        """Let the first item (the rule being edited) be changed here."""
        self.editor = editor
        self.editable = 0
        self.note.set_text(
            "Lane 1 is this rule. Drag on empty space to add a time slot, drag a slot's top or bottom edge to change it, "
            "right-click a slot or a gap for more (remove, allowance applies here, fill the gap). Point at an interval to see its rule."
        )

    def set_items(self, items: list[dict[str, Any]]) -> None:
        # Turned-off rules only show their autostart times; the rule being
        # edited (first) is always shown, so its lane stays lane 1.
        keep = items[:1] if self.editor is not None else []
        rest = items[1:] if self.editor is not None else items
        self.items = keep + [i for i in rest if i.get("enabled", True) or i.get("autostart")]
        for c in self.legend.get_children():
            self.legend.remove(c)
        for n, item in enumerate(self.items, 1):
            self.legend.add(Gtk.Label(label=f"{n}. {item['name']}", xalign=0, ellipsize=Pango.EllipsizeMode.END))
        self.legend.show_all()
        self._resize()
        self.area.queue_draw()

    def _shift(self, weeks: int) -> None:
        self.offset = 0 if weeks == 0 else self.offset + weeks
        self.area.queue_draw()

    def _lanes(self) -> int:
        return max(1, len(self.items))

    def _resize(self) -> None:
        self.area.set_size_request(560, HEADER_H + 24 * HOUR_H + 4)

    def _hit(self, x: float, y: float) -> tuple[Any, ...] | None:
        for h in self._hits:
            if h[0] <= x <= h[0] + h[2] and h[1] <= y <= h[1] + max(h[3], 4):
                return h
        return None

    def _describe(self, h: tuple[Any, ...]) -> str:
        _x, _y, _w, _h, item, d, a, b, kind = h
        start = model.week_start(datetime.now().astimezone()) + timedelta(weeks=self.offset, days=d)
        when = f"{start:%a %d %b}, {model.fmt_hm(a)}–{model.fmt_hm(b % 1440 if b < 1440 else 0)}"
        return f"{item['name']}\n{model.WEEK_KIND_TEXT[kind]}\n{when}"

    def _tooltip(self, _w: Gtk.Widget, x: int, y: int, _kb: bool, tip: Gtk.Tooltip) -> bool:
        h = self._hit(x, y)
        if h is None:
            return False
        tip.set_text(self._describe(h))
        return True

    # -- editing in the rule editor ----------------------------------------

    SNAP = 15  # minutes

    def _at(self, x: float, y: float) -> tuple[int, int, int] | None:
        """(day column, minute, lane) under a point, or None."""
        if self._geo is None:
            return None
        col_w, lane_w, grid_h = self._geo
        if x < LABEL_W or y < HEADER_H:
            return None
        col = int((x - LABEL_W) // col_w)
        if not 0 <= col < 7:
            return None
        minute = int(max(0, min(1440, (y - HEADER_H) / grid_h * 1440)))
        lane = int((x - LABEL_W - col * col_w - DAY_PAD) // lane_w)
        return col, minute, lane

    def _snap(self, m: int) -> int:
        return int(max(0, min(1440, round(m / self.SNAP) * self.SNAP)))

    def _day(self, col: int) -> Any:
        return (model.week_start(datetime.now().astimezone()) + timedelta(weeks=self.offset, days=col)).date()

    def _schedule(self) -> dict[str, Any] | None:
        if self.editable is None or not self.items:
            return None
        s = self.items[self.editable].get("schedule") or {}
        return s if s.get("type") == "weekly" else None

    def _edge(self, col: int, minute: int, y: float) -> tuple[str, str, str] | None:
        """(source key, range, "start"|"end") if the point is on the top or
        bottom edge of one of the edited rule's slots."""
        s = self._schedule()
        if s is None or self._geo is None:
            return None
        px = 1440 / self._geo[2]  # minutes per pixel
        for a, b, key, r in model.day_coverage(s, self._day(col)):
            ra, rb = model.range_minutes(r)
            if abs(minute - a) <= 5 * px and a == ra:
                return key, r, "start"
            if abs(minute - b) <= 5 * px and (b == rb or (rb < ra and b == rb)):
                return key, r, "end"
        return None

    def _pressed(self, w: Gtk.Widget, ev: Any) -> bool:
        if self.editor is None:
            return self._clicked(w, ev)
        at = self._at(ev.x, ev.y)
        if ev.triggers_context_menu():
            if at:
                self._menu(ev, *at)
            return True
        if ev.button != 1 or at is None:
            return False
        col, minute, _lane = at
        edge = self._edge(col, minute, ev.y)
        if edge:
            key, r, which = edge
            a, b = model.range_minutes(r)
            edge_m = a if which == "start" else (b if b else 1440)
            # The fixed end, as seen in this column (an overnight slot's
            # other end is on the other day: the column's edge).
            fixed = (0 if which == "end" else 1440) if b < a else (a if which == "end" else b)
            self._drag = {"mode": "resize", "col": col, "key": key, "range": r, "which": which,
                          "m0": fixed, "m1": edge_m, "orig": edge_m, "moved": False}
        else:
            self._drag = {"mode": "new", "col": col, "m0": self._snap(minute), "m1": self._snap(minute), "moved": False,
                          "ev": ev.copy()}
        return True

    def _moved(self, w: Gtk.Widget, ev: Any) -> bool:
        at = self._at(ev.x, ev.y)
        if self._drag is None:
            # A resize cursor over the edges of the rule's own slots.
            win = w.get_window()
            if win is not None and self.editor is not None:
                name = "ns-resize" if at and self._edge(at[0], at[1], ev.y) else None
                win.set_cursor(Gdk.Cursor.new_from_name(w.get_display(), name) if name else None)
            return False
        if at is not None:
            m = self._snap(at[1])
            if m != self._drag["m1"]:
                self._drag["m1"] = m
                if self._drag["mode"] == "resize":
                    self._drag["moved"] = m != self._drag["orig"]
                else:
                    self._drag["moved"] = abs(m - self._drag["m0"]) >= self.SNAP
                self.area.queue_draw()
        return True

    def _released(self, w: Gtk.Widget, ev: Any) -> bool:
        d, self._drag = self._drag, None
        if d is None:
            return False
        self.area.queue_draw()
        if not d["moved"]:
            if d["mode"] == "new":
                return self._clicked(w, d["ev"])
            return True
        day = self._day(d["col"])
        if d["mode"] == "new":
            a, b = sorted((d["m0"], d["m1"]))
            if b > a:
                self.editor.week_add(day, a, b)
        else:
            self.editor.week_resize(d["key"], d["range"], d["which"], d["m1"])
        return True

    def _menu(self, ev: Any, col: int, minute: int, _lane: int) -> None:
        day = self._day(col)
        s = self._schedule() or {"type": "weekly"}
        menu = Gtk.Menu()

        def item(label: str, cb: Any, sensitive: bool = True, check: bool | None = None) -> None:
            mi = Gtk.CheckMenuItem(label=label, active=bool(check)) if check is not None else Gtk.MenuItem(label=label)
            mi.set_sensitive(sensitive)
            mi.connect("activate", lambda _m: cb())
            menu.append(mi)

        # Another rule's interval: copy its times into the rule being edited.
        hit = self._hit(ev.x, ev.y)
        if hit is not None and self.editable is not None and hit[4] is not self.items[self.editable]:
            other = hit[4]
            os_ = other.get("schedule") or {"type": "always"}
            if os_.get("type") == "weekly":
                osrc = model.source_at(os_, day, minute)
            elif os_.get("type") == "always":
                osrc = (model.DAYS[day.weekday()], "00:00-24:00")
            else:
                osrc = None
            if osrc:
                okey, orng = osrc
                item(f"Copy {model.fmt_range(orng)} from “{other['name']}” into this rule",
                     lambda: self.editor.week_copy(okey, orng, day))
            if os_.get("type") in ("weekly", "always"):
                item(f"Copy all of “{other['name']}”'s times into this rule", lambda: self.editor.week_copy_all(os_))
            menu.append(Gtk.SeparatorMenuItem())
        src = model.source_at(s, day, minute) if self._schedule() else None
        if src:
            key, r = src
            when = model.fmt_range(r)
            item(f"Remove {when}", lambda: self.editor.week_remove(key, r))
            applies = self.editor.allowance_applies(key, r)
            item("Allowance applies here", lambda: self.editor.week_toggle_allowance(key, r),
                 sensitive=applies is not None, check=bool(applies))
            item("Edit times…", lambda: self.editor.week_edit_times(key, r))
            if len(key) == 3:
                item(f"Make {day:%a %d %b} different…", lambda: self.editor.week_make_date(day))
        else:
            gap = model.gap_at(s, day, minute) if self._schedule() else (0, 1440)
            if gap and gap[1] - gap[0] >= self.SNAP:
                a, b = gap
                item(f"Fill this gap ({model.fmt_hm(a)}–{model.fmt_hm(b % 1440)})", lambda: self.editor.week_add(day, a, b))
            start = min(self._snap(minute), 1440 - 60)
            item(f"Add an interval here ({model.fmt_hm(start)}, 1 hour)", lambda: self.editor.week_add(day, start, min(1440, start + 60)))
        menu.show_all()
        menu.attach_to_widget(self.area, None)
        menu.popup_at_pointer(ev)

    def _clicked(self, _w: Gtk.Widget, ev: Any) -> bool:
        h = self._hit(ev.x, ev.y)
        if h is None:
            return False
        item = h[4]
        pop = Gtk.Popover(relative_to=self.area)
        rect = Gdk.Rectangle()
        rect.x, rect.y, rect.width, rect.height = int(h[0]), int(h[1]), int(max(h[2], 4)), int(max(h[3], 4))
        pop.set_pointing_to(rect)
        box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6, margin=10)
        head = Gtk.Label(xalign=0)
        head.set_markup(f"<b>{GLib.markup_escape_text(item['name'])}</b>")
        box.add(head)
        box.add(Gtk.Label(label=self._describe(h).split("\n", 1)[1], xalign=0))
        when = model.schedule_text(item)
        exp = Gtk.Expander(label="When (intervals)")
        lab = Gtk.Label(label=(when or "Always").replace(" · ", "\n"), xalign=0, wrap=True, max_width_chars=50)
        lab.set_margin_start(12)
        exp.add(lab)
        exp.set_expanded(True)
        box.add(exp)
        if self.on_edit and item.get("id"):
            b = Gtk.Button(label="Edit rule…", halign=Gtk.Align.START)
            b.connect("clicked", lambda _b: (pop.popdown(), self.on_edit(item)))
            box.add(b)
        pop.add(box)
        box.show_all()
        pop.popup()
        return True

    def _draw(self, w: Gtk.DrawingArea, cr: cairo.Context) -> bool:
        ctx = w.get_style_context()
        fg = ctx.get_color(Gtk.StateFlags.NORMAL)
        width = w.get_allocated_width()
        col_w = (width - LABEL_W - 4) / 7
        grid_h = 24 * HOUR_H
        lane_w = max(0.5, (col_w - DAY_PAD * 2) / self._lanes())  # never past the day's column
        self._geo = (col_w, lane_w, grid_h)
        now = datetime.now().astimezone()
        start = model.week_start(now) + timedelta(weeks=self.offset)
        end = start + timedelta(days=6)
        self.title.set_markup(f"<b>{start:%d %b} – {end:%d %b %Y}</b>")
        layout = PangoCairo.create_layout(cr)
        layout.set_font_description(Pango.FontDescription("Sans 8"))

        def text(x: float, y: float, s: str, alpha: float = 0.8, centre: float | None = None) -> None:
            layout.set_text(s, -1)
            if centre is not None:
                tw = layout.get_pixel_size()[0]
                x = x + (centre - tw) / 2
            cr.set_source_rgba(fg.red, fg.green, fg.blue, alpha)
            cr.move_to(x, y)
            PangoCairo.show_layout(cr, layout)

        def ymin(m: float) -> float:
            return HEADER_H + grid_h * m / 1440

        # Day columns.
        for d in range(7):
            x = LABEL_W + d * col_w
            day = start + timedelta(days=d)
            is_today = day.date() == now.date()
            if d % 2 == 0 or is_today:
                cr.set_source_rgba(fg.red, fg.green, fg.blue, 0.08 if is_today else 0.03)
                cr.rectangle(x, 0, col_w, HEADER_H + grid_h)
                cr.fill()
            text(x, 8, f"{day:%a %d}", 1.0 if is_today else 0.75, centre=col_w)
        # Hour lines.
        for h in range(0, 25, 1):
            y = ymin(h * 60)
            cr.set_source_rgba(fg.red, fg.green, fg.blue, 0.15 if h % 3 == 0 else 0.06)
            cr.set_line_width(1)
            cr.move_to(LABEL_W - 4, int(y) + 0.5)
            cr.line_to(width, int(y) + 0.5)
            cr.stroke()
            if h < 24 and h % 2 == 0:
                if model.CLOCK_24H:
                    label = f"{h:02d}:00"
                else:
                    label = f"{h % 12 or 12} {'AM' if h < 12 else 'PM'}"
                text(4, y - 6, label, 0.6)
        # Where weekly allowances renew (Settings > Display), if not the
        # first column's edge.
        for d in range(7):
            day = start + timedelta(days=d)
            # During a change of day the current week is stretched: no
            # renewal before it ends.
            if day.weekday() == model.RENEW_DAY and not (model.RENEW_AFTER and day.date().isoformat() < model.RENEW_AFTER):
                x = LABEL_W + d * col_w
                cr.set_source_rgba(0.88, 0.55, 0.2, 0.95)
                cr.set_line_width(3 if d else 2)
                cr.move_to(x + (1.5 if d == 0 else 0), HEADER_H - 2)
                cr.line_to(x + (1.5 if d == 0 else 0), HEADER_H + grid_h)
                cr.stroke()
                self.renew_x = x
        # Lane numbers (as in the list below) under each day, when they fit.
        if lane_w >= 10 and len(self.items) > 1:
            layout.set_font_description(Pango.FontDescription("Sans 6"))
            for d in range(7):
                for lane in range(len(self.items)):
                    x0 = LABEL_W + d * col_w + DAY_PAD + lane * lane_w
                    text(x0, HEADER_H - 12, str(lane + 1), 0.55, centre=lane_w)
            layout.set_font_description(Pango.FontDescription("Sans 8"))
        # Intervals: coloured by what happens in them, one lane per rule.
        self._hits = []
        for lane, item in enumerate(self.items):
            # While editing, the rule being edited is solid and the others
            # are faded behind it.
            alpha = 0.92 if self.editable is None or lane == self.editable else 0.32
            for d, a, b, kind in model.week_pieces(item, start):
                colour = _rgb(model.WEEK_COLOURS[kind])
                x0 = LABEL_W + d * col_w + DAY_PAD + lane * lane_w + 1
                lw = lane_w - 2
                y0, y1 = ymin(a), ymin(b)
                hgt = max(2.0, y1 - y0)
                self._hits.append((x0, y0, lw, hgt, item, d, a, b, kind))
                if kind == "open":
                    cr.set_source_rgba(*colour, min(0.9, alpha + 0.2))
                    cr.set_line_width(1)
                    cr.rectangle(x0 + 0.5, y0 + 0.5, lw - 1, hgt - 1)
                    cr.stroke()
                    continue
                cr.rectangle(x0, y0, lw, hgt)
                cr.set_source_rgba(*colour, alpha)
                cr.fill()
        # The edited rule's own slots, with their boundaries marked.
        s = self._schedule()
        if s is not None and self.editable is not None:
            for d in range(7):
                for a, b, _k, _r in model.day_coverage(s, (start + timedelta(days=d)).date()):
                    x0 = LABEL_W + d * col_w + DAY_PAD + self.editable * lane_w + 1
                    cr.set_source_rgba(fg.red, fg.green, fg.blue, 0.85)
                    cr.set_line_width(1)
                    cr.rectangle(x0 + 0.5, ymin(a) + 0.5, lane_w - 3, max(1.0, ymin(b) - ymin(a) - 1))
                    cr.stroke()
        # A time slot being drawn or resized.
        if self._drag and self._drag.get("moved"):
            dcol, a, b = self._drag["col"], *sorted((self._drag["m0"], self._drag["m1"]))
            x = LABEL_W + dcol * col_w + DAY_PAD
            cr.set_source_rgba(*_rgb(model.WEEK_COLOURS["blocked"]), 0.35)
            cr.rectangle(x, ymin(a), col_w - 2 * DAY_PAD, max(2.0, ymin(b) - ymin(a)))
            cr.fill_preserve()
            cr.set_source_rgba(*_rgb(model.WEEK_COLOURS["blocked"]), 1)
            cr.set_line_width(1.5)
            cr.stroke()
            text(x + 3, ymin(a) + 2, f"{model.fmt_hm(a)}–{model.fmt_hm(b % 1440)}", 1.0)
        # Now.
        if self.offset == 0:
            mins = (now - start).total_seconds() / 60
            d, m = int(mins // 1440), mins % 1440
            x = LABEL_W + d * col_w
            y = ymin(m)
            cr.set_source_rgba(0.85, 0.2, 0.2, 0.95)
            cr.set_line_width(2)
            cr.move_to(x, y)
            cr.line_to(x + col_w, y)
            cr.stroke()
            cr.arc(x, y, 3, 0, 2 * math.pi)
            cr.fill()
        return False
