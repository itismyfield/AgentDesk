import json
import unittest
from unittest.mock import patch

from scripts import agy_cloud


class AntigravityCloud(unittest.TestCase):
    def test_stops_without_input_when_remote_requests_consent(self):
        for question in (
            "Do you trust the contents of this folder?",
            "Sign in to GitHub",
            "Connect GitHub",
            "Upload local files?",
            "Approve Bash",
            "Approve ReadFile",
            "Permission required",
        ):
            with self.subTest(question=question):
                calls = []

                def hc(action, address):
                    self.assertEqual(address, "remote-1")
                    calls.append(action)
                    return {
                        "get": json.dumps({"state": "live", "status": {"state": "working"}}),
                        "read": "ADK_CLOUD_DIFF_END\n" + question,
                        "kill": "",
                    }[action]

                with patch.object(agy_cloud, "hc", hc), self.assertRaises(RuntimeError):
                    agy_cloud.read_answer("remote-1")
                self.assertIn("read", calls)
                self.assertEqual(calls[-1], "kill")
