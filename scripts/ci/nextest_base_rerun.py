import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

from nextest_archives import plan_archives
from nextest_removal import PlanError


RECEIPT = "base-failed-tests.json"
PUSH_WORKFLOW = "ci-main-build.yml"
PUSH_REUSE_SECONDS = 600


def failed_ids(problems, cases, row):
    if row["exit_code"] == 100 and all(p["kind"] in ("nonzero-exit", "failed", "retry-exhausted") for p in problems):
        return {case["id"] for case in cases if case["outcome"] == "failed"}
    return set()


def reproduced(report, read_cases, wanted, code):
    cases = list(read_cases(report))
    if (len(cases) != len(wanted) or {c[0] for c in cases} != wanted
            or any(outcome not in ("passed", "failed") or attempts != 1 or total is None
                   for _, outcome, attempts, _, total in cases)):
        raise PlanError("base JUnit did not execute exactly the failed IDs once")
    failures = sorted(list(test) for test, outcome, *_ in cases if outcome == "failed")
    if type(code) is not int or code != (100 if failures else 0):
        raise PlanError("base exit code does not match its JUnit")
    return failures


def base_identity(ci, plan_path, rid, sha, head, wanted):
    base = ci.load_plan(plan_path)
    identity = base["identity"]
    if ("pr_scope" in base or identity["sha"] != sha or identity["run_id"] != str(rid)
            or any(identity[k] != head[k] for k in ("scope", "rust", "nextest", "build"))
            or not wanted <= {tuple(t) for w in base["workers"] for t in w["tests"]}):
        raise PlanError("CI Main plan does not match the base run, build or failed IDs")
    return identity


def adjudicate(ci, head, base_sha, wdir, meta, problems, cases, row):
    wanted = failed_ids(problems, cases, row)
    path = wdir / RECEIPT
    if not wanted or not path.exists():
        return
    try:
        proof = json.loads(path.read_text())
        if (not re.fullmatch("[0-9a-f]{40}", base_sha) or proof["base_sha"] != base_sha
                or proof["head_worker"] != meta or type(proof["base_run_id"]) is not int or proof["base_run_id"] <= 0):
            raise PlanError("base replay identity mismatch")
        base_identity(ci, wdir / "base-plan.json", proof["base_run_id"], base_sha, head, wanted)
        failed = reproduced(wdir / "base-junit.xml", ci._reported_cases, wanted, proof["exit_code"])
        if proof["tests"] != failed:
            raise PlanError("base failure list does not match replay JUnit")
    except (KeyError, TypeError, OSError, ValueError) as exc:
        problems.append({"worker": row["index"], "kind": "bad-base-evidence", "detail": str(exc)})
        return
    row["base_rerun"] = {"base_sha": base_sha, "base_run_id": proof["base_run_id"], "tests": failed}
    if len(failed) == len(wanted):
        problems.clear()


def summary(rows):
    return [f"- Base failure (worker {row['index']}): `{' '.join(test)}` · base `{base['base_sha']}` · CI Main run {base['base_run_id']}"
            for row in rows if (base := row.get("base_rerun")) for test in base["tests"]]


def workflow_runs(repo, sha, workflow, timeout=30):
    endpoint = f"repos/{repo}/actions/workflows/{workflow}/runs?branch=main&head_sha={sha}&per_page=20"
    for run in json.loads(subprocess.check_output(["gh", "api", endpoint], timeout=timeout))["workflow_runs"]:
        rid = run["id"]
        if (run["event"] in ("push", "workflow_dispatch") and run["head_branch"] == "main"
                and run["path"] == f".github/workflows/{workflow}" and run["head_sha"] == sha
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
        for run in workflow_runs(repo, sha, PUSH_WORKFLOW, remaining(deadline, 30)):
            if run["event"] != "push":
                continue
            if run["status"] in ("queued", "in_progress", "requested", "waiting", "pending"):
                pending = True
            elif run["status"] == "completed" and run["conclusion"] == "success" and run["id"] not in attempted:
                attempted.add(run["id"])
                yield run["id"]
        if not pending:
            return
        time.sleep(remaining(deadline, 10))


def download(repo, sha, temp, *, push_only=False):
    if push_only:
        deadline = time.monotonic() + PUSH_REUSE_SECONDS
        ids = successful_pushes(repo, sha, deadline)
    else:
        ids = (run["id"] for workflow in (PUSH_WORKFLOW, "ci-main.yml") for run in workflow_runs(repo, sha, workflow))
    for rid in ids:
        folder = temp / str(rid)
        if subprocess.run(["gh", "run", "download", str(rid), "--repo", repo, "--name", "nextest-plan",
                           "--dir", str(folder)], timeout=remaining(deadline, 90) if push_only else 600).returncode == 0:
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


def place(commit, env):
    subprocess.run(["git", "checkout", "--quiet", "--force", "--detach", commit], env=env, check=True)
    subprocess.run(["git", "diff", "--quiet", commit], env=env, check=True)


def verify_embedded_root(extract, archives):
    for archive in archives:
        metadata = extract / archive["file"].removesuffix(".tar.zst") / "target/nextest/cargo-metadata.json"
        if json.loads(metadata.read_text())["workspace_root"] != str(Path.cwd()):
            raise PlanError("base archive was built outside this checkout path")


def run(index):
    import nextest_ci as ci
    from nextest_base_config import base_config

    work = Path(os.environ["RUNNER_TEMP"]).resolve()
    record = work / "nextest-result"
    (record / RECEIPT).unlink(missing_ok=True)
    plan = ci.load_plan(work / "nextest/plan/plan.json")
    sha = os.environ["BASE_SHA"]
    ident = plan["identity"]
    head, parent = subprocess.check_output(["git", "rev-parse", "HEAD", "HEAD^1"], text=True).splitlines()
    if ("pr_scope" not in plan or head != ident["sha"] or head != os.environ["GITHUB_SHA"] or parent != sha
            or ident["run_id"] != os.environ["GITHUB_RUN_ID"] or not re.fullmatch("[0-9a-f]{40}", sha)):
        raise PlanError("PR plan, merge checkout and event base do not agree")
    if not 0 <= index < len(plan["workers"]):
        raise PlanError("unplanned PR worker")
    policy = {(p["binary_id"], p["test"]) for p in plan["retry_policy"]}
    problems, cases, row = ci.audit_worker(plan, index, record, policy)
    wanted = failed_ids(problems, cases, row)
    meta = json.loads((record / "worker.json").read_text())
    if not wanted or meta["run_attempt"] != os.environ["GITHUB_RUN_ATTEMPT"]:
        raise PlanError("head does not have a complete, test-only worker failure")
    with tempfile.TemporaryDirectory(dir=work) as directory:
        temp = Path(directory)
        rid, plan_path = download(os.environ["GITHUB_REPOSITORY"], sha, temp)
        identity = base_identity(ci, plan_path, rid, sha, ident, wanted)
        archives = verified_archives(ci, plan_path, identity)
        scripts = temp / "ci"
        shutil.copytree(Path(ci.__file__).parent, scripts)
        env = {k: v for k, v in os.environ.items() if k != "GH_TOKEN"}
        try:
            place(sha, env)
            config, _, _ = base_config(Path(".config/nextest.toml").read_text(), wanted)
            cfg = temp / "replay.toml"
            cfg.write_text(ci.worker_config(config, wanted, []))
            output, extract = temp / "results", temp / "extract"
            code = subprocess.run([sys.executable, str(scripts / "nextest_ci.py"), "run-worker", "--plan", str(plan_path),
                                   "--config", str(cfg), "--record", str(output), "--extract-to", str(extract)],
                                  env={**env, "GITHUB_SHA": sha}).returncode
            verify_embedded_root(extract, archives)
            failed = reproduced(output / "junit.xml", ci._reported_cases, wanted, code)
            shutil.copyfile(output / "junit.xml", record / "base-junit.xml")
            shutil.copyfile(plan_path, record / "base-plan.json")
        finally:
            place(head, env)
        proof = {"base_sha": sha, "base_run_id": rid, "tests": failed, "exit_code": code,
                 "head_worker": meta}
        (record / RECEIPT).write_text(json.dumps(proof, sort_keys=True) + "\n")
        lines = summary([{"index": index, "base_rerun": proof}])
        for line in lines:
            print(line)
        if lines and os.environ.get("GITHUB_STEP_SUMMARY"):
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
                out.write("\n".join(lines) + "\n")
        return 0 if len(failed) == len(wanted) else 100


if __name__ == "__main__":
    try:
        sys.exit(run(int(sys.argv[1])))
    except (OSError, ValueError, KeyError, IndexError, TypeError, subprocess.SubprocessError) as exc:
        sys.exit(f"Cannot verify base rerun: {exc}")
