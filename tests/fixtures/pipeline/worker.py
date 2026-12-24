#!/usr/bin/env python3
from __future__ import annotations
import json
import datetime
import os
import pathlib
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent


def answer(job: dict, run: dict) -> dict | None:
    if job.get("mode") == "cancel":
        return {"status": "cancelled" if job["tool"] == "lane" else "failed", "reason": "중단"}
    try:
        given = HERE / f"{job['tool']}-{run['item']['id']}.answer"
        return json.loads(given.read_text(encoding="utf-8"))
    except FileNotFoundError:
        pass
    if job["tool"] == "skip":
        return {"status": "ok", "measures": {"skip": run["item"]["id"] == job["with"]["item"]}}
    inputs = run["inputs"]
    made = inputs.get("land", {}).get("main") or inputs.get("make", {}).get("doc", {})
    made = made.get("value")
    if job["tool"] in ("land", "ship"):
        return {"status": "ok", "outputs": {"main": made}}
    word = job["with"].get("word", run["item"]["title"])
    if "criteria" in run.get("submit", {}):
        marks = [
            {"id": by["id"], "pass": word in made["text"], "reason": f"{word}이 빠졌습니다"}
            for by in run["criteria"]
        ]
        return {"status": "ok", "criteria": marks}
    if job["tool"] == "lane":
        reasons = [reason for failure in run["feedback"] for reason in failure["reasons"]]
        outputs = {"doc": {"text": " ".join(["초안", *reasons])}}
        return {"status": "ok", "outputs": outputs, "handle": {"session": run["item"]["id"]}}
    if word in made["text"]:
        return {"status": "ok", "measures": {"score": 1}}
    failure = {"class": "default", "reasons": [f"{word}이 빠졌습니다"]}
    return {"status": "ok", "measures": {"score": 0}, "failures": [failure]}


def record(name: str, value: dict) -> None:
    with (HERE / f"{name}.calls").open("a", encoding="utf-8") as calls:
        calls.write(json.dumps(value) + "\n")


def host() -> None:
    mode = sys.argv[1]
    if mode == "snapshot":
        request = json.load(sys.stdin)
        record("lane-snapshot", request)
        if (HERE / "host-unavailable").exists():
            sys.exit(1)
        next_week = (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=7)).isoformat()
        accounts = [dict(id=account, enabled=True, relogin=False, kind="subscription",
                         work=False, weekly_pct=i, session_pct=0,
                         weekly_reset_at=next_week, session_reset_at=None)
                    for i, account in enumerate(("first", "second"))]
        if (HERE / "host-no-accounts").exists():
            accounts = []
        json.dump({"order": [a["id"] for a in accounts], "accounts": accounts}, sys.stdout)
        return
    args = dict(zip(sys.argv[2::2], sys.argv[3::2]))
    assert mode in ("start", "resume", "ask"), mode
    call = {"action": mode, "args": args, "cwd": str(pathlib.Path.cwd()),
            "pid": os.getpid(), "parent": os.getppid(),
            "input": json.loads(pathlib.Path("input.json").read_text(encoding="utf-8"))}
    record("lane-host", call)
    while (HERE / "host-hold").exists():
        time.sleep(0.01)
    plan = json.loads((HERE / "host-plan").read_text(encoding="utf-8"))
    if plan.get("quota") == args["--account"]:
        sys.exit(75)
    if mode != "ask" and plan.get("omit"):
        return
    if mode != "ask" and plan.get("nonfinite"):
        pathlib.Path("result.json").write_text('{"status":"ok","outputs":{"doc":1e400}}', encoding="utf-8")
        return
    result = plan.get("report", {"status": "ok", "outputs": {"doc": {"text": "초안"}}})
    if mode != "ask" and plan.get("invalid"):
        result = {"status": "ok", "outputs": {"missing": "invalid"}}
    pathlib.Path("result.json").write_text(json.dumps(result), encoding="utf-8")


def account_contract() -> None:
    from lane_accounts import pick

    weekday = "2026-12-24T10:00:00+09:00"
    next_week = "2026-12-31T10:00:00+09:00"
    base = dict(kind="subscription", enabled=True, relogin=False, work=False, weekly_pct=5,
                session_pct=3, weekly_reset_at=next_week, session_reset_at=next_week)
    first, second = dict(base, id="first"), dict(base, id="second")
    work = dict(base, id="work", work=True, work_weekly_cap=80, work_session_cap=65)
    busy = {"first": 3}
    cases = [
        ([first, second], weekday, {}, "first"),
        ([dict(first, weekly_pct=98), second], weekday, {}, "second"),
        ([dict(first, session_pct=90), second], weekday, {}, "second"),
        ([dict(first, weekly_pct=97.9, session_pct=89.9)], weekday, {}, "first"),
        ([work, first], "2026-12-25T17:59:59+09:00", {}, "first"),
        ([first, work], "2026-12-25T18:00:00+09:00", {}, "work"),
        ([first, work], "2026-12-28T07:00:00+09:00", {}, "first"),
        ([dict(work, session_pct=65)], "2026-12-27T12:00:00+09:00", {}, None),
        ([first, dict(second, kind="api_key")], weekday, {}, "second"),
        ([first, second], weekday, busy, "second"),
        ([first], weekday, busy, "first"),
        ([dict(first, relogin=True), dict(second, enabled=False)], weekday, {}, None),
    ]
    for rows, now, counts, expected in cases:
        result = [pick("claude", {"accounts": rows}, {"running": counts, "blocked": {}}, [], now)
                  for _ in range(2)]
        if result != [expected, expected]:
            raise AssertionError((expected, result))
    print(len(cases))


def quota_contract() -> None:
    import tempfile
    import uuid
    from lane_quota import before, exhausted

    session, user, reply = [str(uuid.uuid4()) for _ in range(3)]
    start, at = "2026-12-24T00:00:00Z", "2026-12-24T00:00:10Z"
    row = dict(id="first", kind="subscription", work=False, enabled=True, relogin=False,
               weekly_pct=100, weekly_reset_at="2026-12-31T00:00:00Z")
    common = dict(sessionId=session, isSidechain=False, timestamp=at)
    asked = dict(common, type="user", uuid=user, message={"role": "user", "content": "one task"})
    message = {"role": "assistant", "model": "<synthetic>",
               "content": [{"type": "text", "text": "You've hit your weekly limit"}]}
    answer = dict(common, type="assistant", uuid=reply, parentUuid=user, message=message,
                  isApiErrorMessage=True, error="rate_limit", apiErrorStatus=429)
    cases = [
        (answer, row, True), (dict(answer, isSidechain=True), row, False),
        (dict(answer, parentUuid=None), row, False), (dict(answer, error="authentication_error"), row, False),
        (dict(answer, isApiErrorMessage=False), row, False),
        (dict(answer, message={**message, "content": [{"type": "text", "text": "Too many requests"}]}), row, False),
        (answer, dict(row, weekly_pct=97), False),
    ]
    with tempfile.TemporaryDirectory() as directory:
        path = pathlib.Path(directory).resolve() / (session + ".jsonl")
        for emitted, profile, expected in cases:
            path.write_text("\n".join(map(json.dumps, (asked, emitted))) + "\n", encoding="utf-8")
            if exhausted([path], {}, session, start, profile, at, now=at) != expected:
                raise AssertionError("incorrect native quota classification")
        if exhausted([path], before([path]), session, start, row, at, now=at):
            raise AssertionError("an old native record was reused")
    print(len(cases) + 1)


def main() -> None:
    if sys.argv[1:] == ["quota-contract"]:
        quota_contract()
        return
    if sys.argv[1:] == ["account-contract"]:
        account_contract()
        return
    if len(sys.argv) > 1:
        host()
        return
    job = json.load(sys.stdin)
    results = {}
    for run in job["runs"]:
        name = f"{job['tool']}-{run['item']['id']}"
        call = {**job, "runs": [run], "together": len(job["runs"]), "env": sorted(os.environ)}
        with (HERE / f"{name}.calls").open("a", encoding="utf-8") as calls:
            calls.write(json.dumps(call) + "\n")
        while (HERE / f"{name}.hold").exists():
            time.sleep(0.01)
        broken = HERE / f"{name}.broken"
        if broken.exists():
            sys.exit(broken.read_text(encoding="utf-8"))
        result = answer(job, run)
        if result is not None:
            if job["tool"] == "lane" and job.get("mode") == "ask":
                result["ask_id"] = job.get("ask_id")
            results[run["run_id"]] = result
    json.dump({"results": results}, sys.stdout)


main()
