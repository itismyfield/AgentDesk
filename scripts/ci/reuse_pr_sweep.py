#!/usr/bin/env python3
"""Prepare a CI Main baseline and timing bundle from a verified first-attempt PR sweep."""

from collections import Counter
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
from zipfile import BadZipFile, ZipFile

import nextest_ci as nextest


PR_WORKFLOW = ".github/workflows/ci-pr.yml"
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
    return (run["event"] == "pull_request" and run["path"] == PR_WORKFLOW
            and run["repository"]["full_name"] == repo and run["head_repository"]["full_name"] == repo
            and run["head_sha"] == head["sha"] and run["head_branch"] == head["ref"]
            and run["run_attempt"] == 1 and run["status"] == "completed" and run["conclusion"] == "success")


def copy_member(bundle, name, path):
    member = bundle.getinfo(name)
    require(member.file_size <= MAX_ARTIFACT_BYTES, "evidence file exceeds the size limit")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(bundle.read(member))


def verify_bundle(repo, run, head, before, tree, work):
    run_id = run["id"]
    require(type(run_id) is int and run_id > 0, "invalid run ID")
    artifacts = json.loads(api(repo, f"actions/runs/{run_id}/artifacts?per_page=100"))["artifacts"]
    proofs = [a for a in artifacts if re.fullmatch(r"nextest-reuse-[0-9a-f]{40}", a["name"])]
    require(len(proofs) == 1 and proofs[0]["expired"] is False, "no unique unexpired PR proof")
    proof = proofs[0]
    merge = proof["name"].removeprefix("nextest-reuse-")
    commit = json.loads(api(repo, f"git/commits/{merge}"))
    require(commit["sha"] == merge and commit["tree"]["sha"] == tree
            and [p["sha"] for p in commit["parents"]] == [before, head["sha"]],
            "PR merge tree or parents differ from the main push")

    require(type(proof["id"]) is int and 0 < proof["size_in_bytes"] <= MAX_ARTIFACT_BYTES,
            "invalid PR evidence artifact")
    data = api(repo, f"actions/artifacts/{proof['id']}/zip")
    require(len(data) <= MAX_ARTIFACT_BYTES and "sha256:" + hashlib.sha256(data).hexdigest() == proof["digest"],
            "PR evidence artifact digest mismatch")
    baseline = work / "publish" / "plan.json"
    results = work / "results"
    with ZipFile(BytesIO(data)) as bundle:
        require(len(set(bundle.namelist())) == len(bundle.infolist()), "duplicate PR evidence files")
        copy_member(bundle, "nextest/plan/plan.json", baseline)
        plan = nextest.load_plan(baseline)
        ident = plan["identity"]
        require(ident["sha"] == merge and ident["run_id"] == str(run_id) and ident["scope"] == "linux-lib"
                and plan["retry_mode"] == "all-once" and len(plan["workers"]) == 12,
                "PR plan identity or sweep differs")
        for worker in plan["workers"]:
            name = f"worker-{worker['index']}"
            for filename in ("worker.json", "exit-code", "junit.xml"):
                copy_member(bundle, f"nextest-results/{name}/{filename}", results / name / filename)
            metadata = json.loads((results / name / "worker.json").read_text())
            require(metadata["run_attempt"] == "1", "worker did not run in the first attempt")

    jobs = json.loads(api(repo, f"actions/runs/{run_id}/attempts/1/jobs?per_page=100"))["jobs"]
    required = REQUIRED_JOBS | {f"Rust tests (worker {w['index']})" for w in plan["workers"]}
    actual = Counter(job["name"] for job in jobs if job["status"] == "completed" and job["conclusion"] == "success")
    require(all(actual[name] == 1 for name in required), "GitHub does not show a complete successful sweep")
    evidence = next(job for job in jobs if job["name"] == "Rust tests evidence" and job["conclusion"] == "success")
    steps = {step["name"]: step["conclusion"] for step in evidence["steps"]}
    require(steps.get("Audit worker results") == steps.get("Upload reusable sweep evidence") == "success",
            "GitHub does not show a successful audit and evidence upload")
    require(nextest.audit(plan, results)["verdict"] == "pass", "PR worker evidence did not pass the main audit")
    require(successful_run(json.loads(api(repo, f"actions/runs/{run_id}")), repo, head),
            "PR run state changed during lookup")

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
                merge = verify_bundle(repo, run, head, before, tree, work)
                (work / "publish").rename(destination)
                return pr["number"], run["id"], merge, tree
        except (ValueError, KeyError, TypeError, OSError, BadZipFile, subprocess.SubprocessError) as exc:
            print(f"CI Main reuse missed PR run {run['id']}: {exc}")
    raise ValueError("no successful PR sweep with reusable evidence")


def main():
    try:
        pr, run, merge, tree = prepare(Path(os.environ["RUNNER_TEMP"]) / "nextest-reused")
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as exc:
        print(f"CI Main will run the full sweep: {exc}")
        return
    summary = f"Reused CI PR #{pr}, run {run}, merge commit `{merge}`, tree `{tree}`."
    print(summary)
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as output:
        output.write(summary + "\n")
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        output.write("matched=true\n")


if __name__ == "__main__":
    main()
