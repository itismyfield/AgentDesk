"""Build, list and run one nextest archive per Cargo call.

The root package and its member crates stay in one Cargo call, as before. Each upper test package
(`crates/adk-upper-*`) is archived by a Cargo call of its own: its dev-dependency on the root's
test-support feature then never unifies into the root lib-test build. The memory sampler records
one phase per archive when requested.

  archive     build and list every archive; write the merged list, the archive arguments for `plan`
              and one evidence row per Cargo call
  run-worker  run one worker config against every archive its plan names; one exit code, one JUnit
  cold-evidence  judge a cold build from each archive row's Cargo process-tree HWM (#8588)
"""

import datetime
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import xml.etree.ElementTree as ET

from nextest_removal import PlanError

ROOT_STEM = "lib-tests"
UPPER_MANIFESTS = "crates/adk-upper-*/Cargo.toml"
JUNIT_COUNTS = ("tests", "failures", "errors", "skipped")
COLD_ENV = "ADK_CI_COLD_BUILD"
PUSH_WORKFLOW = "ci-main-build.yml"
PUSH_REUSE_SECONDS = 600
HWM_LIMIT_BYTES = 10 * 1024 ** 3
SCCACHE_NAMES = ("sccache", "sccache.exe")
SCCACHE_STATS_TIMEOUT_SECONDS = 15
COMPILING_LINE = re.compile(rb"^(?:\x1b\[[0-9;]*m)*\s*Compiling(?:\x1b\[[0-9;]*m)*\s")


def archive_groups(root):
    """(archive stem, Cargo package selection); the root archive comes first."""
    uppers = sorted(tomllib.loads(path.read_text("utf-8"))["package"]["name"] for path in root.glob(UPPER_MANIFESTS))
    groups = [(ROOT_STEM, ["--workspace", *(arg for name in uppers for arg in ("--exclude", name))])]
    return groups + [(f"{ROOT_STEM}-{name}", ["-p", name]) for name in uppers]


def plan_archives(identity):
    """The archive files a plan names; plans of one archive carry only its digest."""
    return identity.get("archives") or [{"file": f"{ROOT_STEM}.tar.zst", "sha256": identity["archive_sha256"]}]


def _memory_phase(phase):
    if phase:
        subprocess.run(["bash", "scripts/ci/runner-memory.sh", "begin", phase], check=False)


def build_context():
    """Runner, jobs, profile and compiler-cache bypass the archive Cargo calls inherit."""
    env = os.environ
    target = Path(env.get("CARGO_TARGET_DIR") or Path.cwd() / "target")
    return {"cold": env.get(COLD_ENV) == "1", "runner_environment": env.get("RUNNER_ENVIRONMENT"),
            "runner_name": env.get("RUNNER_NAME"), "jobs": env.get("CARGO_BUILD_JOBS"),
            "profile": {key: env.get(key) for key in ("CARGO_PROFILE_DEV_DEBUG", "CARGO_PROFILE_TEST_DEBUG")},
            "target_dir": str(target), "target_dir_isolated": bool(env.get("CARGO_TARGET_DIR")),
            "target_dir_empty": not target.is_dir() or not any(target.iterdir()),
            "rustc_wrapper": env.get("RUSTC_WRAPPER", ""),
            "rustc_workspace_wrapper": env.get("RUSTC_WORKSPACE_WRAPPER", "")}


def cold_bypass_errors(context):
    """Why a cold measurement could reuse earlier compilation; empty when it cannot."""
    checks = {"target_dir_not_isolated": context["target_dir_isolated"], "target_dir_not_empty": context["target_dir_empty"],
              "rustc_wrapper_set": not context["rustc_wrapper"],
              "rustc_workspace_wrapper_set": not context["rustc_workspace_wrapper"]}
    return [error for error, passed in checks.items() if not passed]


def _sccache_wrapper(context):
    for key in ("rustc_wrapper", "rustc_workspace_wrapper"):
        value = (context.get(key) or "").strip()
        if value and Path(value.replace("\\", "/")).name.lower() in SCCACHE_NAMES:
            return value
    return None


def _sccache_mode(env, *snapshots):
    if env.get("SCCACHE_GHA_ENABLED", "").strip().lower() not in ("", "0", "false", "no"):
        rw_mode = env.get("SCCACHE_GHA_RW_MODE", "").strip()
        if rw_mode:
            return rw_mode
    for snapshot in snapshots:
        if snapshot and snapshot.get("effective_cache_mode"):
            return snapshot["effective_cache_mode"]
    return None


def _sccache_counts(stats, field):
    bucket = stats.get(field)
    counts = bucket.get("counts") if isinstance(bucket, dict) else None
    if not isinstance(counts, dict):
        return None
    parsed = {}
    for language, value in counts.items():
        if not isinstance(language, str) or isinstance(value, bool) or not isinstance(value, int) or value < 0:
            return None
        parsed[language] = value
    return parsed


def _sccache_snapshot(wrapper):
    try:
        result = subprocess.run([wrapper, "--show-stats", "--stats-format", "json"], capture_output=True,
                                text=True, timeout=SCCACHE_STATS_TIMEOUT_SECONDS, check=False)
        payload = json.loads(result.stdout) if result.returncode == 0 else None
    except (OSError, subprocess.SubprocessError, ValueError):
        return None
    stats = payload.get("stats") if isinstance(payload, dict) else None
    if not isinstance(stats, dict):
        return None
    hits, misses = _sccache_counts(stats, "cache_hits"), _sccache_counts(stats, "cache_misses")
    requests = stats.get("compile_requests")
    if hits is None or misses is None or (
        requests is not None and (isinstance(requests, bool) or not isinstance(requests, int) or requests < 0)
    ):
        return None
    effective = payload.get("effective_cache_mode")
    effective = effective.strip() if isinstance(effective, str) and effective.strip() else None
    return {"hits": hits, "misses": misses, "compile_requests": requests, "effective_cache_mode": effective}


def _sccache_row(active, status, reason, cache_mode, hits=None, misses=None, hit_rate=None):
    return {"active": active, "status": status, "reason": reason, "cache_mode": cache_mode,
            "hits": hits, "misses": misses, "hit_rate": hit_rate}


def _sccache_evidence(wrapper, env, before, after):
    if not wrapper:
        return _sccache_row(False, "unavailable", "inactive", None)
    cache_mode = _sccache_mode(env, after, before)
    if before is None or after is None:
        return _sccache_row(True, "unavailable", "query_failed", cache_mode)
    if (any(after["hits"].get(lang, 0) < count for lang, count in before["hits"].items())
            or any(after["misses"].get(lang, 0) < count for lang, count in before["misses"].items())
            or (before["compile_requests"] is not None and after["compile_requests"] is not None
                and after["compile_requests"] < before["compile_requests"])):
        return _sccache_row(True, "unavailable", "counter_reset", cache_mode)
    hits = sum(after["hits"].values()) - sum(before["hits"].values())
    misses = sum(after["misses"].values()) - sum(before["misses"].values())
    total = hits + misses
    return _sccache_row(True, "measured", None, cache_mode, hits, misses,
                        round(hits / total, 4) if total else None)


def merge_list(ci, merged, listing):
    if merged is None:
        return listing
    suites = merged["rust-suites"]
    for key, suite in listing["rust-suites"].items():
        if key in suites:
            raise ci.PlanError(f"binary {key!r} is in more than one archive")
        suites[key] = suite
    merged["test-count"] = merged.get("test-count", 0) + listing.get("test-count", 0)
    return merged


def _cold_cargo(argv):
    """Exit code, compiled-crate count and the largest HWM in the Cargo process tree, from wait4."""
    cargo = subprocess.Popen(argv, stderr=subprocess.PIPE)
    compiled = 0
    for line in cargo.stderr:
        sys.stderr.buffer.write(line)
        sys.stderr.buffer.flush()
        compiled += bool(COMPILING_LINE.match(line))
    cargo.stderr.close()
    _, status, usage = os.wait4(cargo.pid, 0)
    cargo.returncode = os.waitstatus_to_exitcode(status)
    return {"exit_code": cargo.returncode, "compiled_crates": compiled, "hwm_bytes": usage.ru_maxrss * 1024}


def base_identity(ci, plan_path, rid, sha, head):
    base = ci.load_plan(plan_path)
    identity = base["identity"]
    if ("pr_scope" in base or identity["sha"] != sha or identity["run_id"] != str(rid)
            or any(identity[k] != head[k] for k in ("scope", "rust", "nextest", "build"))):
        raise PlanError("CI Main plan does not match the base run or build")
    return identity


def push_runs(repo, sha, timeout):
    endpoint = f"repos/{repo}/actions/workflows/{PUSH_WORKFLOW}/runs?branch=main&head_sha={sha}&per_page=20"
    for run in json.loads(subprocess.check_output(["gh", "api", endpoint], timeout=timeout))["workflow_runs"]:
        rid = run["id"]
        if (run["event"] == "push" and run["head_branch"] == "main"
                and run["path"] == f".github/workflows/{PUSH_WORKFLOW}" and run["head_sha"] == sha
                and (run["repository"] or {}).get("full_name") == repo
                and (run["head_repository"] or {}).get("full_name") == repo and type(rid) is int and rid > 0):
            yield run


def remaining(deadline, limit):
    seconds = deadline - time.monotonic()
    if seconds <= 0:
        raise PlanError("CI Main Build reuse deadline reached")
    return min(seconds, limit)


def successful_pushes(repo, sha, deadline):
    attempted = set()
    while True:
        pending = False
        for run in push_runs(repo, sha, remaining(deadline, 30)):
            if run["status"] in ("queued", "in_progress", "requested", "waiting", "pending"):
                pending = True
            elif run["status"] == "completed" and run["conclusion"] == "success" and run["id"] not in attempted:
                attempted.add(run["id"])
                yield run["id"]
        if not pending:
            return
        time.sleep(remaining(deadline, 10))


def download(repo, sha, temp):
    deadline = time.monotonic() + PUSH_REUSE_SECONDS
    for rid in successful_pushes(repo, sha, deadline):
        folder = temp / str(rid)
        if subprocess.run(["gh", "run", "download", str(rid), "--repo", repo, "--name", "nextest-plan",
                           "--dir", str(folder)], timeout=remaining(deadline, 90)).returncode == 0:
            return rid, folder / "plan/plan.json"
    raise PlanError(f"no downloadable CI Main nextest-plan for base {sha}")


def verified_archives(ci, plan_path, identity):
    archives = plan_archives(identity)
    if (archives[0] != {"file": "lib-tests.tar.zst", "sha256": identity["archive_sha256"]}
            or len({a["file"] for a in archives}) != len(archives)):
        raise PlanError("unexpected base archive list")
    for archive in archives:
        if (not re.fullmatch(r"lib-tests(?:-[\w.-]+)?\.tar\.zst", archive["file"])
                or ci._sha256_file(plan_path.parent.parent / archive["file"]) != archive["sha256"]):
            raise PlanError("base archive digest or name mismatch")
    return archives


def _reuse_push(ci, sha, out, groups, context):
    env = os.environ
    repo = env.get("GITHUB_REPOSITORY")
    if (context["cold"] or not repo or env.get("GITHUB_EVENT_NAME") != "workflow_dispatch"
            or env.get("GITHUB_WORKFLOW_REF") != f"{repo}/.github/workflows/ci-main.yml@refs/heads/main"
            or env.get("GITHUB_REF") != "refs/heads/main" or env.get("GITHUB_RUN_ATTEMPT") != "1"
            or env.get("GITHUB_JOB") != "rust_build" or not sha or env.get("GITHUB_SHA") != sha):
        return None
    try:
        with tempfile.TemporaryDirectory(dir=out.parent) as directory:
            rid, path = download(repo, sha, Path(directory))
            head = {"scope": "linux-lib",
                    "rust": subprocess.check_output(["rustc", "--version"], text=True).split()[1],
                    "nextest": subprocess.check_output(["cargo-nextest", "nextest", "--version"], text=True).split()[1],
                    "build": {"target": "x86_64-unknown-linux-gnu", "features": ["default"], "cargo_profile": "test",
                              "nextest_profile": "ci", "options": sorted(f"{k}={v}" for k, v in context["profile"].items())}}
            identity = base_identity(ci, path, rid, sha, head)
            archives = verified_archives(ci, path, identity)
            if [a["file"] for a in archives] != [f"{stem}.tar.zst" for stem, _ in groups]:
                raise ci.PlanError("push archive set differs from the workspace")
            for entry in archives:
                (path.parent.parent / entry["file"]).replace(out / entry["file"])
            print(f"Reusing test archives from CI Main Build {rid}")
            return rid
    except (OSError, ValueError, KeyError, IndexError, TypeError, AttributeError, subprocess.SubprocessError) as exc:
        print(f"Building test archives locally ({type(exc).__name__})")
        return None


def cmd_archive(ci, args):
    out = Path(args.output).resolve()
    out.mkdir(parents=True, exist_ok=True)
    root = Path.cwd()
    sha = subprocess.run(["git", "rev-parse", "HEAD"], capture_output=True, text=True).stdout.strip()
    list_env = dict(os.environ)
    if os.environ.get("RUNNER_ENVIRONMENT") == "self-hosted":
        list_env["ADK_CARGO_SLOT_HELD"] = "1"
    merged, evidence, archive_args, code = None, [], [], 0
    context = build_context()
    errors = cold_bypass_errors(context) if context["cold"] else []
    if errors:
        # A warm cache would understate the peak; record the refusal instead of a measurement.
        evidence.append({"sha": sha, "archive": None, "build": context, "errors": errors, "exit_code": 2})
        (out / "archives.json").write_text(json.dumps(evidence, indent=1, sort_keys=True) + "\n")
        return 2
    groups = archive_groups(root)
    reused = _reuse_push(ci, sha, out, groups, context)
    sccache_bin = _sccache_wrapper(context)
    for stem, selection in groups:
        archive = out / f"{stem}.tar.zst"
        if reused:
            row = {"sha": sha, "archive": archive.name, "reused_run_id": reused, "exit_code": 0}
        else:
            argv = ["cargo", "nextest", "archive", "--lib", *selection, "--archive-file", str(archive)]
            before = _sccache_snapshot(sccache_bin) if sccache_bin else None
            _memory_phase(args.memory_phase and f"{args.memory_phase} / {stem}")
            started, started_at = time.monotonic(), _now()
            tree = _cold_cargo(argv) if context["cold"] else {"exit_code": subprocess.run(argv).returncode}
            code = tree["exit_code"]
            elapsed, finished_at = round(time.monotonic() - started, 1), _now()
            after = _sccache_snapshot(sccache_bin) if sccache_bin and before is not None else None
            row = {"sha": sha, "archive": archive.name, "build": context, "cargo_args": argv[1:], **tree,
                   "elapsed_seconds": elapsed, "build_started_at": started_at, "build_finished_at": finished_at,
                   "sccache": _sccache_evidence(sccache_bin, os.environ, before, after)}
        evidence.append(row)
        if code:
            break
        listing_argv = ["cargo", "nextest", "list", "--archive-file", str(archive),
                        "--workspace-remap", args.workspace_remap]
        if args.extract_to:
            extract = Path(args.extract_to) / stem
            extract.mkdir(parents=True, exist_ok=True)
            listing_argv += ["--extract-to", str(extract), "--extract-overwrite"]
        listing = json.loads(subprocess.run(listing_argv + ["--ignore-default-filter", "--message-format", "json"],
                                            env=list_env, stdout=subprocess.PIPE, text=True, check=True).stdout)
        if context["cold"]:
            row["archive_sha256"] = ci._sha256_file(archive)
            row["binaries"] = [{"binary_id": suite["binary-id"], "kind": suite.get("kind"),
                                "sha256": ci._sha256_file(path) if args.extract_to and path and Path(path).is_file() else None}
                               for suite in listing["rust-suites"].values() for path in [suite.get("binary-path")]]
        merged = merge_list(ci, merged, listing)
        archive_args += ["--archive", str(archive)]
    _memory_phase(args.memory_phase)
    (out / "archives.json").write_text(json.dumps(evidence, indent=1, sort_keys=True) + "\n")
    if code:
        return code
    with (out / "universe.json").open("w") as universe:
        json.dump(merged, universe)
        universe.write("\n")
    (out / "archive-args").write_text(
        "".join(f"{arg}\n" for arg in archive_args), encoding="utf-8", newline="\n"
    )
    return 0


def _take_junit(extract, record, stem):
    """Move this archive's report aside so the next archive's run cannot be read for it."""
    workspace = Path(os.environ.get("GITHUB_WORKSPACE", ".")) / "target"
    for base in (extract, workspace):
        found = sorted(base.glob("**/nextest/ci/junit.xml")) if base.is_dir() else []
        if found:
            target = record / f"junit-{stem}.xml"
            shutil.move(found[0], target)
            return target
    return None


def iter_junit_cases(path, child_tags, error_type):
    try:
        with open(path, "rb") as source:
            parents = []
            case = root_tag = None
            for event, element in ET.iterparse(source, events=("start", "end")):
                if event == "start":
                    if not parents:
                        root_tag = element.tag
                    if (len(parents) == 2 and root_tag == "testsuites"
                            and parents[-1].tag == "testsuite" and element.tag == "testcase"):
                        case = element
                    parents.append(element)
                    continue

                parents.pop()
                if not parents:
                    continue
                parent = parents[-1]
                if element is case:
                    yield parent.get("name"), element
                    case = None
                elif parent is case and element.tag in child_tags:
                    continue
                parent.remove(element)
                element.clear()
        if root_tag != "testsuites":
            raise error_type(f"JUnit {path} root is <{root_tag}>, expected <testsuites>")
    except (OSError, ET.ParseError) as exc:
        raise error_type(f"cannot parse JUnit {path}: {exc}") from exc


def _stage_junit(path, staged, *, keep_root_children=False):
    with open(path, "rb") as source:
        events = ET.iterparse(source, events=("start", "end"))
        _, root = next(events)
        depth = 1
        completed_child = None
        for event, element in events:
            if completed_child is not None:
                if keep_root_children or completed_child.tag == "testsuite":
                    ET.ElementTree(completed_child).write(staged, encoding="utf-8")
                root.remove(completed_child)
                completed_child = None
            if event == "start":
                depth += 1
            else:
                if depth == 2:
                    completed_child = element
                depth -= 1
    return root


def merge_junit(paths, output):
    paths = iter(paths)
    output = Path(output)
    with tempfile.TemporaryFile() as staged:
        root = _stage_junit(next(paths), staged, keep_root_children=True)
        for path in paths:
            counts = _stage_junit(path, staged).attrib
            for key in JUNIT_COUNTS:
                if key in root.attrib or key in counts:
                    root.set(key, str(int(root.get(key, 0)) + int(counts.get(key, 0))))

        opening, closing = ET.tostring(root, encoding="utf-8", xml_declaration=True,
                                      short_empty_elements=False).rsplit(b"</", 1)
        staged.seek(0)
        with tempfile.TemporaryDirectory(dir=output.parent) as directory:
            merged = Path(directory) / output.name
            with merged.open("wb") as report:
                report.write(opening)
                shutil.copyfileobj(staged, report, length=64 * 1024)
                report.write(b"</" + closing)
            merged.replace(output)


def cmd_run_worker(ci, args):
    plan_path = Path(args.plan)
    archives = plan_archives(ci.load_plan(plan_path)["identity"])
    record, code, reports = Path(args.record), 0, []
    record.mkdir(parents=True, exist_ok=True)
    # One archive keeps the old guard; with several, a worker may have no test in one of them and
    # the audit, not nextest, proves every planned test ran.
    no_tests = "fail" if len(archives) == 1 else "pass"
    # Archive replay doesn't compile, and the Cargo shim's slot marker would leak into the tests.
    nextest = (["cargo-nextest", "nextest"] if os.environ.get("RUNNER_ENVIRONMENT") == "self-hosted"
               else ["cargo", "nextest"])
    for entry in archives:
        stem = entry["file"].removesuffix(".tar.zst")
        extract = Path(args.extract_to) / stem
        extract.mkdir(parents=True, exist_ok=True)
        print(f"Running cargo nextest run --archive-file {entry['file']} with the verified worker config", flush=True)
        result = subprocess.run([*nextest, "run", "--archive-file", str(plan_path.parent.parent / entry["file"]),
                                 "--workspace-remap", args.workspace_remap, "--extract-to", str(extract),
                                 "--extract-overwrite", "--config-file", args.config, "--profile", "ci",
                                 "--no-tests", no_tests]).returncode
        report = _take_junit(extract, record, stem)
        if result and code in (0, 100):
            code = 1 if result == 100 and not report else result
        if report:
            reports.append(report)
    (record / "exit-code").write_text(f"{code}\n")
    if reports:
        merge_junit(reports, record / "junit.xml")
    return code


def _now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def _gib(value):
    return "unavailable" if value is None else f"{value / 1073741824:.2f} GiB"


def cmd_cold_evidence(ci, args):
    """One verdict per run: every archive built and each archive row carries its process-tree HWM."""
    archives_path = Path(args.archives)
    rows = json.loads(archives_path.read_text()) if archives_path.is_file() else []
    failures = [error for row in rows for error in row.get("errors", [])]
    built = {row.get("archive"): row for row in rows}
    archives = []
    for stem, _ in archive_groups(Path.cwd()):
        row = built.get(f"{stem}.tar.zst")
        hwm = row and row.get("hwm_bytes")
        if row is None:
            failures.append(f"archive_evidence_missing:{stem}")
        elif row["exit_code"]:
            failures.append(f"build_failed:{stem}")
        elif hwm is None:
            failures.append(f"hwm_evidence_missing:{stem}")
        archives.append({"archive": stem, "exit_code": row and row["exit_code"], "hwm_bytes": hwm,
                         "reused": bool(row) and row.get("compiled_crates") == 0,
                         "under_limit": None if hwm is None else hwm < HWM_LIMIT_BYTES})
    first = rows[0] if rows else {}
    verdict = {"status": "failed" if failures else "measured", "failures": failures, "sha": first.get("sha"),
               "build": first.get("build"), "limit_bytes": HWM_LIMIT_BYTES, "archives": archives}
    output = Path(args.output)
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(verdict, indent=1, sort_keys=True) + "\n")
    lines = [f"### Cold lib-test build: {verdict['status']}", ""] + [
        f"- {a['archive']}: reused (no compile)" if a["reused"] else
        f"- {a['archive']}: largest process HWM {_gib(a['hwm_bytes'])}" for a in archives
    ] + [f"- failure: {failure}" for failure in failures]
    print("\n".join(lines), flush=True)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            summary.write("\n".join(lines) + "\n")
    return 1 if failures else 0


def register(sub):
    archive = sub.add_parser("archive")
    archive.add_argument("--output", required=True, help="directory for the archives, universe.json and archive-args")
    archive.add_argument("--workspace-remap", required=True)
    archive.add_argument("--extract-to", help="keep each archive's binaries under <dir>/<archive stem>")
    archive.add_argument("--memory-phase", help="runner-memory step to split per Cargo call")
    run = sub.add_parser("run-worker")
    run.add_argument("--plan", required=True, help="plan/plan.json; the archives sit beside plan/")
    run.add_argument("--config", required=True)
    run.add_argument("--record", required=True)
    run.add_argument("--extract-to", required=True)
    run.add_argument("--workspace-remap", default=os.environ.get("GITHUB_WORKSPACE", "."))
    cold = sub.add_parser("cold-evidence")
    cold.add_argument("--archives", required=True, help="archives.json written by archive")
    cold.add_argument("--output", required=True)
    return {"archive": cmd_archive, "run-worker": cmd_run_worker, "cold-evidence": cmd_cold_evidence}
