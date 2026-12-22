"""Focus noise: plays the sound files of one folder while you work, each on a
seamless loop. With no files there, generated white, pink or brown noise.

The player lives in the panel-icon process, so it goes on with the window
closed. It has its own volume, never starts by itself, and is only created
on the first Play. Two ways to control it from the keyboard:

* its own shortcuts (play/pause, volume, next and previous sound), which work
  anywhere;
* optionally the system's play/pause and other media keys, plus the sound
  applet and headset buttons (:mod:`.mediakeys`). Off by default, so those
  keys keep going to your music or video.
"""

from __future__ import annotations

import sys
import time
from collections.abc import Callable, Collection
from pathlib import Path
from typing import Any, NamedTuple

import gi

gi.require_version("Gdk", "3.0")
gi.require_version("Gtk", "3.0")
from gi.repository import Gdk, GLib, Gtk  # noqa: E402

from . import model  # noqa: E402

EXTENSIONS = {".mp3", ".wav", ".m4a", ".aac", ".flac", ".ogg", ".oga", ".opus", ".wma"}

DEFAULTS: dict[str, Any] = {
    "folder": None,  # None = the Noise folder in your Music folder
    "volume": 40,  # percent; the player's own
    "step": 5,  # percent per press of a volume shortcut or − / + button
    "repeat": True,  # loop the chosen sound; off = go on through the folder
    "last": None,  # the sound last chosen
    "skip": [],  # ids of the sounds not ticked: next and previous pass over them
    "media_keys": False,  # system play/pause also controls the noise
    "play_pause_key": "",  # GTK accelerators, e.g. "<Primary><Alt>p"; "" = none
    "volume_up_key": "",
    "volume_down_key": "",
    "next_key": "",
    "previous_key": "",
}
KEYS = {
    "play_pause_key": "Play / pause",
    "volume_up_key": "Volume up",
    "volume_down_key": "Volume down",
    "next_key": "Next sound",
    "previous_key": "Previous sound",
}


class Track(NamedTuple):
    id: str  # the file name, or "gen:<wave>"
    name: str
    path: Path | None  # None = generated


GENERATED = [
    Track("gen:white-noise", "White noise", None),
    Track("gen:pink-noise", "Pink noise", None),
    Track("gen:red-noise", "Brown noise", None),
]


# Pure helpers --------------------------------------------------------------


def default_folder() -> Path:
    music = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_MUSIC)
    return Path(music or Path.home() / "Music") / "Noise"


def tracks_in(folder: Path) -> list[Track]:
    """The folder's sound files in name order, or the generated noises when
    it has none."""
    try:
        files = [p for p in folder.iterdir() if p.suffix.lower() in EXTENSIONS and p.is_file()]
    except OSError:
        files = []
    files.sort(key=lambda p: p.name.casefold())
    return [Track(p.name, p.stem, p) for p in files] or list(GENERATED)


def step_volume(volume: int, direction: int, step: int) -> int:
    """Up or down to the next multiple of the step."""
    n = volume // step + 1 if direction > 0 else (volume + step - 1) // step - 1
    return max(0, min(n * step, 100))


def parse_percent(text: str) -> int | None:
    """A typed volume such as "80" or "80 %", kept within 0–100."""
    try:
        return max(0, min(round(float(text.strip().rstrip("%").strip())), 100))
    except (ValueError, OverflowError):
        return None


def following(tracks: list[Track], index: int, repeat: bool, skip: Collection[str] = ()) -> int | None:
    """What plays when a file ends: itself with repeat, otherwise the next
    ticked file. None = stop. (Generated noise never ends.)"""
    if repeat:
        return index
    return next((i for i in range(index + 1, len(tracks)) if tracks[i].id not in skip), None)


def neighbour(tracks: list[Track], index: int, direction: int, skip: Collection[str]) -> int:
    """The next (+1) or previous (-1) ticked sound, going round at the ends;
    the same one when no other is ticked."""
    n = len(tracks)
    return next((i for k in range(1, n) if tracks[i := (index + direction * k) % n].id not in skip), index)


def check_key(accel: str) -> str | None:
    """Why a shortcut can't be used, or None when it can."""
    key, mods = Gtk.accelerator_parse(accel)
    if not key or not Gtk.accelerator_valid(key, mods):
        return "that isn't a shortcut"
    if not mods & (Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.MOD1_MASK | Gdk.ModifierType.SUPER_MASK):
        return "add Ctrl, Alt or Super, so normal typing isn't caught"
    return None


def key_label(accel: str) -> str:
    key, mods = Gtk.accelerator_parse(accel)
    return Gtk.accelerator_get_label(key, mods) if key else ""


# Sound ---------------------------------------------------------------------


class Player:
    """One track list on GStreamer. Files are streamed, so a 10-hour file
    costs no memory; one file follows another (or itself) without a gap."""

    def __init__(self, on_change: Callable[[], None], sink: str = "autoaudiosink") -> None:
        gi.require_version("Gst", "1.0")
        from gi.repository import Gst

        Gst.init(None)
        self.gst = Gst
        self.on_change = on_change
        self.sink = sink
        self.tracks: list[Track] = []
        self.index = 0
        self.repeat = True
        self.skip: Collection[str] = ()
        self.volume = 40
        self.playing = False
        self.error: str | None = None
        self._pipe: Any = None
        self._vol: Any = None
        self._queued: int | None = None

    def load(self, tracks: list[Track], index: int) -> None:
        self.stop()
        self.tracks, self.index = tracks, index

    def set_volume(self, percent: int) -> None:
        self.volume = percent
        if self._vol is not None:
            # Cubed, like the system's own slider: even steps to the ear.
            self._vol.set_property("volume", (percent / 100) ** 3)

    def play(self) -> None:
        self.error = None
        if self._pipe is None:
            self._build()
        self.playing = self._pipe is not None
        if self.playing:
            self._pipe.set_state(self.gst.State.PLAYING)
        self.on_change()

    def pause(self) -> None:
        self.playing = False
        if self._pipe is not None:
            self._pipe.set_state(self.gst.State.PAUSED)
        self.on_change()

    def stop(self) -> None:
        """Let go of the sound device and go back to the track's start."""
        self.playing = False
        self._queued = None
        if self._pipe is not None:
            self._pipe.get_bus().remove_signal_watch()
            self._pipe.set_state(self.gst.State.NULL)
            self._pipe = self._vol = None

    def go(self, index: int) -> None:
        """Switch tracks; goes on playing if it was."""
        was = self.playing
        self.stop()
        self.index = index
        if was:
            self.play()
        else:
            self.on_change()

    def position(self) -> float:
        if self._pipe is None:
            return 0.0
        ok, ns = self._pipe.query_position(self.gst.Format.TIME)
        return ns / self.gst.SECOND if ok else 0.0

    def _build(self) -> None:
        gst, track = self.gst, self.tracks[self.index]
        try:
            if track.path is None:
                wave = track.id.removeprefix("gen:")
                pipe = gst.parse_launch(f"audiotestsrc wave={wave} ! audioconvert ! volume name=vol ! audioconvert ! audioresample ! {self.sink}")
                self._vol = pipe.get_by_name("vol")
            else:
                pipe = gst.ElementFactory.make("playbin", None)
                self._vol = gst.ElementFactory.make("volume", None)
                if pipe is None or self._vol is None:
                    raise RuntimeError("GStreamer's base plugins are missing")
                pipe.set_property("flags", 0x2)  # audio only: no cover art or video window
                pipe.set_property("audio-filter", self._vol)
                pipe.set_property("audio-sink", gst.parse_bin_from_description(self.sink, True))
                pipe.set_property("uri", track.path.as_uri())
                pipe.connect("about-to-finish", self._about_to_finish)
        except (GLib.Error, RuntimeError) as e:
            self.error = getattr(e, "message", None) or str(e)
            self._vol = None
            return
        self._pipe = pipe
        self.set_volume(self.volume)
        bus = pipe.get_bus()
        bus.add_signal_watch()
        bus.connect("message", self._message)

    def _about_to_finish(self, pipe: Any) -> None:
        # On a GStreamer thread: only queue the next file here.
        nxt = following(self.tracks, self.index, self.repeat, self.skip)
        if nxt is not None:
            self._queued = nxt
            pipe.set_property("uri", self.tracks[nxt].path.as_uri())  # type: ignore[union-attr]

    def _message(self, _bus: Any, msg: Any) -> None:
        kind = self.gst.MessageType
        if self._pipe is None:
            return
        if msg.type == kind.STREAM_START and self._queued is not None:
            self.index, self._queued = self._queued, None
            self.on_change()
        elif msg.type == kind.EOS:
            self.stop()
            self.on_change()
        elif msg.type == kind.ERROR:
            err, _debug = msg.parse_error()
            if self._queued is not None:  # the file that failed is the next one
                self.index = self._queued
            self.stop()
            self.error = f"Can't play {self.tracks[self.index].name}: {err.message}"
            self.on_change()


# Shortcuts -----------------------------------------------------------------


class Hotkeys:
    """Shortcuts that work in every window (X11 only). Grabbed directly
    through python3-xlib: Keybinder accepts Shift with a letter or digit but
    then never reports it."""

    _MODS = (
        (Gdk.ModifierType.SHIFT_MASK, 1),
        (Gdk.ModifierType.CONTROL_MASK, 4),
        (Gdk.ModifierType.MOD1_MASK, 8),
        (Gdk.ModifierType.SUPER_MASK, 64),
    )
    _LOCKS = (0, 2, 16, 18)  # with and without Caps Lock and Num Lock

    def __init__(self) -> None:
        self.bound: dict[tuple[int, int], Callable[[], None]] = {}  # (keycode, modifiers) -> action
        self.x: Any = None
        if "X11" not in type(Gdk.Display.get_default()).__name__:
            return
        try:
            from Xlib import display

            self.x = display.Display()
        except Exception as e:  # noqa: BLE001 — shortcuts are optional
            print(f"stillwater-ui: noise shortcuts unavailable: {e}", file=sys.stderr)
            return
        GLib.io_add_watch(self.x.fileno(), GLib.PRIORITY_DEFAULT, GLib.IOCondition.IN, self._read)

    def set(self, wanted: dict[str, tuple[str, Callable[[], None]]]) -> list[str]:
        """Replace every shortcut: {label: (accelerator, action)}. Returns
        what could not be set."""
        self.clear()
        problems = []
        for label, (accel, action) in wanted.items():
            if not accel:
                continue
            if self.x is None:
                problems.append(f"{label}: shortcuts need X11 and the package python3-xlib.")
                continue
            if (why := check_key(accel)) is not None:
                problems.append(f"{label}: {why}.")
                continue
            keyval, mods = Gtk.accelerator_parse(accel)
            combo = (self.x.keysym_to_keycode(keyval), sum(x for g, x in self._MODS if mods & g))
            if combo in self.bound:
                problems.append(f"{label}: {key_label(accel)} is already used above.")
            elif not combo[0] or not self._grab(*combo):
                problems.append(f"{label}: {key_label(accel)} is taken by the system or another app.")
            else:
                self.bound[combo] = action
        return problems

    def clear(self) -> None:
        for combo in self.bound:
            self._ungrab(*combo)
        self.bound = {}

    def _grab(self, code: int, mods: int) -> bool:
        from Xlib import X, error

        failed = error.CatchError(error.BadAccess)
        root = self.x.screen().root
        for lock in self._LOCKS:
            root.grab_key(code, mods | lock, False, X.GrabModeAsync, X.GrabModeAsync, onerror=failed)
        self._sync()
        if failed.get_error():
            self._ungrab(code, mods)
            return False
        return True

    def _ungrab(self, code: int, mods: int) -> None:
        for lock in self._LOCKS:
            self.x.screen().root.ungrab_key(code, mods | lock)
        self._sync()

    def _sync(self) -> None:
        self.x.sync()
        # Presses that arrived with the answer no longer wake the watch.
        GLib.idle_add(lambda: self._read() and False)

    def _read(self, *_a: Any) -> bool:
        from Xlib import X

        while self.x.pending_events():
            ev = self.x.next_event()
            if ev.type == X.KeyPress and (action := self.bound.get((ev.detail, ev.state & (1 | 4 | 8 | 64)))):
                action()
        return True


# Service -------------------------------------------------------------------


class Noise:
    """The one player of this process, its settings and its keys."""

    def __init__(self, raise_window: Callable[[], None] = lambda: None, sink: str = "autoaudiosink") -> None:
        saved = model.load_prefs().get("noise")
        saved = saved if isinstance(saved, dict) else {}
        self.cfg: dict[str, Any] = {k: saved.get(k, v) for k, v in DEFAULTS.items()}
        for key, low, high in (("volume", 0, 100), ("step", 1, 50)):
            try:
                self.cfg[key] = max(low, min(int(self.cfg[key]), high))
            except (TypeError, ValueError):
                self.cfg[key] = DEFAULTS[key]
        skip = self.cfg["skip"]
        self.cfg["skip"] = [s for s in skip if isinstance(s, str)] if isinstance(skip, list) else []
        self.listeners: list[Callable[[], None]] = []
        self.notice: str | None = None
        self.key_problems: list[str] = []
        self.player: Player | None = None
        self.hotkeys = Hotkeys()
        self.media: Any = None
        self._raise = raise_window
        self._sink = sink
        self._save_id = 0
        self._was_playing = False
        self.tracks: list[Track] = []
        self._index = 0
        self.rescan()
        self.bind_keys()

    # state

    @property
    def playing(self) -> bool:
        return self.player is not None and self.player.playing

    @property
    def index(self) -> int:
        return self.player.index if self.player is not None else self._index

    @property
    def track(self) -> Track:
        return self.tracks[self.index]

    @property
    def folder(self) -> Path:
        return Path(self.cfg["folder"]) if self.cfg["folder"] else default_folder()

    @property
    def file_count(self) -> int:
        return sum(t.path is not None for t in self.tracks)

    def _changed(self) -> None:
        if self.player is not None:
            self.notice = self.player.error
        if self.tracks and self.track.id != self.cfg["last"]:
            self._save(last=self.track.id)
        started = self.playing and not self._was_playing
        self._was_playing = self.playing
        self._sync_media(started)
        for fn in self.listeners:
            fn()

    def _save(self, **changes: Any) -> None:
        # A little later, so dragging the volume doesn't write each step.
        self.cfg.update(changes)
        if not self._save_id:
            self._save_id = GLib.timeout_add(500, self.flush)

    def flush(self) -> bool:
        if self._save_id:
            GLib.source_remove(self._save_id)
            self._save_id = 0
            try:
                model.save_prefs(noise=dict(self.cfg))
            except OSError as e:
                print(f"stillwater-ui: could not save the noise settings: {e}", file=sys.stderr)
        return False

    # playing

    def play(self) -> None:
        if self.playing:
            return
        if self.player is None:
            try:
                player = Player(self._changed, self._sink)
            except (ImportError, ValueError) as e:
                self.notice = f"The noise player needs the package gir1.2-gstreamer-1.0 ({e})."
                self._changed()
                return
            player.load(self.tracks, self._index)
            player.repeat = bool(self.cfg["repeat"])
            player.skip = self.cfg["skip"]
            player.set_volume(self.cfg["volume"])
            self.player = player
        self.player.play()

    def pause(self) -> None:
        if self.playing:
            self.player.pause()  # type: ignore[union-attr]

    def toggle(self) -> None:
        self.pause() if self.playing else self.play()

    def _once(self, action: Callable[[], None]) -> Callable[[], None]:
        """Holding a shortcut repeats it: for these, only the press counts."""
        last = 0.0

        def run() -> None:
            nonlocal last
            before, last = last, time.monotonic()
            if last - before > 0.3:
                action()

        return run

    def select(self, index: int) -> None:
        if index == self.index:
            return
        if self.player is not None:
            self.player.go(index)
        else:
            self._index = index
            self._changed()

    def next(self) -> None:
        self.select(neighbour(self.tracks, self.index, +1, self.cfg["skip"]))

    def previous(self) -> None:
        self.select(neighbour(self.tracks, self.index, -1, self.cfg["skip"]))

    @property
    def can_swap(self) -> bool:
        return neighbour(self.tracks, self.index, +1, self.cfg["skip"]) != self.index

    def set_ticked(self, track_id: str, on: bool) -> None:
        """Whether next and previous stop at this sound."""
        skip = [s for s in self.cfg["skip"] if s != track_id] + ([] if on else [track_id])
        self._save(skip=skip)
        if self.player is not None:
            self.player.skip = skip
        self._changed()

    def set_volume(self, percent: int) -> None:
        percent = max(0, min(int(percent), 100))
        if percent == self.cfg["volume"]:
            return
        self._save(volume=percent)
        if self.player is not None:
            self.player.set_volume(percent)
        self._changed()

    def step(self, direction: int) -> None:
        self.set_volume(step_volume(self.cfg["volume"], direction, self.cfg["step"]))

    def set_step(self, percent: int) -> None:
        self._save(step=max(1, min(int(percent), 50)))
        self._changed()

    def set_repeat(self, on: bool) -> None:
        self._save(repeat=on)
        if self.player is not None:
            self.player.repeat = on
        self._changed()

    # the folder

    def rescan(self) -> None:
        """Pick up added or removed files; stops playing."""
        tracks = tracks_in(self.folder)
        self._index = next((i for i, t in enumerate(tracks) if t.id == self.cfg["last"]), 0)
        self.tracks = tracks
        if self.player is not None:
            self.player.load(tracks, self._index)
        self._changed()

    def set_folder(self, folder: str | None) -> None:
        self._save(folder=folder, last=None)
        self.rescan()

    # keys

    def bind_keys(self) -> None:
        self.key_problems = self.hotkeys.set({
            KEYS["play_pause_key"]: (self.cfg["play_pause_key"], self._once(self.toggle)),
            KEYS["volume_up_key"]: (self.cfg["volume_up_key"], lambda: self.step(+1)),
            KEYS["volume_down_key"]: (self.cfg["volume_down_key"], lambda: self.step(-1)),
            KEYS["next_key"]: (self.cfg["next_key"], self._once(self.next)),
            KEYS["previous_key"]: (self.cfg["previous_key"], self._once(self.previous)),
        })

    def set_key(self, name: str, accel: str) -> None:
        self._save(**{name: accel})
        self.bind_keys()
        self._changed()

    def set_media_keys(self, on: bool) -> None:
        self._save(media_keys=on)
        self._changed()

    def _sync_media(self, started: bool) -> None:
        # Like a Windows media session: it exists from the first Play on, so
        # an idle Stillwater never takes the keys from your music.
        want = bool(self.cfg["media_keys"]) and self.player is not None
        if want and self.media is None:
            from .mediakeys import MediaSession

            try:
                self.media = MediaSession(self, self._raise)
            except GLib.Error as e:
                print(f"stillwater-ui: media keys unavailable: {e.message}", file=sys.stderr)
                return
            started = self.playing
        elif not want and self.media is not None:
            self.media.close()
            self.media = None
        if self.media is not None:
            self.media.update(started)

    def close(self) -> None:
        self.flush()
        self.hotkeys.clear()
        if self.media is not None:
            self.media.close()
            self.media = None
        if self.player is not None:
            self.player.stop()
