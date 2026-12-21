from __future__ import annotations

import copy
import datetime as dt
import json
import subprocess
import sys
import tempfile
import unittest
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts" / "e2e"))

import extract_replay_bundle as extractor  # noqa: E402

BUNDLES = ROOT / "tests" / "fixtures" / "e2e_replay"
INCIDENT = BUNDLES / "incident_20261220_2343_native_receipt.json"
CHANNEL = 9969000000000001
PLANTED_TOKEN = "xox" + "b-" + "4242424242-" + "fixturefixture"
PLANTED_TEXT = "please check whether the relay still holds my 05:58 audit input"


def snowflake(moment: str) -> int:
    created = dt.datetime.fromisoformat(moment.replace("Z", "+00:00"))
    return (round(created.timestamp() * 1000) - extractor.DISCORD_EPOCH_MS) << 22


def incident_sources(directory: Path) -> list[str]:
    source = {"session_id": "sess-a", "path": "/redacted/sess-a.jsonl", "dev": 1, "ino": 1880563881}
    previous = dict(source, session_id="sess-prev", ino=1880560000)

    def row(seq, committed, new, cause, hook=None, old=None, received=None, published=None):
        line = {"seq": seq, "channel_id": CHANNEL, "provider": "claude", "tmux_session": "pane-a",
                "execution_nonce": "nonce-a", "old": old, "new": new, "cause": cause, "parent_hint": None,
                "evidence": {"hook_event": hook, "received_at": received or committed}, "committed_at": committed}
        if published:
            line.update(verified=True, published_at=published)
        return line

    binding = [
        row(94, "2026-12-20T14:31:02.000000Z", {"source": previous}, "same_session_verified",
            "user_prompt_submit", previous, published="2026-12-20T14:31:01.950000Z"),
        row(95, "2026-12-20T14:45:19.925073Z",
            {"pending": {"payload_session_id": "sess-a", "payload_transcript_path": source["path"]}}, "startup"),
        row(96, "2026-12-20T14:45:20.397768Z", {"resolved": {"pending_seq": 95, "source": source}}, "startup"),
        row(97, "2026-12-20T14:45:20.402097Z", {"source": source}, "startup", "session_start", source,
            "2026-12-20T14:45:19.825956Z", "2026-12-20T14:45:19.794049Z"),
        row(98, "2026-12-20T14:46:53.274683Z", {"source": source}, "same_session_verified",
            "user_prompt_submit", source, published="2026-12-20T14:46:53.206982Z"),
    ]

    def message(moment, role, content, stop=None):
        body = {"role": role, "content": content}
        row = {"type": role, "uuid": str(uuid.uuid5(uuid.NAMESPACE_URL, moment)), "sessionId": "sess-a",
               "cwd": "/redacted/work", "timestamp": moment, "message": body}
        if role == "assistant":
            body.update(id="msg_" + uuid.uuid5(uuid.NAMESPACE_DNS, moment).hex, type="message", stop_reason=stop,
                        content=[{"type": "text", "text": content}])
            row.update(apiBlockIndex=0, isSidechain=False)
        return row

    def system(moment, subtype):
        return {"type": "system", "subtype": subtype, "hookCount": 1, "hasOutput": True, "sessionId": "sess-a",
                "timestamp": moment}

    transcript = [
        {"type": "attachment", "sessionId": "sess-a", "timestamp": "2026-12-20T14:45:20.390000Z",
         "attachment": {"type": "hook_success", "hookName": "SessionStart:startup", "hookEvent": "SessionStart",
                        "stdout": "", "exitCode": 0}},
        message("2026-12-20T14:46:53.150000Z", "user", PLANTED_TEXT),
        message("2026-12-20T14:49:55.900000Z", "assistant", "relay ok; token=" + PLANTED_TOKEN, "end_turn"),
        system("2026-12-20T14:49:56.200000Z", "stop_hook_summary"),
        system("2026-12-20T14:49:56.210000Z", "turn_duration"),
        message("2026-12-20T14:52:10.300000Z", "user", "and the follow-up " + PLANTED_TEXT),
        message("2026-12-20T14:52:15.000000Z", "assistant", "follow-up answered", "end_turn"),
        system("2026-12-20T14:52:15.200000Z", "stop_hook_summary"),
        system("2026-12-20T14:52:15.210000Z", "turn_duration"),
    ]
    first, second = snowflake("2026-12-20T14:46:53.000Z"), snowflake("2026-12-20T14:52:10.000Z")
    log = [
        f"2026-12-20T14:46:53.010Z  INFO intake_stage msg_id={first} stage=received since_created_ms=10 "
        f"channel_id={CHANNEL}",
        f"2026-12-20T14:47:00.000Z  INFO intake_stage msg_id={snowflake('2026-12-20T14:46:59.000Z')} "
        f"stage=received since_created_ms=1000 channel_id={CHANNEL + 1}",
        f"2026-12-20T14:52:10.020Z  INFO intake_stage msg_id={second} stage=received since_created_ms=20 "
        f"channel_id={CHANNEL}",
    ]
    paths = [directory / name for name in ("binding.log", "transcript.jsonl", "dcserver.log")]
    paths[0].write_text("".join(json.dumps(line) + "\n" for line in binding))
    paths[1].write_text("".join(json.dumps(line) + "\n" for line in transcript))
    paths[2].write_text("\n".join(log) + "\n")
    return ["--channel", str(CHANNEL), "--since", "2026-12-20T14:43:00Z", "--until", "2026-12-20T14:55:00Z",
            "--binding-events", str(paths[0]), "--transcript", str(paths[1]), "--dcserver-log", str(paths[2]),
            "--incident", "12-20 23:43 KST restart, first turn pinned on native receipt source differs",
            "--tag", "9969"]


class ReplayBundleLeakContract(unittest.TestCase):
    def test_repository_bundles_hold_no_token_or_conversation_text_and_drive_every_input(self):
        bundles = sorted(BUNDLES.glob("*.json"))
        self.assertGreaterEqual(len(bundles), 2)
        for path in bundles:
            bundle = json.loads(path.read_text())
            self.assertEqual(extractor.leaks(bundle), [], path.name)
            self.assertEqual(bundle["schema"], extractor.SCHEMA, path.name)
            for row in bundle["inputs"]:
                self.assertIn(row.get("message", next(iter(bundle["steps"]))), bundle["steps"], path.name)

    def test_scan_rejects_planted_token_and_plain_conversation_text(self):
        bundle = json.loads(INCIDENT.read_text())
        tokened = copy.deepcopy(bundle)
        tokened["steps"]["in1-9969"]["events"].append({"record": {"type": "system", "subtype": PLANTED_TOKEN}})
        spoken = copy.deepcopy(bundle)
        spoken["inputs"][0]["message"] = PLANTED_TEXT
        self.assertTrue(any("secret-shaped" in found for found in extractor.leaks(tokened)))
        self.assertTrue(any("conversation text" in found for found in extractor.leaks(spoken)))


class ReplayBundleExtractorContract(unittest.TestCase):
    def test_one_command_rebuilds_the_incident_bundle_without_conversation_text(self):
        with tempfile.TemporaryDirectory() as scratch:
            out = Path(scratch) / "bundle.json"
            argv = incident_sources(Path(scratch)) + ["--out", str(out)]
            result = subprocess.run([sys.executable, str(ROOT / "scripts/e2e/extract_replay_bundle.py"), *argv],
                                    capture_output=True, text=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            text = out.read_text()
        self.assertEqual(json.loads(text), json.loads(INCIDENT.read_text()))
        for planted in (PLANTED_TOKEN, PLANTED_TEXT, "follow-up answered", "/redacted/work"):
            self.assertNotIn(planted, text)


if __name__ == "__main__":
    unittest.main()
