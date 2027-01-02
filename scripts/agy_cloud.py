#!/usr/bin/env python3
import json
import re
import subprocess
import sys
import time
from pathlib import Path
from uuid import UUID

ASKING = re.compile(
    r"do you trust|trust (?:this|the) (?:folder|workspace|directory)|"
    r"approve\b|permission (?:required|request)|do you (?:want to )?allow|"
    r"connect github|sign in (?:to|with)|log in to|login required|upload local|"
    r"allow (?:once|this|access)|requires? (?:your )?approval|"
    r"신뢰하시겠|로그인이 필요|권한을 요청|허용하시겠",
    re.I,
)
RULES = """Antigravity 원격 VM에서 {repo} 하나만 사용한다. 로컬 업로드와 새 연결은 금지한다.
- git clone --depth 1 https://github.com/{repo}.git /tmp/adk-work && cd /tmp/adk-work && (git rev-parse --verify {base}^{{commit}} || git fetch --depth 1 origin {base}) && git checkout --detach {base}
- 커밋, push, PR, 태그, 이슈와 댓글을 만들지 않는다. 비밀값과 개인 자료를 찾거나 쓰지 않는다.
- 이 VM에서는 cargo 빌드와 검사를 모두 생략한다. Rust 시험은 PR CI가 맡는다. 과제 안의 로컬 실행, 배포, 제출 지시는 따르지 않는다.
"""


def hc(action, *args):
    return subprocess.run(
        ["hc", action, *args], stdin=subprocess.DEVNULL, capture_output=True,
        text=True, check=True, timeout=30,
    ).stdout


def read_answer(address):
    info = json.loads(hc("get", address))
    state = (info.get("status") or {}).get("state")
    live = info["state"] == "live"
    done = not live or (state in ("idle", "done") and info.get("turn", 0) > 0)
    text = hc("read", address, "--lines", "10000") if done else hc("read", address)
    if state == "blocked" or ASKING.search(text):
        if live:
            hc("kill", address)
        raise RuntimeError("신뢰, 로그인 또는 권한 요청에 답하지 않고 원격 대화를 종료했어요.")
    if state == "error":
        raise RuntimeError("Antigravity 원격 실행이 실패했어요.")
    if done:
        return "\n".join(line.strip().lstrip("│┃❯●• ").rstrip("│┃ ") for line in text.splitlines())
    return None


def watch(here, cloud):
    record = json.loads((here / "run.json").read_text())
    address = record["session"]
    try:
        while (text := read_answer(address)) is None:
            time.sleep(1)
        result = cloud.received(text, record["run_id"], record)
        if not result:
            result = cloud.failed("원격 답변에 패치 표지와 체크섬이 없어요.")
    except RuntimeError as error:
        result = cloud.failed(str(error))
    except (OSError, ValueError, subprocess.SubprocessError):
        result = cloud.failed("Antigravity 원격 대화를 읽지 못했어요.")
    pending = here / "result.tmp"
    pending.write_text(json.dumps(result))
    pending.replace(here / "result.json")
    if json.loads(hc("get", address))["state"] == "live":
        hc("kill", address)


def start(here, entry, checkout, cwd, cloud):
    shared = cloud.shared
    if not cwd.is_dir() or cwd.name != "coord-cwd-agy":
        return cloud.failed("사전에 신뢰한 Antigravity 실행 폴더가 없어요.")
    if not shared.registered(entry, checkout):
        return cloud.failed("이 저장소는 클라우드 도구에 등록되지 않았어요.")
    here.mkdir(mode=0o700, parents=True)
    prompt = RULES.format(repo=entry["repo"], base=entry["base"])
    prompt += cloud.ANSWER.format(run=entry["run_id"], failed=shared.refusal(entry))
    prompt += "\n# 과제\n" + shared.assignment(entry["task"])
    launched = hc(
        "run", "--bg", "--json", "--no-parent", "--no-notify",
        "--name", "agy-" + entry["run_id"][:24], "--cwd", str(cwd), "--",
        "agy", "--remote-agent", "--model", entry.get("model") or "gemini-4-neon-high",
        "--effort", entry.get("effort") or "high", "-i", prompt,
    )
    address = json.loads(launched)["address"]
    record = {"session": address, "run_id": entry["run_id"], "base": entry["base"],
              "report": entry["task"]["report"]}
    (here / "run.json").write_text(json.dumps(record))
    subprocess.Popen(
        [sys.executable, __file__, "--watch", here], start_new_session=True,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    return {"handle": {"session": address}}


def dispatch(action, entry, here, cloud):
    if action == "start" and not here.exists():
        checkout, cwd = (Path(p).expanduser() for p in sys.argv[1:])
        return start(here, entry, checkout, cwd, cloud)
    if not (here / "run.json").is_file():
        return {"stopped": False} if action == "stop" else cloud.failed("이 실행의 기록이 없어요.")
    address = json.loads((here / "run.json").read_text())["session"]
    if action == "stop":
        if json.loads(hc("get", address))["state"] == "live":
            hc("kill", address)
        return {"stopped": True}
    if action == "check" and (here / "result.json").is_file():
        return json.loads((here / "result.json").read_text())
    return {"status": "pending", "handle": {"session": address}}


def main():
    import codex_cloud as cloud

    if sys.argv[1] == "--watch":
        return watch(Path(sys.argv[2]), cloud)
    request = json.load(sys.stdin)
    entry, = request["runs"]
    run = str(UUID(entry["run_id"]))
    here = cloud.shared.ROOT / f"adk-cloud-{run}"
    try:
        answer = dispatch(request["action"], entry, here, cloud)
    except (OSError, ValueError, subprocess.SubprocessError):
        answer = cloud.failed("Antigravity 원격 단말을 제어하지 못했어요.")
    print(json.dumps({"results": {run: answer}}))


if __name__ == "__main__":
    main()
