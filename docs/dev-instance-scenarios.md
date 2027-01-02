# 시험 인스턴스 시나리오 목록

착지 묶음 head를 확인할 때 시험 인스턴스에서 돌리는 시나리오다. 인스턴스 기동·정리 절차는
`docs/dev-instance.md`를 따른다(`scripts/dev-instance.sh up` → 시나리오 → `down`).
시나리오마다 보고서에 `DEV_VERIFY <key> <head 앞 10자> OBSERVED in=<입력 msg id> out=<응답 msg id>`
한 줄을 쓴다. 인스턴스가 뜨지 않으면 `DEV_INSTANCE_DOWN <key> <사유>`를 쓴다.

새 행은 배포 뒤 확인에서 실패한 사례가 나올 때마다 하나씩 더한다. 추가 계기 열에 그 사례를 적는다.

| 시나리오 | 명령 | OBSERVED 판정 | 추가 계기 |
| --- | --- | --- | --- |
| Claude 셀 driver 턴 1회 | `python3 -m scripts.dev_instance.driver --instance <uuid> --provider claude` | 출력 JSON `status`가 `OBSERVED`이고 종료 코드 0. `UNEVALUABLE(*)`는 실패로 센다 | #8894: 빈 tmux server의 `has-session` `no current target`을 probe 실패로 읽어 턴이 `pane_unobserved`로 거절됐다(driver `UNEVALUABLE(admission)`) |
| E-50 `/clear` | 시험 인스턴스에서 돌리지 않고 운영 셀에 시험 메시지를 보내지 않는다 — `scripts/e2e/run_tui_relay.py`의 `cell_default_agent`가 운영 E2E agent `adk-claude-tui-e2e`를 가리키므로 운영 배포 뒤 `scripts/e2e/post_deploy_smoke.sh` 전용이다. 준비 기한(`POST_DEPLOY_SMOKE_GATEWAY_READY_S`, 기본 120초)은 초기 `/api/health`·`/api/health/detail` 점검, `run_tui_relay.py --health-ready-deadline-s <초>`, `post_deploy_turn_smoke.py preflight --deadline-s <초>`, `cell-reset --deadline-s <초>`에 전달한다. 옵션 확인은 `python3 scripts/e2e/run_tui_relay.py --help`와 `python3 scripts/e2e/post_deploy_turn_smoke.py preflight --help`로 한다 | 묶음 head 확인은 Claude 셀 driver 턴 1회 행으로 한다. 배포 전용 스모크에서 일시적 HTTP 503이 기한 내 200으로 회복하면 실패 0건·정상 200 본문으로 진행하고, 기한 초과 지속 503은 초기 API 점검에서 1회 `FAIL`(지속 시간·시도 수 표시) 및 `preflight` `rc=2`(미준비)로 구분하며, 500 등 비-503은 재시도 없이 즉시 실패한다 | `/clear` 뒤 세션 교체·첫 턴 전달(`tests/e2e/tui_relay/scenarios/E-50-claude-clear-and-turns.yaml`)과 #10158 배포 직후 일시적 HTTP 503(`db_slow`) 거짓 실패 방지 |
| 진행 중 추가 입력·완료 전환 (`#13323-live-steered`) | `--acp-agents`로 띄운 시험 인스턴스의 Claude·Codex·Antigravity 채널 및 새 스레드에서 답변 진행 중 추가 입력을 보내고 완료까지 대시보드 대화·Discord로 확인 | 진행 중 대화 본문에 접수된 추가 입력이 표시되고, 완료 직후 원본 입력 출처와 본문이 중복 0건으로 유지되며 다른 스레드에 혼입되지 않는다 | #13323: 진행 중 접수된 추가 입력을 대화 본문에 합치고 완료 직후 원본 입력 출처를 먼저 확정하도록 변경(`src/services/chat/answer/agy/live.rs`, `projection.rs`) |
| 진행 중 예약 입력 표시 (`#13323-live-routine`) | `features.routines: true` 시험 인스턴스의 Claude·Codex·Antigravity 채널에서 답변 진행 중 예약 입력 실행 뒤 완료까지 대시보드 대화·Discord로 확인 | 답변 중 예약 입력이 즉시 올바른 위치에 표시되고 완료 뒤에도 중복이나 누락이 없다 | #13323: 답변 중 예약 입력의 진행 중·완료 후 대화 본문 표시 전환 확인(`src/services/chat/answer/agy/live.rs`, `projection.rs`) |

## 기능별 화면 확인 목록 (`SCREEN_CHECK`)

코드를 바꾼 뒤 시험 서버에서 무엇을 볼지 기능별로 바로 고르기 위한 목록이다(#13508).

- **리뷰어**: 첫 리뷰에서 바뀐 기능에 맞는 항목을 아래 목록에서 골라 `SCREEN_CHECK <항목 ID>: <볼 것>` 줄로 빠짐없이 적는다. 목록에 없는 새 화면만 한 줄로 직접 적는다.
- **구현·수리**: 사용자에게 보이는 화면·카드·명령의 진입 경로·표시·주의점을 바꿨으면 아래 명령으로 시험 서버에서 확인하고, 달라진 내용은 **같은 PR에서 이 목록도 함께 갱신**한다.
- **목록 추가 기준**: 새 항목은 시험 서버에서 명령을 직접 실행해 적힌 화면이 실제로 나온 것만 넣는다.

### 선정 근거 (최근 7일 `git log` 기준)

기준 커밋 `origin/main` `a551d6c049`, 기간 `2026-12-26 16:15 KST ~ 2027-01-02 16:15 KST`의 first-parent 커밋 1,256건(`git log HEAD --since=2026-12-26T16:15:00+09:00 --first-parent --diff-merges=first-parent`)에서 사용자 체감 기능별 변경 횟수를 세어 상위 10개를 골랐다.

| 순위 | 항목 ID | 기능 | 7일 커밋 수 | 집계 코드 경로 |
| --- | --- | --- | --- | --- |
| 1 | `turn-relay` | Discord 대화 턴 왕복·답변 전달 | 334 | `src/services/tui_o/`, `src/services/chat/answer/`, `src/services/chat/input/`, `src/services/agy_acp/` |
| 2 | `session-switch` | Discord AI 전환·세션 제어 | 219 | `src/services/discord/commands/`, `src/services/chat/actions/`, `src/services/chat/session/` |
| 3 | `projects-board` | 프로젝트 보드·일감·단계 | 176 | `dashboard/src/components/projects/`, `dashboard/src/api/projects*`, `src/server/routes/projects*`, `src/services/project_engine/` |
| 4 | `agents-console` | 에이전트 목록·대화·스킬 | 131 | `dashboard/src/components/agent-manager/`, `dashboard/src/components/AgentManagerView*`, `dashboard/src/components/SkillCatalog*`, `src/server/routes/agents*` |
| 5 | `discord-cards` | Discord 답 아래 버튼·카드·세션 선택 | 110 | `src/services/discord/button_cards*`, `src/services/discord/session_choice*`, `src/services/discord/subagent_card*` |
| 6 | `routines-schedule` | 루틴·예약 카드 | 87 | `dashboard/src/components/RoutinesPageView*`, `dashboard/src/api/routines*`, `src/server/routes/routines*`, `src/services/routines/` |
| 7 | `decisions-forum` | 결정 포럼·결정 카드 | 71 | `dashboard/src/components/decisions/`, `dashboard/src/api/decisions*`, `src/services/chat/decisions*`, `src/services/discord/decisions*`, `src/server/routes/decisions*` |
| 8 | `home-mobile-shell` | 홈·내 작업·모바일 셸 | 54 | `dashboard/src/components/home/`, `dashboard/src/components/tasks/`, `dashboard/src/components/dashboard/`, `dashboard/src/app/` |
| 9 | `settings-connections` | 설정·기기 연결·온보딩 | 37 | `dashboard/src/components/settings/`, `dashboard/src/components/SettingsView*`, `dashboard/src/components/onboarding/`, `dashboard/src/components/OnboardingWizard*`, `src/server/routes/settings*`, `src/server/routes/phones*` |
| 10 | `desktop-handoff` | 화면 넘겨받기·원격 조작 | 31 | `src/server/routes/desktop_handoff*`, `dashboard/src/handoff/` |

- 제외 참고: `sidecars/voice/`(67건)는 `scripts/dev-instance.sh`에 음성 sidecar와 음성 봇이 포함되지 않아 시험 서버 실행 검증 목록에서 뺐다.

### 공통 준비

1. `docs/dev-instance.md` 절차로 격리 시험 인스턴스를 띄운다(`prepare` → `credential` → `validate` → `up`). Codex 턴을 돌리려면 `prepare`에 `--codex-login --codex-slot 1`을 붙이고, 공식 통신 방식(기본값)으로 턴을 돌리려면 `--acp-agents`를 붙인다(화면 방식만 볼 때는 채널에 `!tuimode on`을 보낸다).
2. CI 빌드 바이너리는 `CARGO_MANIFEST_DIR`이 로컬과 달라 `<instance_root>/dashboard/dist`가 비어 있다. 대시보드 화면을 보려면 `up` 뒤 빌드된 `dashboard/dist`를 `<instance_root>/dashboard/dist`로 복사하고, `down` 전에 지운다.
3. 원격 Linux/WSL 시험 서버의 대시보드(포트 `<port>`, 기본 `18791`~`18806`)를 맥의 `ego-browser`로 열 때는 `ssh -L <port>:127.0.0.1:<port> <시험-호스트>`로 로컬 포트를 연결한다.
4. 아래 명령의 `<uuid>`, `<port>`, `<ch>`는 `prepare` 출력 JSON의 `instance_id`, `api.port`, `profile.channels[0]`(Claude 시험 채널)으로 바꾼다.

### 1. `turn-relay` — Discord 대화 턴 왕복·답변 전달

- **진입 방법**: `scripts/dev-instance.sh up` 완료 및 `logs/dcserver.stdout.log`의 `Reconcile complete — intake open` 확인 뒤, 시험 채널과 새 스레드(`adk-test-<uuid>`)에 드라이버로 턴을 보낸다.
- **시험 서버 명령**:

```sh
python3 -E -s -m scripts.dev_instance.driver --instance <uuid> --provider codex --timeout 180
```

- **볼 것**: 출력 JSON의 `status`가 `OBSERVED`이고 종료 코드 0인지, 생성된 시험 스레드에서 `first_turn`·`followup_turn`(`same_session: true`)·`stop`·`clear`·`post_clear_turn`이 모두 `ok: true`이고 입력 메시지에 ✅ 반응이 붙는지, `hc_session: true`와 `transcript_persisted: true`가 확인되는지 본다.
- **무인 프로젝트의 거절 안내**는 아래 `projects-board`의 쓰기 요청으로 Claude·Codex·Antigravity(agy)에서 한 번씩 확인한다. 각 AI가 거절된 요청의 내용과 거절 사유, 실제 작업 폴더 경로를 전달받고 같은 대화에서 그 폴더 안의 작업을 끝내는지 본다.
- **실행 복구 후**에도 같은 프로젝트의 권한 요청이 즉시 거절되고 같은 대화에서 작업이 이어지는지 확인한다.
- **볼 것**: 출력 JSON의 `status`가 `OBSERVED`이고 종료 코드 0인지, 생성된 시험 스레드에서 `first_turn`·`followup_turn`(`same_session: true`)·`stop`·`clear`·`post_clear_turn`이 모두 `ok: true`이고 입력 메시지에 ✅ 반응이 붙는지, `hc_session: true`와 `transcript_persisted: true`가 확인되는지 본다. 진행 중 추가 입력·예약 입력 변경은 위 표의 `#13323-live-steered`·`#13323-live-routine` 시나리오로 Claude·Codex·Antigravity의 진행 중 표시, 완료 직후 원본 입력 유지·중복 0건, 스레드 격리를 함께 본다.
- **자주 틀리는 점**: `prepare`에 `--codex-login --codex-slot 1`을 빠뜨리면 Codex 드라이버가 전송 전에 `UNEVALUABLE(codex_login)`으로 거절한다. 기본값이 공식 통신 방식(ACP)이라 `prepare`에 `--acp-agents`를 빼고 실행하면 `BeforeKey(AcpSetup)`에서 입력이 멈춘다. 화면 방식을 시험할 때는 먼저 해당 채널에 `!tuimode on`을 보내 전환해야 한다. Claude 경로까지 같이 돌릴 때는 `prepare`에 `--acp-agents`와 유효한 `--claude-login` 슬롯을 함께 넘긴다. macOS에서 `~/.adk/release/` 하위 작업 나무나 `/tmp` 심볼릭 링크 경로를 넘기면 `prepare`가 거절한다.

### 2. `session-switch` — Discord AI 전환·세션 제어 (`/switch`·`/clear`·`!tuimode`·`!terminal`)

- **진입 방법**: 시험 서버의 Claude 또는 Codex 시험 채널에 `!tuimode`, `!tuimode on`, `!tuimode off`, `!terminal hc` 명령을 보내고 봇 답장을 확인한다.
- **시험 서버 명령**:

```sh
python3 - <uuid> <<'PY'
import sys, time
from pathlib import Path
from scripts.dev_instance import driver_admission, discord_rest

deadline = time.monotonic() + 30
adm = driver_admission.admit(Path.home() / ".adk/dev/instances", sys.argv[1], deadline)
client = discord_rest.Client(adm, deadline)
ch = client.select_parent("claude")
for cmd in ("!tuimode", "!terminal hc"):
    sid = client.send_prompt(ch, cmd)
    for _ in range(10):
        time.sleep(1)
        msgs = client._request("notify", "GET", f"/channels/{ch}/messages?after={sid}&limit=10")
        hit = next((m["content"] for m in reversed(msgs)
                    if m.get("author", {}).get("id") == adm.manifest["profile"]["bots"]["claude"] and m.get("content")), None)
        if hit:
            print(cmd, "->", hit)
            break
PY
```

- **볼 것**: `!tuimode`가 현재 모드(`공식 통신 방식 (기본값)` 또는 화면 방식)를 답하고, `!terminal hc`가 현재 터미널 엔진 상태를 답하는지 본다. Codex 채널에서는 `select_parent("codex")`와 `bots["codex"]`로 `!tuimode on` 답장을 확인한다.
- **자주 틀리는 점**: `client.select_parent(...)`를 호출하지 않고 `send_prompt`를 부르면 `unselected input target refused`로 거절된다. `Reconcile complete — intake open` 전에 전환 명령을 보내면 복구 중으로 거절된다.

### 3. `projects-board` — 프로젝트 보드·일감·단계 (`/projects`)

- **진입 방법**: 대시보드 `http://127.0.0.1:<port>/projects`(단축키 `5`)에서 목록을 보고, 프로젝트 카드를 눌러 `/projects?id=<프로젝트 ID>` 보드로 들어간다.
- **시험 서버 명령**:

```sh
curl -sf -X POST http://127.0.0.1:<port>/api/projects \
  -H 'Content-Type: application/json' -H 'X-Agent-Id: claude' \
  -d '{"project":{"id":"screen-check-demo","workspace_id":"lab","name":"화면 확인 샘플","decision_agent":"claude"},"pipeline":{"pipeline":"screen-check-demo","roles":{"worker":[{"agent":"claude","provider":"claude"}]},"stages":[{"id":"draft","name":"초안","outputs":{"note":"data"},"run":{"agent":"worker","brief":"샘플 단계"}}]}}'
curl -sf -X POST http://127.0.0.1:<port>/api/projects/screen-check-demo/items \
  -H 'Content-Type: application/json' -H 'X-Agent-Id: claude' \
  -d '{"id":"sample-1","title":"시험 서버 보드 표시 확인"}'
ego-browser nodejs <<'EOF'
const task = await createTaskSpace("adk-check-projects");
const page = task.page("p1");
await page.goto("http://127.0.0.1:<port>/projects?id=screen-check-demo");
await page.waitForTimeout(1000);
console.log(await page.evaluate(() => ({
  url: location.pathname + location.search,
  text: document.body.innerText.replace(/\s+/g, " ").trim().slice(0, 240),
  overflowX: document.documentElement.scrollWidth > window.innerWidth,
})));
await task.finish({ keep: [] });
EOF
```

- **볼 것**: `/projects` 목록에 프로젝트 카드(`화면 확인 샘플`, `1개 중 0개 끝남`)가 보이고, `/projects?id=screen-check-demo`에서 제어 막대(`일감 추가`, `프로젝트 시작`), 보기 탭(`보드`, `목록`, `타임라인`, `파이프라인`), `시작 전 1` 열의 일감 카드가 가로 넘침 없이 보이는지 확인한다.
- **로그인 알림**: 활성 프로젝트의 일감이 AI 로그인 대기에 들어가면 담당 봇 카드에서 다시 로그인하라는 안내, 제공자와 일감 제목, 프로젝트 이름을 확인한다. 외부에서 열 수 있는 대시보드 주소를 설정한 경우 `프로젝트 보기`로 해당 보드를 연다. 같은 프로젝트에서 같은 제공자의 로그인을 기다리는 일감이 여럿이면 대표 일감 하나를 표시한다.
- **무인 프로젝트**의 일감에서 허용된 작업 폴더 밖의 시험용 경로에 파일 쓰기를 시도한다. 추가 권한 요청이 승인이나 카드 대기 없이 즉시 거절되는지 확인하고, 보드에서 일감이 계속 진행되는지 본다.
- **볼 것**: `/projects` 목록에 프로젝트 카드(`화면 확인 샘플`, `1개 중 0개 끝남`)가 보이고, `/projects?id=screen-check-demo`에서 제어 막대(`일감 추가`, `프로젝트 시작`), 보기 탭(`보드`, `목록`, `타임라인`, `파이프라인`), `시작 전 1` 열의 일감 카드가 가로 넘침 없이 보이는지 확인한다. 타임라인에서 밝은/어두운 테마의 막대 글자 대비·실패/지연 무늬와 범례, 키보드 초점·단계별 시간 읽기·현재 위치 목록을 데스크톱과 390px 폭에서 확인한다.
- **자주 틀리는 점**: 상세 주소는 `/projects/<id>`가 아니라 `/projects?id=<id>`다. `/projects/<id>`로 들어가면 없는 경로로 판정되어 `/home`으로 돌아간다. `POST /api/projects`는 `X-Agent-Id` 헤더가 없으면 `403 actor_required`가 나고, `pipeline` 정의의 `outputs` 값은 `commit`·`file`·`data`만 허용한다.

### 4. `agents-console` — 에이전트 목록·대화·스킬 (`/agents`)

- **진입 방법**: 대시보드 `http://127.0.0.1:<port>/agents`(단축키 `6`)와 하위 탭(`스킬`, `프롬프트·앵커`, `/agents/diagnosis`)으로 들어간다.
- **시험 서버 명령**:

```sh
curl -sf http://127.0.0.1:<port>/api/agents | head -c 400
ego-browser nodejs <<'EOF'
const task = await createTaskSpace("adk-check-agents");
const page = task.page("p1");
await page.goto("http://127.0.0.1:<port>/agents");
await page.waitForTimeout(1000);
console.log(await page.evaluate(() => ({
  title: document.title,
  text: document.body.innerText.replace(/\s+/g, " ").trim().slice(0, 240),
  overflowX: document.documentElement.scrollWidth > window.innerWidth,
})));
await task.finish({ keep: [] });
EOF
```

- **볼 것**: `에이전트 · AgentDesk` 제목, `에이전트 / 스킬 / 프롬프트·앵커` 탭, 상태 요약(`전체 2`, `작업 중`, `기다림`, `쉬는 중`, `세션 없음`)과 `Test Claude`·`Test Codex` 카드가 표시되는지 본다. 대화 날짜 구분에 읽을 이름이 있으며 검색 결과와 최신으로 이동할 때 해당 대화로 키보드 초점도 이동하는지 확인한다.
- **자주 틀리는 점**: 시험 인스턴스의 에이전트 ID는 운영 이름(`project-agentdesk`)이 아니라 프로필이 만든 `claude`·`codex`다. `dashboard/dist`를 복사하지 않은 시험 서버에서는 `/api/agents`는 200인데 `/agents` 화면은 빈 응답이 나온다.

### 5. `discord-cards` — Discord 답 아래 버튼·카드·세션 선택

- **진입 방법**: 시험 서버의 `POST /api/discord/card`로 시험 채널에 A2UI 카드를 보내고, Discord REST로 실제 게시된 Components V2 구조를 확인한다.
- **시험 서버 명령**:

```sh
MSG_ID=$(curl -sf -X POST http://127.0.0.1:<port>/api/discord/card \
  -H 'Content-Type: application/json' \
  -d '{"channel_id":"<ch>","card":{"version":"1.0","createSurface":{"surfaceId":"screen-check-smoke","catalogId":"https://openui.com/catalogs/channels","components":[{"component":"Card","id":"root","children":["heading","desc","go","copy"]},{"component":"Header","id":"heading","text":"시험 화면 카드"},{"component":"Text","id":"desc","text":"버튼과 본문이 함께 표시되는지 확인해요."},{"component":"Button","id":"go","child":"label","action":{"event":{"name":"confirm"}}},{"component":"Text","id":"label","text":"확인"},{"component":"CopyButton","id":"copy","label":"예시 복사","text":"echo hello"}]}}}' \
  | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["message_ids"][0]); assert d["ok"] and not d["fallback"]')
python3 - <uuid> "$MSG_ID" <<'PY'
import json, sys, time
from pathlib import Path
from scripts.dev_instance import driver_admission, discord_rest

deadline = time.monotonic() + 20
adm = driver_admission.admit(Path.home() / ".adk/dev/instances", sys.argv[1], deadline)
client = discord_rest.Client(adm, deadline)
ch = adm.manifest["profile"]["channels"][0]
m = client._request("notify", "GET", f"/channels/{ch}/messages/{sys.argv[2]}")
def walk(nodes):
    for n in nodes:
        yield n
        yield from walk(n.get("components", []))
flat = list(walk(m.get("components", [])))
types = [n.get("type") for n in flat]
buttons = [n.get("custom_id") for n in flat if n.get("type") == 2]
print("flags=", m.get("flags"), "types=", types, "buttons=", buttons)
assert any(isinstance(cid, str) and cid.startswith("a2c:") for cid in buttons)
assert any(isinstance(cid, str) and cid.startswith("a2y:") for cid in buttons)
PY
```

- **볼 것**: API 응답이 `ok: true`, `fallback: false`이고 `message_ids`가 돌아오는지, Discord 메시지에 Components V2 플래그(`flags`에 `32768` 포함)와 컨테이너(`type: 17`)·텍스트(`type: 10`)·버튼(`type: 2`, `custom_id: a2c:...`)이 들어 있는지 확인한다.
- **권한 카드**는 무인 프로젝트에서 0건이어야 한다. 사람이 직접 쓰는 시험 채널에서는 같은 요청에 기존 권한 카드가 뜨고, 10분 동안 누르지 않으면 요청이 자동 거절되고 안내가 표시되는지 확인한다.
- **CopyButton 확인**: 위 카드에 복사 단추(`type: 2`, `custom_id: a2y:...`)도 함께 나타난다. 시험 채널에서 복사 단추를 두 번 누르면 각각 누른 사람에게만 `echo hello`가 그대로 보이고, 카드가 닫히거나 에이전트 턴이 시작되지 않아야 한다. 24시간이 지난 단추는 거절하는지 별도로 확인한다. 긴 글은 정확히 2,000 UTF-16 단위 이하씩 최대 다섯 메시지, 그보다 길면 `copy.txt`로 돌려주는지 확인한다.
- **화면 넘기기 카드 확인**: `agentdesk screen-handoff --channel <ch> ...` 요청에서 브라우저 필수 대상(`--expect-text` 또는 `--ego-space`·`--ego-tab`) 누락, 대상 창 가림, 기대 문구 없음, 배포·재시작 대기(`handoff_browser_target_required`·`remote_unavailable`·`handoff_restart_pending`)로 거절되면 사유 안내만 돌아오고 시험 채널에 카드가 게시되지 않아야 한다. 이미 게시된 카드의 `화면 열기`가 가림·기대 문구 불일치·배포 중으로 실패하면 다른 앱 제목을 드러내지 않는 안전한 이유와 재준비 요청이 돌아오며 카드는 닫히지 않고 남고, 대상 창을 다시 준비한 뒤 같은 카드에서 다시 열 수 있어야 한다.
- **자주 틀리는 점**: 컴포넌트 수가 40개를 넘거나 접힌 본문을 합쳐 UTF-16 4,000자를 넘기면 `fallback: true`가 되어 버튼 없는 일반 글로 내려간다. `accentColor`를 문자열(`"#5865F2"`)로 적으면 거부되므로 정수(`5793266`)로 넘겨야 한다.

### 6. `routines-schedule` — 루틴·예약 카드 (`/routines`·Discord 예약)

- **진입 방법**: 시험 프로필에 `"features": {"routines": true}`를 켜고 `POST /api/routines`로 예약을 만든 뒤 대시보드 `http://127.0.0.1:<port>/routines`(단축키 `7`)에서 확인한다.
- **시험 서버 명령**:

```sh
DUE_AT=$(python3 -c 'from datetime import datetime, timedelta, timezone; kst=timezone(timedelta(hours=9)); print((datetime.now(kst)+timedelta(days=1)).replace(microsecond=0).isoformat())')
curl -sf -X POST http://127.0.0.1:<port>/api/routines \
  -H 'Content-Type: application/json' \
  -d "{\"agent_id\":\"claude\",\"requester_channel_id\":\"<ch>\",\"name\":\"시험 화면 확인 예약\",\"prompt\":\"시험 서버 예약 카드 표시 확인\",\"next_due_at\":\"$DUE_AT\",\"one_shot\":true}"
curl -sf http://127.0.0.1:<port>/api/routines | head -c 400
ego-browser nodejs <<'EOF'
const task = await createTaskSpace("adk-check-routines");
const page = task.page("p1");
await page.goto("http://127.0.0.1:<port>/routines");
await page.waitForTimeout(1000);
console.log(await page.evaluate(() => ({
  title: document.title,
  text: document.body.innerText.replace(/\s+/g, " ").trim().slice(0, 260),
  overflowX: document.documentElement.scrollWidth > window.innerWidth,
})));
await task.finish({ keep: [] });
EOF
```

- **볼 것**: `켜짐 1/1`, `실행 시간표`(24시간·7일·한국 시간), `반복 예약` 목록에 등록한 예약(`시험 화면 확인 예약`, `지정 시각`, `Test Claude`)과 `새 루틴`·필터(`전체`/`켜짐`/`일시정지`/`연결 해제`)가 보이는지 확인한다.
- **자주 틀리는 점**: `GET /api/routines`에 일반 셸에서 `caller_channel_id`를 붙이면 `403 routine_turn_required`가 나온다(봇 예약 턴 밖 조회는 쿼리를 생략한다). 기본 프로필은 `routines.enabled: false`라 실제 실행까지 보려면 프로필 `features.routines: true`가 필요하다.

### 7. `decisions-forum` — 결정 포럼·결정 카드 (`/decisions`·Discord 결정)

- **진입 방법**: `POST /api/decisions`로 시험 결정(`record_only: true`)을 올린 뒤 `GET /api/decision-inbox?status=all`과 대시보드 `http://127.0.0.1:<port>/decisions`(단축키 `2`)에서 확인한다.
- **시험 서버 명령**:

```sh
OWNER_CAP=$(python3 -c 'import secrets; print(secrets.token_hex(32))')
curl -sf -X POST http://127.0.0.1:<port>/api/decisions \
  -H 'Content-Type: application/json' -H "X-AgentDesk-Decision-Owner: $OWNER_CAP" \
  -d '{"ref":"screen-check-smoke-01","agent_id":"claude","target":{"channel_id":"<ch>"},"title":"시험 화면 결정 카드","context":"시험 서버 결정 화면 표시를 확인해요.","record_only":true,"options":[{"label":"첫째 안","detail":"샘플 선택지 1"},{"label":"둘째 안","detail":"샘플 선택지 2"}]}'
curl -sf 'http://127.0.0.1:<port>/api/decision-inbox?status=all' | head -c 400
ego-browser nodejs <<'EOF'
const task = await createTaskSpace("adk-check-decisions");
const page = task.page("p1");
await page.goto("http://127.0.0.1:<port>/decisions");
await page.waitForTimeout(1000);
console.log(await page.evaluate(() => ({
  title: document.title,
  text: document.body.innerText.replace(/\s+/g, " ").trim().slice(0, 240),
  overflowX: document.documentElement.scrollWidth > window.innerWidth,
})));
await task.finish({ keep: [] });
EOF
```

- **볼 것**: `POST /api/decisions`가 `201`과 `forum_thread_id`·`forum_message_id`를 돌려주고, `/decisions`의 `기다리는 결정` 목록에 `시험 화면 결정 카드 · Test Claude · 답을 기다리고 있어요`가 뜨는지 본다. 긴 한글 및 끊기지 않는 제목의 그림 확대 화면을 390px 폭으로 열어 제목 줄바꿈·세로 스크롤·닫기 버튼을 확인한다. 선택지에 링크가 있을 때 링크를 열어도 고른 답이 바뀌지 않는지, 제목과 입력을 눌러서는 선택되는지 확인한다.
- **자주 틀리는 점**: 목록 API는 `GET /api/decisions`(405)가 아니라 `GET /api/decision-inbox?status=all`이다. `POST /api/decisions`에 `X-AgentDesk-Decision-Owner`(64자리 16진수) 헤더가 빠지면 `400 decision_owner_required`, `ref`가 빠지면 `422`가 난다. 시험 때 세션을 깨우지 않으려면 `record_only: true`를 넣는다.

### 8. `home-mobile-shell` — 홈·내 작업·모바일 셸 (`/home`·`/my-tasks`)

- **진입 방법**: 대시보드 `http://127.0.0.1:<port>/home`(단축키 `1`)과 `/my-tasks`(단축키 `3`)를 데스크톱과 모바일(390×844) 폭에서 연다.
- **시험 서버 명령**:

```sh
ego-browser nodejs <<'EOF'
const task = await createTaskSpace("adk-check-home");
const page = task.page("p1");
for (const r of ["/home", "/my-tasks"]) {
  await page.goto("http://127.0.0.1:<port>" + r);
  await page.waitForTimeout(1000);
  console.log("PC", r, await page.evaluate(() => ({
    title: document.title,
    text: document.body.innerText.replace(/\s+/g, " ").trim().slice(0, 200),
    overflowX: document.documentElement.scrollWidth > window.innerWidth,
  })));
}
await page.cdp("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
await page.goto("http://127.0.0.1:<port>/home");
await page.waitForTimeout(1000);
console.log("MOBILE", await page.evaluate(() => ({
  w: window.innerWidth,
  sw: document.documentElement.scrollWidth,
  overflowX: document.documentElement.scrollWidth > window.innerWidth,
})));
await page.cdp("Emulation.clearDeviceMetricsOverride");
await task.finish({ keep: [] });
EOF
```

- **볼 것**: `/home`에 `실시간 연결` 배지·시작 카드(`루틴 만들기`, `컴퓨터 연결`, `대화 진단`)·`할 일`이 보이고, 미연결 브라우저의 `/my-tasks`에 `이 기기를 먼저 연결해 주세요` 안내와 `이 기기 연결` 버튼이 뜨는지, 390×844 모바일 폭에서 가로 넘침(`overflowX: false`)과 하단 탭바(`홈·결정·프로젝트·에이전트·더 보기`)가 깨지지 않는지 확인한다. 사이드바 프로젝트 상태가 색 없이도 읽히는지, 달력 직접 쓴 기록의 수정 취소·저장 후 수정 버튼으로 초점이 돌아오는지 확인한다.
- **자주 틀리는 점**: `ego-browser`에는 Playwright의 `page.setViewportSize`가 없으므로 모바일 폭은 `page.cdp("Emulation.setDeviceMetricsOverride", ...)`로 바꾼다. `/api/my-tasks`를 인증 없이 `curl`로 직접 부르면 `403 owner_required`가 정상 동작이다.

### 9. `settings-connections` — 설정·기기 연결·온보딩 (`/settings`)

- **진입 방법**: 대시보드 `http://127.0.0.1:<port>/settings`(단축키 `9`)와 연결 탭 `/settings?category=connections`, 상태 API(`/api/health/detail`, `/api/settings/operator-connectors`)로 들어간다.
- **시험 서버 명령**:

```sh
curl -sf http://127.0.0.1:<port>/api/settings/operator-connectors | head -c 400
ego-browser nodejs <<'EOF'
const task = await createTaskSpace("adk-check-settings");
const page = task.page("p1");
for (const r of ["/settings", "/settings?category=connections"]) {
  await page.goto("http://127.0.0.1:<port>" + r);
  await page.waitForTimeout(1000);
  console.log(r, await page.evaluate(() => ({
    title: document.title,
    text: document.body.innerText.replace(/\s+/g, " ").trim().slice(0, 220),
    overflowX: document.documentElement.scrollWidth > window.innerWidth,
  })));
}
await task.finish({ keep: [] });
EOF
```

- **볼 것**: `/settings`의 분류(`전체`, `시스템`, `사용량`, `맥락`, `연결`)와 기본값/재시작 필요 개수, `/settings?category=connections`의 `서버 상태 정상`, `Discord 봇 연결됨`, `Discord 서버 연결됨 · 봇 2개 가동` 표시를 본다. AI 계정 상태 및 한도 막대의 경고·위험을 문자와 읽기 가능한 수치로 확인한다. 사용량 미확인은 0%로 읽히지 않아야 하며 갱신 상태도 색 외에 문자로 구분한다.
- **자주 틀리는 점**: 시험 인스턴스 기동 직후 복구(`reconcile_in_progress`) 중에는 `/api/health`가 `degraded`를 반환한다. `Reconcile complete — intake open` 뒤에 확인해야 정상 연결 상태가 나온다.

### 10. `desktop-handoff` — 화면 넘겨받기·원격 조작 (`/handoff`·`/api/handoffs`)

- **진입 방법**: 시험 서버 API `GET /api/handoffs`로 활성 공유 수를 확인하고, 대시보드 `http://127.0.0.1:<port>/handoff/<id>` 경로를 열어 만료·활성 화면을 확인한다.
- **시험 서버 명령**:

```sh
curl -sf http://127.0.0.1:<port>/api/handoffs
ego-browser nodejs <<'EOF'
const task = await createTaskSpace("adk-check-handoff");
const page = task.page("p1");
await page.goto("http://127.0.0.1:<port>/handoff/test-expired");
await page.waitForTimeout(1000);
console.log(await page.evaluate(() => ({
  title: document.title,
  text: document.body.innerText.replace(/\s+/g, " ").trim().slice(0, 220),
  overflowX: document.documentElement.scrollWidth > window.innerWidth,
})));
await task.finish({ keep: [] });
EOF
```

- **볼 것**: `GET /api/handoffs`가 `{"active":0}`을 반환하고, `/handoff/test-expired`에서 `도움 요청 · AgentDesk` 제목, `발급 후 10분 유효`, `이 링크는 닫혔어요` 안내가 가로 넘침 없이 뜨는지 본다. 실제 창 공유를 시험할 때는 `agentdesk screen-handoff --help` 절차로 발급한 카드·링크로 아래 사전 검증·전환·복원까지 확인한다.
- **사전 검증·거절 확인**:
  - 브라우저 창 카드에 `--expect-text` 또는 `--ego-space`·`--ego-tab`을 빠뜨리면 카드 게시 전에 `handoff_browser_target_required`(`브라우저 창 카드는 기대한 글자(--expect-text)나 ego lite 작업 공간(--ego-space, --ego-tab)이 필요해요.`)로 거절되는지 본다.
  - 대상 창이 숨겨졌거나 같은 앱·다른 앱 창에 가려진 상태에서 카드 생성이나 `화면 열기`를 시도하면 가림 사유로 거절되고(다른 앱 가림 시 타 앱 제목 미노출), 대상 창을 맨 앞으로 가져온 뒤 재시도하면 통과하는지 본다.
  - `--expect-text` 문구가 현재 화면 본문에 없거나 카드 생성 뒤 다른 탭·화면으로 바뀌었을 때 `요청한 문구를 찾지 못했어요.` 안내로 거절되고, 기대 화면을 복원한 뒤 같은 카드에서 다시 열면 열리는지 본다.
  - 배포·재시작 대기(`restart_pending` 또는 배포 잠금) 중에는 새 카드 생성과 화면 열기가 `503 handoff_restart_pending`(`배포나 재시작이 끝난 뒤 다시 요청해 주세요.`)으로 거절되고, 대기 해제 뒤 정상 동작하는지 본다.
- **열기 중 새 창 전환·닫기 복원 확인**:
  - 카드를 연 뒤 승인 범위 안의 작업에서 새 창이 앞에 뜨면 가상 디스플레이가 그 창으로 전환되고, 새 창이 닫히면 원래 대상 창으로 돌아오는지 확인한다. 열기 전부터 있던 기존 사용자 창은 이동·노출되지 않고, 승인 범위 밖 창이나 시스템 보안·권한 창은 공유·자동 클릭하지 않아야 한다.
  - 작업 완료나 `agentdesk screen-handoff --agent <agent> --close <링크 또는 close_id>`로 닫으면 가상 디스플레이가 제거되고 원래 대상 창과 추적된 새 창의 위치·화면 배치가 열기 전 상태로 복원되며 `/handoff/<id>`가 만료(`이 링크는 닫혔어요`)로 전환되는지 확인한다.
- **자주 틀리는 점**: 배포·재기동 직후 `/api/handoffs`가 준비되기 전에 링크를 열면 404/503이 날 수 있다. 브라우저 창 카드는 `--expect-text`(열린 탭 본문의 고유 문구)나 `--ego-space`·`--ego-tab` 중 하나가 필수이며 둘은 동시에 쓸 수 없다(`--ego-space` 사용 시 `task.handOff()`를 먼저 부르지 않는다). 비밀번호·인증 창은 `--no-thumbnail` 없이 썸네일을 보내지 않고, `화면 열기`가 사전 검증으로 거절되어도 카드는 남으므로 같은 창을 다시 준비해 열거나 창이 바뀌었으면 `--close`로 닫고 새로 요청한다.
