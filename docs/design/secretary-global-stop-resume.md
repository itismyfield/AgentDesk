# #8540 전체 에이전트 중단·재개

기준은 작업 나무의 `02a5e98bafb5f9a02677d0912cc57dd7c7635216`이다. #10915 `982a79f59c`와 #10990 `ab4c165983`가 모두 포함돼 있다. 아래 좌표는 이 판본에서 후속 구현을 연결할 곳이다. 새 상태와 요청 형식은 설계 제안이다.

## 이슈 원문 수용 기준(DoD)

- [ ] 전체 범위 중단 한 번으로 모든 에이전트의 진행 중 턴·대기 입력·루틴·감시가 멈추고, 재개 한 번으로 원래대로 돌아온다(시험 채널에서 직접 확인).

## 결정과 복구 경계

global-stop-1209의 전체 단위는 한 AgentDesk 설치의 PostgreSQL과 이를 공유하는 모든 실행 노드다. 한 요청으로 모든 요청자, 요청자 미상, 모든 provider, 부모 채널과 스레드, 위임한 작업자까지 닫는다. 단일 노드도 같은 규칙을 쓴다. 중단 버튼을 누른 순간과 모든 작업이 멈춘 시점을 응답에서 구별한다.

| 대상 | 중단 중 | 재개 뒤 |
|---|---|---|
| 이미 시작한 턴, 진행 중인 위임 턴 | 소유 실행만 interrupt하고 종료를 확인한다. 이미 자연 종료한 턴도 종결로 센다 | **재실행 0회**. 같은 프롬프트를 다시 넣지 않는다. 세션과 대화 이력은 다음 입력을 위해 유지한다. 외부에 이미 일어난 효과를 되돌리지 않는다 |
| 아직 보내지 않은 대기 입력, 연속 입력, 예약된 앞 항목 | 원래 큐와 전달 증거에 그대로 둔다. 대기 자체를 취소하거나 대기 시간 때문에 소진시키지 않는다 | 취소되지 않은 원본만 원래 순서와 병합 규칙으로 한 번 처리한다 |
| 새 Discord 입력 | 기존 권한·중복·용량 검사를 거쳐 영속 대기가 가능하면 저장 후 대기 안내. 불가능하면 미수락을 알리고 기존 인수 책임을 유지한다 | 같은 큐를 깨운다. 성공 안내만 보고 새 원본을 만들지 않는다 |
| 새 기계 요청, 즉시 실행, webhook, 직접 주입 | 새 실행 요청은 권한과 대상 확인 후 인수 전에 409 `global_stopped`. 재전송 키를 소비하지 않는다. 기존 수락 건 조회·중복 응답은 유지한다 | 거절한 요청의 자동 재전송은 없다. 발신자가 원 키로 다시 요청할 수 있다 |
| 루틴, 일정, 조건 감시, 위임 재확인 | 실행과 깨우기만 정지한다. 정의 생성·수정과 개별 중단은 허용한다. 예약 시각과 체크포인트는 유지한다 | 현재 유효한 정의에서만 기한이 지난 회차를 합쳐 최대 한 번 평가한다. 이후 정상 주기다. 취소·완료·만료·개별 정지 항목은 되살리지 않는다 |

감시는 에이전트를 깨우는 업무 감시다. 종료를 확인하는 관측기, heartbeat, 상태 조회, 취소, 이미 수락한 결과의 정산과 outbox 전달은 계속한다. 외부 터미널에서 사람이 직접 시작하는 작업은 AgentDesk가 진입을 통제할 수 없다. 관측된 관리 대상 턴은 다시 정지 대상으로 넣는다. DM·무음 복원, 온보딩, 승인 질문 재시도, Sonnet 비교, 에이전트별 자동 회로차단기는 다루지 않는다. 삭제 조각은 없다.

## 기존 API에 추가할 계약

`src/server/routes/domains/runtime.rs:103–107`의 POST `/api/automations/control`을 그대로 쓴다. 같은 경로에 GET을 추가해 현재 상태를 읽는다. 기존 GET `/api/automations`의 필터·표시와 `/inputs`의 노드 조회는 유지한다.

* `src/server/routes/queued_inputs_api.rs:204–234,306–337`의 단일 Stop 열거형과 조합 검사를 엄격한 요청 변형으로 바꾼다. 기존 `{"action":"stop","scope":"item","id":"…"}`와 `{"action":"stop","scope":"requester","requester_user_id":"…"}`에만 기존 선택 필드 `caller_channel_id`를 허용한다. requester 생략 시 검증된 호출자 사용자로 귀속한다. 잘못된 조합과 미지 필드는 422다.
* 기존 호출은 `queued_inputs_api.rs:241–296,316–357`과 `src/services/automation/list.rs:366–423`의 채널 턴→사용자→소유자 판정, 채널 생략 시 Operator, 미검증·타인 requester 403, 보이지 않는 item 404를 보존한다. `src/services/automation/stop.rs:68–137,175`의 호출 턴·부모 제외, 종료 항목 판정, 재조회와 200/207 결과 형식도 유지한다. `src/services/discord/internal_api.rs:141–143`의 item 호출도 그대로다.
* 전체 요청은 아래 네 필드만 필수다. 키는 UUID, 세대는 음이 아닌 십진 문자열이다. GET에서 읽은 현재 세대를 보낸다. item·requester의 resume, global에 id·requester·caller를 넣는 조합(null 포함)은 422다.

```json
{"scope":"global","action":"stop","request_id":"a47d38c6-73ea-4df0-b0bc-6fbac0a06312","expected_epoch":"0"}
```

```json
{"scope":"global","action":"resume","request_id":"eef9d803-4227-4068-a3cb-22e7aeb3124b","expected_epoch":"1"}
```

**전체 권한**은 GET과 POST 모두 `src/server/routes/auth.rs:146–176,188–198,200–258`에서 삽입한 `RequestPrincipal.auth_strength == ServerAdmin`만 인정한다(`src/api_caller_observability.rs:9–23,40–46`). 설정한 비어 있지 않은 서버 Bearer가 필요하다. 미들웨어의 401을 보존하고 미설정·Loopback·TailnetPeer·principal 부재·에이전트/채널 대리 표식·전달 요청은 403으로 거절한다. 기존 Viewer::Operator, 봇 owner, 본문의 채널 생략만으로 승격하지 않는다. 인증 후에만 상태·멱등 키를 조회한다. 서버 토큰 보유자는 관리자와 같은 신뢰 경계이므로 일반 요청자에게 토큰을 배포하지 않는다. 감사에는 인증 종류, 키, 세대, 동작, 시각, 노드별 결과 코드만 남긴다.

`Automations`(`src/services/automation/list.rs:144–148,253–264`)에 전체 제어와 상태 조회를 둔다. 기존 stop의 `close`는 위임 예약을 잊고 루틴을 중단하며 입력 취소까지 수행한다(`stop.rs:88–103,139–172`, `src/server/routes/queued_inputs_api.rs:361–420`). 이를 전체 항목에 반복하면 재개할 원본이 사라진다. 전체 제어는 같은 store와 런타임을 사용하고 진행 턴에만 기존 보존형 취소를 공유한다.

### 결과와 클라이언트

```json
{"ok":false,"scope":"global","action":"stop","request_id":"a47d38c6-73ea-4df0-b0bc-6fbac0a06312","epoch":"1","phase":"partial","stage":"draining","gate":"closed","summary":{"confirmed":1,"unconfirmed":1,"failed":0},"results":[{"node":"a","result":"confirmed","ended":2,"held":3},{"node":"b","result":"unconfirmed","reason":"node_timeout"}],"retry":"same_request"}
```

* GET은 200으로 최신 스냅숏을 반환한다. 초기 상태는 epoch 0, running/open, action과 request_id는 null이다. POST는 목표 도달 200, 접수 후 진행 중 202, 미확인·실패 207이다. 202와 207은 ok=false다. summary 단위는 노드이고 관측하지 못한 수량은 생략한다. 중단 완료는 stopped/closed, 재개 완료는 running/open이다. 재개 결과에는 노드별 깨운 큐 수와 남은 보류 수를 표시한다. 재개 완료가 모든 대기 턴의 완료를 뜻하지 않는다.
* 키 충돌·낡은 세대·중단 미확정 중 resume은 409와 현재 세대·단계·사유를 준다. 저장 불가 또는 커밋 불명은 503이다. 응답 유실과 503은 같은 키로 확인한다. 새 키로 반대 동작을 추측해 보내지 않는다.
* 대시보드 `dashboard/src/app/AppShellRoutes.tsx:102`, `dashboard/src/components/RoutinesPageView.tsx:8–30`의 루틴 페이지 상단에 전체 범위와 종료 턴 재실행 불가를 표시한다. `dashboard/src/api/routines.ts:18–26,68–73`, `dashboard/src/api/httpClient.ts:238`, `dashboard/src/api/client.ts:13`, `dashboard/src/api/index.ts:42`에서 공통 인증과 캐시 없는 GET, POST를 연결한다. 권한 없으면 전체 버튼만 비활성화한다. 새로고침 때 현재 작업을 다시 읽고 중복 클릭은 같은 키로 합친다.
* CLI `agentdesk automations status|stop|resume --global`은 `src/cli/args.rs:21`, `src/cli/run.rs:77,240`, `src/cli/client.rs:17–37`, `src/cli/client/transport.rs:4,29–85`를 쓴다. stop/resume은 GET 후 키를 생성해 출력하며 재시도는 `--request-id`와 `--expected-epoch` 쌍을 받는다. `--json`은 응답 본문을 보존한다. 완료 0, 진행·부분 2, 거절·통신 오류 1이다. 양쪽 모두 2xx만으로 성공을 표시하지 않고 gate, stage, 세대, 노드별 사유, 같은 요청 재시도를 보여 준다. 202 뒤 GET은 조회만 한다. 클라이언트가 꺼져도 작업은 진행한다.

## 상태 차트와 저장 계약

`migrations/postgres/20261225090000_automation_requester.sql:1`과 `migrations/postgres/expectations/20261225090000.json:1` 뒤에 새 migration과 기대 목록을 함께 추가한다. 다음 세 관계는 서로 다른 사실을 소유한다. 기존 routine_runs에는 외부 검사의 소유 기동과 프로세스 식별 정보를 추가한다.

1. `automation_control`은 설치당 단일 행이다. epoch, 현재 request_id, stage, 전환 시각을 둔다. 초기 행은 migration에서만 만든다. gate는 running과 waking에서만 open이다. partial은 현 단계에 실패가 있는 응답 표현으로 stage를 보존한다. 별도 전역 플래그나 항목별 paused 사본을 만들지 않는다.
2. `automation_control_requests`는 request_id 기본키, action, expected_epoch, 배정 epoch, 감사 주체와 결과를 둔다. 같은 세대에 합류한 요청도 매핑한다. 종결 시 결과를 고정한다. 옛 키가 재사용돼도 새 작업을 일으키지 않는다. 선점된 재개 요청은 superseded로 종결하고 해당 키에 409를 반환한다. 과거 결과를 받은 클라이언트는 GET으로 현재 상태를 다시 읽는다.
3. `automation_control_nodes`는 (epoch, instance_id, boot_id)별 참여·단계 확인과 사유, 수량을 기록한다. boot_id는 프로세스 기동마다 새로 부여한다. 현재 실행 자격과 마지막 정상 인계 여부를 추적하고 미해결 이전 기동의 책임을 보존한다. 입력 본문, 실행 토큰, 루틴 상태는 복사하지 않는다. 원본 큐·run·세션 증거가 복구 기준이다.

상태 변경은 단일 행을 FOR UPDATE로 잠그고 키 조회→세대 검사→전이와 참여자 확정→커밋 순이다. 같은 키와 같은 인자는 기존 작업의 최신 결과 또는 보관 결과를 반환한다. 같은 키의 다른 인자는 거절한다. 다른 키는 현재 세대가 일치할 때만 같은 목표에 합류한다. 이미 도달한 목표는 무효과 성공이다. 새 방향마다 epoch를 1 올린다. 중단은 재개 준비·깨우기 중에도 선점할 수 있다. 늦은 확인, 타이머, 깨우기는 epoch·stage·boot_id가 모두 유효할 때만 반영한다. 전이 완료 판단도 같은 잠금 아래 한다. 네트워크 응답과 호스트 종료를 기다리는 동안 이 잠금을 잡지 않는다.

```mermaid
stateDiagram-v2
    [*] --> Recover
    Recover --> Running: open 확인
    Running --> Closing: Stop
    Closing --> Draining: Fence
    Draining --> Stopped: Confirm
    Stopped --> Stopped: Hold
    Stopped --> Preparing: Resume
    Preparing --> Waking: Open
    Waking --> Running: Wake
    Preparing --> Closing: Stop
    Waking --> Closing: Stop
    Closing --> Partial: Fail
    Draining --> Partial: Fail
    Preparing --> Partial: Fail
    Waking --> Partial: Fail
    Partial --> Recover: Retry
    Recover --> Closing: 닫기 계속
    Recover --> Draining: 종료 재관측
    Recover --> Stopped: 유지 확인
    Recover --> Preparing: 준비 계속
    Recover --> Waking: 깨우기 계속
```

모든 상태에서 Crash는 해당 노드의 메모리만 잃고 Recover로 간다. Recover는 노드의 시작 상태다. PG의 stage를 초기화하지 않는다. 다음 표와 뒤의 실행 경로 표를 합쳐 각 전이의 진입점을 정의한다. 경로 앞의 S는 `src/services/`, D는 `src/services/discord/`, R은 `src/server/`다.

| 행동과 전이 | 진입점과 연결 좌표 | 완료 조건 |
|---|---|---|
| Stop, running·preparing·waking → closing | 두 클라이언트 → R `routes/domains/runtime.rs:106–107` → R `routes/queued_inputs_api.rs:306–337` → S `automation/list.rs:253` | 닫힌 세대와 참여자 커밋. 이전 세대의 신규 허가가 막힌다 |
| Fence, closing → draining | R `worker_registry/registry.rs:328–340`, S `cluster/node_registry.rs:126,310,468`, D `queue_io/input_owner/drive.rs:687–694`, S `routines/store/scheduled_claim.rs:87` | 모든 노드가 기존 진입 구간을 빠져나오고 소유 작업을 열거한다. 확인한 노드는 타 노드를 기다리지 않고 바로 중단을 시작한다 |
| Confirm, draining → stopped | D `health/waiting_inputs.rs:116–204`, S `queue.rs:133,321`, D `turn_finalizer/finalize.rs:3–23`, S `routines/store/recovery.rs:19` | 모든 참여자에서 진행 턴·실행 중 검사·미결 전송 0, 대기 보존 확인 |
| Hold, stopped → stopped | D `queue_io/input_owner/ingress.rs:506,684`, R `routine_runtime.rs:43,205`, S `agents/delegation.rs:1082,1163` | 저장과 정산만 허용. 새 실행 발견 시 같은 세대의 확인을 무효화해 draining으로 돌린다 |
| Fail, 진행 단계 → partial(stage) | S `automation/list.rs:289–349`, D `health/waiting_inputs.rs:130–156`, S `cluster/node_registry.rs:400` | 거절·읽기 오류·시간 초과를 노드별 기록. 해당 단계의 gate 유지 |
| Retry, partial → Recover → 원 단계 | R `routes/queued_inputs_api.rs:306`, S `cluster/node_registry.rs:310`, D `runtime_bootstrap/queued_recovery.rs:196` | 동일 키 또는 재접속으로 미확인만 다시 관측한다 |
| Resume, stopped → preparing | Stop과 같은 HTTP·서비스 진입점, S `automation/list.rs:314`, D `runtime_bootstrap/queued_recovery.rs:248` | 닫힌 채 각 노드의 원본 읽기, 소유권, 복구 가능성 확인 |
| Open, preparing → waking | R `worker_registry/registry.rs:328`, S `cluster/node_registry.rs:310`, S `automation/list.rs:253` | 전원 준비와 이전 실행 종결을 재검사한 한 트랜잭션에서 개방한다 |
| Wake, waking → running | D `queue_io.rs:561,587`, D `queue_io/input_owner/drive.rs:137`, R `routine_runtime.rs:35,253`, S `agents/delegation.rs:1395–1406` | 각 소유자가 현 세대 재탐색과 기동을 확인한다. 이미 연 뒤 일부 실패하면 열린 상태를 표시하고 남은 깨우기만 계속한다 |
| Crash·Recover, 모든 단계 → 저장 단계 | R `mod.rs:131`, S `cluster/node_registry.rs:126,310`, D `runtime_bootstrap.rs:166,411,437`, D `runtime_bootstrap/queued_recovery.rs:79,99,196,456` | 등록 전 기본 차단. 새 기동의 재검증을 거쳐 저장 단계에 합류한다 |

### 동시 실행과 재시작

등록한 실행 프로세스마다 하나의 진입 제어기를 공유한다. 기동·리더 변경·standby 승격 때 전역 행과 현재 참여자를 같은 순서로 잠그고 합류한다. 로컬 노드, 등록 작업자, 세션·입력·미종결 run 소유자와 미확인 이전 boot의 합집합을 쓴다. S `automation/list.rs:314–349`의 TTL 기반 조회는 발견용이다. 목록에서 사라진 노드도 인계나 종료 증거가 있어야 제외한다. 기존 활동 중인 옛 버전이 이 경계를 모르면 전체 기능을 열 수 없다. 배포 시 전 실행 노드의 지원 등록과 기존 소유권 대조를 먼저 마치고 혼합 판본은 503으로 표시한다. 닫힌 설치에서 이 규약을 모르는 버전으로 내리지 않는다.

* DB 안에서 끝나는 claim은 **같은 트랜잭션**에서 전역 행 FOR SHARE → 참여 기동 확인 → 대상 행 잠금 순으로 처리한다. 후보 조회 결과만으로 허가하지 않는다. 외부 효과는 해당 노드에서 로컬 읽기 허가를 잡고 PG의 열린 세대와 기동을 확인한 뒤 기존 owner에 시도를 등록한다. 이 검사가 진입의 선형화 지점이다. 큐 선점과 실제 전송 사이에 대기했다면 전송 직전에 다시 허가를 받는다. 동기 호출에는 이 짧은 허가를 넘기며 분리된 작업도 효과·증거 인계까지 허가를 소유한다. 전체 턴 종료까지 잡지 않는다.
* 닫기 커밋 전에 허가받은 전송은 커밋 뒤 끝날 수 있다. 노드는 신규 허가를 닫고 로컬 쓰기 잠금으로 앞선 허가를 배출한 뒤에만 Fence를 확인한다. PG 전역 행을 잠근 제어 요청은 로컬 쓰기 잠금을 기다리지 않는다. 이후 같은 세대에서 실제 시작은 0이어야 한다. 선점만 한 작업은 미전송을 증명해 원위치로 돌리거나 진행 작업에 포함한다. 종료·취소·정산은 실행 허가를 요구하지 않는다. PG 연결 단절 때 캐시된 open으로 진행하지 않는다. 미확인 진입이 남으면 성공으로 세지 않는다.
* 작업자들은 같은 DB에서 세대를 읽고 각자 소유한 작업만 처리한다. 커밋 알림과 기존 heartbeat 재조회, 부팅 시 전량 대조를 함께 쓴다. 새 원격 전역 명령이나 재귀 전달을 만들지 않는다. 어느 노드든 조건부 갱신으로 집계할 수 있어 요청 서버가 죽어도 진행한다. 단계별 노드 응답 3초 초과는 unconfirmed로 표시한다(S `automation/list.rs:25,326` 기준). 지연된 응답은 기동과 세대를 대조한다. 미응답은 종료 증거가 아니다.
* 재기동 시 PG를 읽기 전에 큐를 실행하지 않는다. D `runtime_bootstrap/owner_execution.rs:93,151`과 `runtime_bootstrap/queued_recovery.rs:53,79,99,196,248,456`에서 디스크 큐와 진행 표식을 먼저 복원한다. 이전 기동이 사라졌어도 살아 있는 호스트를 찾아 원 실행에 연결한다. 이전 소유권 회수와 보관 큐 접근 증명이 있어야 새 boot가 이전 책임을 정산한다. 읽기 실패·분할·소유자 충돌은 해당 노드를 partial로 유지한다. 운영자는 해당 노드의 연결·원본을 복구하고 동일 요청을 재확인한다. 강제 성공이나 시간 기반 자동 재개는 없다.
* preparing 도중 새 참여자나 입력이 생기면 참여자 집합과 큐 세대를 다시 대조한다. waking에서는 원본을 재탐색하고 이후 유입은 정상 enqueue 알림으로 처리한다. wake 직후 죽으면 같은 큐를 다시 깨워도 원본 claim이 중복 전송을 막는다. open 후 실패를 closed로 표시하거나 이미 시작한 턴을 롤백하지 않는다.

## 실행 진입점 전수표

표의 여러 호출자는 같은 허가를 소비한다. HTTP·Discord별로 상태를 따로 기록하지 않는다. D 아래의 Q는 `queue_io/input_owner/`, M은 `router/message_handler/`다.

| 전이와 경로 | 현행 호출 좌표 | 후속 변경 또는 유지할 경계 |
|---|---|---|
| Fence·Hold, 채널·스레드·재전달 | D `router/message_handler/intake_turn.rs:26,80,101,927`, D `router/message_handler.rs:106,244`, D `health/thread_turn.rs:86,131,221,332` | 명령·권한과 원래 부모 확인 후 실행 대신 기존 대기로 보낸다. 스레드 생성·호스트 시작·replay도 실행 허가가 필요하다 |
| Fence, HTTP 시작·전달·사람 입력 | R `routes/domains/runtime.rs:135–140`, R `routes/agents.rs:338`, R `routes/agents_turn_deliver.rs:136`, D `health/turn_deliver.rs:41,160,232,434`, D `health/turn_deliver/prepared.rs:30` | 인증과 기존 origin 결과 조회는 유지한다. 외부 신규 POST는 인수 전 거절한다 |
| Fence, 위임·자기 스레드·봇 전달 | R `routes/domains/agents.rs:38`, R `routes/agents.rs:761–810`, D `agent_handoff.rs:437`, R `routes/domains/ops.rs:15–19`, R `routes/health_api/discord_control.rs:50` | 위임 기록·자식 생성 전 검사한다. 일반 메시지 전달은 유지하고 에이전트 실행으로 넘어가는 지점에 적용한다 |
| Fence, 예약된 headless·합성 입력 | D `health/headless_turn.rs:16,45,51,89,149,212,318,326,363`, Q `start.rs:13,56`, Q `effort_continue.rs:9` | 준비 전과 readiness 뒤 최종 허가를 연결한다. 이전 예약은 새 세대의 실행권이 아니다 |
| Hold, 인수·저장 | Q `ingress.rs:39,370,461,506,684`, Q `admission.rs:52,68,81,91,105`, D `queue_io/turn_admission.rs:212,222,238` | 기존 ticket·원본과 영속 저장 경계를 유지한다. 저장 실패 시 수락 완료를 내지 않는다 |
| Fence·Wake, 기존 mailbox·복구·soft 입력 | D `mailbox_ops.rs:98,120`, D `queue_io/turn_admission.rs:9,32,66,149`, D `queue_dispatch.rs:156,187,209`, D `queue_dispatch/kickoff.rs:16,82,309,328` | take·승격·턴 획득 전에 허가한다. 닫힘은 재시도 횟수를 늘리는 실행 실패가 아니다 |
| Fence·Hold, owner와 기한 | Q `drive.rs:44,137,143,311,525,639,687,694,769`, Q `held_watch.rs:274,348`, Q `restart_gate.rs:95,118` | grant와 timeout 소진을 함께 막는다. 기존 shutdown의 미전송 반환 규칙을 공유하고 전역 중단을 영구 shutdown으로 설정하지 않는다 |
| Fence, busy·native·채널·cold 전송 | Q `pump.rs:37,49,61–76,126,139`, Q `effect.rs:69,78,98,254`, Q `cold.rs:79,88,113`, Q `effect/claude.rs:31`, Q `effect/codex.rs:42,85` | 예약 이후 첫 키 직전과 실행 생성 전까지 허가 수명을 연결한다. 미전송 반환과 이미 키를 보낸 시도의 정산을 구분한다 |
| Fence, 새 세션·직접 명령 | S `session_host/hosted_turn_launch.rs:56,116,277`, S `session_host/registry.rs:239,249,265`, D `commands/tui_passthrough.rs:191,254` | 시작·주입·compact 등 실행을 일으키는 명령만 닫는다. 공통 키 API 전체를 막아 interrupt까지 차단하지 않는다 |
| Fence·Confirm, 기록형 agy·ACP | M `intake_turn/agy_recorded.rs:42,232,411,425,484`, S `tui_o/store/agy_delivery.rs:875`, S `session_forwarding/acp_cancel.rs:48,125,156,184`, S `queue.rs:54,154` | 기록된 실행과 진행 원본을 포함한다. 살아 있는 mailbox와 재기동한 실행의 nonce를 기존 취소 경계에서 맞춘다 |
| Confirm, 직접·전달 취소 | R `routes/agents_stop.rs:17`, R `routes/queue_api.rs:85,125,148`, R `routes/queued_inputs_api.rs:361–420`, D `commands/stop.rs:99,114,135`, S `queue.rs:133,171,270,303–334,391,529` | 기존 사용자 중단 경로는 유지한다. 전체 중단은 소유 노드에서 expected_message_id와 실행 세대를 검증한 force=false 경로만 공유한다 |
| Confirm·Wake, 종료 후 다음 입력 | D `turn_finalizer.rs:55,65,111,133`, D `turn_finalizer/finalize.rs:3,23`, D `turn_finalizer/episode.rs:6,16,32`, D `turn_finalizer/native_control.rs:8,47`, D `health/recovery/channel_runtime.rs:122,173`, D `queue_io.rs:449,496,518,561,587,603` | 정확한 episode 정산은 계속한다. 취소 직후 drain·writer 준비·race 복구·평상시 kick도 같은 실행 허가를 통과한다 |
| Hold·Wake, 디스크 전용·standby | D `health/waiting_inputs.rs:95,116,140–172,259,276`, Q `recovery.rs:4,24,50`, D `runtime_bootstrap/queued_recovery.rs:32,53,196,248` | 메모리에 없는 채널까지 복원하고 현 소유자만 깨운다. 개별 취소는 D `queue_io.rs:138,270`의 기존 권한과 결과를 유지한다 |
| Fence, 정기·화면 대기 복귀 | R `routine_runtime.rs:205,253–275,309`, S `routines/runtime.rs:47,69,82`, S `routines/store/scheduled_claim.rs:19,28,35,48–56,87`, S `routines/store/screen_wait.rs:118` | 후보 조회와 실제 claim 사이에서 세대를 재확인한다. paused/screen의 ready 경로도 포함한다 |
| Fence, 즉시 실행·원격 전달·hook | R `routes/routines/handlers.rs:496,588,627,640,663`, R `routes/routines/hook.rs:32,89,122`, S `routines/store.rs:222,230,296`, S `routines/store/hook.rs:47` | 배치 노드의 실제 claim 트랜잭션에 적용한다. 기존 hook 인증·중복 판정 뒤 새 키 소비 전에 닫는다 |
| Confirm, 검사·스크립트·후속 효과 | S `routines/runtime/claimed.rs:5,64–85,226–277,375`, S `routines/builtin_check.rs:189,234`, S `routines/loader.rs:438`, S `routines/runtime.rs:450,530,600–626` | 실행 중 검사와 blocking 작업의 실제 종료를 기다리고 뒤늦은 결과가 새 action을 시작하지 못하게 한다 |
| Confirm, 외부 검사 프로세스 | S `routines/trigger.rs:19,62,91,124–145`, S `routines/builtin_check.rs:267,290`, S `process/output.rs:28,43–72` | capture_group_output의 고정 false를 run 취소 신호에 연결한다. GroupStop::Cancelled를 검사 성공과 분리하고 stop_group과 회수를 확인한다. 재시작 뒤 고아 검사를 식별하도록 기존 run에 실행 노드·기동·프로세스 그룹과 시작 식별자를 결부한다. 재사용 PID에는 신호를 보내지 않는다 |
| Confirm·Wake, run → 채널·스레드 | S `routines/store.rs:461–487,517`, S `routines/channel_input.rs:30,52–81`, D `health/routine_delivery.rs:29,97,128`, S `routines/store/once.rs:6,15,39`, S `routines/store/recovery.rs:19,55` | run의 입력 인수와 원본 receipt를 대조한다. 이미 수락한 입력의 재생성을 금한다 |
| Hold·Wake, 유지보수·개별 변경 | R `routine_runtime.rs:43,63–91,125–130,166`, R `routes/routines/handlers.rs:269,376,415,430,446`, S `routines/store/decision_wait.rs:93`, S `routines/store/pause_resume.rs:29,37`, S `routines/store/stop.rs:82` | 만료·결과 정산과 실행 재활성화를 분리한다. 자동 재활성화는 닫힌 동안 보류한다. 개별 조작은 현재 정의에 반영한다 |
| Hold·Wake, 위임 결과·기한 | S `agents/delegation.rs:738,1082–1136,1163,1225,1260,1395–1406` | 결과 게시와 요청자 wake를 분리한다. attempted 기록 전에 닫고 원래 next_check와 보고 origin을 보존한다 |

### 진행 턴 종료의 증거와 호스트 다형성

S `session_host/traits.rs:27–122`의 InteractiveSessionHost 중 관련 메서드와 한계는 다음과 같다.

| 메서드 | 책임과 사용 규칙 |
|---|---|
| `interrupt(session, timeout)` 77–83 | 진행 턴에 중단을 요청한다. S `session_host/model.rs:166–173`의 Stopped·Exited는 해당 실행에 대한 종료 증거 후보, StillWorking은 계속 실행, SentUnverified는 전송만 확인, Refused·Indeterminate·오류는 거절 또는 불명이다 |
| `observe_status(session)` 89–91, `subscribe_osc_events(session)` 97–102 | 현재 상태와 상태 변화 관측이다. S `session_host/model.rs:142–148`의 Reported는 턴 번호와 시점이 맞아야 한다. Exited는 동일 실행 부재를 대조한다. Silent·Unsupported·Unavailable이나 구독 단절로 종료를 추정하지 않는다 |
| `liveness(session)` 29, `presence(session)` 31–33, `execution_pid(session)` 119–121 | 세션 생존·존재·프로세스 보조 증거다. 열린 세션에서 턴은 끝날 수 있다. PID 단독으로 실행을 식별하지 않는다 |
| `kind()`, `capabilities()`, `answers()` 28,35–41, `capture_screen`, `current_working_dir` 104–117 | 등록·지원·호스트 응답과 진단용이다. 화면 문자열이나 응답 가능 여부는 턴 종료 증거가 아니다 |
| `terminate(session)` 85–87, `observe_resume_command(session)` 93–95 | 세션 종료와 대화 재연결 관측이다. 전체 중단·재개에서 호출하지 않는다. `create`, `find_by_idempotency_key`, `submit_input`, `send_keys` 43–75로 종료 턴을 재구성하지 않는다 |

S `session_host/registry.rs:45–75,207–245,271–275,378`에서 실제 기록의 실행 노드·위치·nonce를 확인하고 등록된 구현을 연다. 현 HerdrCoreHost는 S `session_host/herdr_core/host.rs:125–147,178–195`에서 blocked를 SentUnverified로 내릴 수 있다. RexHost는 S `session_host/rex/host.rs:181–191,208–219`에서 Escape 뒤 SentUnverified를 반환한다. 기존 HerdrHost는 S `session_host/herdr_host.rs:98–132`에서 interrupt와 observe_status를 재정의하지 않으며 S `session_host/hosted_run.rs:37–66`의 기존 대상 어댑터가 있다. #7583이 남기는 호스트(hc·rex, 전환 중 남아 있는 기존 어댑터)에만 적용한다. tmux·Process를 되살리지 않는다(`README.md:290`).

특히 S `session_host/hosted_run.rs:156–173`에서 rests는 Silent도 받아들이며 interrupt는 StillWorking·SentUnverified도 HostMutation::Confirmed로 합친다. **이 값이나 HTTP 2xx로 완료를 판정하지 않는다.** 기존 HostedRun 포트에서 원래 interrupt 결과와 관측 증거를 보존해 공통 판정기에 전달한다. 기존 소비자의 응답 의미는 유지한다. 호출부에 호스트 종류 분기, 직접 Escape, 별도 kill 경로를 추가하지 않는다.

1. D `turn_stop/judged_stop.rs:43,100,162,174,235,271`, D `turn_stop/codex_stop_delivery.rs:96,426,663,697–702,784`의 현재 토큰·재시작 대상 확인과 중단 의도를 공유한다. (노드, provider, 채널, 원본 메시지, episode 세대/nonce, 실행 nonce)를 대조한다. 교체됐으면 오래된 신호를 보내지 않고 새 소유자를 다시 열거한다.
2. 같은 실행의 provider End 또는 해당 턴의 중단·종료를 입증하는 호스트 관측과 기존 finalizer의 episode 정산을 모두 요구한다. D `turn_finalizer/finalize.rs:10–25`의 Deferred·AlreadyFinalized도 단독 증거로 쓰지 않는다. 활성 토큰만 사라졌거나 오래된 idle, 다른 턴의 End, 응답 유실이면 unconfirmed다. 재시작으로 mailbox가 없으면 기록된 실행·종료 증거와 미결 전달 정산을 대조한다. 재시도는 기존 중단 의도를 조회하고 동일 턴이 계속 실행 중이라고 입증될 때만 기존 중단 소유자가 다시 신호를 보낸다.
3. 모든 provider의 메모리, 디스크, 기록형 실행, 진행 run을 다시 열거한다. 소유자가 불분명하거나 큐를 읽지 못하면 노드 확인을 보류한다. stopped 뒤 관측된 새 작업도 같은 절차를 거친다.

### 재개 시 유실과 중복 방지

* 큐 복사·재삽입 없이 현재 owner의 ticket, provider와 token 범위, 채널, message_id, queued generation, 병합 원본과 origin을 유지한다. V1 queue·dispatch marker와 V2 owner의 기존 인계 규칙을 따른다. 세대는 실행 허가에만 쓰며 중복 제거 키에 넣지 않는다. 전송 전임이 증명된 시도만 예약을 풀고, 전송이 확인되면 기존 receipt로 정산한다. 첫 키 이후 불명인 시도는 원래 보관 책임을 유지한 채 재관측한다. 증거 없이 재전송하거나 완료 처리하지 않는다.
* 큐 대기 한도는 중단 구간을 제외한다. 기존 owner의 기한 계산에서 요청 이력의 닫힘 구간과 항목 대기 구간의 교집합만 뺀다. 중단 중 들어온 입력과 반복 재기동에서도 같은 시간을 두 번 빼지 않는다. 명시한 절대 만료와 업무 예약의 시계는 계속 간다. 앞 항목이 불명이면 후속 입력이 추월하지 않는다.
* 실행 중 run은 claim만 마친 것, 검사 중인 것, 입력이 이미 넘어간 것으로 나눈다. 앞의 두 경우 미발행을 확인한 뒤 기존 guarded close에서 중단 사유로 정산하고 원래 due와 checkpoint를 보존한다. 실패 횟수·완료·one-shot 소비를 늘리지 않는다. 취소 불가능한 동기 검사와 spawn_blocking은 결과 폐기만으로 정지했다고 하지 않는다. 실제 반환까지 기다리며 시한 초과는 partial이다. 입력이 넘어갔다면 원 origin의 receipt로 닫고 다시 예약하지 않는다. 수락 경계가 불명이면 기존 recover_once와 실행 노드 receipt 조회로 가른다. 수동·hook 실행 자체는 자동 반복하지 않는다.
* 재개 시각 이전에 밀린 반복 일정은 유효한 최초 claim 하나로 합치고 다음 due는 재개 이후의 정상 미래 시각으로 계산한다(S `routines/store.rs:373,386`). 감시는 저장된 checkpoint에서 현재 조건을 한 번 확인한다. 일회성 예약은 유효하고 미소비일 때 한 번만 실행한다. 원래 paused·detached·completed·expired인 항목에 resume을 호출하지 않는다. decision·screen 대기는 실제 답이나 완료 사건이 있어야 풀린다. 실패 자동 복귀는 전역 재개와 분리해 원래 정책으로만 처리한다.
* 위임 검사와 결과 wake는 prefix와 origin별 기존 감사 기록을 사용한다. 닫힌 동안 아직 발행하지 않은 보고는 결과 카드 게시 후에도 다시 찾을 수 있도록 원래 보고 대상과 wake 기록의 차집합을 재평가한다. 중단과 attempted 사이 경합은 같은 허가 안에서 처리한다. 불명인 시도는 원 origin 결과를 먼저 확인한다. 명시적으로 잊은 next_check나 취소한 원본은 복구 후보에서 제외한다.

## 모델 검증 계획

`docs/statecharts/`의 기존 모델은 단위 전이를 검토하는 근거로 쓴다. `automation/WatchOnce.tla`의 OncePerCondition·StopBeatsLateInput·CompletedHasReceipt, `routine-run/RoutineRun.tla`의 NoDuplicateInput·AdmissionDisposition·ClaimEventuallyTerminates, `routine-run/RoutineDecisionWait.tla`의 ResumesOnce, `input-single-path/ShutdownGrantCustody.tla`의 NoLateGrant·NoLateSend·WaitingRemainsItems·OneQueuedSend, `claude-stop/ClaudeStop.tla:163–165,195–197`의 실행 소유권 조건을 재사용한다. shutdown의 영구 닫힘이나 개별 stop의 종결 규칙을 그대로 쓰면 재개를 표현하지 못한다.

후속 모델은 기존 automation 차트와 연결해 두 노드, 각각 두 기동, 두 요청자, 진행 턴과 두 대기 원본, 활성·비활성 감시, 두 번의 중단 주기를 유한 탐색한다. 변수는 epoch, stage, 요청 키별 결과, 참여 기동별 확인, 진입 허가 집합, 실행·종료 증거, 원본별 보관자와 발행 횟수, 정의 상태와 due다. Init은 running과 기존 작업이 공존하는 상태다. Next는 전이표의 행동과 입력 수락·개별 취소·전송·종료·기한 도래·기동 교체의 교차 실행이다. Fail은 stage를 유지하고 Retry는 미해결 책임만 선택한다.

| 불변식 또는 진행 조건 | TLC에서 실패해야 하는 변형과 최소 반례 |
|---|---|
| 닫힘 커밋 뒤 새 허가 0, Fence 뒤 새 전송 0 | 열린 상태 조회 → stop → 예전 예약으로 busy 입력 전송 |
| stopped이면 모든 소유자의 진행·불명 작업 0 | B 단절 → TTL 탈락 → A만 확인하고 성공. 또는 Escape 전송 → StillWorking인데 성공 |
| 원본은 대기·인계 중·인수됨·명시 취소 중 한 곳에만 있고 발행 ≤ 1 | 첫 키 → 응답 유실 → crash → marker 무시 → 재전송. 또는 grant 후 닫힘에서 원본 소실 |
| 종료된 턴 재시작 0, 개별 비활성 상태 보존 | 재개가 전체 snapshot을 덮어써 중단 중 취소한 watch나 종료 턴을 재생 |
| 세대 단조 증가, 이전 세대·다른 기동의 효과 0 | 준비 완료 → 새 stop → 늦은 Open 또는 이전 boot의 확인이 새 세대를 개방 |
| 한 조건당 깨우기 ≤ 1, 미발행 회차 보존 | 검사 완료 → 닫힘 → attempted만 기록 → 재개 때 건너뜀. 또는 두 노드가 같은 due를 claim |
| 전원 준비 전 개방 0, 정상화 후 유효 대기 진행 | 일부 준비 후 서버 재기동 → 기본 open. 또는 open 커밋 후 wake 전 crash → 알림 유실로 영구 대기 |

고정 모델에서 위 불변식을 함께 확인한다. 진행성은 PG·노드·원본 증거가 복구되고 소유권이 안정되며 관측·정산·깨우기가 약한 공정성을 갖는 조건에서만 요구한다. 영구 단절·불명은 partial 유지가 맞다. TLC 반례는 후속 모델 검증 계획이며 이번에 실행한 결과가 아니다.

## 구현 조각과 비시험 순증

이번 설계는 제품 코드 **+0줄**이다. `git diff --numstat 982a79f59c^1 982a79f59c`에서 경로에 test가 있거나 docs 아래인 행을 제외한 비교치는 +1,567/−115, 순증 1,452줄이다. 이 방식은 파일 내부 시험까지 완전히 분리한 계측은 아니다. 아래는 현재 파일의 `wc -l`과 선행 변경량을 기준으로 새 책임의 크기를 합한 추정이다. 기존 구현 재사용분은 제외하고 각 공통 변경은 한 번만 센다.

| 조각 | 의존 | 실측 기준과 산식 | 순증 |
|---|---|---|---:|
| 1. 원자적 제어 저장소와 요청 판정 | #10915 | S `automation/list.rs` 491줄, `stop.rs` 183줄 규모. migration·기대 목록 90, 상태와 키 트랜잭션 330, 권한·요청·응답 200 | +620 |
| 2. 노드 등록·진입 허가·재기동 | 1 | D `runtime_bootstrap/queued_recovery.rs` 464줄, `health/waiting_inputs.rs` 344줄. 등록·인계 260, 허가 220, 확인 집계·재기동 370 | +850 |
| 3. 대기 보관과 입력 경계 | 2 | Q `drive.rs` 837줄, `effect.rs` 284줄. 진입·예약 280, 보관·기한 250, 복구·wake 210 | +740 |
| 4. 진행 턴 확인 | 2, 3 | D `turn_stop/codex_stop_delivery.rs` 968줄과 #10915의 waiting_inputs +128/−3. 대상 열거 190, 포트·기록형 취소 270, 종료 대조 300 | +760 |
| 5. 루틴·감시·위임 | 2, 3 | S `routines/store/stop.rs` 154줄, `scheduled_claim.rs` 187줄, R `routine_runtime.rs` 502줄. claim·기한 200, 검사 종료·run 인계 270, 위임 170 | +640 |
| 6. 전체 경로 활성화와 두 클라이언트 | 1–5 | R `routes/queued_inputs_api.rs` 선행 +235/−3, `dashboard/src/api/routines.ts` 86줄. 경로 결합 60, 화면·API 180, CLI 120 | +360 |
| **합계** | | **620 + 850 + 740 + 760 + 640 + 360** | **+3,970** |

1–5는 기존 동작을 유지하며 6에서 전체 요청을 공개한다. 회귀 시험은 구현 전 RED를 확보하고 통합 시 같은 시험으로 GREEN을 확인한다. 파일 수 상한은 없다. 단일 순증 상한 +5,000줄까지 예상 여유 1,030줄이다. 구현 전망이 상한을 넘으면 NEEDS_COORD로 조율한다. 실제 CODE_READY 시점의 초과가 10% 이내이면 지시대로 SCOPE_CHECK 대신 `CAP_MARGIN <실측>/5000`을 한 줄로 남긴다. 현재 값은 실측 초과 보고가 아니다. 제거 제안은 없으며 후속에서 경로·게이트를 제거한다면 동일 조각에서 기대 목록과 기존 동작 보호 시험을 함께 갱신한다.

## 검증 경계

| provider | 시나리오 | 실행자리(preland-wsl\|postdeploy-live\|manual) |
|---|---|---|
| HTTP·PostgreSQL | 전체 중단·재개, 기존 중단 항목 유지, 요청자 권한 격리, 반복 요청 멱등성 | preland-wsl |
| Discord·시험 인스턴스 | 복수 에이전트의 진행 턴·대기 입력·루틴·감시를 한 번에 중단하고 재시작 뒤 한 번에 재개 | preland-wsl |
| 대시보드·CLI | 같은 제어 API를 호출하고 부분 실패와 재개 결과를 일관되게 표시 | preland-wsl |

**새 시험 ① 실제 이슈 RED→GREEN 회귀** — `src/server/routes/routines/execution_mode_http_tests.rs`의 `global_stop_resume_preserves_inactive_and_delivers_waiting_once_pg` 한 개만 추가한다. 새 시험 파일은 없다.

1. 같은 파일 159–174,336–362,1520–1550의 격리 PostgreSQL과 라우터를 재사용한다. 현재 conditional_router에는 인증 계층이 없으므로 이 시나리오의 실제 라우터에 auth_middleware를 적용하고 테스트용 Bearer를 보낸다. principal을 직접 심지 않는다. 두 에이전트와 활성 일정·감시, 사전에 개별 정지한 항목을 공개 API로 만들고 실제 입력 경로로 진행 턴과 대기를 만든다. 시험이 큐 파일·원장·완료 상태를 직접 쓰거나 지우지 않는다.
2. **수정 전 RED**는 최초 관리자 POST global stop(초기 expected_epoch 0)에 대한 수락 단언이다. 현재 `queued_inputs_api.rs:210–234,306–315`의 ScopeName에 global이 없어 422가 예상된다. 새 GET이나 새 타입을 먼저 요구해 404·컴파일 오류로 가리지 않는다.
3. **구현 후 PASS**는 단일 stop 이후 상태 조회에서 stopped, 진행 종료, 중단 중 기한이 지나도 새 실행 0건, 대기 원본 유지다. 같은 키 중복과 권한 없는 resume을 보내도 세대·결과가 바뀌지 않아야 한다. 중단 중 새 입력을 맡기고 다른 항목을 개별 정지한다. 같은 영속 루트로 런타임을 다시 열고 닫힘을 확인한다.
4. 단일 resume과 동일 키 재전송 뒤 입력 결과·턴 이력·루틴 실행 내역에서 유효한 원본마다 1건, 중복 0건, 종료 턴 재실행 0건, 중단 전과 도중 비활성화한 항목의 실행 0건을 확인한다. 다음 정상 주기까지 관측한다. 늦은 옛 stop 키가 다시 닫지 않아야 한다. 기존 1520–1702의 요청자 격리와 1911–1959의 디스크 전용 취소 시험은 그대로 유지한다.

WSL 시험 인스턴스에서는 두 노드와 복수 에이전트, 일반 채널과 자기 스레드, #7583 잔존 호스트를 사용한다. 첫 중단에서 실제 종료와 대기를 확인하고 닫힌 채 재시작한 뒤 한 번 재개한다. 시험 채널 메시지 링크와 원본별 실행 결과, 세대·노드 상태를 증거로 남긴다. 별도 장애 구간에서는 한 노드 연결을 끊어 207과 재개 거절을 확인하고 복구 뒤 같은 키로 수렴시키며, 준비 후 개방 직후의 재기동도 확인한다. 화면과 CLI를 번갈아 사용해 같은 세대와 실패 이유가 보이는지 확인한다. tmux는 현행 실행 호스트가 없어 실동작 검증 대상에서 제외한다.

설계 단계에서는 cargo·시험·TLC·검사용 ref push를 하지 않는다. 후속 RED는 위 한 건만 WSL 풀에서 분리해 공유 PG 시험을 직렬 실행한다. 결과 수준 실패는 제품 원인에서 고치고 환경 실패는 main 대조로 구분한다. 착지 PR CI에서 빌드·회귀, migration 기대 목록, 모듈 계층·스크립트 상한·생성 문서 및 상태 차트 검사를 확인한다. 시험 채널 직접 확인과 두 클라이언트의 관측은 WSL 증거로 따로 제출한다. CI 성공만으로 DoD를 체크하지 않는다.
