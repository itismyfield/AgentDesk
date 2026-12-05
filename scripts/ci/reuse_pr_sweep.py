#!/usr/bin/env python3
"""Verify full first-attempt sweeps for CI PR and publish reusable baselines for CI Main."""

from collections import Counter
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from zipfile import BadZipFile, ZipFile

import nextest_ci as nextest


PR_WORKFLOW = ".github/workflows/ci-pr.yml"
MAIN_WORKFLOW = ".github/workflows/ci-main.yml"
PROOF = "nextest-reuse-"
MAIN_JOBS = {
    "Rust tests build and plan", "Rust tests evidence", "Main non-lib tests",
    "Main lint and non-lib tests", "Main script checks", "Main script checks (guards)",
    "Main script checks (census)", "Main script checks (contracts)", "Main script checks (contracts2)",
}
MISS = (ValueError, KeyError, TypeError, OSError, BadZipFile, subprocess.SubprocessError)
PROTECTED_PATHS = (".github", ".cargo", ".config", "scripts", "build.rs")
REQUIRED_JOBS = {
    "Rust tests build and plan", "Rust tests base comparison", "Rust tests evidence",
    "Non-lib tests", "Lint runner", "CI required",
    "Script checks runner", "Script checks runner (guards)", "Script checks runner (census)",
    "Script checks runner (contracts)", "Script checks runner (contracts2)",
}
MAX_ARTIFACT_BYTES = 32 * 1024 * 1024


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def git(*args):
    return subprocess.check_output(["git", *args], text=True, timeout=20).strip()


def api(repo, endpoint):
    return subprocess.check_output(["gh", "api", f"repos/{repo}/{endpoint}"], timeout=20)


def successful_run(run, repo, head):
    return (eligible_run(run, repo) and run["path"] == PR_WORKFLOW
            and run["head_sha"] == head["sha"] and run["head_branch"] == head["ref"])


def copy_member(bundle, name, path):
    member = bundle.getinfo(name)
    require(member.file_size <= MAX_ARTIFACT_BYTES, "evidence file exceeds the size limit")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(bundle.read(member))


def verify_source(repo, run, proof, tree, work, *, before=None, base_tree=None):
    run_id = run["id"]
    require(type(run_id) is int and run_id > 0, "invalid run ID")
    is_pr = run["path"] == PR_WORKFLOW
    require(proof["expired"] is False, "expired sweep proof")
    require(type(proof["id"]) is int and 0 < proof["size_in_bytes"] <= MAX_ARTIFACT_BYTES,
            "invalid PR evidence artifact")
    data = api(repo, f"actions/artifacts/{proof['id']}/zip")
    require(len(data) <= MAX_ARTIFACT_BYTES and "sha256:" + hashlib.sha256(data).hexdigest() == proof["digest"],
            "PR evidence artifact digest mismatch")
    baseline = work / "publish" / "plan.json"
    results = work / "results"
    context = {}
    with ZipFile(BytesIO(data)) as bundle:
        require(len(set(bundle.namelist())) == len(bundle.infolist()), "duplicate PR evidence files")
        copy_member(bundle, "nextest/plan/plan.json", baseline)
        plan = nextest.load_plan(baseline)
        ident = plan["identity"]
        merge = ident["sha"]
        require(re.fullmatch(r"[0-9a-f]{40}", merge), "invalid tested commit")
        require(proof["name"] in (PROOF + tree, PROOF + merge), "artifact name does not bind the proof")
        context_path = "nextest-results/sweep-context.json"
        if context_path in bundle.namelist():
            copy_member(bundle, context_path, work / "context.json")
            context = json.loads((work / "context.json").read_text())
        require(not is_pr or context.get("script_checks") == "full",
                "PR proof does not establish full script checks")
        require(ident["run_id"] == str(run_id) and ident["scope"] == "linux-lib"
                and plan["retry_mode"] == "all-once" and len(plan["workers"]) == 12,
                "PR plan identity or sweep differs")
        for worker in plan["workers"]:
            name = f"worker-{worker['index']}"
            for filename in ("worker.json", "exit-code", "junit.xml"):
                copy_member(bundle, f"nextest-results/{name}/{filename}", results / name / filename)
            metadata = json.loads((results / name / "worker.json").read_text())
            require(metadata["run_attempt"] == "1", "worker did not run in the first attempt")

    commit = json.loads(api(repo, f"git/commits/{merge}"))
    parents = [p["sha"] for p in commit["parents"]]
    require(commit["sha"] == merge and commit["tree"]["sha"] == tree
            and bool(parents) and (parents[1:] == [run["head_sha"]] if is_pr else merge == run["head_sha"]),
            "tested tree or parents differ")
    require(before is None or parents[0] == before, "PR merge tree or parents differ from the main push")
    if base_tree is not None:
        base = json.loads(api(repo, f"git/commits/{parents[0]}"))
        require(base["sha"] == parents[0] and base["tree"]["sha"] == base_tree, "comparison base tree changed")

    jobs = json.loads(api(repo, f"actions/runs/{run_id}/attempts/1/jobs?per_page=100"))["jobs"]
    required = (REQUIRED_JOBS if is_pr else MAIN_JOBS) | {f"Rust tests (worker {w['index']})" for w in plan["workers"]}
    actual = Counter(job["name"] for job in jobs if job["status"] == "completed" and job["conclusion"] == "success")
    require(all(actual[name] == 1 for name in required), "GitHub does not show a complete successful sweep")
    evidence = next(job for job in jobs if job["name"] == "Rust tests evidence" and job["conclusion"] == "success")
    steps = {step["name"]: step["conclusion"] for step in evidence["steps"]}
    require(steps.get("Audit worker results") == steps.get("Confirm reusable sweep publication") == "success",
            "GitHub does not show a successful audit and evidence upload")
    require(nextest.audit(plan, results)["verdict"] == "pass", "PR worker evidence did not pass the main audit")
    latest = json.loads(api(repo, f"actions/runs/{run_id}"))
    require(eligible_run(latest, repo) and latest["head_sha"] == run["head_sha"]
            and latest["path"] == run["path"], "source run state changed during lookup")
    return plan, baseline, results, {**context, "base": parents[0]}


def publish_baseline(tree, plan, baseline, results):
    ident = plan["identity"]
    merge = ident["sha"]
    run_id = int(ident["run_id"])

    # This baseline is used only for inventory comparison. The original SHA and
    # digest still identify the execution; they are never relabeled in worker records.
    plan["reused_from"] = {"run_id": run_id, "sha": merge, "tree": tree, "plan_digest": plan["plan_digest"]}
    ident["sha"] = os.environ["GITHUB_SHA"]
    plan["plan_digest"] = nextest._plan_digest(plan)
    baseline.write_text(json.dumps(plan, indent=1, sort_keys=True) + "\n")
    for worker in plan["workers"]:
        index = worker["index"]
        directory = baseline.parent / f"nextest-worker-{index}-attempt-1"
        directory.mkdir()
        (results / f"worker-{index}" / "junit.xml").rename(directory / "junit.xml")
    return merge


def eligible_run(run, repo):
    source = (run.get("path"), run.get("event"))
    return (source in ((PR_WORKFLOW, "pull_request"), (MAIN_WORKFLOW, "push"),
                       (MAIN_WORKFLOW, "workflow_dispatch"))
            and (source[0] == PR_WORKFLOW or run.get("head_branch") == "main")
            and (run.get("repository") or {}).get("full_name") == repo
            and (run.get("head_repository") or {}).get("full_name") == repo
            and run.get("run_attempt") == 1 and run.get("status") == "completed"
            and run.get("conclusion") == "success")


def tree_sources(repo, tree):
    artifacts = json.loads(api(repo, f"actions/artifacts?name={PROOF}{tree}&per_page=30"))["artifacts"]
    for proof in artifacts:
        source = proof.get("workflow_run") or {}
        if proof["expired"] or type(source.get("id")) is not int:
            continue
        try:
            run = json.loads(api(repo, f"actions/runs/{source['id']}"))
            if eligible_run(run, repo) and run.get("id") == source["id"]:
                yield run, proof
        except MISS as exc:
            print(f"Sweep source lookup missed: {exc}")


def prepare(destination):
    repo, sha = os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_SHA"]
    before = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["before"]
    require(re.fullmatch(r"[0-9a-f]{40}", before) and git("rev-parse", "HEAD", "HEAD^1").splitlines() == [sha, before],
            "the push base is not the landed commit's first parent")
    require(not git("diff", "--name-only", before, sha, "--", *PROTECTED_PATHS),
            "the push changes the protected CI definition")
    tree = git("rev-parse", "HEAD^{tree}")
    pulls = json.loads(api(repo, f"commits/{sha}/pulls?per_page=100"))
    landed = [p for p in pulls if p["merged_at"] and p["merge_commit_sha"] == sha
              and p["base"]["ref"] == "main" and p["base"]["repo"]["full_name"] == repo
              and (p["head"]["repo"] or {}).get("full_name") == repo]
    require(len(landed) == 1, "no unique merged same-repository PR for this commit")
    pr = landed[0]
    head = pr["head"]
    require(re.fullmatch(r"[0-9a-f]{40}", head["sha"]), "invalid PR head")
    runs = json.loads(api(repo, f"actions/workflows/ci-pr.yml/runs?event=pull_request&head_sha={head['sha']}&per_page=20"))
    for run in runs["workflow_runs"]:
        if not successful_run(run, repo, head) or run["created_at"] > pr["merged_at"]:
            continue
        try:
            with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
                work = Path(directory)
                artifacts = json.loads(api(repo, f"actions/runs/{run['id']}/artifacts?per_page=100"))["artifacts"]
                proof = [a for a in artifacts if re.fullmatch(r"nextest-reuse-[0-9a-f]{40}", a["name"])]
                require(len(proof) == 1 and proof[0]["expired"] is False, "no unique unexpired PR proof")
                plan, baseline, results, _ = verify_source(repo, run, proof[0], tree, work, before=before)
                merge = publish_baseline(tree, plan, baseline, results)
                (work / "publish").rename(destination)
                return pr["number"], run["id"], merge, tree
        except MISS as exc:
            print(f"CI Main reuse missed PR run {run['id']}: {exc}")
    # A rebased PR may have reused its earlier run without issuing another proof.
    for run, proof in tree_sources(repo, tree):
        try:
            with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
                work = Path(directory)
                plan, baseline, results, _ = verify_source(
                    repo, run, proof, tree, work, base_tree=git("rev-parse", f"{before}^{{tree}}"))
                merge = publish_baseline(tree, plan, baseline, results)
                (work / "publish").rename(destination)
                return pr["number"], run["id"], merge, tree
        except MISS as exc:
            print(f"CI Main tree lookup missed: {exc}")
    raise ValueError("no successful PR sweep with reusable evidence")


def record_proof():
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    context = {}
    if "pull_request" in event:
        require(os.environ.get("FULL_SCRIPT_CHECKS") == "true", "PR proof requires full script checks")
        context = {"pr": event["number"], "script_checks": "full"}
    results = Path(os.environ["RUNNER_TEMP"]) / "nextest-results"
    (results / "sweep-context.json").write_text(json.dumps(context))
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        output.write(f"tree={git('rev-parse', 'HEAD^{tree}')}\n")


def lookup_pr():
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    pr = event["pull_request"]
    repo, sha = os.environ["GITHUB_REPOSITORY"], os.environ["GITHUB_SHA"]
    require((pr["head"]["repo"] or {}).get("full_name") == repo and pr["base"]["repo"]["full_name"] == repo,
            "PR must come from the base repository")
    head, base = pr["head"]["sha"], pr["base"]["sha"]
    require(git("rev-list", "--parents", "-n1", "HEAD").split() == [sha, base, head],
            "checkout differs from the PR event")
    require(not git("diff", "--name-only", "origin/main", sha, "--", *PROTECTED_PATHS),
            "PR differs from the protected main CI definition")
    tree = git("rev-parse", "HEAD^{tree}")
    base_tree = git("rev-parse", f"{base}^{{tree}}")
    based_on_current = git("merge-base", base, head) == base
    head_tree = git("rev-parse", f"{head}^{{tree}}")
    sweep = None
    for run, proof in tree_sources(repo, tree):
        try:
            with tempfile.TemporaryDirectory() as directory:
                plan, _, _, context = verify_source(repo, run, proof, tree, Path(directory), base_tree=base_tree)
            if run["path"] == PR_WORKFLOW and context.get("pr") == event["number"] and based_on_current:
                comparison = json.loads(api(repo, f"compare/{context['base']}...{run['head_sha']}?per_page=1"))
                if (comparison["merge_base_commit"]["sha"] == context["base"]
                        and json.loads(api(repo, f"git/commits/{run['head_sha']}"))["tree"]["sha"] == head_tree):
                    return "full", run["id"], tree, plan["identity"]["sha"]
            sweep = ("sweep", run["id"], tree, plan["identity"]["sha"])
        except MISS as exc:
            print(f"CI PR tree lookup missed: {exc}")
    return sweep


def main(command=None):
    if command == "record":
        record_proof()
        return
    if command == "pr":
        try:
            hit = lookup_pr()
        except MISS as exc:
            print(f"CI PR will run the full sweep: {exc}")
            return
        if hit is not None:
            mode, run, tree, commit = hit
            print(f"Reuse {mode} from Actions run {run}, tree {tree}, tested commit {commit}")
            with open(os.environ["GITHUB_OUTPUT"], "a") as output:
                output.write(f"mode={mode}\n")
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as output:
                output.write(f"Verified {mode} evidence from run {run} at tree `{tree}`.\n")
        return
    try:
        pr, run, merge, tree = prepare(Path(os.environ["RUNNER_TEMP"]) / "nextest-reused")
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as exc:
        print(f"CI Main will run the full sweep: {exc}")
        return
    summary = f"Reused full sweep for PR #{pr} from run {run}, tested commit `{merge}`, tree `{tree}`."
    print(summary)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as output:
        output.write(summary + "\n")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        output.write("matched=true\n")


if __name__ == "__main__":
    main(sys.argv[1] if len(sys.argv) > 1 else None)
