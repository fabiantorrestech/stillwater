import json
import os
import socketserver
import sys
import tempfile
import threading
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from stillwater_ui.client import Client, DaemonError, NotRunning, item_target  # noqa: E402


class FakeDaemon(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    daemon_threads = True

    def __init__(self, path):
        self.requests_seen = []
        super().__init__(path, Handler)


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        req = json.loads(self.rfile.readline())
        self.server.requests_seen.append(req)
        op = req["op"]
        if op == "status":
            resp = {"result": "ok", "reply": {"reply": "status", "items": [], "now": "2026-12-07T10:00:00Z"}}
        elif op == "create_item":
            resp = {"result": "ok", "reply": {"reply": "created", "id": 7}}
        elif op == "delete_item":
            resp = {"result": "error", "code": "locked", "message": "item 1 is locked"}
        else:
            resp = {"result": "ok", "reply": {"reply": "done"}}
        self.wfile.write(json.dumps(resp).encode() + b"\n")


class ClientTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.path = os.path.join(self.dir.name, "ctl.sock")
        self.server = FakeDaemon(self.path)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.c = Client(self.path)

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()
        self.dir.cleanup()

    def test_calls_and_errors(self):
        self.assertEqual(self.c.status()["items"], [])
        self.assertEqual(self.c.create_item({"name": "x"}), 7)
        with self.assertRaises(DaemonError) as e:
            self.c.delete_item(1)
        self.assertEqual(e.exception.code, "locked")
        self.c.request_unlock(item_target(3))
        self.assertEqual(self.server.requests_seen[-1], {"op": "request_unlock", "target": {"type": "item", "id": 3}})

    def test_not_running(self):
        with self.assertRaises(NotRunning):
            Client(os.path.join(self.dir.name, "missing.sock")).status()


if __name__ == "__main__":
    unittest.main()
