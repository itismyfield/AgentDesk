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
        if request["provider"] != "claude":
            accounts = [dict(id=request["provider"], enabled=True, relogin=False, kind="unmanaged", work=False)]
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
    if args["--account"] in plan.get("quota", []):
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


def lane_user_contract() -> None:
    import pwd
    import subprocess
    import tempfile

    with tempfile.TemporaryDirectory() as directory:
        probe = pathlib.Path(directory) / "python3"
        probe.write_text('#!/bin/sh\nprintf %s "$USER"\n', encoding="utf-8")
        probe.chmod(0o700)
        env = {"HOME": directory, "PATH": directory + os.pathsep + os.defpath}
        current = pwd.getpwuid(os.geteuid()).pw_name
        cases = [(None, current), ("", current), ("fixture-user", "fixture-user")]
        for supplied, expected in cases:
            child_env = env if supplied is None else dict(env, USER=supplied)
            seen = subprocess.check_output([HERE / "lane_run.sh"], env=child_env, text=True)
            assert seen == expected, (supplied, seen, expected)
    print(len(cases))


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


def linked_projects(root: pathlib.Path) -> list[pathlib.Path]:
    shared = root / "projects"
    (shared / "work").mkdir(parents=True)
    links = [root / "sessions" / f"{number}-lab" / "projects" for number in range(1, 4)]
    for link in links:
        link.parent.mkdir(parents=True)
        link.symlink_to(shared)
    return [shared, *links]


def quota_contract() -> None:
    import tempfile
    import uuid
    from lane_quota import before, exhausted

    session, user, reply = [str(uuid.uuid4()) for _ in range(3)]
    start, at = "2026-12-24T00:00:00Z", "2026-12-24T00:00:10Z"
    common = dict(sessionId=session, isSidechain=False, timestamp=at)
    asked = dict(common, type="user", uuid=user, message={"role": "user", "content": "one task"})
    message = {"role": "assistant", "model": "<synthetic>",
               "content": [{"type": "text", "text": "You've hit your weekly limit"}]}
    answer = dict(common, type="assistant", uuid=reply, parentUuid=user, message=message,
                  isApiErrorMessage=True, error="rate_limit", apiErrorStatus=429)
    cases = [
        (answer, True), (dict(answer, isSidechain=True), False),
        (dict(answer, parentUuid=None), False), (dict(answer, error="authentication_error"), False),
        (dict(answer, isApiErrorMessage=False), False),
    ]
    cases += [(dict(answer, message={**message, "content": [{"type": "text", "text": text}]}), expected)
              for text, expected in (
                  ("Too many requests", False), ("You've hit your session limit", True),
                  ("You've hit your limit · resets 3pm", True),
                  ("You've hit your limit (not your usage limit)", False))]
    with tempfile.TemporaryDirectory() as directory:
        path = pathlib.Path(directory).resolve() / (session + ".jsonl")
        for emitted, expected in cases:
            path.write_text("\n".join(map(json.dumps, (asked, emitted))) + "\n", encoding="utf-8")
            if exhausted([path], {}, session, start, now=at) != expected:
                raise AssertionError("incorrect native quota classification")
        if exhausted([path], before([path]), session, start, now=at):
            raise AssertionError("an old native record was reused")
        root = path.parent
        name = pathlib.Path("work", path.name)
        aliases = [projects / name for projects in linked_projects(root)]
        aliases[0].write_text("", encoding="utf-8")
        cursor = before(aliases)
        aliases[0].write_text("\n".join(map(json.dumps, (asked, answer))) + "\n", encoding="utf-8")
        if not exhausted(aliases, cursor, session, start, now=at):
            raise AssertionError("one transcript behind linked project directories was not recognized")
        if exhausted(aliases, before(aliases), session, start, now=at):
            raise AssertionError("an old record was reused through a linked project directory")
        leaf = root / "leaf" / path.name
        leaf.parent.mkdir()
        leaf.symlink_to(aliases[0])
        relative, missing = root / "relative", root / "missing"
        relative.symlink_to("projects")
        missing.symlink_to(root / "absent")
        for refused in (leaf, relative / name, missing / name):
            if before([refused]) is not None or exhausted([refused], {}, session, start, now=at):
                raise AssertionError(f"untrusted transcript path was accepted: {refused}")
    print(len(cases) + 6)


LANE_HELPER = """import subprocess
from pathlib import Path
HOME = Path(__file__).parent
RECORDS = dict.fromkeys(("claude", "codex"), ["projects/*/{}.jsonl", "sessions/*/projects/*/{}.jsonl"])
def records(native, provider):
    if (HOME / "plan").read_text(encoding="utf-8") == "reinspect":
        return []
    projects = [HOME / "projects", *(HOME / "sessions").glob("*/projects")]
    return [path for each in projects for path in each.glob(f"*/{native}.jsonl")]
def checkout(clone, tree, branch, base):
    subprocess.run(["git", "-C", clone, "worktree", "add", *(["-b", branch] if branch else ["--detach"]), tree, base], check=True)
"""


def hold(run: pathlib.Path, plan: pathlib.Path) -> None:
    import fcntl
    import subprocess

    with (run / "tool").open("w") as held:
        fcntl.flock(held, fcntl.LOCK_EX)
        tool = subprocess.Popen(["sh", "-c", "trap '' TERM; sleep 60; :"], start_new_session=True,
                                pass_fds=[held.fileno()])
    (run / "session.part").write_text(str(os.getpid()), encoding="utf-8")
    (run / "session.part").rename(run / "session")
    while plan.read_text(encoding="utf-8") == "hold":
        time.sleep(0.02)
    os.killpg(tool.pid, 9)


def tool_alive(run: pathlib.Path) -> bool:
    import fcntl

    with (run / "tool").open() as held:
        try:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return True
    return False


TOUCHES = {
    "edit tracked": "echo edited > kept",
    "add file": "echo added > new",
    "edit dirty again": "echo twice > dirty",
    "commit": "git add -A && git commit -q --allow-empty -m moved",
}


def review_target_contract(root: pathlib.Path, follow) -> int:
    import uuid

    cases = [(provider, plan) for provider in ("claude", "codex") for plan in (*TOUCHES, "limit")]
    taken = []
    for provider, plan in cases:
        first, second, third = [str(uuid.uuid4()) for _ in range(3)]
        began = follow(first, "limit", provider=provider)
        tree = root / "trees" / began["handle"]["session"]
        (tree / "dirty").write_text("once", encoding="utf-8")
        judged = follow(second, plan, provider=provider, previous_run_id=first, previous_handle=began["handle"])
        assert judged["handle"]["session"] == began["handle"]["session"], judged
        if plan == "limit":
            assert judged["status"] == "ok", (provider, judged)
            continue
        if judged["status"] == "ok":
            taken.append((provider, plan))
            continue
        assert judged["status"] == "errored" and "바뀌어" in judged["reason"], (provider, plan, judged)
        again = follow(third, "limit", provider=provider, previous_run_id=second, previous_handle=judged["handle"])
        assert again["status"] == "ok" and again["handle"]["session"] != judged["handle"]["session"], (plan, again)
    assert not taken, f"a review of a changed target was taken: {taken}"
    return len(cases)


def engine() -> None:
    import subprocess
    import uuid

    result = pathlib.Path(sys.argv[5]).with_name("result.json")
    args = {"--acct": sys.argv[3], **dict(zip(sys.argv[7::2], sys.argv[8::2]))}
    root = result.parents[3]
    plan = (root / "plan").read_text(encoding="utf-8")
    with (root / "launches").open("a", encoding="utf-8") as launches:
        launches.write(json.dumps([args["--acct"], args.get("--resume")]) + "\n")
    if plan == "silent":
        sys.exit(1)
    native = args.get("--resume") or str(uuid.uuid4())
    said = f"# session={native} acct={args['--acct']} model={args['--model']} effort={args['--effort']}\n"
    pathlib.Path(args["--log"]).write_text(f"session id: {native}\n" if sys.argv[3] == "codex" else said, encoding="utf-8")
    asked, answered = str(uuid.uuid4()), str(uuid.uuid4())
    row = dict(sessionId=native, isSidechain=False, timestamp=datetime.datetime.now(datetime.timezone.utc).isoformat())
    limit = [{"type": "text", "text": "You've hit your 5 hour usage limit"}]
    rows = [dict(row, type="user", uuid=asked, message={"role": "user", "content": "one task"}),
            dict(row, type="assistant", uuid=answered, parentUuid=asked, isApiErrorMessage=True, error="rate_limit",
                 message={"role": "assistant", "model": "<synthetic>", "content": limit})]
    with (root / "projects" / "work" / f"{native}.jsonl").open("a", encoding="utf-8") as transcript:
        transcript.writelines(json.dumps(each) + "\n" for each in rows[:1 if plan == "hold" else 2])
    if plan == "hold":
        hold(result.parents[1], root / "plan")
    if plan == "unproven":
        sys.exit(255)
    if plan in TOUCHES:
        subprocess.run(["sh", "-ec", TOUCHES[plan]], check=True)
    if plan == "linger":
        result.write_text('{"status": "ok"}', encoding="utf-8")
        time.sleep(60)
    if args["--acct"] == "first" and plan != "reinspect":
        sys.exit(1)
    result.write_text('{"status": "ok"}', encoding="utf-8")


def seat_contract(root: pathlib.Path, lane: list, call, follow) -> None:
    import subprocess
    import uuid

    (root / "seat.sh").write_text('echo "$*" > "${0%/*}/seat-asked"\n. "${0%/*}/seat-plan"\n', encoding="utf-8")
    seat = ["--seat-cmd", f"/bin/sh '{root / 'seat.sh'}' seat {{provider}} {{role}} {{host}}"]
    lane += seat
    book, launches, run = root / "snapshot.json", root / "launches", str(uuid.uuid4())
    before, launched = json.loads(book.read_text(encoding="utf-8")), launches.read_text(encoding="utf-8")
    full = "mac 레인 자리가 없습니다: 6/6"
    for plan, reason in ((f"echo '{full}' >&2; exit 1", full), ("sleep 60", "no answer"), ("exit 3", "exited 3")):
        (root / "seat-plan").write_text(plan, encoding="utf-8")
        refused = call(run, "run")
        assert refused["status"] == "pending" and refused["started"] is False, refused
        capacity = json.loads(book.read_text(encoding="utf-8"))["capacity"]
        assert capacity["available"] is False and reason in capacity["reason"], capacity
        assert launches.read_text(encoding="utf-8") == launched, plan
    (root / "seat-plan").write_text("exit 0", encoding="utf-8")
    seated = follow(run, "limit")
    assert seated["status"] == "ok" and launches.read_text(encoding="utf-8") != launched, seated
    after = json.loads(book.read_text(encoding="utf-8"))
    capacity = after.pop("capacity")
    assert capacity["available"] is True and capacity["observed_at"] > before["observed_at"], capacity
    assert after == before, "the seat supplier changed the account observation"
    assert (root / "seat-asked").read_text(encoding="utf-8") == "seat claude review mac\n"
    book.unlink()
    codex = [HERE / "worker.py", *lane[4:], "--codex-bin", root / "engine.sh", "snapshot"]
    viewed = subprocess.run(codex, input='{"host": "mac", "provider": "codex"}', capture_output=True, text=True, check=True)
    assert json.loads(viewed.stdout)["available"] is True, viewed


def writer_tree_contract(root: pathlib.Path, lane: list, follow) -> None:
    import subprocess
    import uuid

    def git(where: pathlib.Path, *command: str) -> str:
        return subprocess.run(["git", "-C", where, *command], check=True, capture_output=True, text=True).stdout.strip()

    def change(where: pathlib.Path, name: str, text: str, commit: bool = True) -> None:
        (where / name).write_text(text, encoding="utf-8")
        if commit:
            git(where, "add", name)
            git(where, "commit", "-q", "-m", name)

    def launched() -> list:
        return [json.loads(line) for line in (root / "launches").read_text(encoding="utf-8").splitlines()]

    clone = root / "clones" / "repo"
    lane += ["--role", "implementation"]
    first, resumed, broken = [str(uuid.uuid4()) for _ in range(3)]
    started = follow(first, "limit", branch="work")
    assert started["status"] == "ok", started
    native = launched()[-1][1]
    tree, = (root / "trees").glob("writer-*[!k]")
    change(tree, "ongoing", "half", commit=False)
    head = git(tree, "rev-parse", "HEAD")
    change(clone, "main-moved", "1")
    again = follow(resumed, "limit", branch="work", previous_run_id=first, previous_handle=started["handle"])
    assert again["status"] == "ok" and launched()[-1][1] == native, again
    assert git(tree, "rev-parse", "HEAD") == head and (tree / "ongoing").read_text(encoding="utf-8") == "half"
    (tree / "ongoing").unlink()
    for name, committed in (("committed", True), ("uncommitted", False)):
        change(tree, name, name, commit=committed)
        change(clone, "main-" + name, name)
        fresh = follow(str(uuid.uuid4()), "limit", branch="work")
        assert fresh["status"] == "ok", (name, fresh)
        git(tree, "merge-base", "--is-ancestor", git(clone, "rev-parse", "HEAD"), "HEAD")
        assert git(tree, "show", "HEAD:" + name) == name and not git(tree, "status", "--porcelain")
    assert "WIP Refs #7438" in git(tree, "log", "--format=%s").splitlines()
    change(tree, "clash", "ours", commit=False)
    change(clone, "clash", "theirs")
    launches = launched()
    refused = follow(broken, "limit", branch="work")
    assert refused["status"] == "errored" and launched() == launches, refused
    assert git(tree, "show", "HEAD:clash") == "ours" and not git(tree, "status", "--porcelain")
    log = (root / "state" / broken / "run.log").read_text(encoding="utf-8").splitlines()
    assert len(log) == 2 and "clash" in log[1], log
    del lane[-2:]


def adapter_contract(review: bool = False) -> None:
    import subprocess
    import tempfile
    import uuid

    with tempfile.TemporaryDirectory(dir=HERE) as directory:
        root = pathlib.Path(directory)
        linked_projects(root)
        clone = root / "clones" / "repo"
        for command in (["init", "-q", clone], ["-C", clone, "remote", "add", "origin", "https://github.com/lab/repo"],
                        ["-C", clone, "config", "user.name", "lab"],
                        ["-C", clone, "config", "user.email", "lab@example.invalid"]):
            subprocess.run(["git", *command], check=True)
        (clone / "kept").write_text("kept", encoding="utf-8")
        for command in (["add", "kept"], ["commit", "-q", "-m", "base"]):
            subprocess.run(["git", "-C", clone, *command], check=True)
        (root / "helper.py").write_text(LANE_HELPER, encoding="utf-8")
        (root / "engine.sh").write_text(f"exec python3 {HERE / 'worker.py'} engine \"$@\"\n", encoding="utf-8")
        now = datetime.datetime.now(datetime.timezone.utc)
        reset = (now + datetime.timedelta(days=3)).isoformat()
        accounts = [dict(id=name, kind="subscription", enabled=True, relogin=False, work=False, weekly_pct=50,
                         session_pct=88, weekly_reset_at=reset, session_reset_at=reset) for name in ("first", "second")]
        (root / "snapshot.json").write_text(json.dumps(
            {"observed_at": now.isoformat(), "available": True, "accounts": accounts}), encoding="utf-8")
        lane = [HERE / "lane_run.sh", "mac", HERE / "worker.py", root / "state", "adapter", "--machine", "mac",
                "--engine", root / "engine.sh", "--host-helper", root / "helper.py", "--clone-root", root / "clones",
                "--snapshot-file", root / "snapshot.json", "--workspace-root", root / "trees"]

        def call(run: str, mode: str, ask: dict = {}, **previous: object) -> dict:
            job = {**ask, "mode": mode, "accounts": {"running": None, "blocked": None}, "runs": [{"run_id": run, "item": {"issue": 7438}}],
                   "assignment": {**dict(provider="claude", model="m", effort="max", repo="lab/repo", base="HEAD"), **previous}}
            done = subprocess.run(lane, input=json.dumps(job), capture_output=True, text=True, check=True)
            return json.loads(done.stdout)["results"].get(run, {"status": "unknown"})

        def settled(run: str, mode: str, ask: dict = {}, **previous: object) -> dict:
            until = time.monotonic() + 20
            while (reply := call(run, mode, ask, **previous))["status"] == "pending" and time.monotonic() < until:
                time.sleep(0.02)
            return reply

        def follow(run: str, plan: str, **previous: object) -> dict:
            (root / "plan").write_text(plan, encoding="utf-8")
            return settled(run, "run", **previous)

        def dispatches(run: str) -> int:
            return (root / "state" / run / "run.log").read_text(encoding="utf-8").count("dispatch")

        if review:
            lane += ["--codex-bin", root / "engine.sh"]
            print(review_target_contract(root, follow))
            return
        limited, silent, retry, unproven = [str(uuid.uuid4()) for _ in range(4)]
        reached = follow(limited, "limit")
        launches = [json.loads(line) for line in (root / "launches").read_text(encoding="utf-8").splitlines()]
        assert reached["status"] == "ok" and list(reached["handle"]["blocked"]) == ["first"], reached
        assert [by[0] for by in launches] == ["first", "second"] and launches[1][1], launches
        failed = follow(silent, "silent")
        assert failed["status"] == "errored", failed
        again = follow(retry, "limit", previous_run_id=silent, previous_handle=failed["handle"])
        assert again["status"] == "ok", again
        lingering = follow(str(uuid.uuid4()), "linger")
        assert lingering["status"] == "ok", lingering
        confirmed = follow(str(uuid.uuid4()), "reinspect")
        assert confirmed["status"] == "ok", confirmed
        assert confirmed["handle"]["log"][-1].endswith("inspect turn=1 code=0"), confirmed
        doubted = follow(unproven, "unproven")
        assert doubted["status"] == "unknown", doubted
        stopped = call(unproven, "cancel")
        assert stopped["status"] == "cancelled", stopped

        (root / "plan").write_text("hold", encoding="utf-8")
        killed, unwatched, dropped = [str(uuid.uuid4()) for _ in range(3)]
        for run in (killed, unwatched, dropped):
            assert call(run, "run")["status"] == "pending"
            until = time.monotonic() + 20
            while not (root / "state" / run / "session").exists() and time.monotonic() < until:
                time.sleep(0.02)
            assert tool_alive(root / "state" / run)
        if sys.platform == "darwin":
            time.sleep(1.5)
        os.kill(int((root / "state" / killed / "session").read_text(encoding="utf-8")), 9)
        call(dropped, "cancel")
        crashed = settled(killed, "run")
        assert crashed["status"] == "invalid_result", crashed
        assert not tool_alive(root / "state" / killed), "the killed session left its tool running"
        assert settled(dropped, "cancel")["status"] == "cancelled"
        assert not tool_alive(root / "state" / dropped), "the cancelled session left its tool running"
        owner = json.loads((root / "state" / unwatched / "turn-1" / "owner.json").read_text(encoding="utf-8"))
        os.kill(owner["pgid"], 9)
        assert [call(unwatched, "run")["status"] for _ in range(3)] == ["pending"] * 3
        assert tool_alive(root / "state" / unwatched) and dispatches(unwatched) == 1
        orphan = follow(unwatched, "limit")
        assert orphan["status"] == "invalid_result" and dispatches(unwatched) == 1, orphan
        ask = {"ask_id": str(uuid.uuid4()), "say": "submit"}
        asked = settled(killed, "ask", ask)
        assert asked["status"] == "ok" and asked["ask_id"] == ask["ask_id"], asked
        assert asked["handle"]["session"] == crashed["handle"]["session"], asked
        writer_tree_contract(root, lane, follow)
        seat_contract(root, lane, call, follow)
    print(3)


def main() -> None:
    if sys.argv[1:2] == ["adapter"]:
        import lane_host_adapter

        lane_host_adapter.physical_host = lambda: "mac"
        lane_host_adapter.SEAT_S = 2
        lane_host_adapter.LINGER_S = 1
        del sys.argv[1]
        sys.exit(lane_host_adapter.main())
    if sys.argv[1:2] == ["engine"]:
        engine()
        return
    if sys.argv[1:] == ["lane-user-contract"]:
        lane_user_contract()
        return
    if sys.argv[1:] == ["adapter-contract"]:
        adapter_contract()
        return
    if sys.argv[1:] == ["review-target-contract"]:
        adapter_contract(review=True)
        return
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
