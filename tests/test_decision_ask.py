import copy
import io
import json
import runpy
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr
from pathlib import Path
from unittest.mock import patch

HELPER = Path(__file__).resolve().parents[1] / "skills/decision-forum/scripts/decision_ask.py"
REQUEST = {
    "agent_id": "a", "target": {"channel_id": "7"}, "ref": "r", "title": "배포할까요?",
    "what": "새 화면을 준비했습니다.", "state": "시험을 마쳤습니다.",
    "why_now": "답을 기다리는 동안 기존 화면을 유지합니다.", "recommend": "일부 공개를 권합니다.",
    "options": [{"label": label, "key": key, "effect": effect, "cost": "반나절",
                 "undo": "이전 화면으로 돌아갑니다.", "next": "담당자가 적용합니다."}
                for label, key, effect in (("진행", "all", "전부 공개"), ("축소", "part", "일부 공개"),
                                           ("보류", "hold", "지금 화면 유지"))],
}


class DecisionAsk(unittest.TestCase):
    def asked(self, decide: str, request=REQUEST, reject=()):
        with tempfile.TemporaryDirectory() as root:
            script, cli, sent, scored = (Path(root) / name for name in ("decide.py", "cli", "sent", "scored"))
            script.write_text(f"open({str(scored)!r}, 'w').close()\n{decide}", encoding="utf-8")
            cli.write_text(
                f"#!{sys.executable}\nimport sys\nopen({str(sent)!r}, 'w').write(sys.stdin.read())\n",
                encoding="utf-8",
            )
            cli.chmod(0o755)
            command = [sys.executable, str(HELPER), "--json-file", "-", "--decide", str(script),
                       "--agentdesk", str(cli), "--timeout", "1"]
            done = subprocess.run(command, input=json.dumps(request), text=True, capture_output=True)
            if reject:
                self.assertNotEqual(done.returncode, 0, done.stdout)
                for message in reject:
                    self.assertIn(message, done.stderr)
                self.assertFalse(sent.exists())
                self.assertFalse(scored.exists())
                return
            self.assertEqual(done.returncode, 0, done.stderr)
            return json.loads(sent.read_text(encoding="utf-8"))

    def test_home_skill_link_over_broken_sibling(self):
        with tempfile.TemporaryDirectory() as root, patch.dict("os.environ", HOME=root, GEMINI_DECISION_SCRIPT=""):
            skills = Path(root) / "release/skills"
            helper = skills / "decision-forum/scripts/decision_ask.py"
            helper.parent.mkdir(parents=True)
            helper.write_bytes(HELPER.read_bytes())
            sibling = skills / "gemini-decision/scripts/decide.py"
            sibling.parent.mkdir(parents=True)
            sibling.write_text("import gemini_keys")
            source = Path(root) / "source/gemini-decision"
            (source / "scripts").mkdir(parents=True)
            (source / "scripts/decide.py").touch()
            link = Path(root) / ".claude/skills/gemini-decision"
            link.parent.mkdir(parents=True)
            link.symlink_to(source)
            self.assertEqual(runpy.run_path(str(helper))["decide_script"](None), link / "scripts/decide.py")

    def test_failure_logs_last_nonempty_stderr_line(self):
        with tempfile.TemporaryDirectory() as root:
            script = Path(root) / "decide.py"
            script.write_text("import sys\nsys.exit('trace\\nmissing gemini_keys\\n  \\n')")
            with redirect_stderr(io.StringIO()) as log:
                self.assertIsNone(runpy.run_path(str(HELPER))["percents"](REQUEST, script, 1))
            self.assertIn("CalledProcessError", log.getvalue())
            self.assertIn("missing gemini_keys", log.getvalue())
            self.assertNotIn("trace", log.getvalue())

    def test_percents_are_whole_and_sum_to_100(self):
        answer = {"probabilities": {"o1": 0.335, "o2": 0.335, "o3": 0.33}}
        sent = self.asked(f"print({json.dumps(answer)!r})", dict(REQUEST, what="#8211 (결정 포럼) 사용"))
        self.assertEqual(set(sent), {"title", "agent_id", "ref", "target", "context", "options"})
        for key in ("title", "agent_id", "ref", "target"):
            self.assertEqual(sent[key], REQUEST[key])
        for key in ("state", "why_now", "recommend"):
            self.assertIn(REQUEST[key], sent["context"])
        self.assertIn("#8211 (결정 포럼) 사용", sent["context"])
        self.assertEqual(len(sent["options"]), len(REQUEST["options"]))
        for option, source in zip(sent["options"], REQUEST["options"]):
            self.assertEqual(set(option), {"label", "key", "detail", "recommendation_percent"})
            self.assertEqual((option["label"], option["key"]), (source["label"], source["key"]))
            for key in ("effect", "cost", "undo", "next"):
                self.assertIn(source[key], option["detail"])
        found = [option["recommendation_percent"] for option in sent["options"]]
        self.assertEqual(sum(found), 100)
        self.assertEqual(found[2], 33)

    def test_record_only_ask_keeps_the_flag_and_may_omit_target(self):
        request = {key: value for key, value in REQUEST.items() if key != "target"}
        sent = self.asked("raise SystemExit(2)", dict(request, record_only=True))
        self.assertIs(sent["record_only"], True)
        self.assertNotIn("target", sent)
        self.asked("raise AssertionError()", request, reject=("DECISION_SPEC_MISSING", "target.channel_id"))

    def test_recipient_reaches_cli_only_when_given(self):
        sent = self.asked("print('{}')", dict(REQUEST, recipient="102"))
        self.assertEqual(sent.get("recipient"), "102")

    def test_images_reach_cli_unchanged(self):
        images = [{"file": "current.png", "place": "context"},
                  {"file": "preview.png", "caption": "시안", "place": "option:part"}]
        sent = self.asked("print('{}')", dict(REQUEST, images=images))
        self.assertEqual(sent.get("images"), images)

    def test_no_answer_asks_without_any_percent(self):
        request = copy.deepcopy(REQUEST)
        request["options"][0]["recommendation_percent"] = 9
        for decide in ("raise SystemExit(2)", "print('{}')", "import time; time.sleep(9)"):
            sent = self.asked(decide, request)
            self.assertTrue(all("recommendation_percent" not in opt for opt in sent["options"]))

    def test_invalid_asks_never_score_or_post(self):
        request = copy.deepcopy(REQUEST)
        request.update(what=" ", state=None, context="기존 본문")
        request["options"][0].update(cost="", detail="기존 설명")
        del request["options"][2]["undo"]
        cases = [
            (request, ("DECISION_SPEC_MISSING", "what", "state", "options[0].cost", "options[2].undo")),
            (dict(REQUEST, options=[]), ("DECISION_SPEC_MISSING", "options")),
            (dict(REQUEST, options=REQUEST["options"][:1]), ("DECISION_OPTION_COUNT",)),
            (dict(REQUEST, options=[dict(REQUEST["options"][0], label=f"안{n}", key=f"k{n}") for n in range(6)]),
             ("DECISION_OPTION_COUNT",)),
            (dict(REQUEST, options=[dict(REQUEST["options"][0], key="2번"), *REQUEST["options"][1:]]),
             ("DECISION_OPTION_NAME",)),
            (dict(REQUEST, options=REQUEST["options"][:1] * 2), ("DECISION_OPTION_NAME",)),
            (dict(REQUEST, recommend="i1234-change 적용"), ("DECISION_INTERNAL_NAME", "recommend")),
            (dict(REQUEST, state="i10000-change 적용"), ("DECISION_INTERNAL_NAME", "state")),
            (dict(REQUEST, what="#1234 참조"), ("DECISION_INTERNAL_NAME", "what")),
            (dict(REQUEST, options=[dict(REQUEST["options"][0], next="#1234()"), *REQUEST["options"][1:]]),
             ("DECISION_INTERNAL_NAME", "next")),
            (dict(REQUEST, why_now="😀" * 701), ("DECISION_TOO_LONG",)),
        ]
        for invalid, error in cases:
            with self.subTest(error=error):
                self.asked("raise AssertionError()", invalid, reject=error)


if __name__ == "__main__":
    unittest.main()
