"""PR-only phase layout and observations for the complete nextest plan."""

from concurrent.futures import ThreadPoolExecutor
import datetime
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import nextest_required


MAIN_HISTORY_RUNS = 10


def configured_count(name, default, minimum, maximum):
    try:
        count = int(os.environ.get(name, ""))
    except ValueError:
        return default
    return min(max(count, minimum), maximum)


def phase_layout(ci, args, weights, serial, test_threads=4):
    """Use separate LPT queues so the first wave uses the same concurrency as the sweep."""
    from nextest_scope import select_scope
    from pr_scope_core import CoreScopeError, MissingCoreTests, select_core_ids

    repo = Path.cwd()
    universe = set(weights)
    branch = os.environ.get("GITHUB_HEAD_REF", "")
    reason = None
    if branch.startswith("land/batch-"):
        reason = "landing-batch"
    elif os.environ.get("PR_FULL_SWEEP") == "1":
        reason = "required-full-sweep"
    else:
        try:
            _, base = nextest_required.comparison_base(
                repo, args.sha, os.environ.get("PR_HEAD_SHA", ""), "origin/main")
        except (OSError, ValueError):
            reason = "git-error"
    if reason is None:
        try:
            core = select_core_ids(repo, universe)
        except MissingCoreTests as exc:
            raise ci.PlanError(str(exc)) from exc
        except CoreScopeError:
            reason = "core-mapping"
    if reason is None:
        choice = select_scope(repo, base, args.sha, branch, universe, core_ids=core)
        reason = choice.reason
        if choice.mode == "scope":
            if not core <= choice.ids <= universe:
                raise ci.PlanError("scope selection does not contain the complete required core")
            if choice.ids and choice.ids < universe:
                def distribute(ids):
                    return ci.lpt({t: weights[t] for t in ids}, min(args.workers, len(ids)), serial, test_threads)

                scope, scope_loads = distribute(choice.ids)
                rest, rest_loads = distribute(universe - choice.ids)
                return scope + rest, scope_loads + rest_loads, {
                    "mode": "scoped", "reason": reason, "scope_workers": len(scope)}
            reason = "scope-covers-all"
    workers, loads = ci.lpt(weights, args.workers, serial, test_threads)
    return workers, loads, {"mode": "full", "reason": reason, "scope_workers": 0}


def _changed_hunks(repo, base, head):
    diff = subprocess.run(
        ["git", "-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-color", "-U0", "-M",
         "--src-prefix=a/", "--dst-prefix=b/", base, head, "--", "*.rs"],
        cwd=repo, capture_output=True, check=True).stdout.decode(errors="replace")
    hunks, path = {}, None
    for line in diff.split("\n"):
        if line.startswith("+++ "):
            path = line[6:].rstrip("\t") if line.startswith("+++ b/") else None
        elif path and (match := re.match(r"@@ -\S+ \+(\d+)(?:,(\d+))? @@", line)):
            hunks.setdefault(path, []).append((int(match[1]), int(match[2] or 1)))
    return hunks


def _touches_tests(sources, path, chains, hunks):
    if sources._rust_cfg().file_is_test_only(chains):
        return True
    raw, ranges = path.read_text("utf-8"), []
    sources.production_tokens(path, raw=raw, test_ranges=ranges)
    regions = [(raw.count("\n", 0, start) + 1, raw.count("\n", 0, end - 1) + 1) for start, end in ranges]
    return any(first <= start + count - 1 and start <= last if count else first <= start < last
               for start, count in hunks for first, last in regions)


def changed_tests(ci, head, tests):
    import rust_test_sources as sources

    repo = Path.cwd().resolve()
    try:
        _, base = nextest_required.comparison_base(repo, head, os.environ.get("PR_HEAD_SHA", ""), "origin/main")
        hunks = _changed_hunks(repo, base, head)
        libraries = sources.lib_tests_by_binary(repo)
        sites = {(binary, name): {site.rpartition(":")[0] for site, _ in declared}
                 for binary, (_, inventory) in libraries.items() for name, declared in inventory.tests.items()}
        chains = {}
        for _, inventory in libraries.values():
            for path, texts in inventory.file_cfg_texts.items():
                chains.setdefault(path, set()).update(texts)
        edited = {path for path in set(hunks) & set().union(*sites.values())
                  if _touches_tests(sources, repo / path, chains.get((repo / path).resolve()), hunks[path])}
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        raise ci.PlanError(f"cannot find the tests this PR adds or edits: {exc}") from exc
    own = {test for test in tests if sites.get(test, set()) & edited}
    print(f"{len(own)} tests this PR adds or edits get no retry; "
          f"{len(set(tests) - set(sites))} tests have no known source file and keep one retry")
    return own


def _main_run_lines(ci, repo, failed, run):
    with tempfile.TemporaryDirectory(dir=os.environ["RUNNER_TEMP"]) as directory:
        if subprocess.run(["gh", "run", "download", str(run["id"]), "--repo", repo, "--dir", directory,
                           "--pattern", "nextest-worker-*", "--pattern", "nextest-reused"],
                          capture_output=True, timeout=60).returncode:
            return []
        return [f"- main 에서도 {'실패' if outcome == 'failed' else '재시도 통과'}: `{' '.join(test)}` · "
                f"[{run['created_at']}]({run['html_url']})"
                for report in sorted(Path(directory).glob("**/junit.xml"))
                for test, outcome, attempts, *_ in ci._reported_cases(report)
                if test in failed and (outcome == "failed" or attempts > 1)]


def cmd_main_history(ci, args):
    failed = {test for test, outcome, *_ in ci._reported_cases(Path(args.record) / "junit.xml") if outcome == "failed"}
    repo, lines = os.environ["GITHUB_REPOSITORY"], []
    try:
        listing = subprocess.check_output(
            ["gh", "api", f"repos/{repo}/actions/workflows/ci-main.yml/runs"
             f"?branch=main&status=completed&per_page={MAIN_HISTORY_RUNS}"], timeout=30)
        runs = json.loads(listing)["workflow_runs"] if failed else []
        with ThreadPoolExecutor(max_workers=5) as pool:
            for found in pool.map(lambda run: _main_run_lines(ci, repo, failed, run), runs):
                lines += found
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        print(f"::warning::cannot read recent CI Main results ({type(exc).__name__})")
    print("\n".join(lines))
    if lines and os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as output:
            output.write("\n".join(lines) + "\n")
    return 0


def validate_layout(ci, plan):
    phase = plan["pr_scope"]
    mode, count = phase.get("mode"), phase.get("scope_workers")
    if not (
        type(count) is int and isinstance(phase.get("reason"), str) and phase["reason"]
        and ((mode == "full" and count == 0) or (mode == "scoped" and 0 < count < len(plan["workers"])))
    ):
        raise ci.PlanError("invalid PR scope layout")
    return count


def base_diff_inventory(ci, args, plan, planned):
    """Use independent discovery for PR removal checks and bind it to the full plan."""
    if not args.head_universe:
        if "pr_scope" in plan:
            raise ci.PlanError("PR base comparison requires the unfiltered head discovery list")
        return planned
    inventory = ci.load_universe(args.head_universe)
    if inventory != planned:
        raise ci.PlanError("unfiltered head discovery does not match the full plan")
    return inventory


def write_matrix(plan, path):
    count = plan["pr_scope"]["scope_workers"]
    fixed_runner = {
        "hosted": "ubuntu-latest",
        "self-hosted": "adk-test",
        "wsl": "adk-wsl-test",
    }.get(os.environ.get("ADK_CI_WORKER_MODE", "").strip().lower())
    with open(path, "a") as output:
        for phase, indices in (("scope", range(count)), ("full", range(count, len(plan["workers"])))):
            size = len(indices)
            if fixed_runner:
                runners = [fixed_runner] * size
            else:
                hosted = configured_count("ADK_CI_HOSTED_WORKERS", (size + 1) // 2, 0, size)
                wsl = configured_count("ADK_CI_WSL_WORKERS", 0, 0, size - hosted)
                runners = ["ubuntu-latest"] * hosted + ["adk-test"] * (size - hosted - wsl) + ["adk-wsl-test"] * wsl
            rows = [{"worker": index, "runs_on": runner} for index, runner in zip(indices, runners, strict=True)]
            output.write(f"{phase}_workers={json.dumps(rows, separators=(',', ':'))}\n")


def cmd_scope_worker(ci, args):
    plan = ci.load_plan(args.plan)
    if "pr_scope" not in plan or not 0 <= args.worker < validate_layout(ci, plan):
        raise ci.PlanError(f"worker {args.worker} is not a scope worker")
    policy_ids = {(entry["binary_id"], entry["test"]) for entry in plan["retry_policy"]}
    problems, _, _ = ci.audit_worker(plan, args.worker, Path(args.record), policy_ids)
    for problem in problems[:20]:
        print(f"ERROR scope worker {args.worker} {problem['kind']}: {problem.get('id', '')} {problem['detail']}")
    return int(bool(problems))


def _phase_complete(workers, kinds_by_worker, indices):
    if None in kinds_by_worker:
        return False
    failed_kinds = {"failed", "retry-exhausted"}
    for index in indices:
        row = workers[index]
        kinds = kinds_by_worker.get(index, set())
        expected_exit = 100 if kinds & failed_kinds else 0
        if (row["executed"] != row["planned"] or row["exit_code"] != expected_exit
                or kinds - failed_kinds - {"nonzero-exit"}):
            return False
    return True


def _scope_seconds(results, count, run_attempts):
    attempt = os.environ["GITHUB_RUN_ATTEMPT"]
    windows = []
    for index in range(count):
        if run_attempts.get(index) != attempt:
            return None
        try:
            start, end = map(int, (results / f"worker-{index}" / "scope-time").read_text().split())
            if start <= 0 or start > end:
                return None
            windows.append((start, end))
        except (OSError, ValueError):
            return None
    return max(end for _, end in windows) - min(start for start, _ in windows) if windows else None


def write_observation(path, summary, *, mode, reason, **fields):
    record = {
        "version": 1, "recorded_at": datetime.datetime.now(datetime.UTC).isoformat(),
        "run_id": os.environ["GITHUB_RUN_ID"], "run_attempt": os.environ["GITHUB_RUN_ATTEMPT"],
        "mode": mode, "reason": reason, "scope_ids": [], "scope_seconds": None,
        "scope_state": "not_run", "full_state": "incomplete", "scope_failure_ids": [],
        "full_failure_ids": [], "scope_miss_ids": [], **fields,
    }
    Path(path).write_text(json.dumps(record, sort_keys=True) + "\n")
    names = ", ".join(f"`{b} {n}`" for b, n in record["scope_miss_ids"][:10]) or "—"
    misses = len(record["scope_miss_ids"])
    duration = "—" if record["scope_seconds"] is None else f"{record['scope_seconds']}s"
    line = (f"PR Rust scope: {mode} ({reason}) · {len(record['scope_ids'])} IDs · {duration} "
            f"· scope {record['scope_state']} · full {record['full_state']} · SCOPE_MISS={misses} {names}")
    if misses > 10:
        line += " (complete IDs in artifact)"
    print(line)
    if summary:
        with open(summary, "a") as output:
            output.write(line + "\n\n")


def audit_observation(ci, args, plan, verdict, cases, run_attempts):
    count = validate_layout(ci, plan)
    phase = plan["pr_scope"]
    scope_ids = {tuple(t) for w in plan["workers"][:count] for t in w["tests"]}
    workers = verdict["workers"]
    kinds_by_worker, unusable = {}, set()
    for problem in verdict["problems"]:
        worker, kind = problem["worker"], problem["kind"]
        kinds_by_worker.setdefault(worker, set()).add(kind)
        if kind in {"bad-identity", "missing-exit-code", "extra", "duplicate"}:
            unusable.add(worker)
    failed = {case["id"] for case in cases if case["outcome"] == "failed"
              and case["worker"] not in unusable and workers[case["worker"]]["exit_code"] == 100}
    early, late = failed & scope_ids, failed - scope_ids
    scope_state, full_state = "not_run", "incomplete"
    if count:
        scope_state = "failed" if early else "incomplete"
        if args.pr_scope_result == "success" and not early and _phase_complete(workers, kinds_by_worker, range(count)):
            scope_state = "passed"
    if args.pr_full_result == "skipped":
        full_state, late = "not_run", set()
    elif ((not count or scope_state == "passed") and args.pr_full_result in ("success", "failure")
          and _phase_complete(workers, kinds_by_worker, range(count, len(plan["workers"])))):
        full_state = "complete"
    write_observation(
        args.pr_scope_out, os.environ.get("GITHUB_STEP_SUMMARY"), mode=phase["mode"], reason=phase["reason"],
        scope_ids=sorted(scope_ids), scope_seconds=_scope_seconds(Path(args.results), count, run_attempts),
        scope_state=scope_state, full_state=full_state, scope_failure_ids=sorted(early),
        full_failure_ids=sorted(late), scope_miss_ids=sorted(late) if count else [],
    )


def cmd_unavailable(args):
    skipped = args.reason == "rust-path-filter"
    write_observation(args.output, os.environ.get("GITHUB_STEP_SUMMARY"),
                      mode="skipped" if skipped else "full", reason=args.reason,
                      full_state="not_run" if skipped else "incomplete")
    return 0


def register(sub):
    worker = sub.add_parser("audit-scope-worker")
    worker.add_argument("--plan", required=True)
    worker.add_argument("--worker", type=int, required=True)
    worker.add_argument("--record", required=True)
    history = sub.add_parser("main-history")
    history.add_argument("--record", required=True)
    unavailable = sub.add_parser("pr-scope-unavailable")
    unavailable.add_argument("--output", required=True)
    unavailable.add_argument("--reason", choices=("rust-path-filter", "rust-build-unavailable", "plan-unavailable"),
                             required=True)
    return {"audit-scope-worker": cmd_scope_worker, "main-history": cmd_main_history, "pr-scope-unavailable": lambda _, args: cmd_unavailable(args)}
