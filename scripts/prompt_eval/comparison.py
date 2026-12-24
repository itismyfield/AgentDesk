from dataclasses import asdict, dataclass
from hashlib import sha256
import json
from pathlib import Path
import re
from typing import Protocol, Sequence

if __package__:
    from .adapters import EFFORT, MODEL
    from .dataset import Case, DecisionUnavailableError, EvalError, external_file_path, reject_json_constant, unique_fields, write_external_json
else:
    from adapters import EFFORT, MODEL
    from dataset import Case, DecisionUnavailableError, EvalError, external_file_path, reject_json_constant, unique_fields, write_external_json


class Generator(Protocol):
    def __call__(self, *, prompt: str, input_text: str) -> str: ...


class Judge(Protocol):
    def __call__(
        self, *, surface: str, input_text: str, user_correction: str,
        must_follow: tuple[str, ...], must_avoid: tuple[str, ...], answer: str,
        judge_question: str | None,
    ) -> bool | None: ...


@dataclass(frozen=True, slots=True)
class Comparison:
    cases: int
    baseline_passed: int
    candidate_passed: int
    regressions: tuple[int, ...]
    uncertain: tuple[int, ...] = ()
    generator_calls: int = 0
    judge_calls: int = 0
    generator_retries: int = 0
    judge_retries: int = 0
    baseline_cache_hits: int = 0
    regression_rechecks: int = 0
    cost_usd: float | None = 0.0
    generator_cost_usd: float | None = 0.0
    judge_cost_usd: float | None = 0.0

    def __post_init__(self) -> None:
        if self.cases <= 0:
            raise EvalError("comparison requires at least one case")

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
            "uncertain_count": len(self.uncertain),
            "uncertain_rows": list(self.uncertain),
            "generator_calls": self.generator_calls,
            "judge_calls": self.judge_calls,
            "generator_retries": self.generator_retries,
            "judge_retries": self.judge_retries,
            "baseline_cache_hits": self.baseline_cache_hits,
            "generator_calls_saved": self.baseline_cache_hits,
            "judge_calls_saved": self.baseline_cache_hits,
            "regression_rechecks": self.regression_rechecks,
            "cost_usd": self.cost_usd,
            "generator_cost_usd": self.generator_cost_usd,
            "judge_cost_usd": self.judge_cost_usd,
        }


def judge_new_answer(case: Case, prompt: str, side: str, generator: Generator, judge: Judge) -> bool | None:
    where = f"{side} at dataset row {case.row}"
    try:
        answer = generator(prompt=prompt, input_text=case.input_text)
    except DecisionUnavailableError:
        raise
    except Exception:
        raise EvalError(f"generator failed for {where}") from None
    if not isinstance(answer, str):
        raise EvalError(f"generator did not return text for {where}")
    try:
        passed = judge(
            surface=case.surface, input_text=case.input_text, user_correction=case.user_correction,
            must_follow=case.must_follow, must_avoid=case.must_avoid, answer=answer,
            judge_question=case.judge_question,
        )
    except DecisionUnavailableError:
        raise
    except Exception:
        raise EvalError(f"judge failed for {where}") from None
    supports_uncertainty = getattr(judge, "allows_uncertain", hasattr(judge, "calls"))
    if type(passed) is not bool and not (passed is None and supports_uncertainty):
        raise EvalError(f"judge did not return PASS/FAIL as a boolean for {where}")
    return passed


def run_case(case: Case, prompt: str, side: str, generator: Generator, judge: Judge) -> bool | None:
    passed = judge_new_answer(case, prompt, side, generator, judge)
    if passed is None:
        for adapter in (generator, judge):
            if hasattr(adapter, "retries"):
                adapter.retries += 1
        passed = judge_new_answer(case, prompt, side, generator, judge)
    return passed


def cache_key(case: Case, prompt: str, model: str) -> str:
    record = asdict(case)
    del record["row"]
    fingerprint = sha256(json.dumps(record, sort_keys=True).encode()).hexdigest()
    components = [model, sha256(prompt.encode()).hexdigest(), fingerprint]
    return sha256(json.dumps(components).encode()).hexdigest()


def load_cache(path: Path) -> dict[str, bool]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_fields,
                          parse_constant=reject_json_constant)
    except FileNotFoundError:
        return {}
    except (OSError, ValueError, RecursionError):
        raise EvalError("cannot read baseline verdict cache") from None
    if not isinstance(data, dict) or any(
        not re.fullmatch(r"[0-9a-f]{64}", key) or type(verdict) is not bool
        for key, verdict in data.items()
    ):
        raise EvalError("invalid baseline verdict cache")
    return data


def metrics(adapter) -> tuple:
    return (getattr(adapter, "calls", None), getattr(adapter, "retries", 0), getattr(adapter, "cost_usd", 0.0))


def compare(
    cases: Sequence[Case], baseline: Sequence[str], candidate: Sequence[str],
    generator: Generator, judge: Judge, *, cache: Path | None = None,
    model: str = f"{MODEL}@{EFFORT}", confirm_regressions: bool = False,
) -> Comparison:
    if not cases:
        raise EvalError("comparison requires at least one case")
    if len(cases) != len(baseline) or len(cases) != len(candidate):
        raise EvalError("comparison requires both prompts for each case")
    if cache is not None:
        cache = external_file_path(cache, Path(__file__).resolve().parents[2])
    cached = load_cache(cache) if cache is not None else {}
    additions = {}
    baseline_passed = candidate_passed = hits = rechecks = logical_calls = 0
    regressions, uncertain = [], []
    gen_start, judge_start = metrics(generator), metrics(judge)
    for case, before, after in zip(cases, baseline, candidate, strict=True):
        key = cache_key(case, before, model) if cache is not None else None
        if key in cached:
            was_pass = cached[key]
            hits += 1
        else:
            was_pass = run_case(case, before, "baseline", generator, judge)
            logical_calls += 1
            if key is not None and was_pass is not None:
                additions[key] = was_pass
        is_pass = run_case(case, after, "candidate", generator, judge)
        logical_calls += 1
        if was_pass is True and is_pass is False and confirm_regressions:
            confirmed = run_case(case, after, "candidate confirmation", generator, judge)
            logical_calls += 1
            rechecks += 1
            is_pass = False if confirmed is False else None
        baseline_passed += was_pass is True
        candidate_passed += is_pass is True
        if was_pass is None or is_pass is None:
            uncertain.append(case.row)
        elif was_pass and not is_pass:
            regressions.append(case.row)
    gen_end, judge_end = metrics(generator), metrics(judge)
    gen_cost, judge_cost = (
        None if start[2] is None or end[2] is None else end[2] - start[2]
        for start, end in ((gen_start, gen_end), (judge_start, judge_end))
    )
    cost_usd = None if gen_cost is None or judge_cost is None else gen_cost + judge_cost
    result = Comparison(
        cases=len(cases), baseline_passed=baseline_passed, candidate_passed=candidate_passed,
        regressions=tuple(regressions), uncertain=tuple(uncertain),
        generator_calls=logical_calls if gen_end[0] is None else gen_end[0] - gen_start[0],
        judge_calls=logical_calls if judge_end[0] is None else judge_end[0] - judge_start[0],
        generator_retries=gen_end[1] - gen_start[1], judge_retries=judge_end[1] - judge_start[1],
        baseline_cache_hits=hits, regression_rechecks=rechecks, cost_usd=cost_usd,
        generator_cost_usd=gen_cost, judge_cost_usd=judge_cost,
    )
    if cache is not None and additions:
        try:
            write_external_json(cache, cached | additions)
        except EvalError:
            raise EvalError("cannot write baseline verdict cache") from None
    return result
