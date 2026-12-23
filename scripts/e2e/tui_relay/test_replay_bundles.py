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

from person_origin_trace import trace

BUNDLES = ROOT / "tests" / "fixtures" / "e2e_replay"
INCIDENT = BUNDLES / "incident_20261220_2343_native_receipt.json"
CHANNEL = 9969000000000001
PLANTED_TOKEN = "xox" + "b-" + "4242424242-" + "fixturefixture"
PLANTED_TEXT = "please check whether the relay still holds my 05:58 audit input"


def snowflake(moment: str) -> int:
    created = dt.datetime.fromisoformat(moment.replace("Z", "+00:00"))
    return (round(created.timestamp() * 1000) - 1_420_070_400_000) << 22


def incident_sources(directory: Path, early_prompt_hook: bool = False) -> list[str]:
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
    if early_prompt_hook:
        binding.append(row(99, "2026-12-20T14:52:10.330000Z", {"source": source}, "same_session_verified",
                           "user_prompt_submit", source, published="2026-12-20T14:52:10.250000Z"))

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
        message("2026-12-20T14:46:53.150000Z", "user", PLANTED_TEXT),
        message("2026-12-20T14:49:55.900000Z", "assistant", "relay ok; token=" + PLANTED_TOKEN, "end_turn"),
        system("2026-12-20T14:49:56.200000Z", "stop_hook_summary"),
        system("2026-12-20T14:49:56.210000Z", "turn_duration"),
        message("2026-12-20T14:52:10.300000Z", "user", "and the follow-up " + PLANTED_TEXT),
        message("2026-12-20T14:52:15.000000Z", "assistant", "follow-up answered", "end_turn"),
        system("2026-12-20T14:52:15.200000Z", "stop_hook_summary"),
        system("2026-12-20T14:52:15.210000Z", "turn_duration"),
    ]
    def reaction(at, created, elapsed, channel=CHANNEL, stage="hourglass"):
        return (f"\x1b[2m2026-12-20T{at}Z\x1b[0m  INFO intake_stage msg_id={snowflake('2026-12-20T' + created + 'Z')} "
                f"stage={stage} since_created_ms={elapsed} channel_id={channel} target_channel_id={channel} "
                "emoji=⏳ result=success")

    log = [
        reaction("14:46:53.010", "14:35:53.000", 660010),
        reaction("14:47:00.000", "14:46:59.000", 1000, CHANNEL + 1),
        f"2026-12-20T14:48:00.000Z  INFO [tui_o] tool card edited channel={CHANNEL} "
        f"msg_id={snowflake('2026-12-20T14:47:58.000Z')}",
        reaction("14:49:00.000", "14:48:59.000", 1000, stage="reaction_ack"),
        reaction("14:52:10.020", "14:52:10.000", 20).replace("stage=", "\x1b[3;1mstage\x1b[0m="),
        reaction("14:55:01.000", "14:54:59.000", 2000),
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


    def test_scan_rejects_personal_paths_in_keys_and_values(self):
        bundle = json.loads(INCIDENT.read_text())
        valued = copy.deepcopy(bundle)
        valued["steps"]["in1-9969"]["events"].append({"record": {"type": "system", "cwd": "/home/alice/work"}})
        keyed = copy.deepcopy(bundle)
        keyed["source"]["C:\\Users\\alice\\notes"] = "kept"
        self.assertTrue(any("personal path" in found for found in extractor.leaks(valued)))
        self.assertTrue(any("personal path" in found for found in extractor.leaks(keyed)))

    def test_scan_rejects_free_text_inside_tool_use_input(self):
        bundle = json.loads(INCIDENT.read_text())
        tool = {"type": "tool_use", "id": "toolu_fixture", "name": "Bash", "input": {"command": "cat notes.txt"}}
        bundle["steps"]["in1-9969"]["events"].append(
            {"record": {"type": "assistant", "message": {"role": "assistant", "content": [tool]}}})
        self.assertTrue(any(".input.command: conversation text" in found for found in extractor.leaks(bundle)))

    def test_scan_requires_source_metadata_and_marker_step_keys(self):
        bundle = json.loads(INCIDENT.read_text())
        bundle["source"].pop("cli_version")
        bundle["steps"]["please check the relay"] = bundle["steps"].pop("in2-9969")
        found = extractor.leaks(bundle)
        self.assertIn("$.source.cli_version: required metadata missing", found)
        self.assertIn("$.steps.please check the relay: step key is not a marker", found)


class PersonOriginTraceContract(unittest.TestCase):
    def test_path_follows_edges_not_dump_order_or_state_ids(self):
        graph = '\n'.join([
            '17 [label="ownTurns = 1"];',
            '-2 -> 17 [label="Idle",color="black"];',
            '-2 [label="ownTurns = 0",style = filled]',
        ])
        self.assertEqual(json.loads(trace(graph)), [
            {"step": "Init", "ownTurns": 0}, {"step": "Idle", "ownTurns": 1},
        ])
        with self.assertRaisesRegex(ValueError, "not a single path"):
            trace(graph + '\n-2 -> 18 [label="Idle",color="black"];')
        with self.assertRaisesRegex(ValueError, "incomplete TLC path"):
            trace(graph + '\n18 [label="ownTurns = 0"];')


class ReplayBundleExtractorContract(unittest.TestCase):
    def test_only_hourglass_inputs_recorded_in_window_are_replayed(self):
        with tempfile.TemporaryDirectory() as scratch:
            incident_sources(Path(scratch))
            inputs = extractor.discord_inputs(Path(scratch) / "dcserver.log", CHANNEL,
                                              extractor.instant("2026-12-20T14:43:00Z"),
                                              extractor.instant("2026-12-20T14:55:00Z"))
        self.assertEqual(inputs, [extractor.instant("2026-12-20T14:46:53.010Z"),
                                  extractor.instant("2026-12-20T14:52:10.020Z")])

    def test_five_digit_issue_tag_is_preserved_in_replay(self):
        with tempfile.TemporaryDirectory() as scratch:
            out = Path(scratch) / "bundle.json"
            argv = incident_sources(Path(scratch))
            argv[argv.index("--tag") + 1] = "10060"
            self.assertEqual(extractor.main(argv + ["--out", str(out)]), 0)
            bundle = json.loads(out.read_text())
        self.assertEqual(bundle["steps"]["in1-10060"]["answer"], "out1-10060")

    def test_prompt_hook_published_before_its_user_row_stays_in_its_turn(self):
        with tempfile.TemporaryDirectory() as scratch:
            out = Path(scratch) / "bundle.json"
            self.assertEqual(extractor.main(incident_sources(Path(scratch), True) + ["--out", str(out)]), 0)
            bundle = json.loads(out.read_text())
        hooks = [[event.get("hook") for event in step["events"] if isinstance(event, dict) and "hook" in event]
                 for step in bundle["steps"].values()]
        self.assertEqual(hooks, [["UserPromptSubmit", "Stop"], ["UserPromptSubmit", "Stop"]])
        self.assertEqual(bundle["steps"]["in2-9969"]["events"][:2], [{"hook": "UserPromptSubmit", "at_ms": 0}, "user"])
        self.assertEqual([event["hook"] for event in bundle["startup"] if "hook" in event], ["SessionStart"])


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
