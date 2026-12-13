from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

RUNNER = "./scripts/ci-script-checks.sh"


def inventory(root, env):
    selection = json.loads(subprocess.check_output(
        [sys.executable, "scripts/ci/script_check_inputs.py", "--gate-selection"], cwd=root, env=env))
    rows = subprocess.check_output([RUNNER], cwd=root, env={**env, "SCRIPT_CHECK_LIST": "1"}, text=True)
    checks = (row.split("\t", 1) for row in rows.splitlines())
    return [(shard, title) for shard, title in checks if title not in selection["excluded"]], set(selection["skipped"])


def run_shard(root, env, shard, titles):
    failures = []
    for title in titles:
        start = time.monotonic()
        with tempfile.TemporaryFile() as log:
            result = subprocess.run([RUNNER, "--check", title], cwd=root, env=env, stdout=log, stderr=subprocess.STDOUT)
            if result.returncode:
                failures.append(title)
                log.seek(max(0, log.tell() - 4096))
                print(log.read().decode(errors="replace"), file=sys.stderr)
        status = "FAIL" if result.returncode else "PASS"
        print(f"{status}\t{shard}\t{time.monotonic() - start:.3f}s\t{title}", flush=True)
    return failures


def git(*args):
    return subprocess.check_output(["git", *args], text=True).strip()


def gate(env, temp):
    if env["GFP_EVENT_NAME"] != "pull_request" or not env["TEST_LANE_BASELINE_REF"]:
        raise ValueError("gate requires a pull_request and a baseline ref")
    base = git("rev-parse", "--verify", "--end-of-options", env["TEST_LANE_BASELINE_REF"] + "^{commit}")
    head = git("rev-parse", "HEAD")
    tree = git("merge-tree", "--write-tree", base, head)
    candidate = git("-c", "user.name=CI", "-c", "user.email=ci@example.invalid",
                    "commit-tree", tree, "-p", base, "-p", head, "-m", "CI gate")
    event = temp / "event.json"
    event.write_text(json.dumps({"pull_request": {"base": {"sha": base}, "head": {"sha": head}}}))
    env.update(GFP_CANDIDATE_SHA=candidate, GFP_BASE_SHA=base, GFP_HEAD_SHA=head,
               GFP_REPOSITORY="itismyfield/AgentDesk", GFP_HEAD_REPOSITORY="itismyfield/AgentDesk",
               TEST_LANE_BASELINE_REF=base, GITHUB_EVENT_NAME=env["GFP_EVENT_NAME"], GITHUB_EVENT_PATH=str(event),
               PR_CAP_MODE="enforce", CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_TARGET_DIR=str(Path(env.get("CARGO_TARGET_DIR", "target")).resolve()))
    with ExitStack() as worktrees, ThreadPoolExecutor() as workers:
        def checkout(name):
            root = temp / name
            git("worktree", "add", "-q", "--detach", str(root), candidate)
            worktrees.callback(git, "worktree", "remove", "--force", str(root))
            return root

        first = checkout("candidate")
        checks, skipped = inventory(first, env)
        shards = {}
        for shard, title in checks:
            if title in skipped:
                print(f"SKIP\t{shard}\t{title}", flush=True)
            else:
                shards.setdefault(shard, []).append(title)
        results = []
        for shard, titles in shards.items():
            root = checkout(shard) if results else first
            runner_temp = temp / f"{shard}-tmp"
            runner_temp.mkdir()
            shard_env = dict(env, RUNNER_TEMP=str(runner_temp))
            if shard == "lint":
                shard_env.update(CARGO_TARGET_DIR=str(Path(env["CARGO_TARGET_DIR"]) / "lint"),
                                 CARGO_BUILD_JOBS="2", CLIPPY_BASE_REF=base)
            elif shard != "cargo":
                shard_env.pop("CARGO_TARGET_DIR")
            if shard == "contracts":
                shard_env["GENERATED_ARTIFACT_REPORT_DIR"] = str(runner_temp / "generated-contracts")
            results.append(workers.submit(run_shard, root, shard_env, shard, titles))
        failures = {title for result in results for title in result.result()}
        return [title for _, title in checks if title in failures]


def main():
    env = dict(os.environ)
    for key in ("SCRIPT_CHECK_SHARD", "SCRIPT_CHECK_SELF_TESTS_ONLY", "GITHUB_ACTIONS", "GITHUB_SHA",
                "GENERATED_ARTIFACT_REPORT_DIR", "ADK_LIB_TEST_ARTIFACT"):
        env.pop(key, None)
    if env.get("SCRIPT_CHECK_LIST"):
        checks, _ = inventory(".", env)
        for row in checks:
            print(*row, sep="\t")
        return 0
    try:
        with tempfile.TemporaryDirectory(prefix="script-gate-") as temp:
            failed = gate(env, Path(temp))
    except (KeyError, OSError, ValueError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        failed = ["gate setup"]
    print("FAILED_CHECKS: " + " | ".join(failed) if failed else "GATE_OK")
    return int(bool(failed))


if __name__ == "__main__":
    sys.exit(main())
