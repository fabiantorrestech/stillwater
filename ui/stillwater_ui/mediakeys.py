"""Lets the system's media controls reach the focus noise: the keyboard's
play/pause, next and previous keys, headset buttons and the sound applet.

This is what a media session is on Windows, made of two parts here:

* an MPRIS player on the session bus, which the sound applet shows;
* a claim on the media keys with the desktop's settings daemon. Without it
  the keys go to whichever player was opened first.

As on Windows, the keys belong to whatever *started playing last*. Once a
video or music player starts after the noise, key presses are passed on to
it until the noise is started again or that player is gone.
"""

from __future__ import annotations

from collections.abc import Callable
from typing import Any

from gi.repository import Gio, GLib

NAME = "org.mpris.MediaPlayer2.stillwater"
PATH = "/org/mpris/MediaPlayer2"
ROOT = "org.mpris.MediaPlayer2"
PLAYER = "org.mpris.MediaPlayer2.Player"
PROPS = "org.freedesktop.DBus.Properties"
# Cinnamon's settings daemon kept GNOME's names for this.
KEYS_NAME = "org.gnome.SettingsDaemon"
KEYS_PATH = "/org/gnome/SettingsDaemon/MediaKeys"
KEYS_IFACE = "org.gnome.SettingsDaemon.MediaKeys"
APP = "Stillwater"
# What the settings daemon calls the keys -> the MPRIS method.
KEY_METHODS = {"Play": "PlayPause", "Pause": "Pause", "Stop": "Stop", "Next": "Next", "Previous": "Previous"}

XML = """
<node>
  <interface name="org.mpris.MediaPlayer2">
    <method name="Raise"/><method name="Quit"/>
    <property name="CanQuit" type="b" access="read"/>
    <property name="CanRaise" type="b" access="read"/>
    <property name="HasTrackList" type="b" access="read"/>
    <property name="Identity" type="s" access="read"/>
    <property name="DesktopEntry" type="s" access="read"/>
    <property name="SupportedUriSchemes" type="as" access="read"/>
    <property name="SupportedMimeTypes" type="as" access="read"/>
  </interface>
  <interface name="org.mpris.MediaPlayer2.Player">
    <method name="Next"/><method name="Previous"/><method name="Pause"/>
    <method name="PlayPause"/><method name="Stop"/><method name="Play"/>
    <method name="Seek"><arg name="Offset" type="x" direction="in"/></method>
    <method name="SetPosition"><arg name="TrackId" type="o" direction="in"/><arg name="Position" type="x" direction="in"/></method>
    <method name="OpenUri"><arg name="Uri" type="s" direction="in"/></method>
    <signal name="Seeked"><arg name="Position" type="x"/></signal>
    <property name="PlaybackStatus" type="s" access="read"/>
    <property name="Rate" type="d" access="read"/>
    <property name="MinimumRate" type="d" access="read"/>
    <property name="MaximumRate" type="d" access="read"/>
    <property name="Metadata" type="a{sv}" access="read"/>
    <property name="Volume" type="d" access="readwrite"/>
    <property name="Position" type="x" access="read"/>
    <property name="CanGoNext" type="b" access="read"/>
    <property name="CanGoPrevious" type="b" access="read"/>
    <property name="CanPlay" type="b" access="read"/>
    <property name="CanPause" type="b" access="read"/>
    <property name="CanSeek" type="b" access="read"/>
    <property name="CanControl" type="b" access="read"/>
  </interface>
</node>
"""


class MediaSession:
    def __init__(self, noise: Any, raise_window: Callable[[], None]) -> None:
        self.noise = noise
        self.raise_window = raise_window
        self.bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        self.other: str | None = None  # the player that started after the noise
        self._sent: dict[str, GLib.Variant] = {}
        node = Gio.DBusNodeInfo.new_for_xml(XML)
        self._objects = [
            self.bus.register_object(PATH, iface, self._call, self._get, self._set) for iface in node.interfaces
        ]
        self._owner = Gio.bus_own_name_on_connection(self.bus, NAME, Gio.BusNameOwnerFlags.NONE, None, None)
        none = Gio.DBusSignalFlags.NONE
        self._subs = [
            self.bus.signal_subscribe(None, KEYS_IFACE, "MediaPlayerKeyPressed", KEYS_PATH, None, none, self._key),
            self.bus.signal_subscribe(None, PROPS, "PropertiesChanged", PATH, PLAYER, none, self._player_changed),
            self.bus.signal_subscribe("org.freedesktop.DBus", "org.freedesktop.DBus", "NameOwnerChanged", None, None, none, self._name_changed),
        ]
        self._claim()

    def close(self) -> None:
        self._keys("ReleaseMediaPlayerKeys", GLib.Variant("(s)", (APP,)))
        for s in self._subs:
            self.bus.signal_unsubscribe(s)
        Gio.bus_unown_name(self._owner)
        for o in self._objects:
            self.bus.unregister_object(o)
        self.bus.flush(None, None)

    def update(self, started: bool) -> None:
        """The noise's state changed; `started` when it began to play."""
        if started:
            self.other = None
            self._claim()
        now = {p: self._player_prop(p) for p in ("PlaybackStatus", "Metadata", "Volume")}
        changed = {k: v for k, v in now.items() if k not in self._sent or not v.equal(self._sent[k])}
        self._sent = now
        if changed:
            body = GLib.Variant("(sa{sv}as)", (PLAYER, changed, []))
            self.bus.emit_signal(None, PATH, PROPS, "PropertiesChanged", body)

    # whose keys ------------------------------------------------------------

    def _claim(self) -> None:
        self._keys("GrabMediaPlayerKeys", GLib.Variant("(su)", (APP, 0)))

    def _keys(self, method: str, args: GLib.Variant) -> None:
        # No answer needed: on other desktops there may be no such service.
        self.bus.call(KEYS_NAME, KEYS_PATH, KEYS_IFACE, method, args, None, Gio.DBusCallFlags.NO_AUTO_START, 2000, None, None)

    def _player_changed(self, _bus: Any, sender: str, _path: str, _iface: str, _sig: str, params: GLib.Variant) -> None:
        if sender != self.bus.get_unique_name() and params.unpack()[1].get("PlaybackStatus") == "Playing":
            self.other = sender

    def _name_changed(self, _bus: Any, _sender: str, _path: str, _iface: str, _sig: str, params: GLib.Variant) -> None:
        name, old, new = params.unpack()
        # The player closed: it left the bus, or gave up its MPRIS name.
        if self.other and not new and (name == self.other or (old == self.other and name.startswith(ROOT + "."))):
            self.other = None

    def _key(self, _bus: Any, _sender: str, _path: str, _iface: str, _sig: str, params: GLib.Variant) -> None:
        app, key = params.unpack()
        method = KEY_METHODS.get(key)
        if app != APP or method is None:
            return
        if self.other is None:
            self._do(method)
        else:
            self.bus.call(self.other, PATH, PLAYER, method, None, None, Gio.DBusCallFlags.NONE, 2000, None, None)

    # the MPRIS player ------------------------------------------------------

    def _do(self, method: str) -> None:
        n = self.noise
        action = {
            "Play": n.play, "Pause": n.pause, "Stop": n.pause, "PlayPause": n.toggle,
            "Next": n.next, "Previous": n.previous, "Raise": self.raise_window,
        }.get(method)  # Quit, Seek and the rest: not supported, ignored
        if action is not None:
            action()

    def _call(self, _bus: Any, _sender: str, _path: str, _iface: str, method: str, _args: Any, inv: Gio.DBusMethodInvocation) -> None:
        inv.return_value(None)
        self._do(method)

    def _get(self, _bus: Any, _sender: str, _path: str, iface: str, prop: str) -> GLib.Variant | None:
        if iface == PLAYER:
            return self._player_prop(prop)
        return {
            "CanQuit": GLib.Variant("b", False),
            "CanRaise": GLib.Variant("b", True),
            "HasTrackList": GLib.Variant("b", False),
            "Identity": GLib.Variant("s", "Stillwater noise"),
            "DesktopEntry": GLib.Variant("s", "stillwater"),
            "SupportedUriSchemes": GLib.Variant("as", []),
            "SupportedMimeTypes": GLib.Variant("as", []),
        }.get(prop)

    def _player_prop(self, prop: str) -> GLib.Variant | None:
        n = self.noise
        if prop == "PlaybackStatus":
            return GLib.Variant("s", "Playing" if n.playing else "Paused")
        if prop == "Metadata":
            return GLib.Variant("a{sv}", {
                "mpris:trackid": GLib.Variant("o", f"/org/stillwater/noise/{n.index}"),
                "xesam:title": GLib.Variant("s", n.track.name),
                "xesam:artist": GLib.Variant("as", ["Stillwater"]),
            })
        if prop == "Volume":
            return GLib.Variant("d", n.cfg["volume"] / 100)
        if prop == "Position":
            return GLib.Variant("x", int(n.player.position() * 1e6) if n.player else 0)
        if prop in ("Rate", "MinimumRate", "MaximumRate"):
            return GLib.Variant("d", 1.0)
        return GLib.Variant("b", prop != "CanSeek")

    def _set(self, _bus: Any, _sender: str, _path: str, _iface: str, prop: str, value: GLib.Variant) -> bool:
        if prop != "Volume":
            return False
        self.noise.set_volume(round(value.get_double() * 100))
        return True
