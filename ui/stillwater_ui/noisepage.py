"""The Noise page: the focus noise player, its folder and its keys."""

from __future__ import annotations

import math
from collections.abc import Callable
from typing import Any

import gi

gi.require_version("Gtk", "3.0")
gi.require_version("Gdk", "3.0")
from gi.repository import Gdk, Gtk, Pango  # noqa: E402

from . import noiseinfo  # noqa: E402
from .noise import KEYS, Noise, check_key, key_label, parse_percent  # noqa: E402


# How the sidebar's edge goes round the play button.
CURVE_RADIUS = 35  # the button's own 26 and a ring of 9
CURVE_FILLET = 16  # rounding where the straight line meets the circle


def icon_button(icon: str, tip: str, cb: Callable[[], None]) -> Gtk.Button:
    b = Gtk.Button.new_from_icon_name(icon, Gtk.IconSize.BUTTON)
    b.set_tooltip_text(tip)
    b.connect("clicked", lambda _b: cb())
    return b


def info_button(name: str) -> Gtk.Widget | None:
    """An "i" that says what this noise is best for: hover, or click it."""
    text = noiseinfo.info(name)
    if text is None:
        return None
    b = Gtk.MenuButton(relief=Gtk.ReliefStyle.NONE, image=Gtk.Image.new_from_icon_name("dialog-information-symbolic", Gtk.IconSize.MENU))
    b.set_tooltip_text(text)
    b.get_accessible().set_name(f"What {name} is best for")
    pop = Gtk.Popover()
    lab = Gtk.Label(label=text, xalign=0, wrap=True, max_width_chars=46, margin=12)
    lab.show()
    pop.add(lab)
    b.set_popover(pop)
    return b


def show_playing(button: Gtk.Button, playing: bool) -> None:
    name = "media-playback-pause-symbolic" if playing else "media-playback-start-symbolic"
    button.set_image(Gtk.Image.new_from_icon_name(name, Gtk.IconSize.BUTTON))
    button.set_tooltip_text("Pause the noise" if playing else "Play the noise")


class VolumeEntry(Gtk.Entry):
    """The volume as "80%": click it and type another. Enter or leaving it
    applies, Escape puts the old one back."""

    def __init__(self, noise: Noise) -> None:
        super().__init__(width_chars=5, max_width_chars=5, max_length=6, xalign=0.5, has_frame=False)
        self.noise = noise
        self.set_tooltip_text("Noise volume. Click to type one.")
        self.get_accessible().set_name("Noise volume, percent")
        self.connect("activate", lambda _e: self._apply(select=True))
        self.connect("focus-out-event", lambda *_a: self._apply())
        self.connect("key-press-event", self._pressed)
        self.connect("button-release-event", self._clicked)
        self._fresh = False
        self.connect("focus-in-event", self._entered)
        noise.listeners.append(self.show_volume)
        self.connect("destroy", lambda _w: noise.listeners.remove(self.show_volume))
        self.show_volume()

    def show_volume(self) -> None:
        text = f"{self.noise.cfg['volume']}%"
        if self.noise.cfg["volume"] != getattr(self, "_shown", None) or not self.has_focus():
            self._shown = self.noise.cfg["volume"]
            self.set_text(text)

    def _entered(self, *_a: Any) -> bool:
        self._fresh = True
        return False

    def _clicked(self, *_a: Any) -> bool:
        # The first click selects it all, so typing replaces the number.
        if self._fresh:
            self._fresh = False
            self.select_region(0, -1)
        return False

    def _apply(self, select: bool = False) -> bool:
        percent = parse_percent(self.get_text())
        if percent is not None:
            self.noise.set_volume(percent)
        self.set_text(f"{self.noise.cfg['volume']}%")
        self.select_region(0, -1 if select else 0)
        return False

    def _pressed(self, _w: Gtk.Widget, ev: Gdk.EventKey) -> bool:
        if ev.keyval == Gdk.KEY_Escape:
            self.set_text(f"{self.noise.cfg['volume']}%")
            self.select_region(0, -1)
            return True
        return False


class MiniPlayer(Gtk.Box):
    """The sound's name, which swaps to the next one when clicked, above
    volume down, volume up and the volume, on every page. The round play/pause button sits on the sidebar's edge, over the divider, so the
    window lays it out: see :meth:`float_play`."""

    PLAY_SIZE = 52

    def __init__(self, noise: Noise) -> None:
        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin_top=8, margin_bottom=8)
        self.noise = noise
        self.name = Gtk.Label(xalign=0, ellipsize=Pango.EllipsizeMode.END, width_chars=8, max_width_chars=8, hexpand=True)
        inside = Gtk.Box(spacing=6)
        inside.add(self.name)
        inside.add(Gtk.Image.new_from_icon_name("media-skip-forward-symbolic", Gtk.IconSize.MENU))
        self.swap = Gtk.Button(relief=Gtk.ReliefStyle.NONE, margin_start=6, margin_end=10)
        self.swap.add(inside)
        self.swap.connect("clicked", lambda _b: noise.next())
        self.add(self.swap)
        self.row = Gtk.Box(spacing=2, margin_start=8, margin_end=self.PLAY_SIZE // 2 + 8, halign=Gtk.Align.CENTER)
        self.add(self.row)
        self.down = icon_button("list-remove-symbolic", "Noise volume down", lambda: noise.step(-1))
        self.play = icon_button("media-playback-start-symbolic", "", noise.toggle)
        self.up = icon_button("list-add-symbolic", "Noise volume up", lambda: noise.step(+1))
        for b in (self.down, self.up):
            b.set_relief(Gtk.ReliefStyle.NONE)
            self.row.add(b)
        for c in ("circular", "sw-noise-play"):
            self.play.get_style_context().add_class(c)
        self.volume = VolumeEntry(noise)
        self.row.add(self.volume)
        noise.listeners.append(self.show_state)
        self.connect("destroy", lambda _w: noise.listeners.remove(self.show_state))
        self.show_state()

    def float_play(self, over: Gtk.Overlay, side: Gtk.Widget) -> None:
        """Put the play button on `over`, centred on the right edge of
        `side` and level with the volume row, and draw that edge: one line from top
        to bottom that swells out round the button."""
        edge_line = Gtk.Box()
        edge_line.connect("draw", self._draw_edge, side)

        def place(_o: Gtk.Overlay, child: Gtk.Widget, rect: Gdk.Rectangle) -> bool:
            edge = side.translate_coordinates(over, side.get_allocated_width(), 0)
            row = self.row.translate_coordinates(over, 0, self.row.get_allocated_height() // 2)
            if not edge or not row:
                return False
            if child is edge_line:
                rect.x, rect.y = edge
                rect.width, rect.height = CURVE_RADIUS + 2, side.get_allocated_height()
                return True
            size = max(self.PLAY_SIZE, child.get_preferred_width()[1], child.get_preferred_height()[1])
            rect.x, rect.y = edge[0] - size // 2, row[1] - size // 2
            rect.width = rect.height = size
            return True

        over.connect("get-child-position", place)
        over.add_overlay(edge_line)
        over.set_overlay_pass_through(edge_line, True)
        over.add_overlay(self.play)

    def _draw_edge(self, w: Gtk.Widget, cr: Any, side: Gtk.Widget) -> bool:
        width, height = w.get_allocated_width(), w.get_allocated_height()
        row = self.row.translate_coordinates(side, 0, self.row.get_allocated_height() // 2)
        if not row:
            return False
        x, cy, r, f = 0.5, row[1], CURVE_RADIUS, CURVE_FILLET
        h = math.sqrt((r + f) ** 2 - f**2)  # from the centre to where the line is straight

        def outline() -> None:
            cr.new_path()
            cr.move_to(x, 0)
            cr.arc_negative(x + f, cy - h, f, math.pi, math.atan2(h, -f))
            cr.arc(x, cy, r, math.atan2(-h, f), math.atan2(h, f))
            cr.arc_negative(x + f, cy + h, f, math.atan2(-h, -f), -math.pi)
            cr.line_to(x, height)

        cr.save()
        outline()
        cr.line_to(0, height)
        cr.line_to(0, 0)
        cr.close_path()
        cr.clip()
        # The sidebar's own background, drawn well past the shape so that no
        # border or rounded corner of it shows.
        Gtk.render_background(side.get_style_context(), cr, -50, -50, width + 100, height + 100)
        cr.restore()
        found, line = side.get_style_context().lookup_color("borders")
        if not found:
            line = side.get_style_context().get_color(Gtk.StateFlags.NORMAL)
            line.alpha = 0.2
        Gdk.cairo_set_source_rgba(cr, line)
        cr.set_line_width(1)
        outline()
        cr.stroke()
        return False

    def show_state(self) -> None:
        n = self.noise
        show_playing(self.play, n.playing)
        self.name.set_text(n.track.name)
        self.swap.set_sensitive(n.can_swap)
        # Kept short: the tip opens over the volume and play buttons below.
        self.swap.set_tooltip_text(f"{n.track.name}: click for the next one" if n.can_swap else "Tick more sounds on the Noise page to swap here")


class HotkeyBox(Gtk.Entry):
    """Records a shortcut: click it and press the keys. Backspace clears."""

    def __init__(self, noise: Noise, key: str, on_problem: Callable[[str | None], None]) -> None:
        super().__init__(editable=False, width_chars=20, placeholder_text="Click, then press keys")
        self.noise, self.key, self.on_problem = noise, key, on_problem
        self.set_tooltip_text("Click and press the keys, e.g. Ctrl+Alt+P. Backspace removes the shortcut.")
        self.get_accessible().set_name(f"{KEYS[key]} shortcut")
        self.connect("key-press-event", self._pressed)
        # Let go of the shortcuts meanwhile, so pressing one records it
        # instead of running it.
        self.connect("focus-in-event", lambda *_a: noise.hotkeys.clear())
        self.connect("focus-out-event", self._left)
        self.connect("unmap", self._left)
        self.show_key()

    def show_key(self) -> None:
        self.set_text(key_label(self.noise.cfg[self.key]))

    def _left(self, *_a: Any) -> bool:
        self.noise.bind_keys()
        return False

    def _pressed(self, _w: Gtk.Widget, ev: Gdk.EventKey) -> bool:
        mods = ev.state & Gtk.accelerator_get_default_mod_mask()
        if ev.keyval in (Gdk.KEY_Tab, Gdk.KEY_ISO_Left_Tab, Gdk.KEY_Escape) and not mods & ~Gdk.ModifierType.SHIFT_MASK:
            return False  # still moves on with the keyboard
        if ev.keyval in (Gdk.KEY_BackSpace, Gdk.KEY_Delete) and not mods:
            self._store("")
            return True
        if not Gtk.accelerator_valid(ev.keyval, mods):
            return True  # Ctrl, Alt and so on alone: wait for the rest
        # The key itself, not what Shift makes of it (1, not !).
        keymap = Gdk.Keymap.get_for_display(self.get_display())
        ok, keyval, *_rest = keymap.translate_keyboard_state(ev.hardware_keycode, Gdk.ModifierType(0), ev.group)
        accel = Gtk.accelerator_name(Gdk.keyval_to_lower(keyval if ok else ev.keyval), mods)
        problem = check_key(accel)
        if problem:
            self.on_problem(f"{KEYS[self.key]}: {problem}.")
        else:
            self._store(accel)
        return True

    def _store(self, accel: str) -> None:
        self.noise.set_key(self.key, accel)
        self.show_key()
        # Tested as it was stored; let go again while the box has the focus.
        if self.has_focus():
            self.noise.hotkeys.clear()


class NoisePage(Gtk.Box):
    def __init__(self, noise: Noise) -> None:
        from .app import dim, section

        super().__init__(orientation=Gtk.Orientation.VERTICAL, spacing=8, margin=16)
        self.noise = noise
        self._showing = False
        self._listed: list[str] | None = None

        self.add(section("Focus noise"))
        self.add(dim("Plays on with this window closed, at its own volume. It never starts by itself."))
        self.combo = Gtk.ComboBoxText(hexpand=True)
        self.combo.connect("changed", self._picked)
        self.add(self.combo)

        row = Gtk.Box(spacing=8)
        self.prev = icon_button("media-skip-backward-symbolic", "Previous ticked sound", noise.previous)
        self.play = icon_button("media-playback-start-symbolic", "Play", noise.toggle)
        self.next = icon_button("media-skip-forward-symbolic", "Next ticked sound", noise.next)
        for b in (self.prev, self.play, self.next):
            row.add(b)
        row.add(Gtk.Image.new_from_icon_name("audio-volume-high-symbolic", Gtk.IconSize.BUTTON))
        self.volume = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 100, 1)
        self.volume.set_hexpand(True)
        self.volume.set_draw_value(False)
        self.volume.set_tooltip_text("Noise volume (its own, apart from the system's)")
        self.volume.connect("value-changed", self._volume_moved)
        row.add(self.volume)
        self.percent = VolumeEntry(noise)
        row.add(self.percent)
        self.add(row)
        self.repeat = Gtk.CheckButton(label="Repeat this sound forever")
        self.repeat.set_tooltip_text("Loops without a gap. Off: goes on to the next ticked sound, and stops after the last.")
        self.repeat.connect("toggled", lambda w: self._showing or noise.set_repeat(w.get_active()))
        self.add(self.repeat)
        self.notice = Gtk.Label(xalign=0, wrap=True, max_width_chars=70)
        self.add(self.notice)

        self.add(section("Your sounds"))
        self.folder = dim("")
        self.add(self.folder)
        self.add(dim(
            "Next, previous and the swap button in the sidebar go through the ticked sounds. Point at an i to see what a noise is best for."
        ))
        self.ticks = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self.add(self.ticks)
        self.tick: dict[str, Gtk.CheckButton] = {}
        row = Gtk.Box(spacing=8)
        for label, cb in (("Choose folder…", self._choose), ("Use Music/Noise", lambda: noise.set_folder(None)), ("Look for new files", noise.rescan)):
            b = Gtk.Button(label=label)
            b.connect("clicked", lambda _b, cb=cb: cb())
            row.add(b)
        self.add(row)

        self.add(section("Keyboard"))
        self.media = Gtk.CheckButton(label="The system's play/pause and other media keys also control the noise")
        self.media.connect("toggled", lambda w: self._showing or noise.set_media_keys(w.get_active()))
        self.add(self.media)
        self.add(dim(
            "On: once the noise has been played, media keys, headset buttons and the sound applet control it. If music or a "
            "video starts after it, they control that instead, until you start the noise again. "
            "Off: they never touch the noise."
        ))
        self.add(dim(
            "Shortcuts for the noise alone. They work in any window, whether or not the box above is ticked. Click a box and "
            "press the keys; if nothing appears, the system already uses that combination (Cinnamon has Ctrl+Alt+arrows)."
        ))
        grid = Gtk.Grid(row_spacing=8, column_spacing=12)
        self.keys: dict[str, HotkeyBox] = {}
        for i, (key, label) in enumerate(KEYS.items()):
            grid.attach(Gtk.Label(label=label, xalign=0), 0, i, 1, 1)
            box = HotkeyBox(noise, key, self._key_problem)
            self.keys[key] = box
            grid.attach(box, 1, i, 1, 1)
            clear = Gtk.Button(label="Clear")
            clear.connect("clicked", lambda _b, box=box: box._store(""))
            grid.attach(clear, 2, i, 1, 1)
        self.add(grid)
        row = Gtk.Box(spacing=8)
        row.add(Gtk.Label(label="Each volume press changes it by"))
        self.step = Gtk.SpinButton.new_with_range(1, 50, 1)
        self.step.connect("value-changed", lambda w: self._showing or noise.set_step(w.get_value_as_int()))
        row.add(self.step)
        row.add(Gtk.Label(label="%"))
        self.add(row)
        self.add(dim("For the shortcuts and for the − and + at the bottom of the sidebar."))
        self.key_notice = Gtk.Label(xalign=0, wrap=True, max_width_chars=70)
        self.add(self.key_notice)

        noise.listeners.append(self.show_state)
        self.connect("destroy", lambda _w: noise.listeners.remove(self.show_state))
        self.show_state()

    def show_state(self) -> None:
        n = self.noise
        self._showing = True
        ids = [t.id for t in n.tracks]
        if ids != self._listed:
            self._listed = ids
            self.combo.remove_all()
            for t in n.tracks:
                self.combo.append_text(t.name)
            self._list_ticks()
        for track_id, cb in self.tick.items():
            cb.set_active(track_id not in n.cfg["skip"])
        self.combo.set_active(n.index)
        show_playing(self.play, n.playing)
        self.volume.set_value(n.cfg["volume"])
        self.step.set_value(n.cfg["step"])
        self.repeat.set_active(bool(n.cfg["repeat"]))
        self.media.set_active(bool(n.cfg["media_keys"]))
        self.notice.set_text(n.notice or "")
        count = n.file_count
        self.folder.set_text(
            f"{n.folder}: {count} sound file{'' if count == 1 else 's'}."
            + ("" if count else " Until you add some, generated noise is offered instead.")
        )
        self._key_problem("\n".join(n.key_problems))
        self._showing = False

    def _list_ticks(self) -> None:
        for w in self.ticks.get_children():
            w.destroy()
        self.tick = {}
        for t in self.noise.tracks:
            row = Gtk.Box(spacing=4)
            cb = Gtk.CheckButton(label=t.name)
            cb.get_child().set_ellipsize(Pango.EllipsizeMode.END)
            cb.connect("toggled", lambda w, i=t.id: self._showing or self.noise.set_ticked(i, w.get_active()))
            self.tick[t.id] = cb
            row.add(cb)
            if (tip := info_button(t.name)) is not None:
                row.add(tip)
            self.ticks.add(row)
        self.ticks.show_all()

    def _key_problem(self, text: str | None) -> None:
        self.key_notice.set_text(text or "")

    def _picked(self, w: Gtk.ComboBoxText) -> None:
        if not self._showing and w.get_active() >= 0:
            self.noise.select(w.get_active())

    def _volume_moved(self, w: Gtk.Scale) -> None:
        if not self._showing:
            self.noise.set_volume(round(w.get_value()))

    def _choose(self) -> None:
        fc = Gtk.FileChooserNative.new("Folder with your sounds", self.get_toplevel(), Gtk.FileChooserAction.SELECT_FOLDER, "Choose", "Cancel")
        start = self.noise.folder if self.noise.folder.is_dir() else self.noise.folder.parent
        fc.set_current_folder(str(start))
        path = fc.get_filename() if fc.run() == Gtk.ResponseType.ACCEPT else None
        fc.destroy()
        if path:
            self.noise.set_folder(path)
