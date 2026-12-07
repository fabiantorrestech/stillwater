"""The bank of test rules (testing/rules-bank.json) against the editor and
a sandbox daemon.

- Every rule opens in the rule editor and saves back unchanged: editing
  must never drop or quietly change a setting.
- Every rule is accepted by a sandbox daemon (skipped if it isn't built:
  `cargo build`), and reads back with its settings.
"""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timedelta
from pathlib import Path
from typing import Any

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "ui"))
sys.path.insert(0, str(ROOT / "testing"))

import bank  # noqa: E402

RULES = bank.rules()


def _gtk():
    if not os.environ.get("DISPLAY") and not os.environ.get("WAYLAND_DISPLAY"):
        pytest.skip("no display for GTK")
    import gi

    gi.require_version("Gtk", "3.0")
    from gi.repository import Gtk

    if not Gtk.init_check()[0]:
        pytest.skip("GTK can't start")
    return Gtk


@pytest.mark.parametrize("clock_24h", [False, True])
@pytest.mark.parametrize("rule", RULES, ids=[r["name"] for r in RULES])
def test_editor_keeps_every_setting(rule, clock_24h, monkeypatch):
    Gtk = _gtk()
    from stillwater_ui import dialogs, model

    monkeypatch.setattr(model, "CLOCK_24H", clock_24h)
    # Build the editor without putting a window on the screen.
    monkeypatch.setattr(Gtk.Dialog, "show_all", lambda self: None)
    item = dict(rule, id=5)
    e = dialogs.ItemEditor(None, item, ["social"])
    try:
        out = e.result()
    finally:
        e.destroy()
    for key, want in item.items():
        have = out.get(key)
        if key == "lock":
            # Single-kind locks may be written as `kind` or `kinds`.
            def norm(lock):
                return (sorted(model.lock_kinds(lock), key=lambda k: k["type"]), bool((lock or {}).get("hold_while_active")))

            want, have = norm(want), norm(have)
        if key == "autostart":
            want, have = sorted(want, key=repr), sorted(have or [], key=repr)  # order doesn't matter
        assert have == want, f"{key} changed: {want!r} -> {have!r}"
    defaults = {"web_action": "redirect", "app_action": "auto"}
    extra = {k for k in set(out) - set(item) - {"prompt", "lock"} if out[k] not in (None, [], False, {}, defaults.get(k))}
    assert not extra, f"settings added: {extra}"


DAEMON = ROOT / "target" / "debug" / "stillwaterd"


@pytest.fixture(scope="module")
def sandbox():
    if not DAEMON.exists():
        pytest.skip("stillwaterd isn't built (cargo build)")
    d = Path(tempfile.mkdtemp(prefix="stillwater-test-"))
    for sub in ("state", "run", "lists"):
        (d / sub).mkdir()
    (d / "hosts").write_text("127.0.0.1 localhost\n")
    p = subprocess.Popen(
        [str(DAEMON), "--sandbox", "--stderr", "--owner-uid", str(os.getuid()), "--state-dir", str(d / "state"),
         "--run-dir", str(d / "run"), "--lists-dir", str(d / "lists"), "--data-dir", str(ROOT / "data"),
         "--hosts", str(d / "hosts"), "--watcher-user", "stillwater-sandbox-nobody"],
        stderr=subprocess.DEVNULL,
    )
    sock = d / "run" / "ctl.sock"
    for _ in range(100):
        if sock.exists():
            break
        time.sleep(0.05)
    from stillwater_ui.client import Client

    try:
        yield Client(str(sock))
    finally:
        p.terminate()
        p.wait(5)
        shutil.rmtree(d, ignore_errors=True)


@pytest.mark.parametrize("rule", RULES, ids=[r["name"] for r in RULES])
def test_daemon_accepts_and_keeps_every_rule(rule, sandbox):
    item_id = sandbox.create_item(rule)
    got = sandbox.get_item(item_id)
    got = got.get("item", got)
    for key in ("name", "kind", "web", "apps", "schedule", "allowance", "prompt", "autostart", "breaks", "reminders",
                "web_action", "app_action", "dnd", "image_blur", "monk_apps", "writer", "places"):
        if key not in rule:
            continue
        want, have = rule[key], got.get(key)
        if key == "web":
            # The daemon sorts and drops empty lists.
            want = {k: sorted(v) for k, v in want.items() if v}
            have = {k: sorted(v) for k, v in (have or {}).items() if v}
        elif key == "apps":
            want, have = sorted(want), sorted(have or [])
        assert have == want, f"{key}: sent {want!r}, kept {have!r}"
    if "lock" in rule:
        from stillwater_ui import model

        assert [k["type"] for k in model.lock_kinds(got["lock"])] == [k["type"] for k in model.lock_kinds(rule["lock"])]
        assert "new_password" not in json.dumps(got["lock"]), "a lock password must never be stored or sent back"


def test_editor_keeps_odd_values_it_cannot_show(monkeypatch):
    """Settings made from the command line that the editor's boxes can't
    show exactly must survive a save untouched."""
    Gtk = _gtk()
    from stillwater_ui import dialogs

    monkeypatch.setattr(Gtk.Dialog, "show_all", lambda self: None)
    base = dict(RULES[0], id=9)
    base["schedule"] = {"type": "weekly", **{d: [] for d in ("mon", "tue", "wed", "thu", "fri", "sat", "sun")}, "mon": ["13:00-17:00"]}
    base["allowance"] = {"type": "daily", "minutes": 20, "period": "day"}
    base["allowance_during"] = {"mon": ["13:00-17:00"], "tue": [], "wed": [], "thu": [], "fri": [], "sat": [], "sun": [], "dates": {"2030-12-30": []}}
    base["lock"] = {"kinds": [{"type": "cooldown", "wait_secs": 90, "relock_secs": 3600}, {"type": "until", "at": "2020-01-01T00:00:00Z"}]}
    e = dialogs.ItemEditor(None, base, [])
    try:
        out = e.result()
    finally:
        e.destroy()
    assert out["allowance_during"]["dates"] == {"2030-12-30": []}
    assert out["lock"]["kinds"] == [{"type": "cooldown", "wait_secs": 90, "relock_secs": 3600}]  # the passed until is dropped


def test_week_view_edits_the_rule(monkeypatch):
    """Drag to add, drag an edge to resize, and the right-click actions,
    on the rule editor's live week view."""
    Gtk = _gtk()
    import gi

    gi.require_version("Gdk", "3.0")
    from gi.repository import Gdk

    from stillwater_ui import dialogs, model, week

    monkeypatch.setattr(Gtk.Dialog, "show_all", lambda self: None)
    monkeypatch.setattr(model, "WEEK_START", 0)
    rule = dict(RULES[0], id=3, schedule={"type": "weekly", **{d: [] for d in model.DAYS}, "tue": ["09:00-12:00"]},
                allowance={"type": "daily", "minutes": 30, "period": "day"})
    e = dialogs.ItemEditor(None, rule, [])
    e.preview_btn.set_active(True)
    v = e.preview
    host = Gtk.OffscreenWindow()
    v.get_parent().remove(v) if v.get_parent() else None
    host.add(v)
    host.set_size_request(900, 700)
    host.show_all()
    e._edited()
    while Gtk.events_pending():
        Gtk.main_iteration()
    col_w, lane_w, grid_h = v._geo

    def xy(col: int, minute: int) -> tuple[float, float]:
        return week.LABEL_W + col * col_w + week.DAY_PAD + 2, week.HEADER_H + grid_h * minute / 1440

    keep: list[Any] = []  # the events own the structs handed to the handlers

    def ev(kind: Any, x: float, y: float, button: int = 1) -> Any:
        g = Gdk.Event.new(kind)
        keep.append(g)
        g.button.x, g.button.y, g.button.button = x, y, button
        g.button.window = v.area.get_window()
        return g.button  # what a real handler gets

    def motion(x: float, y: float) -> Any:
        g = Gdk.Event.new(Gdk.EventType.MOTION_NOTIFY)
        keep.append(g)
        g.motion.x, g.motion.y = x, y
        g.motion.window = v.area.get_window()
        return g.motion

    # The week shown starts on Monday: column 0 is Monday.
    v._pressed(v.area, ev(Gdk.EventType.BUTTON_PRESS, *xy(0, 600)))
    v._moved(v.area, motion(*xy(0, 690)))
    v._released(v.area, ev(Gdk.EventType.BUTTON_RELEASE, *xy(0, 690)))
    assert e.week.get_slots()["mon"] == [(600, 690)]
    # Resize Tuesday's end from 12:00 to 13:00 by its bottom edge.
    v._pressed(v.area, ev(Gdk.EventType.BUTTON_PRESS, *xy(1, 720)))
    v._moved(v.area, motion(*xy(1, 780)))
    v._released(v.area, ev(Gdk.EventType.BUTTON_RELEASE, *xy(1, 780)))
    assert e.week.get_slots()["tue"] == [(540, 780)]
    # Allowance only in Tuesday's slot, then remove Monday's.
    e.week_toggle_allowance("mon", "10:00-11:30")
    assert e.a_times.some.get_active()
    assert e.allowance_applies("tue", "09:00-13:00") is True
    assert e.allowance_applies("mon", "10:00-11:30") is False
    e.week_remove("mon", "10:00-11:30")
    assert e.week.get_slots()["mon"] == []
    # Fill the gap after Tuesday's slot, and make a date different.
    a, b = model.gap_at(e.week.schedule(), model.week_start(datetime.now().astimezone()).date().replace() + timedelta(days=1), 900)
    assert (a, b) == (780, 1440)
    # Dragging an edge past the other one swaps them, never overnight.
    e.week_resize("tue", "09:00-13:00", "start", 14 * 60)
    assert e.week.get_slots()["tue"] == [(780, 840)]
    e.week_resize("tue", "13:00-14:00", "end", 9 * 60)
    assert e.week.get_slots()["tue"] == [(540, 780)]
    out = e.result()
    assert out["schedule"]["tue"] == ["09:00-13:00"]
    assert out["allowance_during"]["tue"] == ["09:00-13:00"]
    e.destroy()
    host.destroy()


def test_copy_another_rules_times(monkeypatch):
    Gtk = _gtk()
    from datetime import date

    from stillwater_ui import dialogs, model

    monkeypatch.setattr(Gtk.Dialog, "show_all", lambda self: None)
    rule = dict(RULES[0], id=3, schedule={"type": "weekly", **{d: [] for d in model.DAYS}, "mon": ["09:00-10:00"]})
    e = dialogs.ItemEditor(None, rule, [])
    other = {"type": "weekly", **{d: [] for d in model.DAYS}, "tue": ["20:00-22:00"], "dates": {"2030-01-07": ["13:00-14:00"]}}
    e.week_copy("tue", "20:00-22:00", date(2030, 1, 1))  # a Tuesday
    assert e.week.get_slots()["tue"] == [(1200, 1320)]
    e.week_copy_all(other)
    assert e.week.get_slots()["tue"] == [(1200, 1320)]  # not twice
    out = e.result()["schedule"]
    assert out["dates"]["2030-01-07"] == ["09:00-10:00", "13:00-14:00"]  # a Monday: its usual slot plus the copied one
    e.destroy()


def test_pass2_editor_fixes(monkeypatch):
    Gtk = _gtk()
    from stillwater_ui import dialogs, model

    monkeypatch.setattr(Gtk.Dialog, "show_all", lambda self: None)
    # A template (no id) is a new rule: with Autostart it starts switched off.
    t = model.new_item("Social", model.split_targets("x.test")) | {"id": 0}
    e = dialogs.ItemEditor(None, t, [])
    assert e.is_new and e.get_title() == "New rule"
    e.as_signin.set_active(True)
    assert e.result()["enabled"] is False
    e.destroy()
    # "Its own times" with nothing in it is refused, not saved as a day off.
    rule = dict(RULES[0], id=4, schedule={"type": "weekly", **{d: [] for d in model.DAYS}, "mon": ["09:00-17:00"],
                                         "dates": {"2030-01-07": ["10:00-11:00"]}})
    e = dialogs.ItemEditor(None, rule, [])
    row = e.dates.row_for("2030-01-07")
    for c in row.box.get_children():
        c.destroy()
    with pytest.raises(ValueError):
        e.result()
    e.destroy()
    # Retiming a ticked slot in the form keeps its tick.
    rule = dict(RULES[0], id=5, allowance={"type": "daily", "minutes": 30, "period": "day"},
                schedule={"type": "weekly", **{d: [] for d in model.DAYS}, "mon": ["09:00-17:00"], "tue": ["09:00-17:00"]},
                allowance_during={**{d: [] for d in model.DAYS}, "mon": ["09:00-17:00"]})
    e = dialogs.ItemEditor(None, rule, [])
    e._refresh_slots()
    e.week._rows("mon")[0].pickers[1].set_minutes(18 * 60)
    e._refresh_slots()
    assert e.result()["allowance_during"]["mon"] == ["09:00-18:00"]
    e.destroy()
