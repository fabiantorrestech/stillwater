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
from pathlib import Path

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
