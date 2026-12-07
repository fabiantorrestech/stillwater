"""Client for stillwaterd's control socket: one JSON object per line."""

from __future__ import annotations

import json
import os
import socket
from typing import Any

DEFAULT_SOCKET = "/run/stillwater/ctl.sock"


class DaemonError(Exception):
    """The daemon refused a request (``code`` as in the protocol)."""

    def __init__(self, code: str, message: str) -> None:
        super().__init__(message)
        self.code = code
        self.message = message


class NotRunning(DaemonError):
    def __init__(self, detail: str) -> None:
        super().__init__("not_running", f"Stillwater's service is not running ({detail}).")


class Client:
    def __init__(self, path: str | None = None, timeout: float = 5.0) -> None:
        self.path = path or os.environ.get("STILLWATER_SOCKET", DEFAULT_SOCKET)
        self.timeout = timeout

    def call(self, request: dict[str, Any]) -> dict[str, Any]:
        """Send one request and return the reply object (with its ``reply`` tag)."""
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(self.timeout)
                s.connect(self.path)
                s.sendall(json.dumps(request).encode() + b"\n")
                buf = b""
                while not buf.endswith(b"\n"):
                    chunk = s.recv(65536)
                    if not chunk:
                        break
                    buf += chunk
        except (FileNotFoundError, ConnectionRefusedError) as e:
            raise NotRunning(type(e).__name__) from e
        except OSError as e:
            raise NotRunning(str(e)) from e
        if not buf:
            raise NotRunning("no answer")
        try:
            resp = json.loads(buf)
        except ValueError as e:  # a cut-off answer (the daemon restarting)
            raise NotRunning("an incomplete answer") from e
        if resp.get("result") == "ok":
            return resp["reply"]
        raise DaemonError(resp.get("code", "internal"), resp.get("message", "unknown error"))

    # ---------------------------------------------------------------- helpers

    def status(self) -> dict[str, Any]:
        return self.call({"op": "status"})

    def get_item(self, item_id: int) -> dict[str, Any]:
        return self.call({"op": "get_item", "id": item_id})

    def create_item(self, item: dict[str, Any]) -> int:
        return int(self.call({"op": "create_item", "item": item})["id"])

    def update_item(self, item: dict[str, Any]) -> None:
        self.call({"op": "update_item", "item": item})

    def delete_item(self, item_id: int) -> None:
        self.call({"op": "delete_item", "id": item_id})

    def pause(self, item_id: int, minutes: int) -> None:
        self.call({"op": "pause", "id": item_id, "minutes": minutes})

    def request_unlock(self, target: dict[str, Any], steps: bool = False) -> dict[str, Any]:
        req: dict[str, Any] = {"op": "request_unlock", "target": target}
        if steps:
            req["steps"] = True
        return self.call(req)

    def unlock(self, target: dict[str, Any], proof: dict[str, Any]) -> None:
        self.call({"op": "unlock", "target": target, "proof": proof})

    def unlock_steps(self, target: dict[str, Any], proofs: list[dict[str, Any]]) -> dict[str, Any]:
        """Give several proofs at once (a combined lock); the steps reply."""
        return self.call({"op": "unlock", "target": target, "proofs": proofs})

    def relock(self, target: dict[str, Any]) -> None:
        self.call({"op": "relock", "target": target})

    def settings(self) -> dict[str, Any]:
        return self.call({"op": "get_settings"})["settings"]

    def update_settings(self, settings: dict[str, Any]) -> None:
        self.call({"op": "update_settings", "settings": settings})

    def emergency_stop(self, proof: dict[str, Any] | None = None) -> None:
        self.call({"op": "emergency_stop", "proof": proof})

    def set_friend_password(self, password: str, current: str | None) -> None:
        self.call({"op": "set_friend_password", "password": password, "current": current})

    def generate_friend_password(self, length: int, current: str | None) -> str:
        return self.call({"op": "generate_friend_password", "length": length, "current": current})["password"]

    def set_vision_key(self, key: str | None) -> None:
        self.call({"op": "set_vision_api_key", "key": key})

    def nuclear(self, minutes: int, harden_boot: bool = False) -> dict[str, Any]:
        return self.call({"op": "nuclear", "minutes": minutes, "harden_boot": harden_boot})

    def nuclear_release(self, password: str) -> None:
        self.call({"op": "nuclear_release", "password": password})

    def request_break(self, item_id: int) -> dict[str, Any]:
        return self.call({"op": "request_break", "id": item_id})

    def take_break(self, item_id: int, code: str) -> None:
        self.call({"op": "take_break", "id": item_id, "code": code})

    def device(self, action: str, minutes: int) -> dict[str, Any]:
        return self.call({"op": "device", "action": action, "minutes": minutes})

    def device_release(self, password: str) -> None:
        self.call({"op": "device_release", "password": password})

    def friend_status(self) -> dict[str, Any]:
        return self.call({"op": "friend_status"})

    def export(self, password: str | None = None) -> dict[str, Any]:
        """A backup. With `password`, saved networks are included,
        encrypted with it; without, they are left out."""
        req: dict[str, Any] = {"op": "export"}
        if password:
            req["password"] = password
        return self.call(req)["backup"]

    def import_backup(self, backup: dict[str, Any], replace: bool = False, password: str | None = None, skip_networks: bool = False) -> dict[str, Any]:
        req: dict[str, Any] = {"op": "import", "backup": backup, "replace": replace}
        if password:
            req["password"] = password
        if skip_networks:
            req["skip_networks"] = True
        return self.call(req)

    def list_networks(self, rescan: bool = False, saved_only: bool = False) -> dict[str, Any]:
        """Current and nearby networks, and the saved ones. `saved_only`
        is quick: it doesn't ask NetworkManager."""
        req: dict[str, Any] = {"op": "list_networks", "rescan": rescan}
        if saved_only:
            req["saved_only"] = True
        return self.call(req)

    def save_network(self, key: str, label: str, add_to: str | None = None) -> dict[str, Any]:
        req: dict[str, Any] = {"op": "save_network", "key": key, "label": label}
        if add_to:
            req["add_to"] = add_to
        return self.call(req)["network"]

    def rename_network(self, net_id: str, label: str) -> None:
        self.call({"op": "rename_network", "id": net_id, "label": label})

    def forget_network(self, net_id: str) -> None:
        self.call({"op": "forget_network", "id": net_id})

    def open_prompt(self, item_id: int) -> int:
        """Start a gentle prompt's wait; returns seconds still to wait."""
        return int(self.call({"op": "open_prompt", "id": item_id})["wait_left_secs"])

    def start_session(self, item_id: int, minutes: int, intent: str) -> None:
        self.call({"op": "start_session", "id": item_id, "minutes": minutes, "intent": intent})

    def end_session(self, item_id: int) -> None:
        self.call({"op": "end_session", "id": item_id})

    def start_round(self, item_id: int) -> None:
        self.call({"op": "start_round", "id": item_id})

    def lists(self) -> list[dict[str, Any]]:
        return self.call({"op": "lists"})["lists"]

    def refresh_lists(self) -> None:
        self.call({"op": "refresh_lists"})


def item_target(item_id: int) -> dict[str, Any]:
    return {"type": "item", "id": item_id}


PROTECTION = {"type": "protection"}
