"""Things the tray does in your session while blocks run: a sound at each
Pomodoro change, and Do Not Disturb while chosen blocks are in force."""

from __future__ import annotations

import shutil
import subprocess
from typing import Any

from gi.repository import GLib

from . import model
from .client import Client, DaemonError

DND_SCHEMA = "org.cinnamon.desktop.notifications"
DND_KEY = "display-notifications"


def _gsettings(*args: str) -> str | None:
    if not shutil.which("gsettings"):
        return None
    try:
        out = subprocess.run(["gsettings", *args], capture_output=True, text=True, timeout=5, check=False)
    except (OSError, subprocess.SubprocessError):
        return None
    return out.stdout.strip() if out.returncode == 0 else None


def play(event: str) -> None:
    """A short system sound; quietly nothing if no player is installed."""
    if shutil.which("canberra-gtk-play"):
        cmd = ["canberra-gtk-play", "-i", event]
    elif shutil.which("paplay"):
        cmd = ["paplay", "/usr/share/sounds/freedesktop/stereo/complete.oga"]
    else:
        return
    try:
        subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except OSError:
        pass


def wants_dnd(views: list[dict[str, Any]]) -> bool:
    """Any block marked for Do Not Disturb is in force (or in a focus round)."""
    for v in views:
        if not v["item"].get("dnd"):
            continue
        c = v.get("cycle")
        if c is not None:
            if c["phase"] == "work":
                return True
        elif v["status"].get("type") in ("blocking", "gated"):
            return True
    return False


class SessionHelper:
    def __init__(self, client: Client) -> None:
        self.client = client
        self.phases: dict[int, str] = {}
        # Restore notifications if a previous run left them off.
        saved = model.load_prefs().get("dnd_saved")
        if saved is not None:
            self._restore(saved)
        GLib.timeout_add_seconds(2, self._tick)

    def _restore(self, saved: str) -> None:
        _gsettings("set", DND_SCHEMA, DND_KEY, saved)
        model.save_prefs(dnd_saved=None)

    @model.keep_timer
    def _tick(self) -> bool:
        try:
            views = self.client.status().get("items", [])
        except DaemonError:
            return True
        prefs = model.load_prefs()
        phases = {v["item"]["id"]: v["cycle"]["phase"] for v in views if v.get("cycle")}
        if prefs.get("sounds", True):
            for i, p in phases.items():
                if self.phases.get(i) not in (None, p):
                    play("complete" if p == "work" else "bell")
            for i in self.phases.keys() - phases.keys():
                play("complete")  # the session ended
        self.phases = phases
        want = wants_dnd(views)
        saved = prefs.get("dnd_saved")
        if want and saved is None:
            current = _gsettings("get", DND_SCHEMA, DND_KEY)
            if current is not None:
                model.save_prefs(dnd_saved=current)
                _gsettings("set", DND_SCHEMA, DND_KEY, "false")
        elif not want and saved is not None:
            self._restore(saved)
        return True
