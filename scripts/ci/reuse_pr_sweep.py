#!/usr/bin/env python3
"""Verify complete GitHub Actions sweep evidence before bypassing test jobs."""

from collections import Counter
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
from zipfile import BadZipFile, ZipFile

import nextest_ci as nextest


PR_WORKFLOW = ".github/workflows/ci-pr.yml"
MAIN_WORKFLOW = ".github/workflows/ci-main.yml"
PROOF_PREFIX = "nextest-reuse-"
CENSUS_KINDS = ("evidence", "identity")
PROTECTED_PATHS = (".github", ".cargo", ".config", "scripts", "build.rs")
MAX_ZIP_BYTES = 32 * 1024 * 1024
MAX_EXPANDED_BYTES = 4 * MAX_ZIP_BYTES
MISS = (ValueError, KeyError, TypeError, AttributeError, OSError, BadZipFile,
        subprocess.SubprocessError, nextest.PlanError)
COMMON_JOBS = {"Rust tests build and plan", "Rust tests evidence"}
SCRIPT_SUFFIXES = ("", " (guards)", " (census)", " (contracts)", " (contracts2)", " (contracts3)", " (e2e)")
PR_JOBS = COMMON_JOBS | {
    "Rust tests base comparison", "Non-lib tests", "Lint runner", "CI required",
    *(f"Script checks runner{suffix}" for suffix in SCRIPT_SUFFIXES),
}
MAIN_JOBS = COMMON_JOBS | {
    "Main non-lib tests", "Main lint and non-lib tests",
    *(f"Main script checks{suffix}" for suffix in SCRIPT_SUFFIXES),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def valid_sha(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value) is not None


def valid_id(value):
    return type(value) is int and value > 0


def git(*args):
    return subprocess.check_output(["git", *args], text=True, timeout=15).strip()


def api_bytes(repo, endpoint):
    return subprocess.check_output(["gh", "api", f"repos/{repo}/{endpoint}"], timeout=15)


def api(repo, endpoint):
    return json.loads(api_bytes(repo, endpoint))


def eligible_run(run, repo):
    workflow, event = run.get("path"), run.get("event")
    eligible_event = (workflow == PR_WORKFLOW and event == "pull_request") or (
        workflow == MAIN_WORKFLOW and event in ("push", "workflow_dispatch")
        and run.get("head_branch") == "main")
    return (eligible_event and valid_id(run.get("id")) and valid_sha(run.get("head_sha"))
            and (run.get("repository") or {}).get("full_name") == repo
            and (run.get("head_repository") or {}).get("full_name") == repo
            and run.get("run_attempt") == 1 and run.get("status") == "completed"
            and run.get("conclusion") == "success")


def source_artifacts(repo, tree):
    """The repository artifact index also finds the original run after a rebase."""
    name = PROOF_PREFIX + tree
    for proof in api(repo, f"actions/artifacts?name={name}&per_page=30")["artifacts"]:
        run_id = (proof.get("workflow_run") or {}).get("id")
        if proof.get("name") == name and proof.get("expired") is False and valid_id(run_id):
            yield run_id, proof


def verify_jobs(repo, run, plan):
    jobs = api(repo, f"actions/runs/{run['id']}/attempts/1/jobs?per_page=100")
    require(jobs["total_count"] == len(jobs["jobs"]), "incomplete Actions job listing")
    completed = [job for job in jobs["jobs"]
                 if job["status"] == "completed" and job["conclusion"] == "success"]
    names = Counter(job["name"] for job in completed)
    required = PR_JOBS if run["path"] == PR_WORKFLOW else MAIN_JOBS
    workers = {f"Rust tests (worker {worker['index']})" for worker in plan["workers"]}
    require(all(names[name] == 1 for name in required | workers), "required sweep jobs did not all succeed")
    evidence = next(job for job in completed if job["name"] == "Rust tests evidence")
    steps = {step["name"]: step["conclusion"] for step in evidence["steps"]}
    require(steps.get("Audit worker results") == steps.get("Confirm reusable sweep publication") == "success",
            "Actions did not report a successful audit and publication receipt")


def verify_source(repo, run_id, proof, tree, base_tree, work):
    run = api(repo, f"actions/runs/{run_id}")
    require(run["id"] == run_id and eligible_run(run, repo), "ineligible Actions run")
    is_pr = run["path"] == PR_WORKFLOW
    artifact_id = proof["id"]
    require(valid_id(artifact_id) and type(proof["size_in_bytes"]) is int
            and 0 < proof["size_in_bytes"] <= MAX_ZIP_BYTES, "invalid sweep artifact metadata")
    data = api_bytes(repo, f"actions/artifacts/{artifact_id}/zip")
    require(len(data) <= MAX_ZIP_BYTES and proof["digest"] == f"sha256:{hashlib.sha256(data).hexdigest()}",
            "sweep artifact digest differs")
    plan_path = work / "plan.json"
    results = work / "results"
    with ZipFile(BytesIO(data)) as bundle:
        members = bundle.infolist()
        require(len({member.filename for member in members}) == len(members)
                and sum(member.file_size for member in members) <= MAX_EXPANDED_BYTES,
                "sweep artifact contains duplicate or oversized members")
        plan_path.write_bytes(bundle.read("nextest/plan/plan.json"))
        plan = nextest.load_plan(plan_path)
        ident = plan["identity"]
        tested_sha = ident["sha"]
        require(valid_sha(tested_sha) and ident["run_id"] == str(run_id)
                and ident["scope"] == "linux-lib" and plan["retry_mode"] == "all-once"
                and 1 <= len(plan["workers"]) <= 20, "plan does not identify the complete sweep")
        context = json.loads(bundle.read("nextest-results/sweep-context.json"))
        require(not is_pr or (context["script_checks"] == "full" and valid_id(context["pr"])
                              and plan["pr_scope"]["mode"] == "full"),
                "PR proof lacks full script or lib coverage")
        for worker in plan["workers"]:
            name = f"worker-{worker['index']}"
            directory = results / name
            directory.mkdir(parents=True)
            for filename in ("worker.json", "exit-code", "junit.xml"):
                with (bundle.open(f"nextest-results/{name}/{filename}") as source,
                      open(directory / filename, "wb") as target):
                    shutil.copyfileobj(source, target)
            require(json.loads((directory / "worker.json").read_text())["run_attempt"] == "1",
                    "worker evidence came from another attempt")

    tested = api(repo, f"git/commits/{tested_sha}")
    parents = [parent["sha"] for parent in tested["parents"]]
    require(tested["sha"] == tested_sha and tested["tree"]["sha"] == tree
            and bool(parents) and valid_sha(parents[0])
            and (parents[1:] == [run["head_sha"]] if is_pr else tested_sha == run["head_sha"]),
            "tested commit does not match the requested tree and source head")
    base = api(repo, f"git/commits/{parents[0]}")
    require(base["sha"] == parents[0] and base["tree"]["sha"] == base_tree,
            "comparison base tree differs")
    verify_jobs(repo, run, plan)
    require(nextest.audit(plan, results)["verdict"] == "pass", "worker evidence failed the nextest audit")
    latest = api(repo, f"actions/runs/{run_id}")
    require(eligible_run(latest, repo) and all(latest[key] == run[key] for key in ("id", "head_sha", "path")),
            "source run changed during verification")
    return run, plan, results, context, parents[0]


def event_data():
    return json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())


def emit(filename, line):
    with open(os.environ[filename], "a") as output:
        output.write(line + "\n")


def record():
    event = event_data()
    context = {}
    if "pull_request" in event:
        require(os.environ.get("FULL_SCRIPT_CHECKS") == "true", "PR proof requires full script checks")
        context = {"pr": event["number"], "script_checks": "full"}
    results = Path(os.environ["RUNNER_TEMP"]) / "nextest-results"
    (results / "sweep-context.json").write_text(json.dumps(context) + "\n")
    emit("GITHUB_OUTPUT", f"tree={git('rev-parse', 'HEAD^{tree}')}")


def same_pr(repo, run, context, source_base, pr, head_tree):
    if (run["path"] != PR_WORKFLOW or context.get("pr") != pr["number"]
            or run["head_branch"] != pr["head"]["ref"]):
        return False
    source_head = run["head_sha"]
    comparison = api(repo, f"compare/{source_base}...{source_head}?per_page=1")
    return (comparison["merge_base_commit"]["sha"] == source_base
            and api(repo, f"git/commits/{source_head}")["tree"]["sha"] == head_tree)


def lookup_pr(repo, sha):
    pr = event_data()["pull_request"]
    head, base = pr["head"]["sha"], pr["base"]["sha"]
    require((pr["head"]["repo"] or {}).get("full_name") == repo
            and pr["base"]["repo"]["full_name"] == repo
            and valid_sha(head) and valid_sha(base)
            and git("rev-list", "--parents", "-n1", "HEAD").split() == [sha, base, head],
            "checkout does not match the same-repository PR event")
    require(not git("diff", "--name-only", "origin/main", sha, "--", *PROTECTED_PATHS),
            "PR tree changes the protected CI definition")
    tree, base_tree, head_tree = git("rev-parse", "HEAD^{tree}", f"{base}^{{tree}}", f"{head}^{{tree}}").splitlines()
    based_on_base = git("merge-base", base, head) == base
    hit = None
    for run_id, proof in source_artifacts(repo, tree):
        try:
            with tempfile.TemporaryDirectory() as directory:
                run, plan, _, context, source_base = verify_source(
                    repo, run_id, proof, tree, base_tree, Path(directory))
            tested = plan["identity"]["sha"]
            hit = hit or ("sweep", run_id, tree, tested)
            if based_on_base and same_pr(repo, run, context, source_base, pr, head_tree):
                return "full", run_id, tree, tested
        except MISS as exc:
            print(f"PR reuse candidate {run_id}: {exc}")
    return hit


def publish_baseline(destination, sha, tree, plan, results):
    ident = plan["identity"]
    # Bind the inventory to landed main while retaining the execution identity.
    plan["reused_from"] = {"run_id": int(ident["run_id"]), "sha": ident["sha"], "tree": tree,
                           "plan_digest": plan["plan_digest"]}
    ident["sha"] = sha
    plan["plan_digest"] = nextest._plan_digest(plan)
    publish = results.parent / "publish"
    publish.mkdir()
    (publish / "plan.json").write_text(json.dumps(plan, indent=1, sort_keys=True) + "\n")
    for worker in plan["workers"]:
        index = worker["index"]
        target = publish / f"nextest-worker-{index}-attempt-1"
        target.mkdir()
        shutil.move(results / f"worker-{index}" / "junit.xml", target / "junit.xml")
    publish.rename(destination)


def lookup_main(repo, sha, destination):
    before = event_data()["before"]
    require(valid_sha(before) and git("rev-parse", "HEAD", "HEAD^1").splitlines() == [sha, before],
            "push does not match the checkout and its first parent")
    pulls = api(repo, f"commits/{sha}/pulls?per_page=100")
    landed = [pr for pr in pulls if pr["merged_at"] and pr["merge_commit_sha"] == sha
              and pr["base"]["ref"] == "main" and pr["base"]["repo"]["full_name"] == repo
              and (pr["head"]["repo"] or {}).get("full_name") == repo]
    require(len(landed) == 1, "no unique same-repository PR merged into this main commit")
    tree, base_tree = git("rev-parse", "HEAD^{tree}", "HEAD^1^{tree}").splitlines()
    for run_id, proof in source_artifacts(repo, tree):
        try:
            with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
                _, plan, results, _, _ = verify_source(repo, run_id, proof, tree, base_tree, Path(directory))
                tested = plan["identity"]["sha"]
                publish_baseline(destination, sha, tree, plan, results)
            return landed[0]["number"], run_id, tree, tested
        except MISS as exc:
            print(f"Main reuse candidate {run_id}: {exc}")
    return None


def source_census(repo, run_id):
    name = "legacy-body-census-test-evidence-1"
    found = [artifact for artifact in api(repo, f"actions/runs/{run_id}/artifacts?name={name}")["artifacts"]
             if artifact.get("name") == name and artifact.get("expired") is False]
    require(len(found) == 1 and valid_id(found[0]["id"])
            and 0 < found[0]["size_in_bytes"] <= MAX_ZIP_BYTES, "census evidence artifact unavailable")
    data = api_bytes(repo, f"actions/artifacts/{found[0]['id']}/zip")
    require(found[0]["digest"] == f"sha256:{hashlib.sha256(data).hexdigest()}", "census evidence digest differs")
    with ZipFile(BytesIO(data)) as bundle:
        return {kind: json.loads(bundle.read(f"legacy_body_census-test-{kind}.json")) for kind in CENSUS_KINDS}


def rebind_census(census, sha, origin, destination):
    require(all(doc.get("build_sha") == origin["sha"] and doc.get("ci_run_id") == str(origin["run_id"])
                for doc in census.values()), "census evidence does not belong to the reused sweep")
    destination.mkdir()
    for kind, doc in census.items():
        doc.update(build_sha=sha, ci_run_id=os.environ["GITHUB_RUN_ID"], reused_from=origin)
        (destination / f"legacy_body_census-test-{kind}.json").write_text(json.dumps(doc, sort_keys=True) + "\n")


def carry_census(repo, sha, temp):
    reused = json.loads((temp / "nextest-reused" / "plan.json").read_text())["reused_from"]
    origin = {key: reused[key] for key in ("run_id", "sha", "tree")}
    rebind_census(source_census(repo, origin["run_id"]), sha, origin, temp / "legacy-body-census-reused")


def main(command):
    if command == "record":
        record()
        return
    repo, sha = os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_SHA"]
    try:
        if command == "pr":
            hit = lookup_pr(repo, sha)
            if hit:
                mode, run, tree, tested = hit
                emit("GITHUB_STEP_SUMMARY", f"Verified {mode} evidence from run {run}, commit `{tested}`, tree `{tree}`.")
                emit("GITHUB_OUTPUT", f"mode={mode}")
        elif command == "main":
            hit = lookup_main(repo, sha, Path(os.environ["RUNNER_TEMP"]) / "nextest-reused")
            if hit:
                pr, run, tree, tested = hit
                emit("GITHUB_STEP_SUMMARY", f"Reused sweep for PR #{pr} from run {run}, commit `{tested}`, tree `{tree}`.")
                emit("GITHUB_OUTPUT", "matched=true")
        elif command == "census":
            carry_census(repo, sha, Path(os.environ["RUNNER_TEMP"]))
        else:
            raise SystemExit("usage: reuse_pr_sweep.py {record|pr|main|census}")
    except MISS as exc:
        print(f"Running CI without reuse: {exc}" if command != "census" else f"Census evidence not carried: {exc}")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) == 2 else "")
