# 윈도우에 맡긴 채널을 맥으로 되돌리거나 비우기

Refs #11360 · 설계 및 구현 · 1~2절의 줄 번호는 수정 전 코드 `33477875c6` 기준

부모 채널에서 맥을 다시 고르면 **윈도우가 대화를 비우고, 명령을 받은 맥이 배정을 한 트랜잭션으로 확정한다.** 윈도우는 공유 DB에서 요청을 가져간다. /clear와 !clear도 같은 길을 쓰되 지목한 채널 하나만 비우고 배정은 유지한다. 로그인 대기로 새 글을 실행할 수 없는 동안에도 이미 있는 대화를 정리할 수 있다.

## 1. 두 번째로 막힌 곳

12월 29~30일에 맥은 `clear_failed`, `partial=false`를 기록했다. 윈도우에는 같은 시각 `verify_family` 경고가 없었고 대화가 남았다. **12월 30일 01시 06분 02초의 재현에서 실제 409와 `{"error":"unverified forwarded clear"}`를 확인했다.** 발신 맥에서 서버와 같은 헤더로 인증 토큰 없이 부모 하나를 보냈다. 수신자 신원 검사에서 거절됐고 대화는 비워지지 않았다. #12785가 멈춘 턴을 정리하면서 그 뒤에 있던 별개의 전달 실패가 드러났다.

1. 윈도우에서는 다른 기기의 연결을 Tailscale Serve가 받아 로컬 서버로 잇는다. 일반 인증을 통과하고 유효한 본문과 레지스트리가 있어도 소켓 상대는 루프백이다. `src/server/routes/channel_clear_api.rs:35-55`는 `idle_family` 또는 `discord_actor`가 있으면 등록 노드 검증을 먼저 한다. `src/server/routes/auth/tailnet_peer.rs:14-25`는 실제 tailnet 상대, Origin 부재, 등록된 발신지와의 일치를 모두 요구한다. `src/services/session_forwarding.rs:152-181`의 주소 대조와 수신자 대조는 서로 다른 검사다.
2. 이 조건으로 들어오면 `verify_family` 호출 전 409와 `{"error":"unverified forwarded clear"}`가 만들어진다. `src/server/routes/respond.rs:16-18`, `src/utils/api.rs:8-14`가 본문 근거다. 소켓 정보 없음은 503, 일반 인증 실패는 401이다. `src/server/routes/auth.rs:131-162`, `src/server/routes/auth.rs:183-238`도 먼저 거친다.
3. `src/services/chat/actions/move_node.rs:409-424`가 409를 `IdleFailure`로 읽는다. 불리언도 `channel`이 있는 객체도 아니면 `false`로 바뀐다. `src/services/turn_orchestrator/native_settlement.rs:41-87`에서 `clear_failed`가 된다. 일반 비우기는 `src/services/chat/actions/control/clear_audit.rs:265-282`의 `RemoteClear` 역직렬화 또는 `ensure!`에서 이유를 잃는다. `src/services/chat/actions/control/clear_report.rs:29-34`, `src/services/chat/actions/control/clear_audit.rs:7-19`를 거쳐 일반 실패로 보인다.
4. 기존 수신 시험은 등록된 발신자의 주소를 직접 넣어 성공시켰다. 이 양성 대조는 남긴다. 새 회귀 사례는 127.0.0.1 소켓에서 본 상대와 실제 발신 헤더를 사용해 이동과 비우기의 409 본문부터 확인한다. 거절을 계속 유지하면서 그 이유가 화면과 기록까지 전달되어야 한다.

## 2. 다른 노드에 일을 넘기는 길

아래 좌표에서 `S/`는 `src/services/`, `R/`는 `src/server/routes/`, `D/`는 `src/db/`다. 표의 운영 경로는 같은 클러스터에서 수신 노드나 해당 실행 소유자를 지정하는 경로다. 프로필·기능·지원 OS에 따라 실제 소비자가 달라진다. `R/mod.rs:201-214`에서 Runner도 runtime API를 가지며 관리 API는 Full에서만 붙는다.

### DB에서 가져가는 일

| 요청과 저장 위치 | 윈도우 쪽에서 가져가는 경계와 재사용 판정 |
|---|---|
| 디스코드·API 글, 예약·대리 입력 중 채널 실행으로 들어온 글 → `intake_outbox`, `intake_session_owners` | `S/chat/input/dispatch/admission.rs:276-348` → `S/cluster/intake_router_hook/o_input.rs:5-52` → `D/intake_outbox/worker_status.rs:120-177`. `S/discord/connect.rs:380-391`, `S/chat/input/boot.rs:40-113`에서 복구·릴레이 확인 후 대상 노드와 제공자별로 구독한다. `S/cluster/intake_worker.rs:266-334`, `S/cluster/intake_worker.rs:402-445`는 가져온 행을 입력·첨부·턴으로 처리한다. 가짜 글을 만들면 명령이 모델 입력이 되고 이동 중 자신이 대기 글로 잡힌다. |
| 미시작 글 보류·재배정, 이전 실행 정리 → `routing_cleanup` 및 `held` | `S/cluster/intake_router_hook/owner_record/cleanup.rs:54-84`는 실제 held 행·세대·다음 대상이 필요하다. 같은 파일 `:92-171`에서 임대 재획득 및 재시도 뒤 입력을 승격한다. `S/chat/recovery/boot/owner_cleanup.rs:30-90`가 가져간다. 빈 채널·소유 행 없는 자식도 다뤄야 하고 비우기는 재실행하면 안 되므로 이 상태를 빌리지 않는다. |
| 배정·쓰기 권한·복구 | `D/channel_home_preferences.rs:34-40`, `S/chat/recovery/boot/owner_execution.rs:186-235`, `S/chat/recovery/boot/owner_execution.rs:394-471`. 현재 배정과 실행 권한 반영에 계속 쓴다. 희망 배정을 미리 쓰면 비우기 전에 새 입력이 옮겨 간다. |
| 새 대화로 이어 보내기 → `kv_meta`의 `session-rotation` | `R/agents_turn_target/rotation.rs:24-69`, `R/agents_turn_target/rotation/advance.rs:55-84` 및 `:88-166`. 지정 노드에서 유휴까지 기다린 뒤 비우고 보관한 프롬프트를 시작한다. 로컬 알림으로 깨어난다. 즉시 거절·입력 없는 이동과 다르다. 대상별 조회 방식만 재사용한다. |
| 선택 카드·승인·전체 중단 | `D/postgres/shared_config.rs:141-171`의 조건부 교환과 알림이 선례다. `S/discord/session_choice.rs:1129-1171`의 선택 소비자는 `S/discord/connect.rs:377-378`상 Unix 전용이다. `R/agents/handoff.rs:81-104`, `R/agents_turn_deliver/card.rs:139-164`의 승인은 HTTP와 결합된다. `D/global_stop.rs:21-33` → `S/chat/stop/everything.rs:62-147`은 전체 중단·복귀용이다. |
| 외부 에이전트, 위임 결과, 예약 작업, 프로젝트 | `src/server/worker_registry.rs:253-307`. `S/remote_agent_mailbox/store.rs:169-174`는 home·mailbox별 요청, `S/routines/store/scheduled_claim.rs:18-107`는 배치된 실행, `D/projects/runs.rs:593-607`는 해당 노드의 단계만 가져간다. 외부 요청에는 별도 답과 만료가 따른다. 위임 결과 카드 및 `message_outbox` 발송(`src/server/worker_registry.rs:248-265`)은 출력용이다. |

### 소유자에게 보내는 HTTP

`S/session_forwarding.rs:201-268`의 대상·등록·신뢰 출처 확인과 `:610-670`의 헤더 구성을 거치는 호출을 수신부까지 대조했다. **같은 소켓 검사에 걸리는 것은 엔드포인트 1개, 본문 형태 2개, 명령 3개, 화면 진입 4개**다. `from_registered_node`의 운영 호출은 `R/channel_clear_api.rs:50` 한 곳이다.

| 일 | 발신 → 수신·판정 |
|---|---|
| `/node`에서 특정 컴퓨터 선택 또는 자동 선택으로 복귀 | `S/chat/actions/move_node.rs:402-425` → `R/channel_clear_api.rs:45-90`. 이전 소유자에게 `idle_family`를 보내면 **걸린다**. 새 목적지가 윈도우인 것만으로는 걸리지 않는다. |
| `/clear`, 거절 카드의 비우기, `!clear` | `S/chat/actions/control/clear_audit.rs:236-278` → `R/channel_clear_api.rs:45-55` 및 `:92-110`. 모두 `discord_actor`로 **걸린다**. |
| 일반 `POST /api/channels/{id}/clear`, 채널 설정 | `R/domains/runtime.rs:105-112` → `R/channel_clear_api.rs:92-110` 및 `:129-152`. 일반 API는 두 필드가 없고 외부 소유자를 만나면 전달하지 않는다. 설정은 Full 전용이다. |
| 끝내기 `force-kill`, 유휴 후보·유휴 종료 | `R/dispatched_sessions.rs:58-73` 및 `:112-142` → `S/dispatched_sessions/termination.rs:225-275`, `S/dispatched_sessions/idle_candidates.rs:163-201` 및 `:268-303`. `S/dispatched_sessions.rs:97-113`의 DB 소유 대조, CLI 전달은 `S/cluster/node_registry/force_kill.rs:213-278`의 별도 허가다. 같은 검사 0건. Unix 전용 hosted 종료와 검증된 로컬 프로세스가 없는 경우의 거절(`S/dispatched_sessions/termination.rs:314-327`)은 남는다. |
| 재개 `resume-previous` | `R/dispatched_sessions.rs:176-187` → `S/session_resume.rs:172-238`. 소유자·제공자 검사다. 같은 검사 0건. `S/session_resume.rs:325-379`의 hosted 재연결은 Unix 전용이며 윈도우에서는 여기까지 오면 `HostUnsupported`다. |
| `/stop`·`!stop`, 턴/대기 입력 취소 | `S/chat/actions/stop.rs:19-36`, `S/session_forwarding.rs:469-541`, `S/session_forwarding/acp_cancel.rs:218-251`, `R/queued_inputs_api.rs:353-380`. 취소 기능·실행 식별자와 소유 대조 경로다. |
| 승인된 카드·메시지 입력, 에이전트 인계·실시간 기록 | `R/agents_turn_deliver/card.rs:85-96`, `R/agents_turn_deliver/channel.rs:248-271`, `R/agents/handoff.rs:141-176`, `R/agents/transcripts.rs:195-236`. 승인 원장이나 각 수신자 검사를 쓴다. |
| 자동화 입력 조회, 루틴 즉시 실행·훅·접수 확인, 프로젝트 산출물 위치 | `S/automation/list.rs:323-327`, `R/routines/handlers.rs:231-288`, `R/routines/hook.rs:32-53`, `S/routines/runtime/claimed.rs:287-299`, `S/routines/discord_port.rs:161-170`, `R/projects/artifacts.rs:105-119`. 관리 경로의 설치 여부와 산출물 위치 안내는 별도다. |
| 노드 진단·준비 확인·실행 빌드 조회 | `S/session_forwarding/probe.rs:194-212` 및 `:328-342`, `S/session_forwarding/probe/build_witness.rs:89` → `R/cluster.rs:134-143` 및 `:250-267`, `R/health_api.rs:87`. `R/auth/tailnet_peer.rs:28-42`는 내부 요청 세 종류에 대한 일반 인증 선택지다. 비우기 전용 검사를 호출하지 않는다. |

같은 검사가 없다는 판정은 해당 기능의 윈도우 실기 성공을 의미하지 않는다. 종료·재개·취소 권한은 변경하지 않는다.

## 3. 소유자와 전달 방법

이하 M은 `S/chat/actions/move_node.rs`, C는 `S/chat/actions/control.rs`, Q는 `S/chat/actions/channel_control.rs`다. Q의 `send`가 두 명령의 원격 경로를 고른다.

| 판정 | 동작 |
|---|---|
| 이동 | M의 `apply`가 최신 소유 행 → 저장한 home → 기본값 순으로 **이전 소유자**를 구한다. 피커의 `direct`는 새 목적지의 모드 제약에만 쓴다. |
| 명시적 비우기 | `S/chat/actions/session_owner.rs`에서 활성 원장을 먼저 본다. 원장이 없으면 실행 위치와 부모 정책까지 보고, 확인된 외부 배정은 오프라인이어도 보존한다. 외부 홈이 알려진 상태에서 조회가 지연되면 거절한다. 로컬에 활성 소유자가 있을 때와 이미 종료한 실행을 제외하는 규칙은 유지한다. |
| 로컬 | 기존 로컬 실행. 일반 HTTP 비우기는 다른 노드로 전달할 수 없다. |
| 등록된 일반 원격 | 기존 `resolve_forward_target_from_nodes`에서 신뢰 출처, 주소, `session_forwarding`을 확인하고 `trusted_request`로 전송한다. 수신부의 `from_registered_node`와 `enforce_receiver_fence`를 모두 통과해야 한다. |
| 윈도우 원격 | `direct_relay_v1` 또는 실행 준비 정보의 OS로 식별한다. 온라인이고 `direct_relay_v1`과 `channel_control_v1` 및 해당 제공자의 REST 준비가 확인될 때만 DB로 전송한다. 옛 판이면 업데이트, 전원이 꺼졌으면 재연결을 안내한다. |

경로는 한 번만 고른다. HTTP 거절·시간 초과 뒤 DB로 다시 보내지 않는다. DB 실패 뒤 로컬에서 대신 비우지도 않는다. 루프백, 전달 헤더, 알림은 신원 증거로 쓰지 않는다. 토큰, 새 서명, 포트, Serve 설정, 방화벽 규칙, 스키마 변경은 없다. 공유 DB의 쓰기 권한은 기존 입력 배정 및 정리 요청과 같은 신뢰 경계다.

## 4. 한 행에서 접수와 결과를 확인하는 순서

1. 맥이 `kv_meta`에 `setting_name=channel_control_v1`과 요청 키로 한 행을 생성한다. 이동 키는 피커의 operation UUID, 비우기 키는 디스코드 상호작용 또는 메시지 ID다. `body`는 종전 HTTP JSON 그대로다. 이동은 `reason=/node`, `provider`, `idle_family`를 보내고 명시적 비우기는 명령 이름, 제공자, `discord_actor`를 보낸다. 바깥에 발신·수신 노드와 각 boot ID, 봇 해시, 채널, 정책 채널, 소유 세대, 이동 operation을 둔다. 소유 행이 없으면 정책 채널의 저장된 홈과 revision을 확인한다.
2. `D/postgres/shared_config.rs`에서 충돌 없는 삽입과 `pg_notify`를 한 문장으로 처리한다. 알림에는 명령을 싣지 않는다. 윈도우는 `S/chat/input/boot.rs`에서 새 입력 워커의 로그인 검사와 독립적으로 수신을 시작한다. 복구와 저널 검사를 마치고 릴레이 및 레지스트리가 준비되면 최초 한 번, 알림이 올 때, 알림 유실에 대비해 4초마다 확인한다. 제공자와 봇 해시, 대상이 모두 일치하는 미착수 행만 읽는다. 같은 제공자의 다른 봇 행은 건드리지 않는다.
3. `Pending → Claimed(UUID)`와 `Pending → Expired`는 `Setting::exchange`로 같은 원본을 조건부 갱신한다. 실행권을 얻은 응답이 끊기면 다시 읽어 자기 UUID를 포함한 값과 일치할 때만 진행한다. 양쪽 온라인 상태와 boot, 수신 프로세스의 실제 boot, 소유 세대, DB 시각 기준 10초 착수 기한을 확인한다. 실행 중인 행은 다른 작업이 인수하지 않는다.
4. Q의 `receiver::receive`는 HTTP 검사 다음에 쓰는 것과 같은 처리다. 선택한 런타임의 봇도 확인한다. 실행권을 가진 작업만 `Finished`와 상태 코드·응답 본문·이동용 전달 목록을 같은 행에 쓴다. 발신 맥이 결과를 읽고 안내한다. 같은 비우기 이벤트는 동일한 요청의 결과만 재사용한다. 이미 쓴 이동 키의 증거는 새 트랜잭션에 재사용할 수 없다. 행은 24시간 보존하고 다음 요청에서 만료된 행을 정리한다. 이 기간을 넘어선 디스코드 이벤트 재전송까지 중복 방지를 보장하지 않는다.

### 이동

M의 `apply`에서 맥이 부모와 자식의 새 입력을 막고 부모부터 순서대로 custody를 잠근다. 기존 home revision, 가족 구성, 답변·전환·외부 소유·대기 상태를 확인한다. 윈도우는 이 잠금을 다시 잡지 않고 `verify_family → forwarded → IdleTargets::run → clear_idle_direct`를 실행한다. 보낸 목록과 수신자가 확인한 대상이 다르면 거절한다. 결과는 `IdleResult`와 전달 목록이다.

맥은 결과 길이, 가족 재조회, 종료된 실행의 소유·봇·채널과 분리 결과, 미시작 증거를 대조한다. 소유 이전·생성, 부모 home 변경, `move_unstarted_on_tx`와 잔여 전달 목록 검사를 한 트랜잭션에서 끝내고 커밋한 뒤 다시 읽는다. 윈도우는 배정을 쓰지 않는다. 윈도우의 `committed`가 맥의 커밋 및 이동한 전달 건을 확인한 뒤에만 이전 큐를 푼다. 원본·본문·출처가 일치하는 `registered_not_started`만 옮긴다. 답변 중이거나 이미 보냈을 가능성이 있는 글은 이동하지 않는다.

### 명시적 비우기

명시적 비우기는 실행 ID에 묶지 않는다. 명령을 보낸 뒤 정상적으로 글이 실행되기 시작해도 같은 세대로 확인되면 비울 수 있다. 수신자가 실행권을 얻은 뒤 짧은 트랜잭션에서 부모와 대상의 custody를 잡아 세대만 대조하고 놓는다. 그 뒤 `HealthRegistry::clear_channel`에서 `Forwarded`로 실행한다. 첫 명령인 스레드는 기존 관계 확인을 거친다. 수신자가 디스코드에 따로 알리거나 재전달하지 않는다. 기존 `RemoteClear`로 받아 명령을 시작한 맥이 안내한다. C의 정산, 전환 잠금 지연 안내, 큐 삭제와 종료 처리는 그대로다.

### 대기 시간

| 명령 | DB 등록과 결과 대기의 상한 | 새 글에 미치는 영향 |
|---|---|---|
| 이동 | 15초 + 대상 수 × 6초. 착수 10초와 결과 전달 여유 5초를 포함한다. | 맥이 이 시간 동안 해당 부모·자식의 진입과 custody를 막을 수 있다. 사전 확인과 마지막 트랜잭션 처리 시간은 별도다. |
| 비우기 | 75초. 착수 10초, 릴레이 정산 최대 60초, 전달 여유 5초다. | 발신 맥은 대기 중 이동용 잠금을 잡지 않는다. 수신자의 정산은 기존 정책을 따른다. |

기한이 지나도 시작한 비우기를 취소했다고 단정할 수 없다. 화면에 미확인으로 알리고 자동 재전송을 금지한다. 이동 성공이 확인되지 않으면 맥의 배정 트랜잭션을 커밋하지 않는다.

## 5. 거절 사유

루프백은 계속 409다. 입구에 `unverified forwarded clear`를 기록하고 두 발신부가 `error`를 먼저 읽는다. `IdleFailure`의 구조화된 거절과 부분 종료, `RemoteClear`의 거절 안내도 보존한다. M의 `message`에서 실행 조회·상태·소유 (`host_lookup`, `host_state`, `host_owner`), 제공자 세션 (`provider_session`), 큐 읽기·처리 중 글 (`queue_load`, `mailbox`), 저장 설정·배정·종료 표시 (`unread`, `owner`, `markers`)를 따로 설명한다. 이동은 막힌 자식과 일부 종료 가능성도 표시한다. 알 수 없는 응답은 성공으로 처리하지 않는다.

## 6. 제공자와 호스트별 차이

| 제공자 | 부모 채널 | 스레드 |
|---|---|---|
| Claude | 맥은 화면 또는 Stream. 윈도우행은 Stream 필요. 돌아올 때는 현재 소유자에서 유휴 비우기 후 부모 배정 확정. | 부모 이동에 포함한다. 열린 자식의 모드와 연결을 검사하고 보관된 자식의 화면 설정은 보존한다. 일반 비우기는 그 자식만 처리한다. |
| Codex | Claude와 같은 경로. 기존 첫 실행 일시정지와 종료 처리 유지(`C:75-96`, `S/chat/actions/control/clear_teardown.rs:158-175`). | 같은 부모·자식 판정과 독립 큐 증명. 전환 중인 자식 때문에 막히면 자식을 표시한다. |
| agy(`antigravity`) | 항상 릴레이. 부모의 ACP 등록을 확인한다(`M의 `apply``). 화면 모드 전환을 요구하지 않는다. | 같은 전달·세대·저널 검사. 부모와 자식 각각 전달 중인 답이 없어야 이동한다. 로그인 대기 글은 미시작 증거가 있어야 옮긴다. |

제공자별 릴레이 선택은 `S/session_host/surface_policy.rs:12-40` 및 `:60-72`, 어댑터는 `S/agy_acp/dialect.rs:35-73`, 부모 관계와 direct 실행 위치는 `S/session_host/thread_host.rs:120-184`가 정한다. `M의 `direct` 분기`의 비어 있는 자식, 저장 모드, 닫힌 자식 예외를 바꾸지 않는다. 세 제공자 모두 자식의 `/node`는 부모로 안내하며, 첫 글 전인 자식의 `/clear`도 부모 배정으로 수신자를 고른다.

| 현재 실행 위치 → 선택 | 전달과 로컬 실행 |
|---|---|
| 명령을 받은 맥 → 다른 맥 또는 윈도우 | 로컬 `M의 `clear``. 맥의 유휴 종료는 `C:273-355`, 명시적 비우기는 `C:54-96`. 윈도우행만 목적지의 direct 제약을 검사한다. |
| 다른 맥 → 명령을 받은 맥 또는 윈도우 | 종전 검증 HTTP와 `verify_family`, `forwarded`, 전달 헤더, `committed`를 유지한다. 두 맥의 역할이 바뀌어도 같다. |
| 윈도우 → 어느 맥이든, 자동 선택 포함 | DB로 현재 소유자에게 한 번 전달한다. 윈도우 `WINDOWS_RELAY` → `clear_idle_direct`(`C:357-385`)와 명시적 비우기(`C:102-207`)를 구분한다. Unix 전용 드라이버를 부르지 않는다. 새 목적지가 다른 맥이어도 중계 맥의 home으로 덮지 않는다. |

`src/domain/host_observation.rs:1-18` 및 `:43-50`의 현행 화면 호스트는 HerdrCore와 Rex다. 옛 Herdr 표식은 retired다. tmux 이름은 기존 식별자·호환 경로에 남는다(`C:133-139`, `S/session_resume.rs:172-196`). 이름으로 실행체를 추정하거나 별도 종료 경로를 추가하지 않는다.

## 7. 실패 후 남는 상태

| 시점 | 결과와 한계 |
|---|---|
| 윈도우 꺼짐·임대 만료 | 기존 배정을 유지한다. **윈도우를 오래 켤 수 없으면 그동안 맥으로 되돌릴 수 없다.** 윈도우를 다시 연결한 뒤 새로 선택한다. |
| 새 맥과 옛 윈도우 / 옛 맥과 새 윈도우 | 각각 업데이트 안내 / 기존 전달 요청이 Serve를 거치면 같은 409가 난다. |
| 착수 전 양쪽 중 하나가 다시 시작 | 등록 boot가 바뀌면 거절한다. 갱신 전의 중단은 착수 기한으로 제한한다. |
| 실행 중 윈도우 재시작·결과 쓰기 실패 | 실행권을 회수하지 않는다. 일부가 비워졌을 수 있다. 상태를 확인한 뒤 새 명령을 고른다. |
| 윈도우에서 비운 뒤 맥이 커밋 전에 중단 | 비운 대화는 복원되지 않는다. 배정은 윈도우에 남고 다시 고를 수 있다. |
| 맥 커밋 직후 윈도우 재시작 | 배정은 맥 하나다. 이전 큐의 잔여 글은 `owner_record/input_start.rs`와 `output.rs`의 세대 검사로 실행·발송하지 않는다. 나중에 다시 윈도우로 보냈다가 돌아올 때 `unproven`으로 막힐 수 있다. 두 맥 사이에도 남는 문제로, 여기서 임의로 지우지 않는다. |

## 8. 회귀 시험

- `idle_handback_accepts_a_legacy_peer_but_rejects_a_bad_delivery_header_pg`에서 실제 루프백 수신과 409 사유를 확인한 뒤 이동 및 비우기 안내를 대조한다. 예전 응답의 헤더 생략은 허용하고 손상된 전달 목록은 거절한다.
- `windows_control_fences_restarts_and_clears_each_command_once_pg`에서 양쪽 boot 변경, 오프라인, 옛 판, 다른 봇, 동시 수신, 답변 중, 증명 없는 대기 글을 확인한다. 같은 이벤트를 재전달하고 감사 기록에서 세 명령의 횟수와 마지막 소유자를 확인한다. 유닉스에서 `DIRECT_FOR_TEST`로 `IdleTargets::run`이 실제 윈도우용 `clear_idle_direct`를 부르게 한다.
- `receiver_accepts_the_family_the_gateway_sends_pg`, `forwarded_handback_releases_only_after_commit_pg`, `text_and_slash_clear_reach_the_remote_owner_and_reply_once_pg`는 두 맥 사이의 양성 대조다. `windows_node_picker_moves_and_resets_an_idle_agy_family_pg`와 `refused_handback_keeps_login_wait_through_timeout_and_restart_pg`가 미시작 글과 복구를 다룬다.
- 실제 윈도우 컴파일과 전체 라이브러리 실행은 PR CI에서 판정한다. 가상 호스트 시험으로 배포 환경의 성공을 대신 판정하지 않는다.

## 9. 배포 뒤 시험 채널 세 곳에서 확인할 순서

1. 각 제공자 전용 시험 채널 하나씩만 쓴다. 시작 전 `/node`와 `/status`에서 현재 설정·실행 위치·대기 글을 기록한다. 두 맥과 윈도우의 배포 버전 및 수신 준비 여부를 제품 API로 확인한다. 일반 채널과 기존 사용자 대화는 건드리지 않는다.
2. **agy** 전용 시험 채널의 자기 스레드에서 릴레이 답을 확인한다. 이동 선택만 전용 부모에서 한다. 통제된 미시작 글을 하나 두고 복귀한 다음 원래 글과 후속 글의 순서, 중복 답·중복 로그인 안내 부재를 확인한다. 대기 상태를 안전하게 만들 수 없으면 이 항목은 미확인으로 적고 장애 주입은 격리 시험에서만 한다. **agy가 맥으로 돌아와 다음 답을 한 번 보내기 전에는 다른 시험 채널을 윈도우로 보내지 않는다.**
3. **Codex**에서 Stream으로 윈도우에 보낸 뒤 자식이 답하는 사이 부모 복귀를 눌러 자식과 이유가 표시되고 배정이 유지되는지 본다. 답이 끝나면 자동 선택으로 돌아온다. `/node`의 저장 설정과 다음 글의 실제 실행 위치를 각각 확인한다. 새 스레드에서 첫 명령으로 비우기도 확인한다.
4. **Claude**에서 맥 둘 사이를 왕복하고 원격 `/clear`를 확인한다. 부모에서 Stream을 선택해 윈도우로 보낸다. 부모와 새 시험 스레드에 서로 다른 표식을 보내 답을 확인한다. 부모 `/clear`와 자식 `!clear`를 차례로 실행해 각 안내 한 번, 다른 대화와 배정 보존을 본다. 부모에서 맥을 직접 선택해 돌아온 뒤 두 곳의 다음 답이 맥에서 한 번씩 오는지 확인한다.
5. 각 시험 뒤 원래 배정·모드를 제품 명령으로 되돌린다. 요청별 판정·부분 종료·이전/이후 설정·실제 답 횟수만 남긴다. 운영 노드 강제 종료, 네트워크 변경, 수동 DB 수정은 하지 않는다. 실패 시 같은 명령을 반복하기 전에 최신 배정과 실행 상태부터 확인한다. 복귀가 다시 거절되면 `NEEDS_MAIN`으로 멈추고 상태·사유를 넘긴다.
