import importlib.util
import json
import plistlib
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "tracker_usage_ingest", Path(__file__).resolve().parents[1] / "scripts" / "tracker_usage_ingest.py"
)
OBSERVED = 1700000000007
adapter = importlib.util.module_from_spec(spec)
spec.loader.exec_module(adapter)


class TrackerUsageIngest(unittest.TestCase):
    def test_mapped_accounts_only_preserve_observed_keys_percentages_and_timestamps(self):
        snapshot = {
            "schemaVersion": 1,
            "providers": {
                "fixture-a": {"providerId": "claude_code", "capturedAtMillis": 1700000000001,
                              "windows": [{"key": "session", "remainingPct": 99.75,
                                           "resetsAtMillis": 1700000000005},
                                          {"key": "weekly_opus", "remainingPct": None},
                                          {"key": "unrecognized", "remainingPct": 35}]},
                "fixture-b": {"providerId": "claude_code", "capturedAtMillis": 1700000000002,
                              "windows": [{"key": "weekly", "remainingPct": 0}]},
                "fixture-c": {"providerId": "codex", "capturedAtMillis": 1700000000003,
                              "windows": [{"key": "weekly", "remainingPct": 100}]},
                "unmapped": {"providerId": "codex"},
                "not-supported": {"providerId": "antigravity"},
                "all-unmeasured": {"providerId": "codex", "capturedAtMillis": 1700000000004,
                                   "windows": [{"key": "weekly", "remainingPct": None}]},
            },
        }
        mapping = {"fixture-a": ["claude", "first"], "fixture-b": ["claude", "second"],
                   "fixture-c": ["codex", "default"], "disconnected": ["claude", "third"],
                   "all-unmeasured": ["codex", "not_measured"]}
        expected = [
            {"provider": "claude", "profile_id": "first", "captured_at_millis": 1700000000001,
             "windows": [{"key": "session", "remaining_pct": 99.75, "resets_at_millis": 1700000000005},
                         {"key": "weekly_opus", "remaining_pct": None, "resets_at_millis": None}]},
            {"provider": "claude", "profile_id": "second", "captured_at_millis": 1700000000002,
             "windows": [{"key": "weekly", "remaining_pct": 0, "resets_at_millis": None}]},
            {"provider": "codex", "profile_id": "default", "captured_at_millis": 1700000000003,
             "windows": [{"key": "weekly", "remaining_pct": 100, "resets_at_millis": None}]},
        ]
        for row in expected:
            row["observed_at_millis"] = OBSERVED
        expected.extend([
            {"provider": "claude", "profile_id": "third", "observed_at_millis": OBSERVED,
             "available": False},
            {"provider": "codex", "profile_id": "not_measured", "observed_at_millis": OBSERVED,
             "available": False},
        ])
        for form in (plistlib.FMT_BINARY, plistlib.FMT_XML):
            raw = plistlib.dumps({"menubar.lastKnownSnapshot": json.dumps(snapshot).encode(),
                                  "menuBarUsageHistoryV1": b"never inspected"}, fmt=form)
            self.assertEqual(adapter.payloads(raw, mapping, OBSERVED), expected)

    def test_no_ambiguous_target(self):
        for mapping in (
            {"one": ["claude", "default"], "two": ["claude", "default"]},
            {"one": ["agy", "default"]},
            {"one": ["claude", "account-1", 1], "two": ["claude", "account-2", 1]},
            {"one": ["claude", "account-1", 1], "two": ["claude", "default"]},
            {},
        ):
            with self.assertRaises(ValueError):
                adapter.payloads(None, mapping, OBSERVED)

    def test_claude_default_follows_the_active_cswap_account(self):
        captured = time.time_ns() // 1_000_000
        accounts = {"fixture-1": (captured - 1000, 80), "fixture-3": (captured, 0)}
        raw = plistlib.dumps({"menubar.lastKnownSnapshot": json.dumps({
            "schemaVersion": 1,
            "providers": {name: {"providerId": "claude_code", "capturedAtMillis": stamp,
                                 "windows": [{"key": "weekly", "remainingPct": pct}]}
                          for name, (stamp, pct) in accounts.items()},
        }).encode()})
        with tempfile.TemporaryDirectory() as directory:
            plist, mapping, cswap = (Path(directory) / name for name in ("source", "mapping", "cswap"))
            plist.write_bytes(raw)
            mapping.write_text(json.dumps({"fixture-1": ["claude", "account-1", 1],
                                           "fixture-3": ["claude", "account-3", 3],
                                           "disconnected": ["claude", "account-4", 4]}))
            argv = ["ingest", "--plist", str(plist), "--mapping", str(mapping),
                    "--server", "http://127.0.0.1", "--cswap", str(cswap)]
            for status, followed in (
                ('{"schemaVersion":1,"active":{"managed":true,"number":3}}', "fixture-3"),
                ('{"schemaVersion":1,"active":{"managed":true,"number":1}}', "fixture-1"),
                ('{"schemaVersion":1,"active":{"managed":true,"number":4}}', None),
                ('{"schemaVersion":1,"active":{"managed":false}}', None),
                ('{"schemaVersion":1,"active":null}', None),
                ('{"schemaVersion":1,"error":{"code":"fixture"}}', None),
            ):
                with self.subTest(status=status):
                    cswap.write_text(f"""#!/bin/sh\n[ "$*" = "status --json" ] && echo '{status}'\n""")
                    cswap.chmod(0o700)
                    with patch.object(adapter, "post_snapshots", return_value=0) as post:
                        with patch.object(sys, "argv", argv):
                            self.assertEqual(adapter.main(), 0)
                    rows = post.call_args.args[2]
                    named = {row["profile_id"]: row for row in rows if row["profile_id"] != "default"}
                    self.assertEqual(named["account-1"]["windows"][0]["remaining_pct"], 80)
                    self.assertEqual(named["account-3"]["windows"][0]["remaining_pct"], 0)
                    default, = [row for row in rows if row["profile_id"] == "default"]
                    if followed:
                        stamp, pct = accounts[followed]
                        self.assertEqual((default["captured_at_millis"], default["windows"][0]["remaining_pct"],
                                          default["source_profile_id"]),
                                         (stamp, pct, followed.replace("fixture", "account")))
                    else:
                        self.assertIs(default["available"], False)

    def test_unavailable_reports_only_known_targets(self):
        mapping = {"expected": ["claude", "default"]}
        unavailable = [{"provider": "claude", "profile_id": "default",
                        "observed_at_millis": OBSERVED, "available": False}]
        for data in (b'{"schemaVersion":1,"providers":{"not_mapped":{"providerId":"agy"}}}',
                     b'{"schemaVersion":2,"providers":{}}', b"42",
                     '{"schemaVersion":1,"providers":{}}', b"bad json"):
            raw = plistlib.dumps({"menubar.lastKnownSnapshot": data})
            self.assertEqual(adapter.payloads(raw, mapping, OBSERVED), unavailable)
        self.assertEqual(adapter.payloads(None, mapping, OBSERVED), unavailable)
        self.assertEqual(adapter.payloads(b"bad plist", mapping, OBSERVED), unavailable)

    def test_capture_freshness_boundary(self):
        mapping = {"expected": ["codex", "default"]}
        for stamp, reset, valid in ((OBSERVED, None, True), (OBSERVED + 1, None, False),
                                    (OBSERVED - 1_799_999, None, True), (OBSERVED - 1_800_000, None, False),
                                    (OBSERVED, OBSERVED, False)):
            raw = plistlib.dumps({"menubar.lastKnownSnapshot": json.dumps({
                "schemaVersion": 1,
                "providers": {"expected": {"providerId": "codex", "capturedAtMillis": stamp,
                                           "windows": [{"key": "weekly", "remainingPct": 80, "resetsAtMillis": reset}]}},
            }).encode()})
            row, = adapter.payloads(raw, mapping, OBSERVED)
            self.assertEqual(row.get("available", True), valid)
            self.assertEqual(row.get("captured_at_millis"), stamp if valid else None)

    def test_transport_keeps_bearer_out_of_redirects(self):
        requests = []

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                requests.append((self.path, self.headers["Authorization"]))
                self.rfile.read(int(self.headers["Content-Length"]))
                self.send_response(307)
                self.send_header("Location", "/elsewhere")
                self.end_headers()

            def log_message(self, *_):
                pass

        with HTTPServer(("127.0.0.1", 0), Handler) as server:
            worker = threading.Thread(target=server.serve_forever)
            worker.start()
            try:
                base = f"http://127.0.0.1:{server.server_port}"
                self.assertEqual(adapter.post_snapshots(base, "synthetic", [{}]), 1)
            finally:
                server.shutdown()
                worker.join()
        self.assertEqual(requests, [("/api/rate-limits/ingest", "Bearer synthetic")])
        with self.assertRaises(ValueError):
            adapter.post_snapshots("http://example.invalid", "synthetic", [{}])

    def test_command_posts_only_the_generic_snapshot(self):
        requests = []

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                requests.append((self.path, self.headers["Authorization"],
                                 json.loads(self.rfile.read(int(self.headers["Content-Length"])))))
                self.send_response(204)
                self.end_headers()

            def log_message(self, *_):
                pass

        captured = time.time_ns() // 1_000_000
        with tempfile.TemporaryDirectory() as directory:
            scratch = Path(directory)
            snapshot, mapping, token = (scratch / name for name in ("source", "mapping", "token"))
            snapshot.write_bytes(plistlib.dumps({
                "menubar.lastKnownSnapshot": json.dumps({
                    "schemaVersion": 1,
                    "providers": {"source-only": {
                        "providerId": "codex", "capturedAtMillis": captured,
                        "windows": [{"key": "weekly", "remainingPct": 95.5}],
                    }},
                }).encode(),
            }, fmt=plistlib.FMT_BINARY))
            mapping.write_text('{"source-only":["codex","work"]}')
            token.write_text("synthetic")
            token.chmod(0o600)
            with HTTPServer(("127.0.0.1", 0), Handler) as server:
                worker = threading.Thread(target=server.serve_forever)
                worker.start()
                try:
                    command = [sys.executable, spec.origin, "--plist", str(snapshot),
                               "--mapping", str(mapping), "--server", f"http://127.0.0.1:{server.server_port}"]
                    first = subprocess.run(command, capture_output=True, timeout=10)
                    command.extend(["--token-file", str(token)])
                    saved = snapshot.rename(scratch / "saved")
                    missing = subprocess.run(command, capture_output=True, timeout=10)
                    saved.rename(snapshot)
                    restored = subprocess.run(command, capture_output=True, timeout=10)
                    mapping.rename(scratch / "saved-map")
                    no_map = subprocess.run(command, capture_output=True, timeout=10)
                finally:
                    server.shutdown()
                    worker.join()
            for result in (first, missing, restored):
                self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(no_map.returncode, 1, no_map.stderr)
        observations = [request[2].pop("observed_at_millis") for request in requests]
        self.assertGreaterEqual(observations[0], captured)
        self.assertLess(observations[0], observations[1])
        self.assertLess(observations[1], observations[2])
        measured = {"provider": "codex", "profile_id": "work", "captured_at_millis": captured,
                    "windows": [{"key": "weekly", "remaining_pct": 95.5, "resets_at_millis": None}]}
        unavailable = {"provider": "codex", "profile_id": "work", "available": False}
        self.assertEqual(requests, [
            ("/api/rate-limits/ingest", auth, body) for auth, body in
            [(None, measured), ("Bearer synthetic", unavailable), ("Bearer synthetic", measured)]
        ])

    def test_tokenless_hosts_and_remote_bearer(self):
        with tempfile.TemporaryDirectory() as directory:
            mapping = Path(directory) / "map"
            mapping.write_text('{"fixture":["claude","default"]}')
            token = Path(directory) / "token"
            token.write_text("synthetic")
            token.chmod(0o600)
            for origin, credential, accepted in [
                ("http://localhost", False, True), ("http://[::1]", False, True),
                ("https://example.invalid", False, False), ("https://example.invalid", True, True),
            ]:
                with self.subTest(origin=origin, credential=credential):
                    argv = ["ingest", "--server", origin, "--plist", str(mapping.with_name("missing")),
                            "--mapping", str(mapping)]
                    if credential:
                        argv.extend(["--token-file", str(token)])
                    with patch.object(adapter.urllib.request.OpenerDirector, "open") as send:
                        send.return_value.__enter__.return_value.status = 204
                        with patch.object(sys, "argv", argv):
                            try:
                                status = adapter.main()
                            except SystemExit as error:
                                status = error.code
                        self.assertEqual(status == 0, accepted)
                        if accepted:
                            req, = send.call_args.args
                            self.assertEqual(req.full_url, origin + "/api/rate-limits/ingest")
                            self.assertEqual(req.get_header("Authorization"), "Bearer synthetic" if credential else None)
                        else:
                            send.assert_not_called()

    def test_token_file_requires_private_permissions(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "token"
            path.write_text("synthetic\n")
            path.chmod(0o644)
            with self.assertRaises(ValueError):
                adapter.read_token(path)
            path.chmod(0o600)
            self.assertEqual(adapter.read_token(path), "synthetic")


if __name__ == "__main__":
    unittest.main()
