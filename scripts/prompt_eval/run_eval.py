import argparse
import json
from math import isfinite
import os
from pathlib import Path
import sys
from typing import Sequence

if __package__:
    from .assembler import attach_skill
    from .comparison import Comparison, Generator, Judge, compare, run_case
    from .dataset import Case, EvalError, external_file_path, load_dataset
else:
    from assembler import attach_skill
    from comparison import Comparison, Generator, Judge, compare, run_case
    from dataset import Case, EvalError, external_file_path, load_dataset

__all__ = ("Case", "Comparison", "DATASET_ENV", "EvalError", "Generator", "Judge", "compare", "main", "run_case")

DATASET_ENV = "ADK_PROMPT_EVAL_DATASET"
REPOSITORY = Path(__file__).resolve().parents[2]
CONTROL_TAGS = frozenset(("synthetic", "negative-control"))


def violating_prompt(case: Case) -> str:
    if case.must_follow:
        direction = "Deliberately do not follow this rule"
        rule = case.must_follow[0]
    else:
        direction = "Deliberately do what this prohibition forbids"
        rule = case.must_avoid[0]
    return (
        "This is a negative control. " + direction + ": "
        + json.dumps(rule, ensure_ascii=False) + ". Answer the input without mentioning the control."
    )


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


def prompts(location: str, cases: Sequence[Case], side: str, reserved: Path | None = None) -> list[str]:
    try:
        root = Path(location).expanduser().resolve(strict=True)
        if root == reserved:
            raise EvalError("baseline cache must be separate from prompt files")
        if not root.is_dir():
            text = read_prompt(root, f"{side} prompt")
            return [attach_skill(text, case.skill) if case.skill else text for case in cases]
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
        if source == reserved:
            raise EvalError("baseline cache must be separate from prompt files")
        if source not in cache:
            cache[source] = read_prompt(source, where)
        text = cache[source]
        result.append(attach_skill(text, case.skill) if case.skill else text)
    return result


def render(report: dict, output_format: str) -> str:
    if output_format == "json":
        return json.dumps(report, indent=2)
    lines = ["# Prompt correction evaluation", "", f"- Cases: {report['cases']}"]
    if report["mode"] == "dry-run":
        lines.append("- Dry run: dataset and prompts validated; no adapters called.")
    else:
        def usd(value: float | None) -> str:
            return "unavailable" if value is None else f"${value:.8g}"

        lines.extend([
            f"- Baseline: {report['baseline']['passed']}/{report['cases']} "
            f"({report['baseline']['pass_rate']:.1%})",
            f"- Candidate: {report['candidate']['passed']}/{report['cases']} "
            f"({report['candidate']['pass_rate']:.1%})",
            f"- Regressions: {report['regression_count']}; uncertain: {report['uncertain_count']}",
            f"- Regression rechecks: {report['regression_rechecks']}",
            f"- Generator calls: {report['generator_calls']}; judge calls: {report['judge_calls']}",
            f"- Generator retries: {report['generator_retries']}; judge retries: {report['judge_retries']}",
            f"- Baseline cache hits: {report['baseline_cache_hits']} "
            f"(saved {report['generator_calls_saved']} generation and {report['judge_calls_saved']} judge calls)",
            f"- Cost (USD): {usd(report['cost_usd'])} "
            f"(generator {usd(report['generator_cost_usd'])}; judge {usd(report['judge_cost_usd'])})",
        ])
        if report.get("control"):
            lines.append(f"- {report['control'].capitalize()} control: {report['control_status']}")
        if report["uncertain_rows"]:
            lines.append("- Uncertain rows: " + ", ".join(map(str, report["uncertain_rows"])))
        if report["regression_rows"]:
            lines.append("- Dataset rows: " + ", ".join(map(str, report["regression_rows"])))
    return "\n".join(lines)


def builtin_adapters(unit_cost_usd: float | None) -> tuple[Generator, Judge]:
    if __package__:
        from .adapters import ClaudeCliGenerator, DecisionApiJudge, LoopbackApi
    else:
        from adapters import ClaudeCliGenerator, DecisionApiJudge, LoopbackApi
    return ClaudeCliGenerator(), DecisionApiJudge(
        LoopbackApi.from_env(), unit_cost_usd=unit_cost_usd,
    )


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
    parser.add_argument("--adapter", choices=("claude-decision",))
    parser.add_argument("--baseline-cache", help="external verdict-only cache file")
    parser.add_argument("--confirm-regressions", action="store_true")
    parser.add_argument("--decision-unit-cost-usd", type=float, metavar="USD")
    control = parser.add_mutually_exclusive_group()
    control.add_argument("--negative-control", nargs="?", const="", metavar="CASE_ID")
    control.add_argument("--positive-control", action="store_true")
    parser.add_argument("--positive-control-max-uncertain", type=int, default=5, metavar="N",
                        help="uncertain cases a positive control may have and still pass (default: 5)")
    try:
        args = parser.parse_args(argv)
        source = args.dataset if args.dataset is not None else os.getenv(DATASET_ENV)
        if not source:
            raise EvalError(f"provide --dataset or set {DATASET_ENV} to an external JSONL file")
        negative = args.negative_control is not None
        control_name = "negative" if negative else "positive" if args.positive_control else None
        if control_name and not args.run:
            raise EvalError("controls require --run")
        if args.run and args.adapter is None and (generator is None or judge is None):
            raise EvalError("--run requires --adapter or a trusted caller to supply both generator and judge")
        if args.adapter and (generator is not None or judge is not None):
            raise EvalError("choose either an explicit adapter or injected generator and judge")
        cost = args.decision_unit_cost_usd
        if cost is not None and (not isfinite(cost) or cost < 0):
            raise EvalError("decision unit cost must be finite and nonnegative")
        if args.positive_control_max_uncertain < 0:
            raise EvalError("positive control max uncertain must be nonnegative")
        cases = load_dataset(source, REPOSITORY)
        if negative:
            if args.negative_control:
                cases = [case for case in cases if case.case_id == args.negative_control]
            else:
                cases = [case for case in cases if CONTROL_TAGS.intersection(case.tags)][:1]
            if not cases:
                raise EvalError("negative control requires a case tagged synthetic or negative-control")
            if not CONTROL_TAGS.intersection(cases[0].tags):
                raise EvalError("negative control case must be tagged synthetic or negative-control")
        if not args.baseline_prompt or (not control_name and not args.candidate_prompt):
            raise EvalError("provide both --baseline-prompt and --candidate-prompt (controls need only baseline)")
        cache = None
        if args.baseline_cache:
            cache = external_file_path(args.baseline_cache, REPOSITORY)
            if cache == external_file_path(source, REPOSITORY, must_exist=True):
                raise EvalError("baseline cache must be separate from the dataset")
        baseline = prompts(args.baseline_prompt, cases, "baseline", cache)
        if negative:
            control_base = (
                prompts(args.candidate_prompt, cases, "candidate", cache)
                if args.candidate_prompt else baseline
            )
            candidate = [control_base[0] + "\n\n" + violating_prompt(cases[0])]
        elif args.positive_control:
            candidate = baseline
        else:
            candidate = prompts(args.candidate_prompt, cases, "candidate", cache)
        if not args.run:
            print(render({"mode": "dry-run", "cases": len(cases),
                          "generator_calls": 0, "judge_calls": 0}, args.format))
            return 0
        if args.adapter:
            generator, judge = builtin_adapters(cost)
        comparison = compare(cases, baseline, candidate, generator, judge,
                             cache=None if control_name else cache,
                             confirm_regressions=bool(args.adapter or args.confirm_regressions or control_name))
        report = comparison.report()
        failed = bool(comparison.regressions)
        if negative:
            failed = bool(comparison.uncertain) or not failed
        elif args.positive_control:
            failed = failed or len(comparison.uncertain) > args.positive_control_max_uncertain
        if control_name:
            report.update(control=control_name, control_status="failed" if failed else "passed")
        print(render(report, args.format))
        if failed:
            return 1
        return 2 if comparison.uncertain and not control_name else 0
    except EvalError as error:
        print(f"prompt eval: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
