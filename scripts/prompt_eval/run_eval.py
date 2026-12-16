import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import sys
from typing import Protocol, Sequence

if __package__:
    from .dataset import Case, EvalError, load_dataset
else:
    from dataset import Case, EvalError, load_dataset

DATASET_ENV = "ADK_PROMPT_EVAL_DATASET"
REPOSITORY = Path(__file__).resolve().parents[2]


class Generator(Protocol):
    def __call__(self, *, prompt: str, input_text: str) -> str: ...


class Judge(Protocol):
    def __call__(
        self, *, surface: str, input_text: str, user_correction: str,
        must_follow: tuple[str, ...], must_avoid: tuple[str, ...], answer: str,
    ) -> bool: ...


class Parser(argparse.ArgumentParser):
    def error(self, message: str) -> None:
        raise EvalError("invalid arguments; use --help for the accepted options")


def read_prompt(path: Path, where: str) -> str:
    try:
        if path.is_file():
            text = path.read_text(encoding="utf-8")
            if text.strip():
                return text
    except (OSError, UnicodeError):
        pass
    raise EvalError(f"{where} must be a nonblank UTF-8 text file")


def prompts(location: str, cases: Sequence[Case], side: str) -> list[str]:
    try:
        root = Path(location).expanduser().resolve(strict=True)
        if not root.is_dir():
            return [read_prompt(root, f"{side} prompt")] * len(cases)
    except (OSError, RuntimeError, ValueError):
        raise EvalError(f"cannot resolve {side} prompt location") from None

    cache: dict[Path, str] = {}
    result = []
    for case in cases:
        where = f"{side} prompt for dataset row {case.row}"
        try:
            source = (root / case.prompt_path).resolve(strict=True)
        except (OSError, RuntimeError, ValueError):
            raise EvalError(f"cannot resolve {where}") from None
        if not source.is_relative_to(root):
            raise EvalError(f"{where} escapes its prompt directory")
        if source not in cache:
            cache[source] = read_prompt(source, where)
        result.append(cache[source])
    return result


@dataclass(frozen=True, slots=True)
class Comparison:
    cases: int
    baseline_passed: int
    candidate_passed: int
    regressions: tuple[int, ...]

    def report(self) -> dict:
        return {
            "mode": "evaluation",
            "cases": self.cases,
            "baseline": {
                "passed": self.baseline_passed, "pass_rate": self.baseline_passed / self.cases,
            },
            "candidate": {
                "passed": self.candidate_passed, "pass_rate": self.candidate_passed / self.cases,
            },
            "regression_count": len(self.regressions),
            "regression_rows": list(self.regressions),
            "generator_calls": 2 * self.cases,
            "judge_calls": 2 * self.cases,
        }


def run_case(case: Case, prompt: str, side: str, generator: Generator, judge: Judge) -> bool:
    where = f"{side} at dataset row {case.row}"
    try:
        answer = generator(prompt=prompt, input_text=case.input_text)
    except Exception:
        raise EvalError(f"generator failed for {where}") from None
    if not isinstance(answer, str):
        raise EvalError(f"generator did not return text for {where}")
    try:
        passed = judge(
            surface=case.surface, input_text=case.input_text, user_correction=case.user_correction,
            must_follow=case.must_follow, must_avoid=case.must_avoid, answer=answer,
        )
    except Exception:
        raise EvalError(f"judge failed for {where}") from None
    if type(passed) is not bool:
        raise EvalError(f"judge did not return PASS/FAIL as a boolean for {where}")
    return passed


def compare(
    cases: Sequence[Case], baseline: Sequence[str], candidate: Sequence[str],
    generator: Generator, judge: Judge,
) -> Comparison:
    baseline_passed = candidate_passed = 0
    regressions = []
    for case, before, after in zip(cases, baseline, candidate, strict=True):
        was_pass = run_case(case, before, "baseline", generator, judge)
        is_pass = run_case(case, after, "candidate", generator, judge)
        baseline_passed += was_pass
        candidate_passed += is_pass
        if was_pass and not is_pass:
            regressions.append(case.row)
    return Comparison(len(cases), baseline_passed, candidate_passed, tuple(regressions))


def render(report: dict, output_format: str) -> str:
    if output_format == "json":
        return json.dumps(report, indent=2)
    lines = ["# Prompt correction evaluation", "", f"- Cases: {report['cases']}"]
    if report["mode"] == "dry-run":
        lines.append("- Dry run: dataset and prompts validated; no adapters called.")
    else:
        lines.extend([
            f"- Baseline: {report['baseline']['passed']}/{report['cases']} "
            f"({report['baseline']['pass_rate']:.1%})",
            f"- Candidate: {report['candidate']['passed']}/{report['cases']} "
            f"({report['candidate']['pass_rate']:.1%})",
            f"- Regressions: {report['regression_count']}",
            f"- Generator calls: {report['generator_calls']}; judge calls: {report['judge_calls']}",
        ])
        if report["regression_rows"]:
            lines.append("- Dataset rows: " + ", ".join(map(str, report["regression_rows"])))
    return "\n".join(lines)


def main(
    argv: Sequence[str] | None = None, *,
    generator: Generator | None = None, judge: Judge | None = None,
) -> int:
    parser = Parser(description="Compare prompts against an external correction dataset.")
    parser.add_argument("--dataset", help=f"external JSONL file (or set {DATASET_ENV})")
    parser.add_argument("--baseline-prompt", help="baseline UTF-8 prompt file or directory")
    parser.add_argument("--candidate-prompt", help="candidate UTF-8 prompt file or directory")
    parser.add_argument("--format", choices=("json", "markdown"), default="json")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true", help="validate without calling adapters (default)")
    mode.add_argument("--run", action="store_true", help="evaluate with an explicitly supplied adapter pair")
    try:
        args = parser.parse_args(argv)
        source = args.dataset if args.dataset is not None else os.getenv(DATASET_ENV)
        if not source:
            raise EvalError(f"provide --dataset or set {DATASET_ENV} to an external JSONL file")
        if args.run and (generator is None or judge is None):
            raise EvalError("--run requires a trusted caller to supply both generator and judge")
        cases = load_dataset(source, REPOSITORY)
        if not args.baseline_prompt or not args.candidate_prompt:
            raise EvalError("provide both --baseline-prompt and --candidate-prompt")
        baseline = prompts(args.baseline_prompt, cases, "baseline")
        candidate = prompts(args.candidate_prompt, cases, "candidate")
        if not args.run:
            print(render({"mode": "dry-run", "cases": len(cases),
                          "generator_calls": 0, "judge_calls": 0}, args.format))
            return 0
        comparison = compare(cases, baseline, candidate, generator, judge)
        print(render(comparison.report(), args.format))
        return int(bool(comparison.regressions))
    except EvalError as error:
        print(f"prompt eval: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
