#!/usr/bin/env python3
import argparse
import datetime as dt
import http.client
import json
import os
import time
import uuid
from urllib.parse import urlencode


def require(ok, why):
    if not ok:
        raise SystemExit(why)


def request(path, data=None, *, public=False):
    headers = {"Content-Type": "application/json"}
    if not public:
        headers["Authorization"] = "Bearer " + os.environ["ADK_TEST_TOKEN"]
        headers["X-Agent-Id"] = args.agent
    conn = http.client.HTTPConnection("127.0.0.1", args.port, timeout=20)
    try:
        body = None if data is None else json.dumps(data).encode()
        conn.request("GET" if data is None else "POST", "/api" + path, body, headers)
        response = conn.getresponse()
        require(200 <= response.status < 300, f"시험 API 요청 실패 HTTP {response.status}")
        return json.load(response)
    finally:
        conn.close()


def witness():
    identity = request("/health", public=True).get("test_instance") or {}
    require(identity.get("schema") == 1 and identity.get("live_ready") is False
            and identity.get("port") == args.port and identity.get("head") == args.head
            and identity.get("nonce"), "지정한 커밋의 시험 인스턴스를 확인하지 못했습니다.")
    return identity["nonce"]


def api(path, data=None):
    require(witness() == nonce, "시험 인스턴스가 바뀌었습니다.")
    return request(path, data)


def until(read, message):
    end = time.monotonic() + 1800
    while time.monotonic() < end:
        result = read()
        if result:
            return result
        time.sleep(12)
    raise SystemExit(message)


def pipeline():
    writer = {"agent": args.agent, "provider": "claude"}
    judge = {"agent": args.judge or args.agent, "provider": "codex"}
    return {
        "pipeline": "code",
        "roles": {"designer": [writer], "implementer": [writer], "verifier": [judge]},
        "stages": [
            {"id": "design", "name": "설계", "optional": True, "outputs": {"plan": "data"},
             "level": ["high", "top", "상", "극상"],
             "run": {"agent": "designer", "brief": "한 줄 자료의 생성 순서를 plan 객체로 내세요."}},
            {"id": "implement", "name": "구현", "needs": ["design"], "limit": 5,
             "outputs": {"commit": "commit"},
             "run": {"agent": "implementer", "brief":
                     "격리된 시험 작업 트리에서 probe.txt만 만들어 로컬 커밋을 내세요. "
                     "파일은 ready 다섯 바이트로 쓰되 검증 피드백을 받으면 그에 맞춰 고치세요. "
                     "외부 전송과 푸시는 금지합니다. Refs #7438"}},
            {"id": "verify", "name": "확인", "judges": "implement",
             "criteria": [{"id": "line", "text": "probe.txt는 ready와 LF 하나로 된 여섯 바이트다."}],
             "run": {"agent": "verifier", "brief":
                     "시험용 임시 폴더에 기대 파일을 직접 만들고 커밋의 파일과 바이트 단위로 비교하세요. "
                     "확인한 길이와 마지막 바이트를 reason에 적으세요. "
                     "item.input.device가 true이면 전용 시험 기기의 출력도 필요합니다. "
                     "기기는 별도로 제공된 경우에만 쓰고 모의 결과로 대체하지 마세요."}}
        ]
    }


def timeline(item):
    query = urlencode({"project": project, "from": start.isoformat(),
                       "to": (dt.datetime.now(dt.timezone.utc) + dt.timedelta(minutes=1)).isoformat()})
    items = api("/project-timeline?" + query)["items"]
    return next(row["runs"] for row in items if row["id"] == item)


def exercise(item, level, revision, *, blocked=False, seed=False):
    path = root + "/items"
    api(path, {"id": item, "title": "한 줄 자료 시험 " + item, "priority": "1", "level": level,
               "input": {"device": blocked}, "acceptance": [{"id": "line", "text": "한 줄 자료를 만든다."}]})

    def finished():
        status = api(path + "/" + item)["item"]["status"]
        require(status not in ("failed", "cancelled"), f"{item} 실행 중단")
        if status in ("done", "needs_decision"):
            require(status == ("needs_decision" if blocked else "done"), f"{item} 종결 상태 불일치")
            return True

    until(finished, f"{item} 실행 시간 초과")
    runs = timeline(item)
    designs = [r for r in runs if r["stage_id"] == "design"]
    require(len(designs) == int(level in ("high", "top")), f"{item} 설계 횟수 불일치")
    require(all(r["outcome"] == "passed" for r in designs), "설계 미완료")
    for row in runs:
        run = api("/project-runs/" + row["id"])["run"]
        require(run["pipeline_revision_id"] == revision, "실행한 판 불일치")
    checks = [r for r in runs if r["stage_id"] == "verify" and not r["decision"]]
    require(checks, "확인 실행 없음")
    outcomes = [row["outcome"] for row in checks]
    expected = ["needs_decision"] if blocked else (["failed", "passed"] if seed else ["passed"])
    require(outcomes == expected, f"{item} 확인 결과 불일치")
    require(sum(row["decision"] for row in runs) == int(blocked), f"{item} 사람 개입 여부 불일치")
    require(sum(row["stage_id"] == "implement" for row in runs) == 1 + int(seed),
            f"{item} 구현 횟수 불일치")
    for row in checks:
        report = api("/project-runs/" + row["id"])["run"]["verdict"]["report"]
        if blocked:
            require("기기" in report["question"] and report["options"], "질문에 기기 사유 또는 선택지 누락")
            require(not any(r["had_failure"] or r["returned"] for r in runs), "준비 불가를 실패로 처리")
        else:
            mark = report["criteria"][0]
            require(mark["id"] == "line" and mark.get("reason", "").strip(), "관찰 근거 누락")
            require(mark["pass"] == (row["outcome"] == "passed"), "관찰과 결과 불일치")
    print(f"{item} 설계 {len(designs)}회, 확인 {len(checks)}회, 판과 결과 일치", flush=True)


def run_test():
    definition = pipeline()
    api("/projects", {"project": {"id": project, "name": "한 줄 자료 확인 " + project,
                                  "workspace_id": args.workspace, "repo": args.repo,
                                  "status": "active", "max_active_items": 1},
                      "pipeline": definition})
    print(f"시험 프로젝트 {project}", flush=True)
    path = root + "/pipeline"
    previous = api(path)["pipeline"]
    exercise("hard", "high", previous["id"], seed=True)
    exercise("easy", "small", previous["id"], seed=True)

    def latest():
        return api(path + "/revisions")["revisions"][0]

    until(lambda: "구현 설명 시험 중" in latest()["reason"], "설명 시험 시작 미확인")
    for item in ("one", "two", "three"):
        exercise(item, "small", previous["id"])
    until(lambda: latest()["revision"] > previous["revision"], "새 판 미확인")
    new = api(path)["pipeline"]
    require(new["actor"] == "server" and new["revision"] == previous["revision"] + 1
            and "재발 없음" in new["reason"], "자동 승격 근거 부족")
    require(new["definition"]["stages"][1]["run"]["brief"] != definition["stages"][1]["run"]["brief"],
            "구현 설명이 바뀌지 않았습니다.")
    exercise("promoted", "top", new["id"])
    exercise("device", "small", new["id"], blocked=True)
    print("새 판 재발 없음. 기기 미제공 일감은 질문 상태로 남겼습니다.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=(
        "ADK_TEST_TOKEN을 환경으로 받습니다. 전용 시험 저장소와 구현·확인 담당이 필요합니다. "
        "시험 프로젝트 하나를 만들고 마지막 기기 질문은 답하지 않은 상태로 둡니다."))
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--head", required=True, help="시험 서버 커밋 전체 해시")
    parser.add_argument("--workspace", required=True)
    parser.add_argument("--repo", required=True, help="시험 서버에만 등록한 폐기 가능 저장소")
    parser.add_argument("--agent", required=True, help="구현 담당 ID")
    parser.add_argument("--judge", help="확인 담당 ID가 구현 담당과 다를 때 지정")
    args = parser.parse_args()
    require(os.getenv("ADK_TEST_TOKEN"), "시험 API 인증 환경이 필요합니다.")
    require(1 <= args.port <= 65535 and args.port != 15433, "시험 HTTP 포트를 지정하세요.")
    require(len(args.head) == 40, "전체 커밋 해시가 필요합니다.")
    project = "probe-" + uuid.uuid4().hex[:12]
    root = "/projects/" + project
    start = dt.datetime.now(dt.timezone.utc) - dt.timedelta(minutes=1)
    try:
        nonce = witness()
        run_test()
    except (OSError, http.client.HTTPException, ValueError, KeyError, TypeError, IndexError, StopIteration):
        raise SystemExit("시험 연결이나 API 응답 형식을 확인하세요.") from None
