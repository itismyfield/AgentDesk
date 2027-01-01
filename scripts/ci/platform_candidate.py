import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

REPO = os.environ.get("GITHUB_REPOSITORY", "")
WINDOWS = "Full tests (windows-latest)"


def sha(value):
    if not isinstance(value, str) or not re.fullmatch("[0-9a-f]{40}", value):
        raise ValueError("invalid candidate SHA")
    return value


def tested_sha(run):
    title = run["display_title"]
    if not title.startswith("CI Platform "):
        raise ValueError("missing candidate in run name")
    return sha(title.removeprefix("CI Platform "))


def pages(path, key=None, total=None):
    sep = "&" if "?" in path else "?"
    seen = 0
    for page in range(1, 10001):
        endpoint = f"/repos/{REPO}/{path}{sep}per_page=100&page={page}"
        result = subprocess.run(["gh", "api", endpoint], check=True, capture_output=True, timeout=30)
        data = json.loads(result.stdout)
        rows = data[key] if key else data
        if not isinstance(rows, list):
            raise ValueError("invalid API page")
        seen += len(rows)
        yield from rows
        if len(rows) < 100:
            if total and seen < data[total]:
                raise ValueError("incomplete API result")
            return
    raise ValueError("API page limit reached")


def jobs(run, attempt):
    return list(pages(f"actions/runs/{int(run)}/attempts/{int(attempt)}/jobs", "jobs", "total_count"))


def windows_result(run, attempt):
    rows = [job for job in jobs(run, attempt) if job["name"] == WINDOWS]
    if len(rows) > 1:
        raise ValueError("ambiguous Windows job")
    return rows[0] if rows else {"conclusion": "not_run"}


def candidate():
    if os.environ["GITHUB_EVENT_NAME"] == "workflow_dispatch":
        return True
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    run = event["workflow_run"]
    if (event["action"], run["name"], run["head_branch"], run["head_repository"]["full_name"]) != (
        "requested", "CI Main", "main", REPO
    ):
        raise ValueError("unexpected triggering run")
    sha(run["head_sha"])
    if "red_tests" in (run.get("inputs") or {}):
        return run["inputs"]["red_tests"] == ""
    for turn in range(18):
        rows = jobs(run["id"], run["run_attempt"])
        red = next((job for job in rows if job["name"] == "red_tests"), None)
        if red is not None:
            if red["conclusion"] == "skipped":
                return True
            if red["status"] == "in_progress" or red["conclusion"] in ("success", "failure"):
                return False
        for job in rows:
            if job["name"] in ("Main lint", "Find a full PR sweep for the main tree"):
                if job["status"] == "in_progress" or job["conclusion"] in ("success", "failure"):
                    return True
        if turn < 17:
            time.sleep(5)
    raise ValueError("CI Main did not expose the RED decision")


def last_success(current):
    for run in pages("actions/workflows/ci-platform.yml/runs?branch=main&status=success", "workflow_runs", "total_count"):
        if (run["id"] >= current or run["head_branch"] != "main" or run["head_repository"]["full_name"] != REPO
                or run["event"] not in ("workflow_run", "workflow_dispatch") or run["conclusion"] != "success"):
            continue
        if windows_result(run["id"], run["run_attempt"])["conclusion"] == "success":
            return tested_sha(run)
    return None


def describe_job(job):
    conclusion = job["conclusion"]
    if conclusion == "timed_out":
        return "Windows 작업 시간 초과"
    if conclusion == "skipped":
        return "배포 후보 판별 실패로 Windows 시험을 시작하지 못했습니다."
    steps = {s["name"]: s["conclusion"] for s in job.get("steps", [])}
    if steps.get("Record Windows command failure") == "success":
        return "Windows 빌드·시험 명령 실패: " + ", ".join(name for name, result in steps.items() if result == "failure")
    if steps.get("sccache stats") == "success" and any(v == "failure" for v in steps.values()):
        return "Windows 환경 준비 실패"
    return f"러너 중단 또는 결과 미확인 ({conclusion}); 시험 명령의 실패로 단정하지 않습니다."


API_ERRORS = (KeyError, TypeError, ValueError, OSError, subprocess.SubprocessError)


def report(run, attempt, head):
    print(f"- 검사한 커밋: {sha(head)}")
    try:
        print("- 실패 분류: " + describe_job(windows_result(run, attempt)))
    except API_ERRORS:
        print("- 실패 분류: 작업 조회 실패")
    try:
        base = last_success(run)
    except API_ERRORS:
        print("- 변경 범위: 마지막 성공 실행 조회 실패")
        return
    if base is None:
        print("- 변경 범위: 이전에 Windows 시험을 통과한 main 실행이 없습니다.")
        return
    span = f"{base}...{head}"
    print(f"- 변경 범위: [{span}](https://github.com/{REPO}/compare/{span})")
    numbers = set()
    try:
        commits = {commit["sha"]: (commit["parents"][0]["sha"], commit["commit"]["message"])
                   for commit in pages(f"compare/{span}", "commits", "total_commits")}
        if commits and head not in commits:
            raise ValueError("candidate missing from its range")
        cursor = head
        while cursor in commits:
            cursor, message = commits.pop(cursor)
            merged = re.match(r"Merge pull request #(\d+)\b|.*\(#(\d+)\)[ \t\r]*(?:\n|$)", message)
            if merged:
                numbers.add(int(merged[1] or merged[2]))
    except API_ERRORS:
        print("- 합쳐진 PR: 조회 실패")
        return
    print("- 합쳐진 PR: " + (", ".join(f"#{n}" for n in sorted(numbers)) or "없음"))


def main(args):
    if args == ["candidate"]:
        print("true" if candidate() else "false")
    elif args == ["head"]:
        print(tested_sha(json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())["workflow_run"]))
    elif len(args) == 3 and args[0] == "result":
        print(windows_result(*args[1:])["conclusion"])
    elif len(args) == 4 and args[0] == "report":
        report(int(args[1]), int(args[2]), args[3])
    else:
        raise ValueError("expected candidate, head, result or report")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except API_ERRORS as exc:
        sys.exit(f"CI Platform: {type(exc).__name__}: candidate evidence unavailable")
