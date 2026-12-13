#!/usr/bin/env python3
"""Plan, preflight and audit time-weighted cargo-nextest workers for CI.

  archive         one archive per Cargo call (root, then each upper test package); see nextest_archives.py
  plan            nextest list JSON + archives -> plan.json and one config per worker (LPT by duration)
  verify-archive  worker preflight: archive digest, checkout SHA, run and config must match the plan
  audit           per-worker artifacts -> verdict JSON and Markdown summary; any gap is red
  base-diff       compare a plan with the plan of a fixed comparison base SHA (or, with --baseline-sha, of an
                  ancestor, adding the base sources' Linux losses); every lost test needs a
                  matching scripts/ci/test-removal-justifications.txt row; stale rows only warn
  required-gate, comparison-base, classify-worker   see nextest_required.py

A missing or unreadable artifact fails the audit.
"""

import argparse
import datetime
import hashlib
import heapq
import json
import math
import os
from pathlib import Path
import re
import sys
import subprocess
import tempfile
import tomllib
import xml.etree.ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parent))
import nextest_archives  # noqa: E402
import nextest_required  # noqa: E402
import pr_nextest  # noqa: E402
from nextest_removal import (  # noqa: E402
    PLATFORMS, PlanError, check_id as _check_id, judge_justifications, load_justifications, row_text, warn_stale,
)


PLAN_KIND = "agentdesk-nextest-plan"
TIMINGS_KIND = "agentdesk-nextest-timings"
PLAN_VERSION = 2
WORKER_VERSION = 1
VERDICT_VERSION = 1
POLICY_VERSION = 1
# Every plan warns this many days before a policy entry expires and fails the plan.
POLICY_EXPIRY_WARNING_DAYS = 7
MAX_WORKERS = 32
# nextest starts one process per test; this per-test cost keeps zero-duration tests spread out.
PER_TEST_OVERHEAD = 0.05
UNIFORM_WEIGHT = 1.0
FALLBACK_PERCENTILE = 0.9
ISSUE_RE = re.compile(r"^#\d+$")
BUILD_OPTION_RE = re.compile(r"^[A-Z_][A-Z0-9_]*=[^\s]*$")
DEFAULT_FILTER_LINE = 'default-filter = "all()"'
POLICY_KEYS = {"scope", "binary-id", "test", "issue", "expires", "reason"}
# CLI/env settings outrank the config file and would bypass the generated policy.
FORBIDDEN_ENV = ("NEXTEST_RETRIES", "NEXTEST_TEST_THREADS", "NEXTEST_FLAKY_RESULT")
RETRY_TAGS = ("flakyFailure", "flakyError", "rerunFailure", "rerunError")
# policy: only the retry policy entries get one retry. all-once: every test gets one retry and a retry
# pass is green but listed as FLAKY.
RETRY_MODES = ("policy", "all-once")


def _sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        for block in iter(lambda: fh.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def _canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)


def _digest(value):
    return hashlib.sha256(_canonical(value).encode()).hexdigest()


def _id_text(test_id):
    return f"{test_id[0]} {test_id[1]}"


def _test_id(value, legacy_binary=None):
    if isinstance(value, list) and len(value) == 2:
        return _check_id(*value)
    if isinstance(value, str) and legacy_binary is not None:
        return _check_id(legacy_binary, value)
    raise PlanError(f"expected a binary-qualified test ID, found {value!r}")


def _test_ids(values, legacy_binary=None):
    if not isinstance(values, list):
        raise PlanError("expected a list of test IDs")
    ids = {_test_id(value, legacy_binary) for value in values}
    if len(ids) != len(values):
        raise PlanError("duplicate test ID")
    return ids


def _single_binary(ids):
    binaries = {test[0] for test in ids}
    return binaries.pop() if len(binaries) == 1 else None


def load_universe(path):
    """Return (runnable IDs, ignored IDs) from an unfiltered `cargo nextest list --message-format json`."""
    try:
        doc = json.loads(Path(path).read_text())
    except (OSError, ValueError) as exc:
        raise PlanError(f"cannot read nextest list {path}: {exc}") from exc
    return universe_from_list(doc)


def universe_from_list(doc):
    suites = doc.get("rust-suites") if isinstance(doc, dict) else None
    if not isinstance(suites, dict):
        raise PlanError("nextest list has no rust-suites object (old or non-nextest format)")
    runnable, ignored, binaries = set(), set(), set()
    for key, suite in suites.items():
        if not isinstance(suite, dict) or not isinstance(suite.get("testcases"), dict):
            raise PlanError(f"suite {key!r} has no testcases object")
        if suite.get("status", "listed") != "listed":
            raise PlanError(f"suite {key!r} was not listed (status={suite.get('status')!r})")
        binary_id = suite.get("binary-id")
        if not isinstance(binary_id, str):
            raise PlanError(f"suite {key!r} has no binary-id")
        if binary_id in binaries:
            raise PlanError(f"duplicate nextest binary ID {binary_id!r}")
        binaries.add(binary_id)
        for name, case in suite["testcases"].items():
            if not isinstance(case, dict) or not isinstance(case.get("ignored"), bool):
                raise PlanError(f"testcase {name!r} has no ignored flag")
            match = case.get("filter-match") or {"status": "matches"}
            if match.get("status") == "mismatch" and match.get("reason") != "ignored":
                raise PlanError(f"discovery list was filtered ({name!r}: {match.get('reason')!r}); "
                                "list with --ignore-default-filter and no filter")
            test_id = _check_id(binary_id, name)
            (ignored if case["ignored"] else runnable).add(test_id)
    if not runnable:
        raise PlanError("nextest list contains no runnable tests")
    return runnable, ignored


def _junit_root(path):
    try:
        root = ET.parse(path).getroot()
    except (OSError, ET.ParseError) as exc:
        raise PlanError(f"cannot parse JUnit {path}: {exc}") from exc
    if root.tag != "testsuites":
        raise PlanError(f"JUnit {path} root is <{root.tag}>, expected <testsuites>")
    return root


def _cases(root):
    for suite in root.findall("testsuite"):
        for case in suite.findall("testcase"):
            yield suite.get("name"), case


def _seconds(element):
    try:
        value = float(element.get("time"))
    except (TypeError, ValueError):
        return None
    return value if math.isfinite(value) and value >= 0 else None


def _retry_children(case):
    return [child for tag in RETRY_TAGS for child in case.findall(tag)]


def case_seconds(case, retry_children=None):
    """(wall seconds of the reported attempt, seconds summed over every attempt); None when unreadable."""
    wall = _seconds(case)
    children = _retry_children(case) if retry_children is None else retry_children
    retries = [_seconds(child) for child in children]
    if wall is None or None in retries:
        return None, None
    return wall, wall + sum(retries)


def load_timings(paths):
    """Per-ID seconds over all attempts from earlier nextest JUnit reports; the slowest observation wins."""
    timings, invalid = {}, 0
    for path in paths:
        for binary_id, case in nextest_archives.iter_timing_cases(path, RETRY_TAGS, PlanError):
            _, total = case_seconds(case)
            if total is None:
                invalid += 1
                continue
            key = (binary_id, case.get("name"))
            timings[key] = max(total, timings.get(key, 0.0))
    return timings, invalid


def _keep_slowest(timings, more):
    for key, seconds in more.items():
        timings[key] = max(seconds, timings.get(key, 0.0))
    return timings


def validated_timings(paths):
    timings = {}
    for path in paths:
        report, invalid = load_timings([path])
        if invalid:
            raise PlanError(f"JUnit {path} has {invalid} testcases without a valid time")
        if not report:
            raise PlanError(f"JUnit {path} has no timed testcase")
        _keep_slowest(timings, report)
    return timings


def cmd_timing_table(args):
    rows = [[*key, seconds] for key, seconds in validated_timings(args.reports).items()]
    Path(args.output).write_text(json.dumps({"kind": TIMINGS_KIND, "timings": rows}) + "\n")
    return 0


def load_timing_table(path):
    try:
        doc = json.loads(Path(path).read_text())
        if doc["kind"] != TIMINGS_KIND:
            raise ValueError(f"kind {doc['kind']!r}")
        return {(binary_id, test): float(seconds) for binary_id, test, seconds in doc["timings"]}
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise PlanError(f"cannot read timing table {path}: {exc}") from exc


def weights_for(universe, timings):
    known = sorted(timings[t] for t in universe if t in timings)
    if not known:
        return {t: UNIFORM_WEIGHT for t in universe}, {"mode": "uniform", "known": 0,
                                                        "fallback": len(universe), "fallback_seconds": UNIFORM_WEIGHT}
    fallback = known[min(len(known) - 1, int(FALLBACK_PERCENTILE * len(known)))]
    weights = {t: timings.get(t, fallback) + PER_TEST_OVERHEAD for t in universe}
    return weights, {"mode": "timed", "known": len(known), "fallback": len(universe) - len(known),
                     "fallback_seconds": fallback}


def lpt(weights, workers):
    """Longest-processing-time assignment; ties fall to sorted IDs and the lowest worker index."""
    if not 1 <= workers <= MAX_WORKERS:
        raise PlanError(f"workers must be between 1 and {MAX_WORKERS}, got {workers}")
    if workers > len(weights):
        raise PlanError(f"{workers} workers but only {len(weights)} tests; every worker needs a test")
    heap = [(0.0, 0, i) for i in range(workers)]
    buckets = [[] for _ in range(workers)]
    loads = [0.0] * workers
    for test_id in sorted(weights, key=lambda t: (-weights[t], t)):
        load, count, index = heapq.heappop(heap)
        buckets[index].append(test_id)
        loads[index] = load + weights[test_id]
        heapq.heappush(heap, (loads[index], count + 1, index))
    return [sorted(b) for b in buckets], loads


def load_policy(path, scope, today, universe, ignored):
    try:
        doc = tomllib.loads(Path(path).read_text())
    except (OSError, tomllib.TOMLDecodeError) as exc:
        raise PlanError(f"cannot read retry policy {path}: {exc}") from exc
    if doc.get("version") != POLICY_VERSION:
        raise PlanError(f"retry policy version must be {POLICY_VERSION}")
    entries, seen = [], set()
    for n, entry in enumerate(doc.get("flaky", []), 1):
        if set(entry) != POLICY_KEYS:
            raise PlanError(f"retry policy entry {n} keys must be exactly {sorted(POLICY_KEYS)}")
        test_id = _check_id(entry["binary-id"], entry["test"])
        if test_id in seen:
            raise PlanError(f"retry policy lists {_id_text(test_id)} twice")
        seen.add(test_id)
        if not ISSUE_RE.match(str(entry["issue"])) or not str(entry["reason"]).strip():
            raise PlanError(f"retry policy entry {n} needs an issue like #123 and a reason")
        expires = entry["expires"]
        if type(expires) is not datetime.date:
            raise PlanError(f"retry policy entry {n} expires must be a TOML date")
        if entry["scope"] != scope:
            continue
        if expires < today:
            raise PlanError(f"retry policy entry {_id_text(test_id)} expired on {expires}")
        days_left = (expires - today).days
        if days_left <= POLICY_EXPIRY_WARNING_DAYS:
            print(f"::warning::retry policy entry {_id_text(test_id)} expires on {expires} ({days_left} days)",
                  file=sys.stderr)
        if test_id not in universe:
            state = "ignored" if test_id in ignored else "absent"
            raise PlanError(f"retry policy entry {_id_text(test_id)} is {state} in the {scope} list")
        entries.append({"binary_id": test_id[0], "test": test_id[1], "issue": entry["issue"],
                        "expires": expires.isoformat()})
    return sorted(entries, key=lambda e: (e["binary_id"], e["test"]))


def _balanced_or(terms):
    """Bound nextest's recursive filter tree depth even on small main-thread stacks."""
    terms = list(terms)
    while len(terms) > 1:
        terms = [f"({terms[i]} | {terms[i + 1]})" if i + 1 < len(terms) else terms[i]
                 for i in range(0, len(terms), 2)]
    return terms[0] if terms else ""


def _exact(binary_id, tests):
    names = _balanced_or(f"test(={t})" for t in tests)
    return f"binary_id(={binary_id}) & ({names})"


def default_filter(tests):
    by_binary = {}
    for binary_id, name in tests:
        by_binary.setdefault(binary_id, []).append(name)
    return _balanced_or(f"({_exact(b, sorted(n))})" for b, n in sorted(by_binary.items()))


def _check_base_config(cfg):
    ci = cfg.get("profile", {}).get("ci", {})
    expected = {"default-filter": "all()", "retries": 0, "flaky-result": "fail",
                "fail-fast": False, "test-threads": 4}
    for key, value in expected.items():
        if type(ci.get(key)) is not type(value) or ci.get(key) != value:
            raise PlanError(f"base config profile.ci.{key} must be {value!r}, got {ci.get(key)!r}")
    if cfg.get("profile", {}).get("default", {}).get("retries", 0) != 0:
        raise PlanError("base config profile.default.retries must be 0")
    for name, profile in cfg.get("profile", {}).items():
        for override in profile.get("overrides", []):
            if "retries" in override or "flaky-result" in override:
                raise PlanError(f"base config profile.{name} overrides may not set retries; "
                                "use the retry policy file")


def _replace_ci_line(lines, old, new):
    """Swap the one `old` line inside [profile.ci]; the same key also appears under other profiles."""
    starts = [i for i, line in enumerate(lines) if line.strip() == "[profile.ci]"]
    if len(starts) != 1:
        raise PlanError("base config must contain exactly one `[profile.ci]` line")
    start = starts[0]
    end = next((i for i in range(start + 1, len(lines)) if lines[i].lstrip().startswith("[")), len(lines))
    hits = [i for i in range(start + 1, end) if lines[i].strip() == old]
    if len(hits) != 1:
        raise PlanError(f"base config [profile.ci] must contain exactly one `{old}` line")
    lines[hits[0]] = new


def base_config(base_text):
    _check_base_config(tomllib.loads(base_text))
    lines = base_text.splitlines()
    hits = [i for i, line in enumerate(lines) if line.strip() == DEFAULT_FILTER_LINE]
    if len(hits) != 1:
        raise PlanError(f"base config must contain exactly one `{DEFAULT_FILTER_LINE}` line")
    return tuple(lines), hits[0]


def worker_config(base, tests, policy, mode="policy"):
    """Checked base config with this worker's exact default-filter and its retries: the policy overrides, or
    one retry with a passing flaky result for every test under all-once."""
    base_lines, filter_line = base
    lines = list(base_lines)
    expr = default_filter(tests)
    lines[filter_line] = f'default-filter = "{expr}"'
    if mode == "all-once":
        _replace_ci_line(lines, "retries = 0", "retries = 1")
        _replace_ci_line(lines, 'flaky-result = "fail"', 'flaky-result = "pass"')
    else:
        for entry in policy:
            lines += ["", "[[profile.ci.overrides]]",
                      f'filter = "{_exact(entry["binary_id"], [entry["test"]])}"',
                      "retries = 1", 'flaky-result = "pass"']
    text = "\n".join(lines) + "\n"
    parsed = tomllib.loads(text)
    ci = parsed["profile"]["ci"]
    retry_filters = [o["filter"] for o in ci.get("overrides", []) if "retries" in o]
    wanted = [] if mode == "all-once" else [_exact(e["binary_id"], [e["test"]]) for e in policy]
    profile_retry = (1, "pass") if mode == "all-once" else (0, "fail")
    if ci.get("default-filter") != expr or retry_filters != wanted or \
            (ci.get("retries"), ci.get("flaky-result")) != profile_retry or \
            any(o.get("retries") != 1 for o in ci.get("overrides", []) if "retries" in o):
        raise PlanError("generated worker config does not round-trip to the planned filter and retries")
    return text


def build_identity(args):
    """Normalized build scope: the parts that must match before two plans are compared."""
    required = {"rust": args.rust_version, "nextest": args.nextest_version, "target": args.target,
                "cargo_profile": args.cargo_profile, "nextest_profile": args.nextest_profile}
    missing = sorted(key for key, value in required.items() if not (value or "").strip())
    if missing:
        raise PlanError(f"plan identity needs {', '.join(missing)}")
    if args.nextest_profile != "ci":
        raise PlanError(f"worker configs are generated for profile ci, not {args.nextest_profile!r}")
    options = sorted(set(args.build_option or []))
    bad = [o for o in options if not BUILD_OPTION_RE.match(o)]
    if bad:
        raise PlanError(f"build options must be KEY=VALUE without spaces: {bad}")
    features = sorted({f.strip() for f in args.features.split(",") if f.strip()})
    if not features:
        raise PlanError("plan identity needs at least one feature (use default)")
    return {"rust": required["rust"], "nextest": required["nextest"], "build": {
        "target": args.target, "features": features, "cargo_profile": args.cargo_profile,
        "nextest_profile": args.nextest_profile, "options": options}}


def _plan_digest(plan):
    return _digest({k: v for k, v in plan.items() if k != "plan_digest"})


def only_listed(universe, ignored, path):
    """Keep the exact non-PG IDs from the source classifier."""
    listed = universe | ignored
    try:
        doc = json.loads(Path(path).read_text())
        if "non_pg_ids" in doc:
            ids = _test_ids(doc["non_pg_ids"])
        else:
            ids = _test_ids(doc["non_pg"], _single_binary(listed))
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise PlanError(f"cannot read non-PG IDs from {path}: {exc}") from exc
    keep = universe & ids
    if not keep or ids - listed:
        raise PlanError(f"{path} names tests outside the listed universe or selects none")
    return keep, ignored & ids


def census_source(root):
    head = subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip()
    dirty = subprocess.check_output(["git", "-C", str(root), "status", "--porcelain", "--untracked-files=normal"], text=True)
    if dirty.strip():
        raise ValueError("census source is dirty")
    return {"build_sha":head, "dependency_hash":_sha256_file(root / "Cargo.lock"),
            "census_hash":_sha256_file(root / "scripts/tui_o_body_probes.json")}


def census_build(args, plan):
    # Capture the real test binary in the build job, independently of worker reports.
    try:
        identity = census_source(Path.cwd())
        suites = json.loads(Path(args.universe).read_text())["rust-suites"].values()
        binaries = {s["binary-id"]: _sha256_file(s["binary-path"]) for s in suites if s["kind"] == "lib"}
        if "agentdesk" not in binaries or identity["build_sha"] != plan["identity"]["sha"] or args.only:
            raise ValueError("census build identity unavailable")
        owners = {}
        for binary_id, name in (t for w in plan["workers"] for t in w["tests"] if t[0] in binaries):
            owners.setdefault(name, set()).add(binary_id)
        identity.update(binary_sha256=hashlib.sha256(json.dumps(binaries, sort_keys=True).encode()).hexdigest(),
                        required_test_ids=sorted(name for name, found in owners.items() if len(found) == 1),
                        census_binaries=sorted(binaries),
                        plan_digest=plan["plan_digest"], archive_sha256=plan["identity"]["archive_sha256"],
                        ci_run_id=plan["identity"]["run_id"])
        return identity
    except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError):
        return {"available":False}


def census_artifact(args, plan, verdict, cases):
    # A fresh output directory prevents a failed re-run from publishing an older proof.
    try:
        directory = Path(tempfile.mkdtemp(prefix="legacy-body-census-", dir=Path(args.json_out).parent))
        proof, identity = {"available":False}, {"available":False}
        try:
            identity = json.loads((Path(args.plan).parent / "census-build.json").read_text())
            source = census_source(Path.cwd())
            if (os.environ["GITHUB_RUN_ATTEMPT"] != "1" or verdict["verdict"] != "pass" or any(identity.get(k) != v for k, v in source.items())
                or identity["plan_digest"] != plan["plan_digest"]
                or identity["archive_sha256"] != plan["identity"]["archive_sha256"]
                or identity["ci_run_id"] != os.environ["GITHUB_RUN_ID"]):
                raise ValueError("census audit identity mismatch")
            identity["ci_run_attempt"] = os.environ["GITHUB_RUN_ATTEMPT"]
            required = set(identity["required_test_ids"])
            proof = {"schema_version":1, "policy_version":1, **identity,
                     "tests":[{"id":c["id"][1], "executed":c["attempts"],
                               "failed":c["attempts"] - (c["outcome"] == "passed"), "skipped":0,
                               "binary_sha256":identity["binary_sha256"]}
                              for c in cases if c["id"][0] in identity["census_binaries"]
                              and c["id"][1] in required]}
        except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError):
            identity = {"available":False}
        for name, value in (("evidence", proof), ("identity", identity)):
            (directory / f"legacy_body_census-test-{name}.json").write_text(json.dumps(value, sort_keys=True) + "\n")
        if os.environ.get("GITHUB_OUTPUT"):
            with open(os.environ["GITHUB_OUTPUT"], "a") as output:
                output.write(f"census_evidence_dir={directory}\n")
    except (OSError, ValueError, TypeError):
        print("::warning::Census evidence unavailable; coverage remains false", file=sys.stderr)


def cmd_plan(args):
    if not (args.scope or "").strip():
        raise PlanError("plan identity needs scope")
    build = build_identity(args)
    universe, ignored = load_universe(args.universe)
    if args.only:
        universe, ignored = only_listed(universe, ignored, args.only)
    timings, invalid = load_timings(args.timings or [])
    if args.timing_table:
        _keep_slowest(timings, load_timing_table(args.timing_table))
    weights, timing = weights_for(universe, timings)
    timing["invalid_records"] = invalid
    phase = None
    if args.pr_scope:
        if args.only:
            raise PlanError("PR scope requires the unfiltered head universe")
        args.workers = pr_nextest.configured_count("ADK_CI_PR_WORKERS", args.workers, 1, 20)
        buckets, loads, phase = pr_nextest.phase_layout(_SELF, args, weights)
    else:
        buckets, loads = lpt(weights, args.workers)
    today = datetime.date.fromisoformat(args.today) if args.today else datetime.datetime.now(datetime.UTC).date()
    policy = load_policy(args.retry_policy, args.scope, today, universe, ignored)
    archives = [Path(path) for path in args.archive]
    for archive in archives:
        if not archive.is_file() or archive.stat().st_size == 0:
            raise PlanError(f"archive {archive} is missing or empty")
    if len({archive.parent for archive in archives}) != 1:
        raise PlanError("archives must share one directory")
    digests = [{"file": archive.name, "sha256": _sha256_file(archive)} for archive in archives]
    base = base_config(Path(args.base_config).read_text())
    out = Path(args.output)
    out.mkdir(parents=True, exist_ok=True)
    workers = []
    for index, tests in enumerate(buckets):
        text = worker_config(base, tests, policy, args.retry_mode)
        (out / f"worker-{index}.toml").write_bytes(text.encode())
        workers.append({"index": index, "tests": [list(t) for t in tests],
                        "expected_seconds": round(loads[index], 3),
                        "config_sha256": hashlib.sha256(text.encode()).hexdigest()})
    plan = {"kind": PLAN_KIND, "version": PLAN_VERSION,
            "identity": {"sha": args.sha, "archive_sha256": digests[0]["sha256"], "scope": args.scope,
                         "run_id": args.run_id, **build, **({"archives": digests} if len(digests) > 1 else {})},
            "universe_count": len(universe), "universe_digest": _digest(sorted(list(t) for t in universe)),
            "ignored": sorted(list(t) for t in ignored), "retry_policy": policy, "retry_mode": args.retry_mode,
            "timing": timing, "workers": workers}
    if phase:
        plan["pr_scope"] = phase
        pr_nextest.validate_layout(_SELF, plan)
        pr_nextest.write_matrix(plan, args.pr_scope)
    plan["plan_digest"] = _plan_digest(plan)
    (out / "plan.json").write_text(json.dumps(plan, indent=1, sort_keys=True) + "\n")
    try:
        (out / "census-build.json").write_text(json.dumps(census_build(args, plan), sort_keys=True) + "\n")
    except OSError:
        print("::warning::Census build identity unavailable", file=sys.stderr)
    print(f"planned {len(universe)} tests on {args.workers} workers "
          f"(timing {timing['mode']}, known {timing['known']}, fallback {timing['fallback']}, "
          f"retry mode {args.retry_mode}); "
          f"plan {plan['plan_digest'][:12]}")
    return 0


def retry_mode(plan):
    """Plans written before the mode existed ran under the policy."""
    return plan.get("retry_mode", "policy")


def load_plan(path):
    try:
        plan = json.loads(Path(path).read_text())
    except (OSError, ValueError) as exc:
        raise PlanError(f"cannot read plan {path}: {exc}") from exc
    if not isinstance(plan, dict) or plan.get("kind") != PLAN_KIND or plan.get("version") != PLAN_VERSION:
        raise PlanError(f"plan {path} is not a version {PLAN_VERSION} {PLAN_KIND}")
    if plan.get("plan_digest") != _plan_digest(plan):
        raise PlanError("plan digest does not match its content")
    if retry_mode(plan) not in RETRY_MODES:
        raise PlanError(f"plan retry_mode {plan['retry_mode']!r} is not one of {RETRY_MODES}")
    seen = set()
    for n, worker in enumerate(plan["workers"]):
        tests = {tuple(t) for t in worker["tests"]}
        if worker["index"] != n or not tests or len(tests) != len(worker["tests"]) or tests & seen:
            raise PlanError(f"plan worker {n} is empty, out of order or overlaps another worker")
        seen |= tests
    if len(seen) != plan["universe_count"] or _digest(sorted(list(t) for t in seen)) != plan["universe_digest"]:
        raise PlanError("plan workers do not cover the listed universe exactly")
    if "pr_scope" in plan:
        pr_nextest.validate_layout(_SELF, plan)
    return plan


def cmd_verify_archive(args):
    plan = load_plan(args.plan)
    ident = plan["identity"]
    if not 0 <= args.worker < len(plan["workers"]):
        raise PlanError(f"worker {args.worker} is not in the plan")
    problems = [f"{name} is set; retries and threads come only from the generated config"
                for name in FORBIDDEN_ENV if os.environ.get(name)]
    if args.sha != ident["sha"]:
        problems.append(f"checkout {args.sha} is not the planned {ident['sha']}")
    if args.run_id != ident["run_id"]:
        problems.append(f"run {args.run_id} is not the planned run {ident['run_id']}")
    archive_sha = _sha256_file(args.archive) if Path(args.archive).is_file() else None
    if archive_sha != ident["archive_sha256"]:
        problems.append("archive digest differs from the plan; rebuild through the build job, not here")
    for entry in ident.get("archives", [])[1:]:
        path = Path(args.archive).parent / entry["file"]
        if (_sha256_file(path) if path.is_file() else None) != entry["sha256"]:
            problems.append(f"archive {entry['file']} digest differs from the plan")
    config_sha = _sha256_file(args.config) if Path(args.config).is_file() else None
    if config_sha != plan["workers"][args.worker]["config_sha256"]:
        problems.append(f"config {args.config} is not the planned worker-{args.worker}.toml")
    if problems:
        for problem in problems:
            print(f"ERROR {problem}", file=sys.stderr)
        return 1
    record = Path(args.record)
    record.mkdir(parents=True, exist_ok=True)
    (record / "worker.json").write_text(json.dumps({
        "version": WORKER_VERSION, "worker": args.worker, "plan_digest": plan["plan_digest"],
        "sha": args.sha, "archive_sha256": archive_sha, "run_id": args.run_id,
        "run_attempt": args.run_attempt}, sort_keys=True) + "\n")
    print(f"worker {args.worker} preflight ok ({len(plan['workers'][args.worker]['tests'])} tests)")
    return 0


def classify(case, retry_children=None):
    """(outcome, attempts) for one nextest JUnit testcase."""
    if case.find("skipped") is not None:
        return "skipped", 0
    retries = len(_retry_children(case) if retry_children is None else retry_children)
    failed = case.find("failure") is not None or case.find("error") is not None
    return ("failed" if failed else "passed"), 1 + retries


def audit_worker(plan, index, wdir, policy_ids, run_attempts=None):
    """Problems, executed-case details and summary row for one planned worker."""
    problems, planned = [], {tuple(t) for t in plan["workers"][index]["tests"]}
    row = {"index": index, "planned": len(planned), "executed": 0, "exit_code": None, "seconds": 0.0,
           "total_attempt_seconds": 0.0}

    def bad(kind, detail, test_id=None):
        problems.append({"worker": index, "kind": kind, "detail": detail,
                         **({"id": _id_text(test_id)} if test_id else {})})

    if not wdir.is_dir():
        bad("missing-artifact", f"no artifact directory {wdir.name}")
        return problems, [], row
    try:
        meta = json.loads((wdir / "worker.json").read_text())
        if not isinstance(meta, dict):
            bad("bad-identity", f"worker.json is {type(meta).__name__}, expected an object")
            meta = None
    except (OSError, ValueError) as exc:
        bad("bad-identity", f"worker.json unreadable: {exc}")
        meta = None
    if run_attempts is not None:
        run_attempts[index] = None if meta is None else meta.get("run_attempt")
    if meta is not None:
        ident = plan["identity"]
        want = {"version": WORKER_VERSION, "worker": index, "plan_digest": plan["plan_digest"],
                "sha": ident["sha"], "archive_sha256": ident["archive_sha256"], "run_id": ident["run_id"]}
        for key, value in want.items():
            if meta.get(key) != value:
                bad("bad-identity", f"worker.json {key}={meta.get(key)!r}, planned {value!r}")
    try:
        row["exit_code"] = int((wdir / "exit-code").read_text().strip())
    except (OSError, ValueError) as exc:
        bad("missing-exit-code", f"exit-code unreadable: {exc}")
    if row["exit_code"] not in (None, 0):
        bad("nonzero-exit", f"nextest exited {row['exit_code']}")
    try:
        root = _junit_root(wdir / "junit.xml")
    except PlanError as exc:
        bad("missing-junit", str(exc))
        return problems, [], row
    executed, cases, all_once = set(), [], retry_mode(plan) == "all-once"
    for binary_id, case in _cases(root):
        test_id = (binary_id, case.get("name"))
        retry_children = _retry_children(case)
        outcome, attempts = classify(case, retry_children)
        if outcome == "skipped":
            bad("unexpected-skip", "testcase reported as skipped", test_id)
            continue
        if test_id in executed:
            bad("duplicate", "testcase reported twice", test_id)
            continue
        executed.add(test_id)
        seconds, total = case_seconds(case, retry_children)
        if total is None:
            bad("bad-time", "testcase or retry time is missing or invalid", test_id)
            seconds = total = 0.0
        row["seconds"] += seconds
        row["total_attempt_seconds"] += total
        cases.append({"worker": index, "id": test_id, "outcome": outcome, "attempts": attempts, "seconds": seconds,
                      "total_attempt_seconds": total})
        if outcome == "failed":
            bad("failed" if attempts == 1 else "retry-exhausted",
                f"failed after {attempts} attempt(s)", test_id)
        if attempts > 1 and not all_once and test_id not in policy_ids:
            bad("retry-not-allowed", f"{attempts} attempts but not in the retry policy", test_id)
        elif attempts > 2:
            bad("retry-over-limit", f"{attempts} attempts; at most one retry is allowed", test_id)
    row["executed"] = len(executed)
    if not executed:
        bad("zero-tests", "no testcase executed")
    for test_id in sorted(planned - executed):
        bad("missing", "planned but not executed", test_id)
    for test_id in sorted(executed - planned):
        bad("extra", "executed but not planned for this worker", test_id)
    row["seconds"] = round(row["seconds"], 3)
    row["total_attempt_seconds"] = round(row["total_attempt_seconds"], 3)
    return problems, cases, row


def audit(plan, results, census_cases=None, run_attempts=None):
    policy = {(e["binary_id"], e["test"]): e for e in plan["retry_policy"]}
    mode = retry_mode(plan)
    problems, rows, retry_pass, totals = [], [], [], {"planned": plan["universe_count"], "executed": 0,
                                                      "passed": 0, "failed": 0, "retry_pass": 0}
    planned_dirs = {f"worker-{w['index']}" for w in plan["workers"]}
    present = {p.name for p in results.glob("worker-*")} if results.is_dir() else set()
    for name in sorted(present - planned_dirs):
        problems.append({"worker": None, "kind": "unplanned-artifact", "detail": f"{name} is not in the plan"})
    for worker in plan["workers"]:
        found, cases, row = audit_worker(plan, worker["index"], results / f"worker-{worker['index']}",
                                         set(policy), run_attempts)
        problems += found
        if census_cases is not None:
            census_cases.extend(cases)
        rows.append(row)
        totals["executed"] += row["executed"]
        for case in cases:
            totals[case["outcome"]] += 1
            if case["outcome"] == "passed" and case["attempts"] == 2 and (mode == "all-once" or case["id"] in policy):
                entry = policy.get(case["id"], {"issue": None, "expires": None})
                retry_pass.append({"id": _id_text(case["id"]), "worker": worker["index"],
                                   "attempts": case["attempts"], "seconds": case["seconds"],
                                   "total_attempt_seconds": case["total_attempt_seconds"],
                                   "issue": entry["issue"], "expires": entry["expires"]})
    totals["retry_pass"] = len(retry_pass)
    if totals["executed"] == 0 and not any(p["kind"] == "zero-tests" for p in problems):
        problems.append({"worker": None, "kind": "zero-tests", "detail": "no testcase executed"})
    return {"version": VERDICT_VERSION, "verdict": "fail" if problems else "pass", "retry_mode": mode,
            "plan_digest": plan["plan_digest"], "identity": plan["identity"], "totals": totals,
            "workers": rows, "retry_pass": retry_pass, "problems": problems}


def render_summary(verdict, limit=50):
    t, ident = verdict["totals"], verdict["identity"]
    lines = [f"## nextest {ident['scope']}: {verdict['verdict'].upper()}", "",
             f"SHA `{ident['sha']}` · plan `{verdict['plan_digest'][:12]}` · "
             f"executed {t['executed']}/{t['planned']} · failed {t['failed']} · retry-pass {t['retry_pass']} · "
             f"retry mode {verdict['retry_mode']}", "",
             "| worker | planned | executed | exit | seconds | all attempts |", "|---|---|---|---|---|---|"]
    lines += [f"| {r['index']} | {r['planned']} | {r['executed']} | {r['exit_code']} | {r['seconds']} "
              f"| {r['total_attempt_seconds']} |"
              for r in verdict["workers"]]
    if verdict["retry_pass"]:
        lines += ["", "### FLAKY: passed only on retry", "", "| test | attempts | seconds | all attempts | issue | expires |",
                  "|---|---|---|---|---|---|"]
        lines += [f"| `{r['id']}` | {r['attempts']} | {r['seconds']} | {r['total_attempt_seconds']} "
                  f"| {r['issue'] or '-'} | {r['expires'] or '-'} |"
                  for r in verdict["retry_pass"]]
    if verdict["problems"]:
        lines += ["", f"### Problems ({len(verdict['problems'])})", ""]
        for p in verdict["problems"][:limit]:
            where = "-" if p["worker"] is None else p["worker"]
            lines.append(f"- worker {where} `{p['kind']}` {p.get('id', '')} {p['detail']}".rstrip())
        if len(verdict["problems"]) > limit:
            lines.append(f"- … {len(verdict['problems']) - limit} more in the verdict JSON")
    return "\n".join(lines) + "\n"


def cmd_audit(args):
    try:
        plan = load_plan(args.plan)
    except PlanError as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        return 1
    cases, run_attempts = [], {}
    verdict = audit(plan, Path(args.results), cases, run_attempts)
    Path(args.json_out).write_text(json.dumps(verdict, indent=1, sort_keys=True) + "\n")
    if args.pr_scope_out:
        if "pr_scope" not in plan:
            raise PlanError("PR audit requires a PR scope layout")
        pr_nextest.audit_observation(_SELF, args, plan, verdict, cases, run_attempts)
    census_artifact(args, plan, verdict, cases)
    summary = render_summary(verdict)
    Path(args.summary_out).write_text(summary)
    print(summary)
    if verdict["retry_pass"]:
        # One workflow warning annotation naming every FLAKY test; %0A is an escaped newline.
        names = "%0A".join(r["id"] for r in verdict["retry_pass"])
        print(f"::warning title=FLAKY tests passed only on retry ({len(verdict['retry_pass'])})::{names}")
    return 0 if verdict["verdict"] == "pass" else 1


def source_losses(path, legacy_binary):
    """Read binary-qualified source losses, presence and verified relocations."""
    platforms = PLATFORMS
    try:
        doc = json.loads(Path(path).read_text())
        if not isinstance(doc, dict):
            raise PlanError("source losses must be an object")
        source = doc.get("by_binary", doc)
        if not isinstance(source, dict):
            raise PlanError("binary-qualified source losses must be an object")
        legacy = legacy_binary if source is doc else None
        removed = {p: _test_ids(source["removed"][p], legacy) for p in platforms}
        new_ignored = {p: _test_ids(source["runnable_to_ignored"][p], legacy) for p in platforms}
        presence = source.get("present_tests")
        present = None
        if presence is not None:
            if source is doc:
                # Old reports may lack native presence or separately lack Linux presence.
                try:
                    present = {p: _test_ids(presence[p], legacy) for p in platforms if p != "linux"}
                except (KeyError, TypeError, PlanError):
                    pass
                if present is not None:
                    try:
                        present["linux"] = _test_ids(presence["linux"], legacy)
                    except (KeyError, TypeError, PlanError):
                        pass
            else:
                present = {p: _test_ids(presence[p]) for p in platforms}
        moves = doc.get("relocated", {})
        if not isinstance(moves, dict) or set(moves) - set(platforms):
            raise PlanError("invalid source relocation platforms")
        relocated = {p: {} for p in platforms}
        for platform, rows in moves.items():
            if not isinstance(rows, list):
                raise PlanError("expected a list of source relocations")
            destinations = set()
            for row in rows:
                if not isinstance(row, list) or len(row) != 2:
                    raise PlanError("expected a source and destination for each relocation")
                old, new = map(_test_id, row)
                if (old in relocated[platform] or new in destinations or old not in removed[platform]
                        or new in removed[platform] or present is None or new not in present.get(platform, ())):
                    raise PlanError(f"invalid {platform} source relocation: {old!r} -> {new!r}")
                relocated[platform][old] = new
                destinations.add(new)
    except (OSError, ValueError, KeyError, TypeError) as exc:
        raise PlanError(f"cannot read source losses {path}: {exc}") from exc
    return removed, new_ignored, present, relocated, doc


def project_ancestor(root, sources, run, ignored):
    from rust_test_sources import platform_tests

    if root is None:
        raise PlanError("ancestor comparison requires the ancestor source tree")
    try:
        ancestor, _, _ = platform_tests(root.resolve())
        base = _test_ids(sources["base_linux"])
        base_ignored = _test_ids(sources["base_linux_ignored"])
    except (OSError, ValueError, KeyError) as exc:
        raise PlanError(f"cannot project ancestor tests onto the comparison base: {exc}") from exc
    static_ids = ancestor["linux"][0] | base
    return (run - static_ids) | (base - base_ignored), (ignored - static_ids) | base_ignored


def cmd_base_diff(args):
    plan = load_plan(args.plan)
    # A digest only proves the plan is self-consistent; this run's rust_build must have written it.
    head = (plan["identity"]["sha"], plan["identity"]["run_id"])
    if head != (args.head_sha, args.head_run_id):
        raise PlanError(f"head plan is {head[0]} run {head[1]}, expected {args.head_sha} run {args.head_run_id}")
    justified = load_justifications(args.justifications)
    path = Path(args.baseline)
    if not path.is_file():
        print(f"ERROR no baseline plan; regenerate it at {args.comparison_base_sha}", file=sys.stderr)
        return 2
    base = load_plan(path)
    baseline_sha = args.baseline_sha or args.comparison_base_sha
    if base["identity"]["sha"] != baseline_sha or base["identity"]["scope"] != plan["identity"]["scope"]:
        print(f"ERROR baseline is {base['identity']['sha']} {base['identity']['scope']}, need "
              f"{baseline_sha} {plan['identity']['scope']}; regenerate it", file=sys.stderr)
        return 2
    if base["identity"]["build"] != plan["identity"]["build"]:
        print(f"ERROR baseline build {_canonical(base['identity']['build'])} differs from "
              f"{_canonical(plan['identity']['build'])} under the same scope; regenerate it", file=sys.stderr)
        return 2

    def sets(p):
        run = {tuple(t) for w in p["workers"] for t in w["tests"]}
        return run, {tuple(t) for t in p["ignored"]}

    run, ign = pr_nextest.base_diff_inventory(_SELF, args, plan, sets(plan))
    base_run, base_ign = sets(base)
    head_ids = run | ign
    removed, new_ignored, present_sources, relocated, sources = source_losses(
        args.source_removed, _single_binary(head_ids | base_run | base_ign))
    ancestor = baseline_sha != args.comparison_base_sha
    incomplete_base = ancestor and sources.get("base_missing_files")
    if ancestor and not incomplete_base:
        base_run, base_ign = project_ancestor(args.ancestor_root, sources, base_run, base_ign)
    base_ids = base_run | base_ign
    linux_moves = relocated["linux"]
    for old, new in linux_moves.items():
        if (old in head_ids or new not in head_ids or new in base_ids
                or (old not in base_ids and not incomplete_base)
                or (old in base_ids and (old in base_ign) != (new in ign))):
            raise PlanError(f"source relocation disagrees with compiled plans: {old!r} -> {new!r}")
    platform_lost = {}
    for platform in removed:
        # The ancestor plan cannot see tests the base added; those Linux losses come from sources.
        if platform == "linux" and not ancestor:
            continue
        for kind, ids in (("removed", removed[platform] - relocated[platform].keys()),
                          ("runnable->ignored", new_ignored[platform])):
            for test in ids:
                platform_lost.setdefault((_id_text(test), kind), []).append(platform)
    diff = {"comparison_base_sha": args.comparison_base_sha, "scope": plan["identity"]["scope"],
            "removed": sorted(_id_text(t) for t in base_ids - head_ids - linux_moves.keys()),
            "runnable_to_ignored": sorted(_id_text(t) for t in base_run & ign),
            "ignored_to_runnable": sorted(_id_text(t) for t in base_ign & run),
            "added": sorted(_id_text(t) for t in head_ids - base_ids - set(linux_moves.values())),
            "platform_losses": {f"{t} | {kind}": p for (t, kind), p in sorted(platform_lost.items())}}
    if any(relocated.values()):
        diff["relocated"] = {p: [[old, new] for old, new in sorted(moves.items())]
                             for p, moves in relocated.items()}
    if ancestor:
        diff["baseline_sha"] = baseline_sha
    losses = {key: set(platforms) for key, platforms in platform_lost.items()}
    for kind, field in (("removed", "removed"), ("runnable->ignored", "runnable_to_ignored")):
        for test in diff[field]:
            losses.setdefault((test, kind), set()).add("linux")
    missing, stale, landed, carried = judge_justifications(
        justified, losses, removed, present_sources, base_ids, head_ids)
    diff["unjustified"] = sorted(f"{t} | {kind}" for t, kind in missing)
    diff["stale_justifications"] = sorted(map(row_text, stale))
    diff["landed_justifications"] = sorted(map(row_text, landed))
    diff["platform_justifications"] = sorted(map(row_text, carried))
    Path(args.json_out).write_text(json.dumps(diff, indent=1, sort_keys=True) + "\n")
    print(f"removed {len(diff['removed'])} · runnable->ignored {len(diff['runnable_to_ignored'])} · "
          f"platform losses {len(platform_lost)} · ignored->runnable {len(diff['ignored_to_runnable'])} · "
          f"added {len(diff['added'])} · justified {len(losses) - len(diff['unjustified'])}")
    for row in diff["unjustified"]:
        print(f"ERROR lost without a justification row: {row}", file=sys.stderr)
    warn_stale(justified, stale, landed, args.comparison_base_sha,
               stream=sys.stderr, summary=os.environ.get("GITHUB_STEP_SUMMARY"))
    return 1 if missing else 0


# The plan and JUnit readers that nextest_required reuses.
_SELF = argparse.Namespace(load_plan=load_plan, PlanError=PlanError, _junit_root=_junit_root, _cases=_cases,
                           classify=classify, lpt=lpt, audit_worker=audit_worker, load_universe=load_universe,
                           _sha256_file=_sha256_file)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="command", required=True)
    p = sub.add_parser("plan")
    p.add_argument("--universe", required=True)
    p.add_argument("--archive", action="append", required=True, help="root archive first (repeatable)")
    p.add_argument("--workers", type=int, required=True)
    p.add_argument("--sha", required=True)
    p.add_argument("--scope")
    p.add_argument("--run-id", default=os.environ.get("GITHUB_RUN_ID", "local"))
    p.add_argument("--rust-version")
    p.add_argument("--nextest-version")
    p.add_argument("--target", help="target triple the archive was built for")
    p.add_argument("--features", default="default", help="comma-separated cargo features of the build")
    p.add_argument("--cargo-profile", default="test")
    p.add_argument("--nextest-profile", default="ci")
    p.add_argument("--build-option", action="append", help="KEY=VALUE build env such as RUSTFLAGS= (repeatable)")
    p.add_argument("--timings", action="append", help="nextest JUnit from an earlier run (repeatable)")
    p.add_argument("--timing-table", help="nextest-timings.sh JSON of validated JUnit times")
    p.add_argument("--base-config", default=".config/nextest.toml")
    p.add_argument("--retry-policy", default="scripts/ci/nextest-retry-policy.toml")
    p.add_argument("--retry-mode", choices=RETRY_MODES, default="policy",
                   help="policy: retry only the policy entries; all-once: retry every test once (FLAKY passes)")
    p.add_argument("--today", help="YYYY-MM-DD for policy expiry (default: UTC today)")
    p.add_argument("--only", help="pg_test_classifier.py JSON; plan only the tests it names under non_pg")
    p.add_argument("--pr-scope", metavar="GITHUB_OUTPUT", help="plan PR scope and write job matrices")
    p.add_argument("--output", required=True)
    v = sub.add_parser("verify-archive")
    v.add_argument("--plan", required=True)
    v.add_argument("--worker", type=int, required=True)
    v.add_argument("--archive", required=True, help="root archive; the plan's other archives sit beside it")
    v.add_argument("--config", required=True)
    v.add_argument("--sha", required=True)
    v.add_argument("--run-id", default=os.environ.get("GITHUB_RUN_ID", "local"))
    v.add_argument("--run-attempt", default=os.environ.get("GITHUB_RUN_ATTEMPT", "1"))
    v.add_argument("--record", required=True)
    a = sub.add_parser("audit")
    a.add_argument("--plan", required=True)
    a.add_argument("--results", required=True, help="directory holding worker-<i>/{worker.json,exit-code,junit.xml}")
    a.add_argument("--json-out", required=True)
    a.add_argument("--summary-out", required=True)
    a.add_argument("--pr-scope-out")
    a.add_argument("--pr-scope-result")
    a.add_argument("--pr-full-result")
    t = sub.add_parser("timing-table")
    t.add_argument("--output", required=True)
    t.add_argument("reports", nargs="+")
    b = sub.add_parser("base-diff")
    b.add_argument("--plan", required=True)
    b.add_argument("--baseline", required=True)
    b.add_argument("--head-universe", help="unfiltered discovery JSON for the PR head")
    b.add_argument("--comparison-base-sha", required=True)
    b.add_argument("--baseline-sha", help="SHA the baseline plan must carry (default: the comparison base)")
    b.add_argument("--ancestor-root", type=Path, help="checkout of the ancestor baseline")
    b.add_argument("--head-sha", required=True, help="SHA the head plan must have been planned for")
    b.add_argument("--head-run-id", required=True, help="run whose rust_build must have written the head plan")
    b.add_argument("--justifications", required=True, help="scripts/ci/test-removal-justifications.txt")
    b.add_argument("--source-removed", required=True, help="rust_test_sources.py removed JSON")
    b.add_argument("--json-out", required=True)
    delegated = nextest_required.register(sub) | pr_nextest.register(sub) | nextest_archives.register(sub)
    args = parser.parse_args(argv)
    handler = {"plan": cmd_plan, "verify-archive": cmd_verify_archive,
               "audit": cmd_audit, "base-diff": cmd_base_diff,
               "timing-table": cmd_timing_table}.get(args.command)
    try:
        return handler(args) if handler else delegated[args.command](_SELF, args)
    except PlanError as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
