import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HELPER = Path(__file__).resolve().parents[1] / "skills/decision-forum/scripts/decision_ask.py"
REQUEST = {
    "agent_id": "a", "target": {"channel_id": "7"}, "ref": "r", "title": "배포", "context": "배경",
    "options": [{"label": "진행", "recommendation_percent": 9}, {"label": "축소"}, {"label": "보류"}],
}


class DecisionAsk(unittest.TestCase):
    def asked(self, decide: str) -> list:
        with tempfile.TemporaryDirectory() as root:
            script, cli, sent = (Path(root) / name for name in ("decide.py", "cli", "sent.json"))
            script.write_text(decide, encoding="utf-8")
            cli.write_text(
                f"#!{sys.executable}\nimport sys\nopen({str(sent)!r}, 'w').write(sys.stdin.read())\n",
                encoding="utf-8",
            )
            cli.chmod(0o755)
            command = [sys.executable, str(HELPER), "--json-file", "-", "--decide", str(script),
                       "--agentdesk", str(cli), "--timeout", "1"]
            done = subprocess.run(command, input=json.dumps(REQUEST), text=True, capture_output=True)
            self.assertEqual(done.returncode, 0, done.stderr)
            options = json.loads(sent.read_text(encoding="utf-8"))["options"]
            return [option.get("recommendation_percent") for option in options]

    def test_percents_are_whole_and_sum_to_100(self):
        answer = {"probabilities": {"o1": 0.335, "o2": 0.335, "o3": 0.33}}
        found = self.asked(f"print({json.dumps(answer)!r})")
        self.assertEqual(sum(found), 100)
        self.assertEqual(found[2], 33)

    def test_no_answer_asks_without_any_percent(self):
        for decide in ("raise SystemExit(2)", "print('{}')", "import time; time.sleep(9)"):
            self.assertEqual(self.asked(decide), [None, None, None], decide)


if __name__ == "__main__":
    unittest.main()
