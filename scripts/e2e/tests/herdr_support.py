import json
import sys
import unittest
from argparse import Namespace
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import run_tui_relay as driver
from tui_relay import herdr


def health():
    return {"status": "healthy", "fully_recovered": True, "degraded_reasons": [], "uptime_secs": 12,
            "herdr": {"admission": "open", "restart_required": False, "configured_channels": ["41"],
                      "channel_endpoints": {"41": "test"}, "endpoints": {"test": {"local": True}}, "input_holds": 0,
                      "reconnect": dict(channels=0, published=0, withheld=0, unknown=0, pending=0)}}


def row():
    return dict(channel="41", provider="claude", state="bound", nonce="same", pane="provider_running", pane_id="test-pane",
                launch_evidence="recorded", input_hold=None)


def status(rows=None):
    return {"executions": [row()] if rows is None else rows, "other_input_holds": []}


def arguments(*extra):
    with patch.object(sys, "argv", ["driver", "--cell", "claude-herdr", "--channel-id", "41",
                                   "--base-url", "http://127.0.0.1:8797", "--herdr-endpoint", "test", *extra]):
        return driver.parse_args()


class HerdrCase(unittest.TestCase):
    def setUp(self):
        self.args = arguments()
        self.http = self.enterContext(patch("urllib.request.urlopen", side_effect=AssertionError("offline only")))
        self.cli = self.enterContext(patch.object(herdr.subprocess, "run", return_value=Namespace(stdout=json.dumps(status()))))
        self.client = Mock()
        self.client.send_control.return_value = {"id": "100"}
        self.client.fetch_messages.return_value = []
