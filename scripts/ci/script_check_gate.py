from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from script_check_inputs import GATE_EXCLUSIONS, gate_skips

RUNNER = "./scripts/ci-script-checks.sh"


def inventory(root, env):
    rows = subprocess.check_output([RUNNER], cwd=root, env={**env, "SCRIPT_CHECK_LIST": "1"}, text=True)
    for row in rows.splitlines():
        shard, title = row.split("\t", 1)
        if title not in GATE_EXCLUSIONS:
            yield shard, title


def run_checks(root, env):
    skipped = gate_skips(env, root)
    failures = []
    for shard, title in inventory(root, env):
        if title in skipped:
            print(f"SKIP\t{shard}\t{title}", flush=True)
            continue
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
    root = temp / "candidate"
    event = temp / "event.json"
    event.write_text(json.dumps({"pull_request": {"base": {"sha": base}, "head": {"sha": head}}}))
    env.update(GFP_CANDIDATE_SHA=candidate, GFP_BASE_SHA=base, GFP_HEAD_SHA=head,
               GFP_REPOSITORY="itismyfield/AgentDesk", GFP_HEAD_REPOSITORY="itismyfield/AgentDesk",
               TEST_LANE_BASELINE_REF=base, GITHUB_EVENT_NAME=env["GFP_EVENT_NAME"], GITHUB_EVENT_PATH=str(event),
               GITHUB_RUN_ID=temp.name, GITHUB_RUN_ATTEMPT="1", RUNNER_TEMP=str(temp), PR_CAP_MODE="enforce",
               CARGO_PROFILE_TEST_DEBUG="0", CARGO_PROFILE_DEV_DEBUG="0",
               CARGO_TARGET_DIR=str(Path(env.get("CARGO_TARGET_DIR", "target")).resolve()),
               ADK_LIB_TEST_ARTIFACT=str(temp / "lib-test-artifact"))
    git("worktree", "add", "-q", "--detach", str(root), candidate)
    try:
        return run_checks(root, env)
    finally:
        git("worktree", "remove", "--force", str(root))


def main():
    env = dict(os.environ)
    env.pop("SCRIPT_CHECK_SHARD", None)
    env.pop("SCRIPT_CHECK_SELF_TESTS_ONLY", None)
    if env.pop("SCRIPT_CHECK_LIST", ""):
        for row in inventory(".", env):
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
