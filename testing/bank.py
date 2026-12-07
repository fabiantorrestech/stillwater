#!/usr/bin/python3
"""The bank of test rules (rules-bank.json).

    python3 testing/bank.py list                 # names
    python3 testing/bank.py load [--socket PATH] # create them all in a daemon

Only ever point `load` at a sandbox daemon (scripts/sandbox.sh sets
STILLWATER_SOCKET for you); `load` refuses the system socket.
"""

from __future__ import annotations

import argparse
import copy
import json
import os
import re
import sys
from datetime import datetime, timedelta, timezone
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
BANK = HERE / "rules-bank.json"
SYSTEM_SOCKET = "/run/stillwater/ctl.sock"
_UNITS = {"m": "minutes", "h": "hours", "d": "days"}


def _fill(value: Any, now: datetime) -> Any:
    if isinstance(value, dict):
        return {k: _fill(v, now) for k, v in value.items()}
    if isinstance(value, list):
        return [_fill(v, now) for v in value]
    if isinstance(value, str) and value.startswith("@now"):
        m = re.fullmatch(r"@now(?:\+(\d+)([mhd]))?", value)
        if not m:
            raise ValueError(f"bad time placeholder {value!r}")
        t = now + (timedelta(**{_UNITS[m.group(2)]: int(m.group(1))}) if m.group(1) else timedelta())
        return t.astimezone(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    return value


def rules(now: datetime | None = None) -> list[dict[str, Any]]:
    """Every test rule, with times filled in relative to `now`."""
    now = now or datetime.now(timezone.utc)
    raw = json.loads(BANK.read_text())["rules"]
    return [_fill(copy.deepcopy(r), now) | {"id": 0} for r in raw]


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("action", choices=("list", "load"))
    ap.add_argument("--socket", default=os.environ.get("STILLWATER_SOCKET"))
    a = ap.parse_args()
    if a.action == "list":
        for r in rules():
            print(r["name"])
        return 0
    if not a.socket or Path(a.socket).resolve().is_relative_to("/run/stillwater"):
        print("bank.py: refusing to load test rules into your real Stillwater; use scripts/sandbox.sh", file=sys.stderr)
        return 2
    sys.path.insert(0, str(HERE.parent / "ui"))
    from stillwater_ui.client import Client, DaemonError

    c = Client(a.socket)
    failed = 0
    for r in rules():
        try:
            print(f"{c.create_item(r):>4}  {r['name']}")
        except DaemonError as e:
            failed += 1
            print(f"  --  {r['name']}: {e}", file=sys.stderr)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
