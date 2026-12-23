from collections import Counter
from fnmatch import fnmatchcase
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time

from script_check_inputs import COMMON_INPUTS, SCRIPT_TEST_INPUTS


def git(*args):
    return subprocess.check_output(["git", *args], timeout=30).decode()


def single_source(fragment, body):
    if fragment.name.startswith("0997"):
        return False
    commands = [line.strip() for line in body.splitlines()[1:-1]
                if line.strip() and not line.lstrip().startswith("#")]
    if len(commands) == 3 and commands[0] == 'if [[ ${GITHUB_EVENT_NAME:-} == pull_request ]]; then' and commands[2] == "fi":
        commands = commands[1:2]
    return bool(commands and re.fullmatch(r'[\w"$./= -]+', commands[0])
                and all(re.fullmatch(r'"\$PYTHON" -m unittest [\w. -]+', line) for line in commands[1:]))


def lines(output, root):
    plain = re.sub(r"\x1b\[[0-9;]*m", "", output).replace(str(root), "<repo>")
    return Counter(re.sub(r"^Ran (\d+ tests?) in [\d.]+s$", r"Ran \1", line)
                   for line in plain.splitlines() if line and not line.startswith("SCRIPT_CHECK_TIME\t"))


def rerun(root, env, title, deadline):
    with tempfile.TemporaryFile() as output:
        with subprocess.Popen(["bash", "scripts/ci-script-checks.sh", "--check", title],
                              cwd=root, env=env, start_new_session=True,
                              stdout=output, stderr=subprocess.STDOUT) as child:
            try:
                rc = child.wait(timeout=deadline - time.monotonic())
            except subprocess.TimeoutExpired:
                os.killpg(child.pid, signal.SIGKILL)
                raise
        output.seek(0)
        result = lines(output.read().decode(), root)
        if not 0 < rc < 128 or f"FAILED_CHECKS: {title}" not in result:
            return None
        return result


def compare(title, fragment, capture):
    env = os.environ
    if env.get("GFP_EVENT_NAME") != "pull_request" or env.get("GITHUB_EVENT_NAME") != "pull_request":
        return False
    base = env["GFP_BASE_SHA"]
    if git("rev-list", "--parents", "-n1", "HEAD").split() != [
            env["GFP_CANDIDATE_SHA"], base, env["GFP_HEAD_SHA"]]:
        return False
    body = fragment.read_text()
    if not single_source(fragment, body):
        return False
    changed = git("diff", "--name-only", "--no-renames", "-z", base, "HEAD").split("\0")[:-1]
    patterns = COMMON_INPUTS + SCRIPT_TEST_INPUTS + ("giant_file_registry.toml",)
    if any(fnmatchcase(path, pattern) for path in changed for pattern in patterns):
        return False
    budget = capture / "deadline"
    if not budget.exists():
        budget.write_text(str(time.monotonic() + 1200))
    deadline = float(budget.read_text())
    if time.monotonic() >= deadline:
        return False
    original = lines((capture / "check_stderr").read_text(), Path.cwd())
    head = rerun(Path.cwd(), env, title, deadline)
    if not head or not any(re.search(r"\b(?:FAIL|ERROR)\b", line) for line in head
                           if not line.startswith(("::error", "FAILED_CHECKS:", "=== "))):
        return False
    parent = re.match(r"tree [0-9a-f]{40}\nparent ([0-9a-f]{40})\n", git("cat-file", "-p", base))
    if not parent or time.monotonic() >= deadline:
        return False
    with tempfile.TemporaryDirectory() as tmp:
        root, event = Path(tmp) / "base", Path(tmp) / "push.json"
        event.write_text(json.dumps({"before": parent[1]}))
        clean = {key: value for key, value in env.items() if not key.startswith(("GFP_", "SCRIPT_CHECK_"))
                 and key not in {"GITHUB_STEP_SUMMARY", "ADK_LIB_TEST_ARTIFACT", "GITHUB_BASE_REF",
                                 "GITHUB_HEAD_REF", "CARGO_TARGET_DIR"}}
        clean.update(GITHUB_EVENT_NAME="push", GITHUB_SHA=base, GITHUB_REF="refs/heads/main",
                     GITHUB_WORKSPACE=str(root), GITHUB_EVENT_PATH=str(event))
        git("worktree", "add", "--quiet", "--detach", root, base)
        try:
            prior = rerun(root, clean, title, deadline)
        finally:
            git("worktree", "remove", "--force", root)
    if not prior or not head <= prior or not original <= prior or time.monotonic() > deadline:
        return False
    text = "\n".join([body, *prior])
    return not any(path in text or Path(path).stem in text for path in changed)


if __name__ == "__main__":
    try:
        allowed = compare(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f"Base comparison unavailable ({type(error).__name__})", file=sys.stderr)
        allowed = False
    sys.exit(0 if allowed else 1)
