# #8540 S3·S4 설계: 내장 조건 감시, 요청자별 자동 작업 목록, 개별·전체 중단과 재개
<!-- doc-path-refs: removed scripts/check_tui_o_writer_census.py -->
<!-- doc-path-refs: proposed src/services/automation/mod.rs src/services/automation/list.rs src/services/automation/stop.rs src/services/automation/control.rs -->
<!-- doc-path-refs: proposed src/server/routes/automations.rs src/services/routines/builtin_check.rs src/services/routines/store/once.rs src/services/routines/store/stop.rs -->
<!-- doc-path-refs: proposed dashboard/src/api/automations.ts dashboard/src/components/AutomationsPanel.tsx src/cli/automation.rs docs/statecharts/automation -->

기준 코드 `01bc9c7cb7`. 이 조각은 설계만 한다(제품 코드 변경 0줄, 실행한 시험 0개). 코드에 대한 서술은 소스를 읽어 확인한 것이며 재현 시험을 돌린 결과가 아니다.

수용 기준(이슈 원문 그대로):

- **DoD 6** — 내장 감시에 조건을 등록하면 세션이 쉬는 동안 확인하다가 조건이 맞을 때 같은 채널에 턴이 한 번 열린다(시험 채널에서 API로 직접 확인).
- **DoD 7** — 통합 목록 API가 예약·루틴·감시를 요청자별로 돌려주고, 중단 API 한 번으로 해당 턴·예약·감시가 모두 끝난다(API 호출과 목록 재조회로 직접 확인).
- **DoD 8** — 전체 범위 중단 한 번으로 모든 에이전트의 진행 중 턴·대기 입력·루틴·감시가 멈추고, 재개 한 번으로 원래대로 돌아온다(시험 채널에서 직접 확인).

범위 밖: 제품 구현, 운영 채널의 실제 중단, 개인 볼트 이관, Sonnet 실물 검증. 이미 착지한 비서 레이어(#10765), 위임 단계 표시(#10691), 온보딩(`14073a802e`)은 다시 설계하지 않는다. 에이전트별 자동 회로차단기는 넣지 않는다.

## 1. 결론

1. 감시는 **이미 있는 루틴**(`wake_on_check`, `one_shot`, `expires_at`)으로 한다. 새 테이블과 새 감시 프로세스는 없다. 더할 것은 내장 확인 종류 셋(웹·빌드·메일), 확인 입력값, 그리고 서버가 도중에 죽었을 때의 중복 기동 방지다.
2. 목록은 기존 기록을 그때그때 읽어 합친 **조회 결과**다. 작업 상태를 따로 저장하지 않는다. 없는 사실인 "누가 요청했나"만 원래 기록에 붙인다.
3. 중단 API는 하나다. `scope`가 `item`·`requester`·`all`을 가른다.
4. 전체 중단은 "지금 멈춤" 사실 한 줄과 기동 관문이다. 루틴의 `status`를 바꾸지 않으므로, 사용자가 전에 정지해 둔 작업은 재개 뒤에도 정지 상태다.
5. 중단된 턴은 재개해도 자동으로 다시 실행하지 않는다. 대기 입력·루틴·감시는 이어진다.

## 2. 지금 있는 것과 모자란 것

### 2.1 저장소와 진입점

| 대상 | 정본 | 진입점(현재 코드) | 모자란 것 |
|---|---|---|---|
| 감시 | `routines.wake_on_check/one_shot/expires_at`, `migrations/postgres/0250_routine_lifecycle.sql:1` | 등록 `src/server/routes/routines/handlers.rs:255`, 확인 `src/services/routines/trigger.rs:19`, 사용법 `docs/routines/conditional-triggers.md` | 조건 값을 넘길 자리, 내장 확인, 요청자, 사고 때 1회 보장 |
| 루틴 | `routines`, `routine_runs`, `migrations/postgres/0035_routines.sql:18` | 목록 `handlers.rs:82`, 정지 `:380`, 재개 `:395`, 분리 `:411` | 실행 중 분리는 409로 거절(`src/services/routines/store/retirement.rs:6`), 정지해도 이미 잡힌 실행은 입력을 보냄 |
| 예약 | 루틴 행(`one_shot`+미래 `next_due_at`, 감시 아님) | 위와 같음 | 별도 예약 메시지는 `migrations/postgres/0230_drop_scheduled_messages.sql`로 삭제됐다. 되살리지 않는다 |
| 위임 | 감사 기록의 `DelegationTerms`(`src/services/agents/delegation.rs:65`) | 상태 `src/services/agents/input_result.rs:141`, 중단 펜스 `delegation.rs:262`, 카드 `src/services/discord/delegation_card.rs:71` | 요청한 사람이 기록에 없음, 요청자별 목록 없음 |
| 진행 턴 | 채널 mailbox(`src/services/turn_orchestrator.rs:326`의 `active_request_owner`) | 중단 `src/server/routes/queue_api.rs:85` → `src/services/queue.rs:133` | 채널 하나씩만 |
| 대기 입력 | 채널 소유자 큐와 mailbox 큐 | 목록 `src/server/routes/queued_inputs_api.rs:72`, 취소 `:98`, 노드 안 취소 `src/services/discord/health/waiting_inputs.rs:151` | 소유 노드가 아니면 409 |
| 에이전트 중단 | 없음(위를 호출) | `src/server/routes/agents_stop.rs:17` | 에이전트의 현재 세션만 다룸 |

### 2.2 고쳐야 할 틈

| # | 틈 | 근거 |
|---|---|---|
| G1 | 입력이 접수된 뒤 완료를 기록하기 전에 서버가 죽으면 턴이 한 번 더 열릴 수 있다. 임대가 끝나면 실행이 `interrupted`로 닫히고 다음 주기에 새 실행 ID가 생긴다. 입력 식별자가 실행 ID를 포함하므로 중복 검사에 걸리지 않는다 | `src/services/routines/store.rs:513`, `src/services/routines/channel_input.rs:76`, `src/services/discord/health/headless_turn.rs:212` |
| G2 | 루틴을 정지해도 이미 잡힌 실행은 입력을 보낸다. 접수 직전 검사가 루틴의 `status`를 보지 않는다 | `src/services/routines/store.rs:468` |
| G3 | 접수 직전 검사에서 거절된 실행은 만료가 아니면 닫히지 않고 임대가 끝날 때까지 `running`으로 남는다 | `src/services/routines/runtime.rs:639` |
| G4 | 모든 기동을 한 번에 막는 관문이 없다. 재시작용 관문은 소유자 큐에만 걸린다 | `src/services/discord/grant_fence.rs:31`, `src/services/discord/queue_io/input_owner/drive.rs:694` |

## 3. S3 — 내장 조건 감시

### 3.1 등록

등록은 기존 `POST /api/routines`다. 새 필드는 `check_input`(선택, 정규화한 JSON 2 KiB 이하)과 `requester_channel_id`(선택) 둘이다.

```json
{
  "agent_id": "example-agent",
  "script_ref": "builtin/watch-web",
  "name": "공지 변경 확인",
  "execution_mode": "channel",
  "schedule": "@every 5m",
  "wake_on_check": true,
  "one_shot": true,
  "expires_at": "2027-01-10T18:00:00+09:00",
  "check_input": {"url": "https://example.com/notice", "expect": {"changed": true}},
  "requester_channel_id": "<요청이 온 채널>"
}
```

| 내장 확인 | 입력 | 충족 | 비고 |
|---|---|---|---|
| `builtin/watch-web` | `url`, `expect`는 `{"status":200}`·`{"contains":"문구"}`·`{"changed":true}` 중 하나 | 적은 상태 코드·문구가 보임 / 본문 해시가 기준값과 다름 | `changed`는 등록할 때 서버가 한 번 읽어 기준 해시를 저장한다. 첫 읽기가 실패하면 등록을 422로 거절한다 |
| `builtin/watch-build` | `repo`, `run_id` | 해당 실행이 끝남(성공·실패 모두) | 노드의 `gh` CLI를 고정 인자로 실행한다. 결과(성공·실패)는 프롬프트에 붙는다 |
| `builtin/watch-mail` | `from_contains`, `subject_contains`, `after`(생략하면 등록 시각) | 조건에 맞는 새 메일이 있음 | 노드 설정에 연결된 메일 확인 명령이 있어야 한다. 없으면 등록을 422 `mail_not_connected`로 거절하고 연결 방법을 안내한다 |

- 내장 확인은 `src/services/routines/builtin_check.rs`(제안)에서 서버가 직접 처리한다. 스크립트 배포나 JSON을 읽는 셸 도구에 기대지 않는다. 시간·출력 상한(15초, 4 KiB)은 `src/services/routines/trigger.rs:59`의 기존 확인과 같다.
- 사용자가 만든 감시 스크립트는 그대로 동작한다. `check_input`이 있으면 표준 입력으로 받고, 없으면 지금처럼 입력이 닫혀 있다. 셸 문자열 등록은 계속 거절한다.
- `check_input`은 `runner.$adk.check_input`에 둔다. 이 영역은 응답에서 이미 숨긴다(`src/services/routines/action.rs:187`).
- 웹 확인은 `https`만 받고, 사용자 정보가 든 URL을 거절한다. 루프백·사설·링크 로컬 주소는 이름 해석 뒤 실제 연결 주소로 막으며, 다른 주소로의 이동(redirect)도 같은 검사를 거친다.
- 메일 확인 명령의 계약: `check_input`을 표준 입력으로 받고 0(있음)·1(없음)·75(확인 실패)로 끝난다. 제품은 메일 비밀번호를 저장하지 않는다.
- 기준값은 등록할 때 정해지고 바뀌지 않는다. 확인 자체에 기억이 없으므로 재시작해도 같은 답이 나온다. 반복 감시에서 같은 상태가 이어지면 매번 깨우므로, `changed`와 `watch-build`·`watch-mail`은 `one_shot`을 요구한다(아니면 422).

### 3.2 평가 결과

| 결과 | 기록 | 다음 동작 |
|---|---|---|
| 충족 | `action=agent` | 입력 접수로 진행 |
| 미충족 | `skipped/check_not_met`(기존) | 다음 주기 |
| 확인 실패(시간 초과, 시작 실패, 내장 확인의 연결 실패) | `failed` | 다음 주기. 연속 실패 상한은 기존 `max_consecutive_failures`를 따른다 |
| 만료 | `paused/expired`(기존, `src/services/routines/store/recovery.rs:232`) | 끝 |
| 전체 중단 중 | 확인하지 않음 | 재개 뒤 한 번 |

사용자 스크립트의 0이 아닌 종료 코드는 지금처럼 모두 미충족이다. 75를 실패로 보는 규칙은 메일 확인 명령에만 적용해 기존 계약을 바꾸지 않는다.

### 3.3 조건당 턴 한 번

보장: **채널 모드의 1회성 감시는 접수된 입력이 최대 하나다.** 확인할 수 없으면 보내지 않고 `delivery_unconfirmed`로 남긴다.

| 경합 | 막는 곳 |
|---|---|
| 두 노드가 동시에 평가 | `FOR UPDATE SKIP LOCKED`와 `in_flight_run_id`(`src/services/routines/store/scheduled_claim.rs:34`). 기존 |
| 같은 실행의 이중 접수 | `claim_agent_input`이 `action IS NULL`일 때만 성공(`src/services/routines/store.rs:461`). 기존 |
| 접수 뒤 완료 기록 전에 서버가 죽음(G1) | **신규.** 1회성의 입력 식별자를 실행 ID 대신 `routine:{id}:once`로 고정한다(`src/services/routines/channel_input.rs:76`). 같은 식별자는 `previous()`가 찾아 기존 턴을 돌려준다 |
| 죽은 사이 조건이 다시 거짓이 됨 | **신규.** 직전 실행이 `interrupted`이고 `action=agent`이면 확인 전에 식별자를 먼저 조회한다. 있으면 감시를 `completed`로 닫고 확인하지 않는다 |
| 그 사이 다른 노드로 옮겨 감 | **신규.** 실행 노드를 `run_spec.node`에 남긴다. 접수 대기는 노드 안 파일에 있으므로(`src/services/agents/input_result.rs:163`) 이전 노드에 물어 확인한다. 답이 없으면 보내지 않고 `delivery_unconfirmed` |
| 접수와 중단이 겹침 | 식별자별 PG 잠금. §5.3 |

- 완료·만료된 루틴은 재개할 수 없으므로(`src/services/routines/store/pause_resume.rs:78`) 고정 식별자가 다음 등록을 막지 않는다. 다시 감시하려면 새로 등록한다.
- 접수 전에 거절된 시도(채널이 바쁨 등)는 식별자를 남기지 않으므로 다음 주기에 같은 식별자로 다시 시도한다.
- 스레드 모드는 실행마다 새 스레드를 열어 조회할 채널이 달라진다. 접수 전에 연 스레드 ID를 `run_spec.input_thread_id`에 먼저 저장하고 복구 때 그 스레드를 조회한다. 저장 전에 죽으면 입력은 아직 접수되지 않은 상태라 다시 시도해도 된다.
- "한 번"은 입력 접수 기준이다. 접수된 턴이 실행 도중 실패해도 감시를 다시 켜지 않는다.

### 3.4 취소와 재시작

- 취소는 §5의 중단 API 또는 기존 분리 API다. 확인이 도는 중에 취소되면 확인은 상한 15초 안에 끝나고, 접수 단계에서 거절된다(G2 수정).
- 재시작하면 저장된 행에서 이어진다. 시작 유예(`src/services/routines/runtime.rs:112`) 동안 놓친 주기는 유예 뒤 한 번만 돈다.

## 4. S4 — 통합 목록

### 4.1 요청자

요청자는 새 사실이므로 저장한다. 작업 상태는 저장하지 않는다.

| 기록 | 추가 | 값을 정하는 곳 |
|---|---|---|
| `routines` | `requester_user_id`, `requester_agent_id`, `requester_channel_id`(모두 NULL 허용) | 등록 처리에서 서버가 도출 |
| `DelegationTerms` | `requester_user`(선택) | 위임 접수(`src/server/routes/agents.rs:702`)에서 서버가 도출 |

도출 규칙:

1. `requester_channel_id`가 해당 에이전트의 채널인지 `src/server/routes/agents_turn_target.rs:240`으로 검증한다. 위임의 `delegation_requester`(`:25`)와 같은 방식이다.
2. 그 채널에서 진행 중인 턴의 `active_request_owner`를 사용자로 적는다.
3. 사람이 연 턴이 아니면 그 턴을 연 루틴·위임의 요청자를 물려받는다. 위임이 이어져도 처음 요청한 사람이 남는다.
4. 확인할 수 없으면 비워 둔다. 본문이나 `x-agent-id` 헤더의 사용자 주장은 쓰지 않는다. 이 헤더는 검증되지 않은 값이다(`src/server/routes/auth.rs:200`의 인증과 별개).

과거 기록은 `requester: null`로 보이고 "요청자 미상"으로 표시한다. 추정해 채우지 않는다. 미상 항목은 요청자 범위 중단에 들어가지 않으며 운영자 목록과 채널 소유자 목록에만 나온다.

### 4.2 조회

`GET /api/automations?requester=me|<id>&channel_id=&agent_id=&kind=&include_ended=false`

| 종류 | 읽는 곳 | 항목 ID |
|---|---|---|
| `watch`·`schedule`·`routine` | `routines`와 최근 `routine_runs` | `routine:<루틴 ID>` |
| `delegation` | 감사 기록과 `input_result::lookup` | `delegation:<위임 ID>` |
| `turn` | 각 노드의 mailbox 상태 | `turn:<채널>:<메시지>` |
| `queued_input` | 각 노드의 대기 입력 | `input:<채널>:<메시지>` |

- 루틴이 연 턴에는 `parent_id`를 붙여 한 작업으로 묶어 보인다.
- 다른 노드의 턴과 대기 입력은 기존 노드 간 인증 요청(`src/services/session_forwarding.rs:593`)으로 읽는다. 노드별 제한 시간은 3초다. 답이 없는 노드는 빈 목록으로 바꾸지 않고 `sources`에 `unavailable`로 적으며 `complete`는 `false`가 된다.
- 감추는 값: 프롬프트, 체크포인트, `check_input`, hook 경로와 토큰, 대기 입력 본문, 확인 출력. 감시 대상은 웹이면 호스트 이름, 빌드면 저장소 이름까지만 보인다.

```json
{
  "control": {"state": "running", "epoch": 4},
  "complete": true,
  "sources": [{"node": "node-a", "status": "ok"}],
  "items": [
    {
      "id": "routine:3f0c", "kind": "watch", "name": "공지 변경 확인",
      "agent_id": "example-agent", "channel_id": "<채널>",
      "requester": {"user_id": "<사용자>", "agent_id": "example-agent"},
      "state": "waiting", "target": "example.com", "one_shot": true,
      "next_check_at": "2027-01-02T03:05:00Z", "expires_at": "2027-01-10T09:00:00Z",
      "allowed_actions": ["stop"]
    }
  ]
}
```

`state`는 읽을 때 계산한다: `waiting`·`checking`·`queued`·`running`·`paused`·`completed`·`expired`·`stopped`·`unconfirmed`. 전체 중단 중에도 각 항목의 원래 상태를 보이고, 멈춤 여부는 `control.state`로 따로 알린다.

### 4.3 권한

| 주체 | 확인 방법 | 볼 수 있는 것 | 할 수 있는 것 |
|---|---|---|---|
| 요청자 | 요청 채널의 진행 턴에서 서버가 도출 | 자기 항목 | `item`, `requester` |
| 채널 소유자 | 채널 바인딩의 `owner_id`, 없으면 스레드 부모, 없으면 봇 소유자. 기존 카드 판정(`src/services/agents/delegation.rs:686`)을 함께 쓴다 | 그 채널 항목 | 그 채널의 `item` |
| 전체 운영자 | 서버 토큰, 또는 봇의 전역 소유자 | 전부 | `item`·`requester`·`all`, 재개 |

- 에이전트가 부를 때는 `caller_channel_id`를 함께 보낸다. 그러면 권한은 그 채널의 요청자로 좁혀진다. 요청자가 전역 소유자가 아니면 `all`은 403이다.
- 권한 밖의 항목 ID는 없는 항목과 똑같이 404다.
- **한계:** 서버 토큰을 설정하지 않은 설치에서는 같은 컴퓨터의 프로세스가 모두 운영자 권한이다. `caller_channel_id`를 빼면 좁혀지지 않는다. 이때 요청자 구분은 실수를 막는 경계이지 보안 경계가 아니다. 여러 사람이 쓰는 설치는 토큰을 설정해야 한다고 문서에 적는다.

## 5. S4 — 중단과 재개

### 5.1 요청과 응답

`POST /api/automations/control`

| `action` | `scope` | 추가 필드 | 뜻 |
|---|---|---|---|
| `stop` | `item` | `id` | 항목 하나와 거기서 열린 턴 |
| `stop` | `requester` | `caller_channel_id` 또는 운영자의 `requester_user_id` | 그 요청자의 턴·대기 입력·위임·예약·감시 전부 |
| `stop` | `all` | 없음 | 모든 에이전트를 멈추고 새 기동도 막음 |
| `resume` | `item` | `id` | 정지한 반복 루틴만. 기존 재개와 같음 |
| `resume` | `all` | `expected_epoch`(선택) | 관문을 엶 |

`resume`+`requester`는 422다. 끝낸 감시·예약은 되살리지 않는다.

```json
{
  "ok": false, "action": "stop", "scope": "requester",
  "summary": {"stopped": 2, "already_ended": 1, "unconfirmed": 1},
  "results": [
    {"id": "routine:3f0c", "result": "stopped"},
    {"id": "turn:<채널>:<메시지>", "result": "unconfirmed", "reason": "node_unreachable"}
  ],
  "retry": "same_request"
}
```

결과 값은 `stopped`·`cancelled_before_start`·`already_ended`·`unconfirmed`·`failed`다. 전부 끝났음을 확인했을 때만 `ok: true`와 200을 준다. 일부가 남으면 207이고, 같은 요청을 다시 보내면 남은 것만 처리한다.

### 5.2 종류별 동작

| 항목 | 중단 | 이후 |
|---|---|---|
| 감시·예약 | 분리(`detached`) | 끝. 다시 하려면 새 등록 |
| 반복 루틴 | 정지(`paused/manual`) | `resume item`으로 재개 |
| 도는 중인 실행 | `skipped`, 사유 `stopped`로 닫음 | 늦게 온 접수는 거절됨 |
| 위임·루틴이 연 턴 | 대기 중이면 식별자로 취소, 실행 중이면 그 실행만 취소 | 자동 재실행 없음 |
| 대기 입력 | 해당 요청자의 것만 취소 | 자동 재실행 없음 |
| 이미 완료·만료·분리 | 바꾸지 않음 | `already_ended` |

요청자 범위의 처리 순서는 정의(감시·예약·루틴) → 위임 → 대기 입력 → 진행 턴이다. 새 일을 만드는 쪽을 먼저 끊는다. 끝나면 목록을 다시 읽고, 처리 중에 새로 생긴 항목이 있으면 최대 세 번 반복한다. 그래도 남으면 `results`에 적는다.

에이전트가 사용자의 "멈춰"를 받아 이 API를 부르면, 그 요청을 처리하는 **현재 턴은 끊지 않고** `results`에 `caller_turn`으로 적는다. 끊으면 결과를 알릴 수 없다. 현재 턴은 서버가 `caller_channel_id`의 진행 턴에서 찾는다. `all`은 예외로 부른 턴도 마지막에 멈추며, 결과는 서버가 그 채널에 글로 남긴다.

### 5.3 접수와 중단이 겹칠 때

중단과 접수는 입력 식별자별 PG 잠금(`src/db/postgres/advisory_lock.rs:15`)을 함께 쓴다. 위임 접수에 이미 같은 방식이 있다(`src/server/routes/agents.rs:803`).

- 접수 쪽(`src/services/discord/health/routine_delivery.rs:128`): 잠금 → 실행이 아직 유효한지 확인 → 입력 접수 → 해제.
- 중단 쪽: 한 트랜잭션에서 루틴과 실행을 닫음 → 같은 잠금 → 식별자 조회 → 있으면 취소.

접수가 먼저면 중단이 그 입력을 찾아 취소하고, 중단이 먼저면 접수가 거절된다. 잠금 순서는 항상 "루틴 행 트랜잭션을 끝낸 뒤 식별자 잠금"이라 서로 기다리지 않는다. `src/services/routines/store.rs:468`의 확인에는 실행 상태와 함께 `r.status`를 더하고(G2), 거절된 실행은 바로 닫는다(G3).

### 5.4 전체 중단

한 행짜리 표를 하나 만든다. "지금 전체가 멈춰 있다"는 기존 어디에도 없는 사실이라 이중 진실원이 아니다.

```sql
CREATE TABLE automation_control (
    id          BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    paused      BOOLEAN NOT NULL DEFAULT FALSE,
    epoch       BIGINT NOT NULL DEFAULT 0,
    changed_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    changed_by  TEXT
);
INSERT INTO automation_control DEFAULT VALUES;
```

순서:

1. `paused=true`, `epoch+1`을 커밋하고 알림을 보낸다. 이미 멈춰 있으면 `epoch`를 바꾸지 않고 3부터 한다.
2. 이때부터 루틴 쪽 획득과 접수 쿼리는 모두 거절된다.
3. 살아 있는 노드마다 관문을 닫으라고 요청한다. 노드는 입력 관문을 닫은 뒤, 진행 중이거나 막 넘겨진 입력을 읽어 **그 메시지 ID에 한정해** 중단한다. 30초 동안 다시 읽어 남은 것이 없는지 확인한다.
4. 노드별 결과를 모아 답한다. 닿지 않은 노드는 `unconfirmed`다. 그 노드의 루틴은 2에서 이미 멈췄지만, 입력과 진행 턴은 확인되지 않았다고 적는다.

`stopping`과 `stopped`는 저장하지 않고 남은 턴 수로 계산한다. 중단 도중에 `epoch`가 바뀌면(누가 재개함) 남은 취소를 그만둔다. 메시지 ID에 한정하므로 재개 뒤 새로 열린 턴은 끊기지 않는다.

기동 경로별 관문:

| 경로 | 걸 곳 | 멈춘 동안 |
|---|---|---|
| 루틴·감시·예약 획득 | `src/services/routines/store/scheduled_claim.rs:34`, 수동 `src/services/routines/store.rs:233`, hook `src/services/routines/store/hook.rs:45`, 화면 대기 재개 `src/services/routines/store/screen_wait.rs:118` | 획득하지 않음. 수동 실행과 hook은 409 `automation_stopped` |
| 이미 획득한 실행의 접수 | `src/services/routines/store.rs:461`, `:468` | 거절. 실행을 `skipped/automation_stopped`로 닫고 `next_due_at`은 그대로 둠 |
| 소유자 큐 | `src/services/discord/queue_io/input_owner/drive.rs:687`, `:694`, `:769`와 `src/services/discord/grant_fence.rs:48` | 접수는 하고 보관. 턴은 열지 않음 |
| 그 밖의 턴 시작 | `src/services/discord/queue_io/turn_admission.rs:90` | 새 턴 거절(호출부는 "바쁨"으로 처리). 되찾기(`Adopt`)와 터미널이 스스로 연 배경 턴의 추적은 통과 |
| 대기열 깨우기 | `src/services/discord/queue_dispatch/kickoff.rs:106` | 바로 돌아감 |
| 진행 턴에 끼워 넣기 | `src/services/discord/router/intake_gate/busy_inject.rs:161` | 하지 않고 대기열로 |
| 서버·에이전트가 여는 턴 | `src/server/routes/agents.rs:337`, `:702`, `src/services/discord/queue_io/input_owner/start.rs:56` | 409 `automation_stopped`. 입력을 저장하지 않음 |
| 위임 확인 시각의 깨움 | `src/services/agents/delegation.rs:1028` | 건너뜀. 재개 뒤 한 번 |
| 프로젝트 엔진 | `src/services/project_engine/planner.rs:148` | 새 계획과 진행을 건너뜀 |
| 원격 에이전트 | `src/services/discord/router/intake_gate/remote_agent.rs:81` | 새 요청을 막음. 이미 나간 요청은 `unconfirmed` |

- 재시작용 닫힘과 섞지 않는다. `GrantFence`에 `paused`를 따로 두고, 재시작 되돌리기가 이 값을 건드리지 않게 한다. 두 값은 같은 mutex 안에서 바뀌므로 닫힌 뒤에 새로 넘겨지는 입력이 없다.
- 부팅할 때는 이 행을 읽기 전까지 관문을 열지 않는다. 운영 중 DB 연결이 끊기면 마지막으로 읽은 값을 유지하고, 연결되면 다시 읽는다. 알림을 놓쳐도 30초 주기로 읽는다.
- 사람이 보낸 메시지는 버리지 않는다. 대기열에 넣고 채널마다 멈춤당 한 번 "전체 중단 중이라 재개되면 처리합니다"라고 알린다. 상태 조회·중단 명령은 계속 동작한다.
- 모든 살아 있는 노드가 이 기능을 지원한다고 등록했을 때만(`src/services/cluster/node_registry.rs:299`의 노드 기능 정보) `all`을 받는다. 아니면 아무것도 바꾸지 않고 409 `nodes_not_ready`와 노드 목록을 준다.
- **한계:** 터미널에 직접 친 입력은 막지 못한다. 턴을 멈춰도 도구가 띄운 별도 프로세스가 남을 수 있다. 강제 종료는 세션을 잃으므로 쓰지 않는다.

### 5.5 재개

`paused=false`, `epoch+1`을 커밋하고 노드 관문을 연다. `expected_epoch`가 다르면 409다. 이미 켜져 있으면 바꾸지 않고 200이다.

| 멈추기 전 | 재개 뒤 |
|---|---|
| 대기 입력, 멈춘 동안 온 사람 입력 | 원래 순서로 처리 |
| 켜져 있던 루틴·감시·예약 | 계속. 놓친 주기는 여러 번이어도 한 번만, 한 번에 `max_due_per_tick`개까지 |
| 사용자가 정지한 루틴, 완료·분리된 항목 | 그대로 |
| 멈춘 동안 만료 시각이 지난 감시 | 만료. 시계는 멈추지 않는다 |
| 중단된 진행 턴 | **자동 재실행하지 않음.** `cancelled`로 남고 목록에 보인다. 파일 수정이나 전송 같은 일을 두 번 할 수 있어서다. 대화는 보존되므로 이어 하라고 말하면 된다 |
| 프로젝트 엔진 작업 | 기존 재요청 규칙대로 결과를 다시 요청. 시작 실패 제한 시간(`src/services/project_engine/agent.rs:22`)은 재개 시각부터 센다 |

일부 노드만 열렸으면 207과 노드별 결과를 준다. 행이 정본이므로 나머지 노드도 다음 읽기에서 열린다. 같은 요청을 다시 보내도 안전하다.

### 5.6 위임 카드, 모델 없는 중단, 호스트

- `[중단]` 버튼의 모양과 문구, 누를 수 있는 사람은 그대로다. 버튼 처리(`src/services/discord/delegation_card.rs:135`)가 `scope=item`과 같은 서비스 함수를 부르게 바꾼다. 위임 펜스(`src/services/agents/delegation.rs:298`)는 루틴 식별자도 받도록 넓히고 위임의 요청자 검사는 유지한다.
- 모델 응답 없이 중단되는 진입점: 위임 카드, 대시보드, CLI, API, 기존 `!stop`(현재 턴만). 모두 서버가 처리하므로 모델이 답하지 않아도 동작한다. 채팅의 "멈춰"는 모델이 API를 부르는 경로이며, 모델이 응답하지 않으면 앞의 진입점을 쓴다.
- 일반 채널도 같은 API와 규칙을 쓴다. 비서 여부로 나누지 않는다. 기존 `POST /api/turns/{channel_id}/cancel`과 루틴 API의 요청·응답은 바뀌지 않는다.
- 호스트 제어는 `cancel_turn(force=false)`(`src/services/queue.rs:133`)에 맡긴다. 새 코드는 호스트 종류를 묻지 않는다. 필요한 동작은 `InteractiveSessionHost`의 `interrupt`(`src/services/session_host/traits.rs:45`), `terminate`(`:47`), `presence`, `liveness`다.
- 호스트별로 남는 책임은 #7583을 따른다. 추상화를 넓힌 뒤 Herdr Core와 rex만 남기고 tmux·Herdr·ProcessBackend는 은퇴한다. 남는 구현은 `interrupt`를 실제로 전달하고 결과를 확인할 책임이 있다. 지원하지 않으면 오류를 돌려주며, 목록에는 `unconfirmed`로 보인다. `queue.rs`에 이미 있는 종류별 처리는 #7583의 일이고 이 이슈가 늘리지 않는다.

### 5.7 대시보드와 CLI

- 대시보드: 루틴 화면(`dashboard/src/components/RoutinesPageView.tsx`)에 "자동 작업" 목록을 더한다. 항목마다 중단 버튼, 위에 "전체 중단" 버튼을 둔다. 전체 중단은 확인을 한 번 받는다. 멈춘 동안에는 띠로 시각과 남은 턴을 보이고 "재개" 버튼을 둔다. 휴대전화 폭에서도 버튼이 보여야 한다.
- CLI(`src/cli/args.rs:21`): `agentdesk automation list`, `agentdesk automation stop <ID>|--requester <사용자>|--all`, `agentdesk automation resume <ID>|--all`. 일부만 끝나면 종료 코드 2다.

## 6. 상태 차트

후속 구현의 ①·③에서 `docs/statecharts/automation/`(제안)에 모델 둘과 보고서를 넣는다. 가까운 기존 모델은 `docs/statecharts/routine-run/`과 `docs/statecharts/input-single-path/`다. 이번에는 TLC를 돌리지 않았다.

```mermaid
stateDiagram-v2
    [*] --> Waiting: W1 등록
    Waiting --> Checking: W2 획득
    Checking --> Waiting: W3 미충족·확인 실패
    Checking --> Admitting: W4 충족
    Admitting --> Completed: W5 접수 확인
    Admitting --> Recovering: W6 서버 중단
    Recovering --> Completed: W7 접수 기록 있음
    Recovering --> Waiting: W8 접수 기록 없음
    Recovering --> Unconfirmed: W9 확인 불가
    Unconfirmed --> Recovering: W10 다음 주기
    Checking --> Waiting: W11 전체 중단으로 반납
    Admitting --> Waiting: W11 접수 전 반납
    Waiting --> Stopped: W12 취소
    Checking --> Stopped: W12 취소
    Admitting --> Stopped: W13 취소
    Unconfirmed --> Stopped: W12 취소
    Waiting --> Expired: W14 만료
    Checking --> Expired: W14 만료
    Unconfirmed --> Expired: W14 만료
```

```mermaid
stateDiagram-v2
    [*] --> Running
    Running --> Stopping: C1 전체 중단
    Stopping --> Stopped: C2 남은 턴 없음 확인
    Stopping --> Stopping: C3 노드 미확인·재시도
    Stopping --> Running: C4 재개
    Stopped --> Running: C4 재개
    Stopped --> Stopped: C5 재시작·중복 요청
```

### 6.1 전이와 코드

| 전이 | 기존 연결 지점 | 예정 구현 |
|---|---|---|
| W1 | `src/server/routes/routines/handlers.rs:255`, `src/services/routines/store/definition_writes.rs:41` | `check_input`·요청자 저장, 내장 확인 검증 |
| W2 | `src/services/routines/store/scheduled_claim.rs:34` | 제어 행 조건 추가 |
| W3, W4 | `src/services/routines/trigger.rs:19`, `:59` | `src/services/routines/builtin_check.rs` |
| W5 | `src/services/routines/channel_input.rs:32`, `src/services/routines/store/terminal_outcomes.rs:131`, `src/services/routines/store/recovery.rs:19` | 고정 식별자 |
| W6 | `src/services/routines/store.rs:513` | 바꾸지 않음 |
| W7–W10 | `src/services/discord/health/headless_turn.rs:212`, `src/services/agents/input_result.rs:141` | `src/services/routines/store/once.rs` |
| W11 | `src/services/routines/runtime.rs:639` | 반납 처리(`next_due_at` 유지) |
| W12, W13 | `src/services/routines/store/retirement.rs:6`, `src/services/routines/store.rs:468` | `src/services/routines/store/stop.rs`, 식별자 잠금 |
| W14 | `src/services/routines/store/recovery.rs:232` | 바꾸지 않음 |
| C1, C3 | `src/services/session_forwarding.rs:593`, `src/services/queue.rs:133` | `src/services/automation/control.rs` |
| C2 | `src/services/turn_orchestrator.rs:326` | 남은 턴 계산 |
| C4 | `src/services/discord/pg_wakeup.rs:274`, `src/services/discord/grant_fence.rs:19` | 관문 열기와 깨움 |
| C5 | `src/services/discord/shared_state.rs:715` | 부팅 때 행을 읽은 뒤 관문 개방 |

신규 기동 진입점의 전수는 §5.4의 표다. 후속 구현은 착지 직전의 `origin/main`에서 표를 다시 대조하고, 빠진 진입점이 있으면 표와 모델을 함께 고친다.

### 6.2 지켜야 할 규칙

| 규칙 | 내용 | 일부러 깨 볼 변형 |
|---|---|---|
| NoStartWhileStopped | 관문이 닫힌 노드에서는 새 턴이 시작되지 않는다(되찾기 제외) | 관문 확인을 mutex 밖으로 옮김 |
| OncePerCondition | 1회성 감시 하나에 접수된 입력은 최대 하나 | 식별자에 실행 ID를 다시 넣음 |
| RequesterIsolation | 요청자 범위 중단은 다른 요청자와 미상 항목을 바꾸지 않는다 | 미상을 요청자로 취급 |
| PausedStaysPaused | 전체 중단·재개 앞뒤로 정지·완료·만료·분리 상태가 같다(시간 만료 제외) | 중단이 `routines.status`를 바꿈 |
| StopBeatsLateInput | 중단이 확인된 항목에서 뒤늦게 턴이 열리지 않는다 | 식별자 잠금을 뺌 |
| ResumeKeepsNewTurns | 이전 중단이 재개 뒤의 새 턴을 끊지 않는다 | 메시지 ID 한정을 뺌 |
| 진행성 | 노드와 DB가 돌아오면 `Stopping`은 끝나고, 재개하면 대기 입력이 처리된다 | 관문을 열 때 깨움을 뺌 |

## 7. 구현 순서

| 조각 | 내용 | 선행 | 비시험 증가 |
|---|---|---|---|
| ① | 내장 감시, `check_input`, 1회 보장, G2·G3 | 없음 | 약 +520 |
| ② | 요청자, 통합 목록, `item`·`requester` 중단, 카드 연결 | ①의 거절·반납 처리 | 약 +980 |
| ③ | 전체 중단·재개, 기동 관문, 노드 전달 | ②의 API | 약 +640 |
| ④ | 대시보드와 CLI | ②, 전체 버튼은 ③ | 약 +480 |

합계 약 +2,620줄로 상한 +5,000 안이다. 각 조각은 따로 착지하고 되돌릴 수 있다. 실측이 예상의 1.5배를 넘으면 멈추고 범위를 다시 확인한다.

| 조각 | 파일 | 예상 |
|---|---|---|
| ① | `src/services/routines/builtin_check.rs` | +260 |
| ① | `src/services/routines/store/once.rs`, `src/services/routines/channel_input.rs`, `src/services/routines/store.rs`, `src/services/routines/runtime.rs` | +150 |
| ① | `src/services/routines/trigger.rs`, `src/services/routines/loader.rs`, `src/server/routes/routines.rs`, `handlers.rs`, 설정, 사용법 문서 | +110 |
| ② | `src/services/automation/list.rs` | +330 |
| ② | `src/services/automation/stop.rs`, `src/services/routines/store/stop.rs` | +300 |
| ② | `src/server/routes/automations.rs`, 라우트 등록 `src/server/routes/domains/ops.rs:27` | +200 |
| ② | `src/services/agents/delegation.rs`, `src/server/routes/agents.rs`, `src/services/discord/delegation_card.rs`, 이관 SQL | +150 |
| ③ | `src/services/automation/control.rs`, 노드 간 경로, 이관 SQL | +340 |
| ③ | `src/services/discord/grant_fence.rs`, `drive.rs`, `turn_admission.rs`, `kickoff.rs`, `busy_inject.rs`, `shared_state.rs` | +170 |
| ③ | 루틴 획득 쿼리 넷, `src/server/routes/agents.rs`, `src/services/project_engine/planner.rs`, `agent.rs` | +130 |
| ④ | `dashboard/src/api/automations.ts`, `dashboard/src/components/AutomationsPanel.tsx`, 루틴 화면 | +330 |
| ④ | `src/cli/automation.rs`, `src/cli/args.rs` | +150 |

생성 문서(API 목록, CLI 안내)는 각 조각에서 기존 생성기로 갱신한다.

**이관.** 열은 모두 NULL을 허용하고 과거 행은 채우지 않는다. SQL을 먼저 적용하고 서버를 바꾼다. 고정 식별자는 새 서버가 획득한 실행부터 쓴다. 바꾸는 순간 도는 1회성 실행은 이전 식별자(`routine:{id}:run:{run}`)로도 한 번 더 조회한다.

**되돌리기.** 이전 서버는 제어 행을 읽지 않으므로, 전체 중단 상태에서 되돌리면 자동 작업이 다시 돈다. 되돌리기 전에 `GET /api/automations`의 `control.state`가 `running`인지 확인한다. 멈춘 채 되돌려야 하면 루틴 기능을 설정으로 끈다. 내장 감시가 남아 있으면 먼저 중단한다. 이전 서버는 `builtin/` 이름을 모르므로 실행 실패로 남는다. 새 열과 표는 남겨 두어도 이전 서버에 영향이 없다.

**삭제.** 이 설계에서 지우는 파일은 없다. 구현 중 삭제가 필요해지면 `scripts/crate_split/partition.json`, `scripts/crate_split/tests/test_vistool.py`와 해당 파일을 세는 `scripts/ci/checks.d/`의 census 검사를 찾아, 기대 목록 갱신과 로컬 재현을 같은 조각에 넣는다. 남는 동작의 시험은 유지한다. 작업 지시에 있던 `scripts/check_tui_o_writer_census.py`는 #8705에서 이미 삭제됐다(removed).

## 8. 검증

### 8.1 시험

새 시험 파일은 만들지 않는다.

| DoD | 기존 시험(계속 통과) | 더할 것 |
|---|---|---|
| 6 | `src/services/routines/execution_mode_pg_tests.rs:1497` 1회성 입력 한 번, `src/services/routines/reliability_pg_tests.rs:127` 리더 교체 중 획득 한 번, `:188` 유예 뒤 한 번 | ① 같은 파일에 "접수 뒤 완료 기록 전 중단 → 턴 하나" 한 개 |
| 7 | `src/server/routes/routines/execution_mode_http_tests.rs:619` 루틴 제어, `src/services/agents/delegation_tests.rs`의 카드 권한·펜스 시험 | ② 아래 회귀 시험 한 개 |
| 8 | `src/services/discord/queue_io/input_owner/drive_tests/retry_wait_tests.rs:1030`의 재시작 관문, `src/server/routes/routines/execution_mode_http_tests.rs:1034`의 수동·hook 감시 거절 | ③ `retry_wait_tests.rs`에 "닫힘 → 접수 보관 → 열림 → 순서대로", `execution_mode_http_tests.rs`에 "전체 중단·재개 뒤 정지 상태 보존" 각 한 개 |

②의 회귀 시험은 `execution_mode_http_tests.rs`에 `automations_isolate_requesters_and_stop_leaves_nothing_live_pg`로 넣는다.

1. 요청자 A의 감시·예약·반복 루틴과 요청자 B의 감시, 요청자 미상 루틴을 만든다.
2. A로 조회하면 A의 셋만 나오고 `check_input`과 hook 토큰이 응답에 없다.
3. A의 `requester` 중단을 한 번 부른다.
4. 다시 조회하면 A의 살아 있는 항목이 0개다. B와 미상 항목은 앞과 같다. 획득 쿼리도 A의 항목을 잡지 않는다.
5. A가 B의 항목 ID로 중단하면 404다.

수정 전에는 `/api/automations`가 없어 2에서 실패한다. 경로가 없어서만 실패하는 시험이 되지 않도록, 구현 뒤 요청자 조건을 뺀 변형에서도 2와 4가 실패하는지 확인한다.

### 8.2 시험 인스턴스에서 API로 확인

운영 채널에서는 하지 않는다. 특히 전체 중단은 시험 인스턴스에서만 한다.

- **DoD 6:** 파일이 있으면 0으로 끝나는 확인 스크립트를 `wake_on_check`·`one_shot`으로 등록한다. 채널이 쉬는 동안 두 주기 이상 `check_not_met`인지 본다. 파일을 만든 뒤 턴이 한 번 열리고 루틴이 `completed`인지 본다. 파일을 그대로 두고 두 주기를 더 기다려 턴 수가 1인지 확인한다. 같은 절차를 `builtin/watch-web`으로 한 번 더 한다.
- **DoD 7:** 요청자 둘이 각각 감시·예약을 만들고 턴을 하나씩 돌린다. 한쪽의 `requester` 중단을 한 번 부르고 목록을 다시 읽는다. 그쪽은 턴·예약·감시가 모두 없어지고 다른 쪽은 그대로여야 한다.
- **DoD 8:** 에이전트 둘에 진행 턴, 대기 입력, 켜진 루틴, 감시, 미리 정지한 루틴을 하나씩 둔다. `all` 중단을 한 번 부르고 목록의 남은 턴이 0인지 본다. 멈춘 동안 메시지를 보내고 감시 조건을 충족시켜 턴이 열리지 않는지 확인한다. 서버를 재시작해도 멈춰 있는지 본다. 재개를 한 번 불러 대기 입력과 보낸 메시지가 순서대로 처리되고, 감시가 한 번 깨우며, 미리 정지한 루틴은 정지 상태인지 확인한다.

### 8.3 기존 API와의 대응

| 기존 API | 바뀌는 점 | 통합 API에서의 자리 |
|---|---|---|
| `POST /api/routines` | 선택 필드 둘 추가 | 등록은 여기로 유지 |
| `GET /api/routines` | 없음 | 목록의 `routine:` 항목 |
| `POST /api/routines/{id}/pause`·`/resume` | 정지가 접수 직전 실행에도 적용됨(G2) | 반복 루틴의 `item` 중단·재개 |
| `POST /api/routines/{id}/detach` | 없음(실행 중이면 여전히 409) | 감시·예약의 `item` 중단은 실행 중에도 처리 |
| `POST /api/routines/{id}/run-now`·hook | 전체 중단 중 409 | 해당 없음 |
| `POST /api/turns/{channel_id}/cancel` | 없음 | `turn:` 항목 중단이 같은 함수를 부름 |
| `GET /api/channels/{id}/queued-inputs`·`/cancel` | 없음 | `input:` 항목 |
| 에이전트 턴 시작·핸드오프 | 전체 중단 중 409, 요청자 기록 | `delegation:`·`turn:` 항목 |

### 8.4 수용 기준 누락 검토

| 요구 | 다룬 곳 |
|---|---|
| DoD 6 등록 / 쉬는 동안 확인 / 같은 채널 / 한 번 | §3.1 / §3.2 / 채널 모드 / §3.3 |
| DoD 7 예약·루틴·감시 / 요청자별 / 중단 한 번 / 재조회 | §4.2 / §4.1, §4.3 / §5.2 / §8.2 |
| DoD 8 진행 턴·대기 입력·루틴·감시 / 모든 에이전트 / 재개 한 번 | §5.4 / §5.4 노드·원격 / §5.5. 진행 턴의 "원래대로"는 §9 결정 1 |
| 이슈 본문의 대시보드·CLI, 모델 없는 중단 | §5.7, §5.6 |

## 9. 사용자 결정이 필요한 항목

1. **DoD 8의 "원래대로"에 중단된 턴의 재실행이 포함되나.** 추천은 포함하지 않는 것이다. 이 설계는 이 추천을 따른다. 자동으로 다시 실행하면 이미 한 수정이나 전송을 반복할 수 있다. 다르게 정하면 §5.5의 한 행과 ③의 범위가 바뀐다.
2. **수식어 없는 "멈춰"의 범위.** 추천은 지금 요청에서 나온 턴·위임·예약·감시만 멈추는 것이다. "내 자동 작업 전부"는 `requester`, "전체"는 `all`이다. API는 셋을 모두 지원하므로 이 결정은 구현을 막지 않고 비서 안내 문구에만 걸린다.
3. **DoD 1·4의 무음 문구.** 두 항목은 비서 채널의 알림·무음 시간을 요구하지만, 그 전용 정책은 #8935에서 승인을 받아 제거했다(`b41c85a364`). 이 설계는 제거를 유지하고 무음을 되살리지 않는다. 추천은 두 항목에서 무음 문구를 빼는 것이다. ①~④와는 무관하다.
