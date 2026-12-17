from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from scripts.prompt_eval.dataset import EvalError, load_dataset
from scripts.prompt_eval.run_eval import DATASET_ENV, main


EXAMPLES = (
    {
        "id": "case-a", "surface": "system_prompt", "input": "Return a shape label.",
        "user_correction": "Use only the requested label.",
        "must_follow": ["circle"], "must_avoid": ["!"], "tags": ["synthetic"],
    },
    {
        "id": "case-b", "surface": "skill", "input": "Return a color label.",
        "user_correction": "Use one color word.",
        "must_follow": ["green"], "must_avoid": ["!"], "tags": [],
        "prompt_path": "skills/example.md",
    },
)


def write_cases(path: Path, records=EXAMPLES) -> None:
    path.write_text("".join(json.dumps(record) + "\n" for record in records), encoding="utf-8")


def fake_generate(*, prompt, input_text):
    return {"Return a shape label.": "circle", "Return a color label.": "green"}[input_text]


def fake_judge(*, surface, input_text, user_correction, must_follow, must_avoid, answer):
    return all(term in answer for term in must_follow) and not any(term in answer for term in must_avoid)


class PromptEvalTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.dataset = self.root / "cases.jsonl"
        write_cases(self.dataset)
        self.baseline = self.root / "before.md"
        self.candidate = self.root / "after.md"
        self.baseline.write_text("baseline", encoding="utf-8")
        self.candidate.write_text("candidate", encoding="utf-8")
        self.repo = self.root / "checkout"
        self.repo.mkdir()

    def cli(self, *extra, dataset=True, generator=None, judge=None):
        stdout, stderr = StringIO(), StringIO()
        args = [
            "--baseline-prompt", str(self.baseline),
            "--candidate-prompt", str(self.candidate), *extra,
        ]
        if dataset:
            args.extend(["--dataset", str(self.dataset)])
        with redirect_stdout(stdout), redirect_stderr(stderr):
            code = main(args, generator=generator, judge=judge)
        return code, stdout.getvalue(), stderr.getvalue()

    def test_valid_jsonl_and_strict_schema(self):
        cases = load_dataset(self.dataset, self.repo)
        self.assertEqual([case.row for case in cases], [1, 2])
        self.assertEqual([case.prompt_path for case in cases], ["system_prompt.md", "skills/example.md"])
        missing = {key: value for key, value in EXAMPLES[0].items() if key != "user_correction"}
        invalid_rows = [
            (missing, "missing required fields: user_correction"),
            (dict(EXAMPLES[0], surface="other"), "surface must"),
            (dict(EXAMPLES[0], must_follow="circle"), "must_follow must be an array"),
            (dict(EXAMPLES[0], must_follow=[], must_avoid=[]), "criterion is required"),
            (dict(EXAMPLES[0], tags=["", "label"]), "tags must be an array of nonblank"),
            (dict(EXAMPLES[0], prompt_path="../outside.md"), "portable relative path"),
            (dict(EXAMPLES[0], extra_private_field="unused"), "unknown field"),
        ]
        for record, error in invalid_rows:
            with self.subTest(error=error):
                write_cases(self.dataset, [record])
                with self.assertRaisesRegex(EvalError, error):
                    load_dataset(self.dataset, self.repo)
        write_cases(self.dataset, [EXAMPLES[0], EXAMPLES[0]])
        with self.assertRaisesRegex(EvalError, "row 2: duplicate id"):
            load_dataset(self.dataset, self.repo)
        self.dataset.write_text('{"id":"case-a","id":"case-b"}\n', encoding="utf-8")
        with self.assertRaisesRegex(EvalError, "row 1: expected valid UTF-8 JSON"):
            load_dataset(self.dataset, self.repo)

    def test_default_and_explicit_dry_run_do_not_call_adapters(self):
        def no_call(**kwargs):
            self.fail("dry run must not call either adapter")

        for flags in ((), ("--dry-run",)):
            code, out, err = self.cli(*flags, generator=no_call, judge=no_call)
            self.assertEqual((code, err), (0, ""))
            self.assertEqual(json.loads(out), {
                "mode": "dry-run", "cases": 2, "generator_calls": 0, "judge_calls": 0,
            })
        code, out, err = self.cli("--run")
        self.assertEqual((code, out), (2, ""))
        self.assertIn("supply both generator and judge", err)

    def test_explicit_fake_adapters_allow_100_percent_pass(self):
        code, out, err = self.cli("--run", generator=fake_generate, judge=fake_judge)
        self.assertEqual((code, err), (0, ""))
        report = json.loads(out)
        self.assertEqual(report["baseline"], {"passed": 2, "pass_rate": 1})
        self.assertEqual(report["candidate"], {"passed": 2, "pass_rate": 1})
        self.assertEqual(report["regression_count"], 0)
        self.assertEqual((report["generator_calls"], report["judge_calls"]), (4, 4))

    def test_directory_regression_and_redacted_reports(self):
        self.baseline = self.root / "before"
        self.candidate = self.root / "after"
        for path in (self.baseline, self.candidate):
            (path / "skills").mkdir(parents=True)
            (path / "system_prompt.md").write_text("baseline", encoding="utf-8")
            (path / "skills/example.md").write_text(path.name, encoding="utf-8")

        def generate(*, prompt, input_text):
            if prompt == "after":
                return "unreported wrong answer"
            return fake_generate(prompt=prompt, input_text=input_text)

        code, out, err = self.cli("--run", generator=generate, judge=fake_judge)
        self.assertEqual((code, err), (1, ""))
        report = json.loads(out)
        self.assertEqual(report["baseline"]["pass_rate"], 1)
        self.assertEqual(report["candidate"]["pass_rate"], 0.5)
        self.assertEqual(report["regression_rows"], [2])
        self.assertEqual(report["regression_count"], 1)
        code, markdown, err = self.cli("--run", "--format", "markdown", generator=generate, judge=fake_judge)
        self.assertEqual((code, err), (1, ""))
        self.assertIn("Dataset rows: 2", markdown)
        for hidden in ("case-b", "Use one color word.", "Return a color label.",
                       "unreported wrong answer", str(self.dataset)):
            self.assertNotIn(hidden, out + markdown)

    def test_missing_dataset_and_environment_fallback(self):
        with patch.dict(os.environ):
            os.environ.pop(DATASET_ENV, None)
            code, out, err = self.cli(dataset=False)
            self.assertEqual((code, out), (2, ""))
            self.assertIn(DATASET_ENV, err)
            os.environ[DATASET_ENV] = str(self.dataset)
            code, out, err = self.cli(dataset=False)
            self.assertEqual((code, err), (0, ""))
            self.assertEqual(json.loads(out)["cases"], 2)
        self.dataset.unlink()
        code, out, err = self.cli()
        self.assertEqual((code, out), (2, ""))
        self.assertIn("dataset file not found", err)
        self.assertNotIn(str(self.dataset), err)

    def test_dataset_must_not_be_inside_checkout_even_through_links(self):
        inside = self.repo / "cases.jsonl"
        write_cases(inside)
        with self.assertRaisesRegex(EvalError, "outside the repository"):
            load_dataset(inside, self.repo)
        link = self.root / "outside-link.jsonl"
        try:
            link.symlink_to(inside)
            (self.repo / "inside-link.jsonl").symlink_to(self.dataset)
        except OSError:
            self.skipTest("symbolic links unavailable")
        with self.assertRaisesRegex(EvalError, "outside the repository"):
            load_dataset(link, self.repo)
        with self.assertRaisesRegex(EvalError, "outside the repository"):
            load_dataset(self.repo / "inside-link.jsonl", self.repo)

    def test_case_prompt_links_cannot_escape_a_prompt_directory(self):
        original = self.baseline
        self.baseline = self.root / "before"
        self.baseline.mkdir()
        try:
            (self.baseline / "system_prompt.md").symlink_to(original)
        except OSError:
            self.skipTest("symbolic links unavailable")
        code, out, err = self.cli()
        self.assertEqual((code, out), (2, ""))
        self.assertIn("baseline prompt for dataset row 1 escapes its prompt directory", err)
        self.assertNotIn(str(original), err)

    def test_invalid_dataset_is_rejected_before_adapters_and_errors_are_redacted(self):
        def fail(**kwargs):
            raise ValueError("unreported adapter input")

        code, out, err = self.cli("--run", generator=fail, judge=fake_judge)
        self.assertEqual((code, out), (2, ""))
        self.assertIn("generator failed for baseline at dataset row 1", err)
        self.assertNotIn("unreported adapter input", err)
        self.dataset.write_text(json.dumps(EXAMPLES[0]) + "\n{\n", encoding="utf-8")
        code, out, err = self.cli("--run", generator=fail, judge=fake_judge)
        self.assertEqual((code, out), (2, ""))
        self.assertIn("dataset row 2", err)
