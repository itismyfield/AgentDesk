# 윈도우에 맡긴 채널을 맥으로 되돌리거나 비우기

Refs #11360 · 설계 검토안 · 기준 코드 `33477875c6`

사용자가 부모 채널에서 맥을 다시 고르면 **지금 대화를 가진 윈도우가 요청을 가져가서 비우고 배정까지 확정한다.** 디스코드 명령을 받은 맥은 결과를 읽어 한 번 알린다. `/clear`와 `!clear`도 같은 전달 수단을 쓰되, 지목한 대화 하나만 비우고 배정을 유지한다. 윈도우가 새 글을 실행할 수 없는 로그인 대기 중에도 기존 대화를 정리할 수 있어야 한다.

## 1. 두 번째로 막힌 곳

12월 29일과 30일의 재발 중 배포본 `65301a57b6`에서 확인한 것은 맥의 `clear_failed`, `partial=false`, 그대로 남은 대화와 같은 시각 윈도우의 `verify_family` 경고 부재다. #12785가 다룬 멈춘 턴을 정리하고 나니 그 뒤의 전달 실패가 드러났다. 두 버전 사이의 아래 입구·발신·배정 코드는 같다. 여기서 채널 묶음(`family`)은 부모와 그 부모의 대화를 따라가는 스레드들이다. **실제 응답 상태와 본문은 미관측**이다. 경고 부재만으로 어느 입구에서 멈췄는지 확정할 수 없다.

1. 윈도우에서는 다른 기기의 연결을 Tailscale Serve가 받아 로컬 서버로 잇는다. 일반 인증을 통과하고 유효한 본문과 레지스트리가 있어도 소켓 상대는 루프백이다. `src/server/routes/channel_clear_api.rs:35-55`는 `idle_family` 또는 `discord_actor`가 있으면 등록 노드 검증을 먼저 한다. `src/server/routes/auth/tailnet_peer.rs:14-25`는 실제 tailnet 상대, Origin 부재, 등록된 발신지와의 일치를 모두 요구한다. `src/services/session_forwarding.rs:152-181`의 주소 대조와 수신자 대조는 서로 다른 검사다.
2. 이 조건으로 들어오면 `verify_family` 호출 전 409와 `{"error":"unverified forwarded clear"}`가 만들어진다. `src/server/routes/respond.rs:16-18`, `src/utils/api.rs:8-14`가 본문 근거다. 소켓 정보 없음은 503, 일반 인증 실패는 401이다. `src/server/routes/auth.rs:131-162`, `src/server/routes/auth.rs:183-238`도 먼저 거친다.
3. `src/services/chat/actions/move_node.rs:409-424`가 409를 `IdleFailure`로 읽는다. 불리언도 `channel`이 있는 객체도 아니면 `false`로 바뀐다. `src/services/turn_orchestrator/native_settlement.rs:41-87`에서 `clear_failed`가 된다. 일반 비우기는 `src/services/chat/actions/control/clear_audit.rs:265-282`의 `RemoteClear` 역직렬화 또는 `ensure!`에서 이유를 잃는다. `src/services/chat/actions/control/clear_report.rs:29-34`, `src/services/chat/actions/control/clear_audit.rs:7-19`를 거쳐 일반 실패로 보인다.
4. 구현 전에 `receiver_accepts_the_family_the_gateway_sends_pg`의 실제 라우터에 등록된 발신자와 Serve 뒤의 소켓 조건을 같이 넣어 상태·본문·무변경을 먼저 채집한다. 아래 회귀 시험의 수정 전 실패와 구별한다. 입구 거절 자체는 수정 후에도 유지한다.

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

## 3. 결정과 저장 계약

**이미 있는 DB 길을 쓴다.** `kv_meta`에 명령당 한 행을 넣고 기존 PG 알림 수신기와 윈도우의 소유자 관리 루프를 연결한다. DB는 현재의 클러스터 등록·배정 원장과 같은 신뢰 경계다. 임의의 알림, 설정값, 등록되지 않은 발신자의 요청은 실행 권한이 없다. 새 표·열·포트·열쇠·방화벽 규칙·Funnel·Serve 변경은 없다. 수동 DB 복구 절차도 없다.

### 어느 쪽이 요청을 받나

- 이동은 `S/chat/actions/move_node.rs:458-470`의 **이전** 소유자(최신 소유 행 → 저장한 home → 기본값)로 보낸다. 피커의 `node.direct`는 **목적지**의 모드 제약이다. 이 값으로 발신 경로를 고르면 맥으로 돌아올 때 또 HTTP를 타게 된다.
- 비우기는 `S/chat/actions/session_owner.rs:17-85`, `:186-228`의 실제 채널 소유자, 실행 기록, 부모 정책을 사용한다. 자식에 행이 없으면 먼저 `S/chat/queue/input_owner/ingress.rs:444-464`로 관계를 확인한다. 활성 로컬 소유자의 우선순위와 이미 retired인 기록 제외를 유지한다. 외부 direct 배정 증거가 있으면 온라인 필터에서 지워지거나 조회가 늦어도 로컬로 떨어지지 않도록 `remote_session`에서 **배정 판정과 생존 판정을 분리**한다. 원장이 없고 홈만 있으면 부모 revision과 대상까지 대조한다. `S/chat/actions/session_owner.rs:30-40`의 조회 시간 초과도 이미 확보한 외부 배정 증거를 지울 수 없다. 모순·미확인은 거절한다.
- 두 발신부를 하나의 경로 선택 함수로 바꾼다. `S/session_forwarding.rs:201-268`의 신뢰 대상 검증을 유지한다. `S/session_forwarding.rs:325-330`은 로컬 ID가 없어도 Local을 반환하므로 원격 후보가 있으면 명시적인 자기 ID 일치가 필요하다. 자신이면 종전 로컬 실행, 등록된 일반 원격 소유자면 종전 HTTP, 원격 `direct_relay_v1` 소유자면 아래 DB 요청이다. 윈도우로 식별되는데 direct 또는 새 수신 기능이 없으면 업데이트 안내로 끝낸다. 주소·이름 추측, HTTP 실패 후 DB로 재전송, DB 시간 초과 후 HTTP나 로컬로 재시도는 없다.
- `S/cluster/intake_worker_capabilities.rs:231-264`가 공급하는 direct와 `routing_owner.control/rest`에 제공자별 `channel_control_v1` 준비 표시를 함께 게시한다. `S/cluster/node_registry/registration.rs:87-95`와 `S/cluster/intake_worker_capabilities.rs:353-377`에서 수신 표시를 실제 실행 중인 boot에 묶고 종료·재등록 때 이전 표시는 승계하지 않는다. `S/chat/recovery/boot/owner_cleanup.rs:226-232`의 REST 준비를 대조한다. **떠나는 쪽**은 기존 실행을 정리할 수 있어야 한다. 새 입력 실행 적격성에 따라 필터되는 `intake_worker.providers`는 **도착하는 쪽**의 검사로 남긴다. `S/chat/actions/node/choice.rs:153-164`, `:173-206`의 목적지 검사와 두 맥 사이 호환성을 유지한다.

**로그인이 풀린 뒤 재시작할 때도 정리 명령을 받을 수 있어야 한다.** `S/chat/input/boot.rs:53-65`의 `relay_ready`는 `src/lib.rs:208-214` → `src/cli/direct.rs:690-710` → `S/onboarding/provider.rs:149-170`에서 로그인을 요구한다. 실패하면 새 입력 워커가 시작되지 않는다. 그러므로 그 분기보다 앞선 `S/chat/input/boot.rs:40-45`의 `owner_cleanup::spawn`에 수신을 연결한다.

`S/chat/recovery/boot/owner_cleanup.rs:30-45`의 기존 상주 작업에서 비동기로 복구 완료(`S/chat/input/boot.rs:24-38`)를 기다린다. `S/discord/connect.rs:387-391`의 `reconcile.arrive`보다 먼저 동기 대기하면 부팅이 막힌다. 윈도우 릴레이 설치·제공자 바인딩·로컬 ID·기록된 입력 스캔(`S/chat/input/boot_native.rs:18-37`)·봇 REST(`S/discord/answer_host/owner_port.rs:43-48`)·복구가 준비된 뒤에만 수신 기능을 표시한다. 정리할 기존 실행을 확인할 수 없으면 거절한다. 새 실행을 시작하는 워커의 로그인·적격성 검사는 변경하지 않는다.

### 누가 무엇을 승인하나

1. 현재 Discord 권한·컴포넌트 소유·채널 바인딩을 통과한 Full만 발행한다. `S/cluster/node_registry.rs:129-136`, `S/cluster/node_registry/force_kill.rs:26-72`, `:158-174`, `:233-276` 및 `:352-371`의 **기존 Full 부팅 서명과 등록 검증**에서 공통 연산만 추출한다. 버전과 용도가 고정된 채널 명령 타입만 서명한다. 임의 바이트 서명 API, 종료 허가 재사용, 키 복사·생성은 없다. 서로의 서명은 용도가 달라 거부한다. 기존 HTTP의 소켓·Origin·Bearer·수신자 검사는 그대로 둔다. 루프백이나 `X-Forwarded-For`를 신원으로 쓰지 않는다.
2. 서명 범위는 용도, 작업 ID, 발신·수신 instance와 양쪽 boot, 발급·착수 기한, 제공자, 봇 바인딩 식별값, 실제 채널·정책 부모, 인증된 사용자, 명령과 대상 스냅샷이다. 이동은 피커의 `operation`, revision, 선택값(자동은 null), 발신 시 해석한 실제 목적지와 그 boot, 부모 우선 정렬한 채널 묶음, 이동 대상별 세대와 실행 식별자(없음도 명시)를 묶는다. 자동 복귀 시 윈도우 자신의 로컬 기본값으로 목적지를 다시 정하지 않는다. 비우기는 종류(슬래시·텍스트), 소유자 세대, 정책 revision과 해당 시점의 실행 식별자(없음 포함)를 묶는다. 큐 본문·토큰·개인 경로·세션 원문은 넣지 않는다.
3. 수신자는 동작 직전에 현재 레지스트리에서 **양쪽** 온라인 임대·boot, 발신 Full의 공개키와 신뢰 대상, 자신의 기능·대상 일치, 유효시간과 서명을 검사한다. 기동 중·종료 중이면 받지 않는다. `S/chat/status/runtime_resolve.rs:89-142`, `:165-184`에서 한 런타임만 선택하고 봇과 제공자를 대조한다. 발신자가 준 채널 목록 자체를 권한으로 삼지 않는다. 부모와의 관계는 로컬 관계·저장된 경로·필요한 Discord 조회로 확인한다. 수신자가 결과를 올려도 발신자가 그 값으로 다른 노드의 실행을 떼거나 배정을 쓰지 않는다.

### 접수·실행·결과를 한 행에 둔다

| 항목 | 계약과 기존 좌표 |
|---|---|
| 저장·중복 | `migrations/postgres/0001_initial_schema.sql:1-5`, `migrations/postgres/20261228193901_named_settings.sql:10-26`, `D/postgres/shared_config.rs:51-63` 및 `:77-111`. `setting_name=channel_control`과 `scope_key`로 명시 삽입한다. 트리거가 기본 키를 합성한다. 원시 key 파서의 접두사 목록에 의존하지 않는다. 이동 키는 피커 UUID, 명시적 비우기 키는 봇·제공자·명령 종류와 원래 상호작용/메시지 ID다. 재수신 때 새 UUID를 만들지 않는다. 접수 원본의 이벤트 ID를 `T:93-100`, `T:126-133`, `T:200-207`에서 넘긴다. 동일 이벤트가 다시 들어오면 현 소유자로 라우팅하기 전에 기존 작업을 먼저 확인한다. 같은 키는 최초 요청만 접수한다. 동일 요청은 결과만 읽고 목적지·사용자 등이 다르면 충돌이다. |
| 값과 기한 | `value`는 서명된 요청과 단계 하나다. 단계는 `requested → running → done 또는 refused`, 미착수는 `expired`, 실행 중 단절은 `unknown`이다. 작업 ID는 상태가 바뀌어도 같다. DB 시각으로 발급하고 착수는 기존 전달 제한 10초 안에서만 허용한다(`S/session_forwarding/trusted_target.rs:12`). 완료 대기 시간은 착수 권한과 분리한다. `expires_at`은 보관용이다. 완료 행은 서명된 요청 본문 대신 비교에 필요한 요청 요약값·작업 ID·처리 결과·미해제 증거만 보관한다. 종료된 결과는 피커 수명 30분(`S/discord/commands/node.rs:22-30`)을 넘겨 24시간 보관하고 다음 발행 때 만료된 이 종류의 종료 행만 조건부 회수한다. 보관 기간을 넘긴 옛 Discord 이벤트로 새 명령을 발급하지 않는다. 미확인 실행·큐 해제 증거는 해소 전 회수하지 않는다. |
| 깨우기 | `S/chat/state/pg_wakeup.rs:40-61`, `:195-235`, `:362-367`의 기존 수신기에 전용 주제 하나를 둔다. `D/postgres/shared_config.rs:153-171`처럼 접수와 종료를 쓰는 트랜잭션에서 빈 알림을 보낸다. 발신은 먼저 구독하고, 읽기 전에 `begin_read`, 변경·재접속·기한마다 키를 재조회한다. 윈도우는 `S/chat/recovery/boot/owner_cleanup.rs:33-64`에서 기존 유휴 생략 판단과 독립적으로 구독한다. 기동·재접속·알림과 저빈도 보완 조회 때 해당 설정 이름의 미결 중 자기 대상·제공자만 본다. 일반 입력 알림마다 조회하지 않는다. 알림이 사라지면 기한 내 재조회하거나 미착수 만료로 끝낸다. 일반 입력 claim과 정리 루프는 명령 완료를 기다리지 않는다. |
| 단일 실행 | 수신 후보가 여러 개여도 동일 키·서명된 원문·이전 값·기한과 부팅 세대를 조건으로 한 **조건부 갱신(CAS)** 한 건의 커밋을 확인한 소비자만 시작한다. 키는 서명된 값으로 다시 만들어 행의 주소와 대조한다. 부팅 세대나 서명이 다른 행은 실행 전에 거절하고, 정상 실행을 시작한 뒤에는 같은 소유자 프로세스의 작업만 결과를 쓸 수 있다. `running`은 다른 소비자가 가져가지 않는다. 실패 응답·늦은 응답도 같은 작업·단계에서만 갱신한다. 잘못된 알림은 효과가 없다. 수신부 오류가 다른 채널 처리를 막지 않게 행별로 격리한다. |
| 유일한 배정 | `D/channel_home_preferences.rs:56-103`의 operation·revision과 `S/cluster/intake_router_hook/owner_record.rs:182-243`의 소유 세대가 기준이다. 명령 행에는 새 배정표를 만들지 않는다. 완료 영수증은 이동 트랜잭션에 함께 기록한다. 발신자는 최신 home을 다시 읽어 `S/session_host/thread_host.rs:86-92`로 관측만 갱신한다. 후속 이동이 앞서면 최신 설정을 표시한다. |

기존 `routing_cleanup`에 명령 종류를 덧붙이는 대안은 채택하지 않는다. `migrations/postgres/0166_execution_cleanup.sql:1-15`의 재시도 상태가 돌아가고, `S/cluster/intake_router_hook/owner_record/output.rs:159-178`에서는 정리 중인 소유자의 출력 권한도 사라진다. 비우기 요청을 접수한 것만으로 답의 전달을 막아서는 안 된다.

## 4. 진입점과 상태 전이

`M`은 `S/chat/actions/move_node.rs`, `C`는 `S/chat/actions/control.rs`, `A`는 `S/chat/actions/control/clear_audit.rs`, `H`는 `S/chat/status/channel_clear.rs`, `N`은 `S/discord/commands/node.rs`, `T`는 `S/discord/commands/text_commands.rs`다. 좌표는 변경 전 코드에서 교체하거나 재사용할 자리다.

| 진입점 전수 | 권한과 실행 경계 | 결과의 주인 |
|---|---|---|
| `/node` 조회 → 선택·자동 복귀 | `S/discord/commands/registration.rs:14`, `N:83-153` → `S/discord/receive.rs:129` 및 `:188-196` → `N:156-216`. 유효한 피커, 본인·제공자·채널·배치 모드·목적지 확인. 자식에서 조회하면 부모 안내만 한다. | `N:217-257` 원래 패널 한 번 갱신 |
| `/clear` | `S/discord/commands/registration.rs:9` → `T:80-110`. 권한 확인 후 `ClearCommand::Slash` | 명령 응답 |
| 거절 카드의 비우기 | `S/discord/receive.rs:172-181` → `S/discord/safety_refusal.rs:20-34` 및 `:48-64`. 소유자와 선택 유효성 확인 후 `T:121-139`의 Slash | 원래 비공개 응답 수정 |
| `!clear` | `S/discord/receive.rs:475-485` 및 `:647` → `T:142-150`, `T:199-226`의 Text | 명령 메시지에 답 한 번. 폐기 수에서 명령 자체 제외 |
| 공개 채널 API | `R/domains/runtime.rs:105-108` → `R/channel_clear_api.rs:27-55`. 일반 본문은 `H:68-107` → `H:137-201` → `A:241-247`의 Http, 원격이면 `A:279-282` 거절 | API가 한 번 알림. DB 명령 발행 권한 없음 |
| 기존 노드 HTTP | `R/channel_clear_api.rs:58-90`은 `M:370-389` → `M:192-224`. `R/channel_clear_api.rs:92-110`은 `H:68-90` → `A:242`의 Forwarded | 응답만 반환. `H:183-189`는 공지를 보내지 않는다. |
| 새 DB 수신 | `S/chat/input/boot.rs:40-45` → `S/chat/recovery/boot/owner_cleanup.rs:30-45` → 명령 행 검증 → 이동은 `M:431-553`에서 추출한 로컬 실행, 일반 비우기는 `H:68-90`의 Forwarded | DB 결과만 반환. 다시 전달하거나 별도 Discord 글을 쓰지 않는다. |

`C:35-44`의 내부 세션 초기화와 `R/agents_turn_target/rotation/advance.rs:72-84`의 후속 입력용 초기화는 발신 진입점이 아니다.

### 이동

```text
선택 → 사전 검사 → 요청됨 → 비우는 중 → 배정과 미시작 글 커밋 → 되돌림
          ↓           ↓          ↓                      ↓
        거절       거절·만료   거절·부분 종료          결과 재조회
                    └──────── 끊김 → 커밋 증거로 판정 ────┘
```

| 전이 | 실행과 판정 | 코드 좌표 |
|---|---|---|
| 선택 → 사전 검사 또는 거절 | 부모 게이트를 먼저 잡고 부모 → 자식 ID 순으로 custody 잠금. 관계, saved revision, 이전 소유자, 움직일 행, 유휴·모드 제약을 확인한다. 자식 하나라도 미확정이면 비우기 전에 막는다. | `N:187-216`, `M:51-114`, `M:129-141`, `M:281-367`, `M:431-500`, `D/channel_custody_lock.rs:4-12` |
| 사전 검사 → 요청됨 | `clear`를 부르기 전 direct 원격이면 요청과 알림만 같은 트랜잭션에 넣어 **커밋하고** 기다린다. 읽는 쪽에 DB 잠금을 넘기지 않는다. 발신 로컬 게이트는 응답 대기 범위까지만 쥔다. 일반 원격·로컬은 기존 경로다. | `M:392-428`, `M:501-507`, `D/postgres/shared_config.rs:153-171` |
| 요청됨 → 비우는 중 또는 거절 | `running` 획득 후 윈도우에서 같은 준비 함수를 다시 실행한다. 발신 채널 목록과 수신자가 발견한 채널 목록의 합집합을 잠그고 이동 대상·순서·각 세대와 보류 중인 정리 여부를 대조한다. 부모 불일치·중복·누락·새 대상, revision·실행 변경, 목적지 이탈, 명령 기한 초과는 거절한다. 발신부만 알던 스레드는 소속이 확인되면 포함한다. 수신 함수에는 재전달 분기가 없다. | `M:335-390`의 검증을 트랜잭션을 빌리는 공통 준비로 추출, `M:448-470`, `S/cluster/intake_router_hook/owner_record.rs:57-73` |
| 비우는 중 → 종료 증거 또는 거절 | `IdleTargets::run`이 필요한 채널만 비우고 원래 순서로 증거를 맞춘다. 윈도우는 모든 채널의 전환·전달·실행 식별자를 먼저 확인한다. 현재 실행만 종료·retire·selector CAS 후 메모리와 감사 기록을 마친다. 실패한 채널과 이미 끝낸 범위를 보존한다. | `M:226-247`, `C:357-444`, `C:445-515`, `S/chat/session/idle_cleanup.rs:331-399` |
| 종료 증거 → 되돌림 | 채널 목록을 같은 기준으로 다시 읽고 증거 수·소유자·봇·채널·제공자·retired 일치 및 잔여 연결 부재를 확인한다. 소유 이전/신규 획득, 부모 home CAS, 미시작 글 재배정, `running → done`을 **한 트랜잭션**에서 커밋한다. 한 건이라도 실패하면 모두 롤백한다. | `M:508-553`, `D/channel_home_preferences.rs:56-103`, `S/cluster/intake_router_hook/owner_record/plan.rs:182-227` |
| 되돌림 → 해제·표시 | 커밋 뒤에만 옛 큐의 일치하는 원본을 해제한다. 양쪽이 저장 결과를 다시 읽는다. 맥 간 HTTP는 기존 증거·전달 ID 헤더와 커밋 확인을 유지한다. 윈도우 경로에는 증거를 HTTP로 직렬화하거나 발신자가 다시 커밋하는 단계가 없다. | `M:147-224`, `M:554-560`, `N:217-232` |
| 거절·끊김 → 판정 | 롤백 후 동일 작업의 실행 중 값만 거절로 바꾼다. 커밋 응답을 잃으면 먼저 같은 부모 잠금 아래 결과와 home을 다시 읽는다. 이미 완료한 행을 덮지 않는다. 종료 부작용은 DB 롤백으로 복원되지 않는다. | `M:502-509`, `M:157-189`, `M:553-560`, `A:62-84` |

### 명시적 비우기

```text
요청 → 수신자 판정 → 요청됨 → 비우는 중 → 비움 확인
         ↓            ↓          ↓
        거절       거절·만료   부분 실패·끊김 → 확인된 결과만 표시
```

| 전이 | 실행과 판정 | 코드 좌표 |
|---|---|---|
| 요청 → 요청됨 또는 거절 | 원래 이벤트 ID와 사용자를 전달한다. 스레드 관계, 소유자·세대와 실행 식별자를 읽는다. 로컬과 일반 원격은 현행, 원격 direct만 접수한다. | `T:93-110`, `T:126-139`, `T:200-224`, `A:236-283`, `S/chat/actions/session_owner.rs:17-85` |
| 요청됨 → 비우는 중 | 단일 소비자가 Forwarded로 진입한다. 스레드 관계를 런타임 선택보다 먼저 확인하고 실제 채널만 연다. 이동과 같은 정책 게이트를 사용해 겹친 명령은 `transition`으로 끝낸다. 부모→실제 채널 custody 아래 소유 세대·home·실행 대상을 재검증한다. 자식 행이 없다는 사실만으로 로컬 실행을 허용하지 않는다. | `M:129-141`, `H:76-106`, `H:137-148`, `A:252-288`, `C:70-74` |
| 비우는 중 → 확인·부분 실패 | 기존 릴레이 취소와 발송자 정산은 출력이 써야 할 custody 잠금을 놓고 수행한다. 게이트와 clear epoch는 유지한다. 정산 뒤 폐기 직전에 다시 잠그고 동일 소유·동일 실행 또는 그 실행의 종료를 확인한다. 변경·불명·전환 잠금 실패면 새 대화를 건드리지 않는다. 기존 큐 폐기, 경계 기록, 실행 종료와 감사를 한 번만 한다. | `C:102-157`, `C:164-207`, `S/chat/actions/control/clear_teardown.rs:177-195` 및 `:349-387`, `A:177-209` |
| 확인·거절·끊김 → 표시 | `!clear`의 메시지 ID는 수신자가 `report.reply()`를 만들기 전에 제외한다. 발신부의 `excluding`만으로는 이미 문자열인 `remote.notice`를 고칠 수 없다. `confirmed`와 실패 항목·폐기 수·안내를 그대로 결과화한다. 명령 행 외에 home, 소유 세대, 이동 계획을 쓰지 않는다. 실행 시작 뒤 결과가 없으면 재실행하지 않는다. | `S/chat/actions/control/clear_report.rs:84-103` 및 `:142-159`, `H:148-200`, `T:103-110` 및 `:210-225` |

### 대기 글과 답을 지키는 경계

- 이동은 `M:251-278`에서 요청 키·원문·출처 메시지·현재 소유 세대가 일대일로 일치하고 `registered_not_started`인 입력만 증명한다. `M:232-245`에서 큐가 바뀌지 않았는지 다시 본다. `S/cluster/intake_router_hook/owner_record/plan.rs:191-225`는 같은 delivery와 receipt를 유지한 채 held로 돌려 새 목적지로 계획한다. 개수 차이, 이미 시작함, 전달 중, 출처 불명은 이전하지 않는다.
- 시작은 `S/cluster/intake_router_hook/owner_record/input_start.rs:28-69`, 재유입은 `S/chat/input/dispatch/admission.rs:119-145`, 답 발송은 `S/cluster/intake_router_hook/owner_record/output.rs:159-189`에서 같은 세대와 원장을 대조한다. `S/chat/session/idle_cleanup.rs:431-445`의 미발송 답·발송 임대가 있으면 먼저 거절한다. 새 제어 요청은 입력이나 답을 복제하지 않는다.
- 커밋과 로컬 큐 저장 사이의 단절도 다룬다. 완료 영수증에 **해제할 채널별 delivery ID·옛 세대·큐 지문 해시**만 남긴다. `S/turn_orchestrator/queued_head/v2/projection.rs:115-117`의 지문은 전체 스냅샷 문자열이므로 그대로 저장하지 않는다. 정상 종료와 `S/discord/connect.rs:387-390`의 큐 복원 후 같은 해제 함수를 쓴다. 커밋 증거와 해당 delivery의 세대 이전, 현재 큐 지문·항목 전부가 일치할 때만 `S/turn_orchestrator/queued_head/v2.rs:538-560`의 `transferred`를 수행한다. 빈 큐면 해제 완료, 불일치면 보존하고 재송신하지 않는다. `M:169-189`의 단순 최신 operation 비교만으로 변경된 큐를 지우지 않는다.
- 명시적 비우기는 대기 글을 지우라는 사용자 명령이다. `S/chat/queue/mailbox_finish.rs:257-282`, `S/turn_orchestrator/queued_head/v2/clear.rs:53-75`, `S/queue/cancel_effects.rs:406-439`, `S/chat/actions/control/clear_report.rs:203-225`의 보호 대상·폐기 수·실패 안내를 보존한다. 이동용 유휴 비우기로 이 동작을 대체하지 않는다.

## 5. 거절 이유가 사라지지 않는 응답

`R/channel_clear_api.rs:35-74` 및 `:92-108`의 입구 오류를 한 응답 함수로 모은다. 일반 인증에서 앞서 막힌 경우는 `R/auth.rs:222-224`의 해당 경로에서 같은 이름 체계를 쓴다. **거절한 입구에서 한 번** 경고를 남긴다. 항목은 명령 종류, 검증된 작업 ID(알 수 없으면 생략), 상태, 단계, `reason`, `partial`이다. 헤더·사용자 글·비밀값·원시 오류는 기록하거나 화면에 복사하지 않는다. `IdleBlock::new`도 경고를 남기므로 이미 기록한 오류를 변환할 때 다시 생성하지 않는다.

| 경계 | 응답과 화면 예 |
|---|---|
| 일반 인증·본문·대상 결정 | 기존 401·400·503을 유지한다. `unauthorized`, `invalid_clear`, `registry_unavailable`, `peer_missing`, `runtime_unavailable`을 구분한다. 인증 실패 안내에는 내부 판정 정보를 노출하지 않는다. |
| 등록 상대·수신자·채널 묶음 검증 | 409의 기존 `error`를 보존하고 `channel`, `reason`, `partial=false`를 함께 준다. `unverified_forwarded_clear`는 “요청을 보낸 컴퓨터를 확인할 수 없어요.”, `session_forward_owner_conflict`는 “배정이 바뀌었어요. /node에서 다시 확인해 주세요.”, `unverified_idle_clear`는 “채널과 스레드 목록을 확인할 수 없어요.”로 구분한다. |
| DB 입구 | `control_unsupported`는 “이전 컴퓨터를 업데이트한 뒤 다시 시도해 주세요.”, `offline`은 연결 확인, `control_expired`는 “기한 안에 시작하지 못했어요.”, `control_unverified`는 요청자 확인 실패, `owner_changed`는 변경된 대상 확인으로 안내한다. |
| 실행 거절·부분 실패 | 기존 `IdleBlock`의 `answering`, `queued`, `custody`, `delivery`, `unproven`, `transition`, `external`, `stream` 등은 유지한다. `partial=true`면 “일부 대화가 종료됐을 수 있어요.”를 앞에 두고 해당 스레드를 가리킨다. `control_unknown`은 “시작 후 결과를 확인하지 못했어요. /node와 /status를 확인해 주세요.”로 표시한다. |

- `M:413-425`와 `A:268-282`의 판독을 공유한다. HTTP 상태와 본문을 한 번 읽고 기존 `IdleResult`·`IdleFailure`·`ChannelClearOutcome` 및 명시적 거절을 구별한다. 옛 409의 알려진 error 문구도 대응하는 이름으로 복원한다. 인식할 수 없는 응답은 `invalid_clear_response`, 착수 불명이면 `partial=true`로 표시한다. 전송 전 거절과 전송 후 연결 유실을 구분한다. 2xx 안의 Err, `refused`, `cleared=false`도 성공으로 바꾸지 않는다. 중복·손상된 전달 헤더는 그대로 거절한다.
- DB 결과도 같은 분류로 읽는다. `M:19-42` → `N:220-231`과 `A:14-19` → `T:103-110`, `T:136-139`, `T:210-224`에서 같은 사유 이름과 대응하는 한국어 문장을 표시한다. 카드도 부분 실패의 안내를 버리지 않는다. 보낸 쪽이 새로 해석할 수 없는 이름은 안전한 미확인 안내로 한정한다. `ClearOwnerRefused`의 “초기화하지 않았어요” 문구는 미착수 확정 때만 쓴다.

## 6. 제공자와 호스트별 차이

| 제공자 | 부모 채널 | 스레드 |
|---|---|---|
| Claude | 맥은 화면 또는 Stream. 윈도우행은 Stream 필요. 돌아올 때는 현재 소유자에서 유휴 비우기 후 부모 배정 확정. | 부모 이동에 포함한다. 열린 자식의 모드와 연결을 검사하고 보관된 자식의 화면 설정은 보존한다. 일반 비우기는 그 자식만 처리한다. |
| Codex | Claude와 같은 경로. 기존 첫 실행 일시정지와 종료 처리 유지(`C:75-96`, `S/chat/actions/control/clear_teardown.rs:158-175`). | 같은 부모·자식 판정과 독립 큐 증명. 전환 중인 자식 때문에 막히면 자식을 표시한다. |
| agy(`antigravity`) | 항상 릴레이. 부모의 ACP 등록을 확인한다(`M:444-447`). 화면 모드 전환을 요구하지 않는다. | 같은 전달·세대·저널 검사. 부모와 자식 각각 전달 중인 답이 없어야 이동한다. 로그인 대기 글은 미시작 증거가 있어야 옮긴다. |

제공자별 릴레이 선택은 `S/session_host/surface_policy.rs:12-40` 및 `:60-72`, 어댑터는 `S/agy_acp/dialect.rs:35-73`, 부모 관계와 direct 실행 위치는 `S/session_host/thread_host.rs:120-184`가 정한다. `M:471-500`의 비어 있는 자식, 저장 모드, 닫힌 자식 예외를 바꾸지 않는다. 세 제공자 모두 자식의 `/node`는 부모로 안내하며, 첫 글 전인 자식의 `/clear`도 부모 배정으로 수신자를 고른다.

| 현재 실행 위치 → 선택 | 전달과 로컬 실행 |
|---|---|
| 명령을 받은 맥 → 다른 맥 또는 윈도우 | 로컬 `M:403-405`. 맥의 유휴 종료는 `C:273-355`, 명시적 비우기는 `C:54-96`. 윈도우행만 목적지의 direct 제약을 검사한다. |
| 다른 맥 → 명령을 받은 맥 또는 윈도우 | 종전 검증 HTTP와 `verify_family`, `forwarded`, 전달 헤더, `committed`를 유지한다. 두 맥의 역할이 바뀌어도 같다. |
| 윈도우 → 어느 맥이든, 자동 선택 포함 | DB로 현재 소유자에게 한 번 전달한다. 윈도우 `WINDOWS_RELAY` → `clear_idle_direct`(`C:357-385`)와 명시적 비우기(`C:102-207`)를 구분한다. Unix 전용 드라이버를 부르지 않는다. 새 목적지가 다른 맥이어도 중계 맥의 home으로 덮지 않는다. |

`src/domain/host_observation.rs:1-18` 및 `:43-50`의 현행 화면 호스트는 HerdrCore와 Rex다. 옛 Herdr 표식은 retired다. tmux 이름은 기존 식별자·호환 경로에 남는다(`C:133-139`, `S/session_resume.rs:172-196`). 이름으로 실행체를 추정하거나 별도 종료 경로를 추가하지 않는다.

## 7. 실패와 복구

| 상황 | 이동 | 일반 비우기·사용자 확인 |
|---|---|---|
| 윈도우 꺼짐·임대 만료·PG 불가 | 요청 전이면 거절, 기존 배정 보존. 이미 발행했다면 착수 여부를 재조회한다. | 알려진 원격을 로컬에서 대신 비우지 않는다. `offline` 또는 `control_unknown`. |
| 알림 유실·응답 지연·이중 클릭 | 미착수 만료와 실행 획득은 같은 행에서 경쟁한다. 알림 후 완료 응답을 놓쳐도 발신자는 기한에 마지막으로 한 번 읽는다. 만료 승자만 미실행을 단언한다. 실행 중이면 요청자를 시간 초과시켜도 작업을 취소하거나 다시 넣지 않는다. | 같은 이벤트의 최초 접수자만 응답한다. 이미 보낸 결과를 모를 때 공지를 한 번 더 보내지 않는다. |
| 발신 맥 재시작 | 미착수는 발신 boot가 바뀌면 거절한다. 검증을 마치고 착수한 작업은 윈도우가 끝낸다. 다음 `/node`는 PG의 최신 revision을 읽는다. | 결과를 잃어도 명령을 재생하지 않는다. `/status`와 원래 감사 기록으로 확인한다. |
| 윈도우 재시작, 실행 중 DB 연결 소실 | 옛 boot의 미착수는 무효다. 실행 중은 동일 부모 잠금을 다시 얻어 완료 영수증과 배정을 읽는다. 미커밋이면 이전 배정, 커밋이면 새 배정이다. 이후 다른 이동이 끝났으면 가장 최근 세대가 우선한다. | 옛 실행이 끝났음을 boot 교체 또는 해당 작업 종료로 확인한 뒤에만 남은 running을 `unknown`으로 닫는다. 시간만으로 새 워커가 재실행하지 않는다. 비운 일부는 복원됐다고 안내하지 않는다. |
| 양쪽 재시작·커밋 직후 응답 또는 큐 해제 유실 | 같은 커밋의 완료 영수증과 전달 증거로 해제만 재개한다. 결과 미확인 시에도 서로 다른 두 배정으로 쓰지 않는다. | 실제 종료와 감사 기록을 조회한다. 사용자 확인 없이 새 세션에 다시 적용하지 않는다. |
| 답하는 중·전송 중·전환 중·외부 실행 | 부모와 자식을 먼저 검사해 한 채널이라도 막히면 이동 거절. 중간 경합은 `partial`과 해당 채널을 남긴다. | 기존 명시적 중지·정산 규칙을 따른다. 정산에 실패하면 미확인으로 남긴다. |
| 대기 글·새 입력·동시 선택 | 미시작 증거만 이전한다. 게이트 획득 사이 들어온 글은 소유자 쪽에서 다시 검사한다. 다른 선택이 revision을 먼저 바꾸면 뒤 요청은 거절한다. | 명령 시점 실행 식별자가 바뀌면 거절한다. 명시적으로 비운 대기 글의 수를 표시한다. |
| 새 맥 + 옛 윈도우 | v1 수신 표시가 없으면 `control_unsupported`. | 양쪽 모두 업데이트 뒤 새로 요청한다. |
| 옛 맥 + 새 윈도우 | 기존 HTTP 검증에서 계속 거절한다. 새 수신자는 409에 구조화된 이유와 기존 error를 준다. | 옛 UI가 이유를 일반 실패로 줄일 수 있다. 수신 기록으로 구별한다. |
| 두 맥 혼합·둘 다 옛 판·롤백 | 맥 간 기존 형식 유지. 양쪽 모두 옛 판이면 윈도우 문제도 그대로다. 롤백 전 신규 접수를 닫고 실행 중 결과를 확인한다. | 구판은 새 설정 이름을 소비하지 않는다. 재배포 때 이전 boot 요청을 재생하지 않는다. |

`running`에서 장애가 나면 발신자 시간 초과만으로 실행 종료를 추정하지 않는다. DB 연결 단절 시 효과를 진행 중인 윈도우는 기존 로컬 게이트를 끝까지 유지하고, 잃은 트랜잭션을 새 연결에서 이어 커밋하지 않는다. **배정과 전달의 판정은 DB에서 복구할 수 있지만, 이미 끝난 프로세스나 Discord가 받았는지 알 수 없는 확인 메시지를 되살릴 수는 없다.** 이때 입력·답을 다시 만들지 않고 미확인을 표시한다.

## 8. 교체 범위와 예상 크기

구현 전 비시험 줄 수 추정이다. 기존 본문을 함수로 옮기는 줄은 삭제와 추가 양쪽에 센다. 이 설계 커밋의 제품 변경은 0줄이다.

| 소유 파일과 교체 내용 | 삭제 | 추가 |
|---|---:|---:|
| `S/chat/actions/control` 아래 공통 전달 모듈. 요청·결과 타입, 키와 CAS, DB 대기·수신·회복 | 0 | 155 |
| `S/cluster/node_registry/force_kill.rs`와 등록 모듈. 기존 부팅 서명 연산 추출과 용도 검증 | 16 | 58 |
| `S/chat/input/boot.rs`, `S/chat/recovery/boot/owner_cleanup.rs`, `S/chat/state/pg_wakeup.rs`, `S/cluster/intake_worker_capabilities.rs`. 구독·준비 표시 | 4 | 30 |
| `M`. 원격 선택, 검증과 준비를 합치고 로컬 비우기·커밋·증거 해제 공유 | 41 | 92 |
| `A`, `C`, `S/chat/actions/session_owner.rs`, `H`. 일반 전달·소유 판정·입구와 결과 변환 공유 | 38 | 76 |
| `R/channel_clear_api.rs`, `R/auth.rs`, `S/chat/actions/control/clear_report.rs`. 원인 손실 변환 교체 | 20 | 48 |
| `N`, `T`, `S/discord/connect.rs`. 이벤트 ID, 알림·복구 연결 | 10 | 27 |
| 기능 지도·시나리오 원천 | 0 | 8 |
| **합계** | **129** | **494** |

예상 순증 **365줄**, 목표보다 115줄 많다. 기존 맥 HTTP 호환부를 지워 줄 수는 없다. 초과분은 Full 명령의 용도·부팅 세대 검증, 중복·만료·착수 후 장애 구분, 커밋과 로컬 큐 해제 사이의 복구에 든다. 이 셋을 생략하면 각각 위조 발신, 늦은 재실행, 이전 큐의 잔존을 구별하지 못한다. 공통 준비·결과 해석·조건부 갱신을 한 번씩만 만들고 구현 후 실측한다. 새 워커 서비스, 제공자별 복제, DB 마이그레이션, 생성 문서 변경은 계획하지 않는다.

## 9. 수정 전 실패와 배포 후 판정

아래는 **시험 계획**이다. 아직 실패나 통과를 관측하지 않았다. 기존 `S/discord/commands/node/home_pg_tests.rs:1862-1928` 및 `:1993-2002`는 등록된 tailnet 상대를 넣는다. `S/chat/actions/control/clear_entry_tests.rs:2078-2126` 및 `:2593-2618`는 성공을 돌려주는 대역을 쓴다. 수신자 검증 이전의 실패와 DB 인계 단절은 이들 시험에서 보이지 않는다.

| 새 시험 이름·범주 | 실제 진입과 관측할 계약 | 잡는 회귀·수정 전 예상 |
|---|---|---|
| `served_windows_owner_returns_family_and_waiting_input_once_pg` ①② | 기존 `home_pg_tests.rs`에서 정상 등록·입력 경로로 윈도우 소유 부모와 미시작 글이 있는 자식을 만든다. 게이트웨이의 `movement::apply`부터 실제 수신 라우터, 워커, 다음 입력 실행과 답까지 잇는다. 반환된 배정·실행 위치와 같은 원본 한 번, 답 한 번을 본다. | 신뢰된 목적지와 일반 인증은 유효하게 두고 Serve 뒤 실제 소켓 조건만 재현한다. 구판은 409 뒤 배정이 그대로여서 **맥 복귀 단언이 실패**해야 한다. 새 판은 이전 소유자 기준으로 고른 DB 경로에서 성공한다. |
| `served_windows_clear_reaches_owner_and_replies_once_pg` ①⑤ | 기존 `clear_entry_tests.rs`에서 Slash·Text를 표로 실행하고 첫 글 전 자식도 포함한다. 실제 소유 런타임의 이전 대화 해제, 명시한 대기 글 수, 원래 사용자 감사 한 번, 안내 한 번, 배정과 다른 대화 보존을 관측한다. | 대역이 감췄던 `discord_actor` 거절로 구판은 **원격 비우기 확인 단언이 실패**해야 한다. 새 판에서 일반 API가 명령을 대신 제출하거나 양쪽이 공지하는 회귀도 잡는다. |
| `forwarded_clear_reports_refusal_without_mutation_pg` ④⑤ | 기존 라우터 시험에 두 본문을 보낸다. 루프백·전달 헤더·Origin·수신 불일치·미등록·소켓 없음에 따른 상태와 사유 이름, 배정·대화 불변, 발신 화면의 해당 사유를 확인한다. 등록된 정상 맥 요청을 대조한다. | 기존 테스트의 단순 409로는 잘못된 거절 사유도 통과한다. 구판은 **구조화된 입구 사유와 화면 단언이 실패**한다. 새 판도 위조 요청은 거절해야 한다. |
| `channel_control_rejects_stale_or_substituted_request_pg` ④ | 정식 발행한 명령을 소비 경계에서 중복 전달하거나 대상·사용자·boot·세대·용도·기한을 바꿔 제시한다. 다른 제공자와 새 대화가 유지되고 원래 유효 명령만 효과를 내야 한다. | 신규 경계의 서명 범위 누락, 재시작 전 명령 재사용과 중복 소비를 검출한다. 기존 HTTP 시험은 DB 소비를 거치지 않는다. |
| `interrupted_return_keeps_one_owner_and_one_delivery_pg` ② | 실제 접수 뒤 발신자 단절, 비움 뒤 커밋 전 수신자 중단, 커밋 뒤 해제 전 재시작을 한 표로 검사한다. 로그인 대기 상태 그대로 정상 복구 경로로 다시 열고, 새 입력 워커가 열리지 않아도 제어를 받으며 한쪽만 다음 입력을 실행하며 원본과 답이 각각 한 번인지 확인한다. | `forwarded_handback_releases_only_after_commit_pg`는 HTTP로 전달 증거를 받은 뒤 시험이 직접 소유를 옮긴다. 새 시험은 제품이 커밋·복원한다. 기한 경합과 결과 유실로 인한 재실행을 검출한다. |

테스트에서는 게이트웨이와 실행자를 서로 다른 프로세스 또는 분리된 런타임으로 두어 로컬 ID·부팅 키·큐가 섞이지 않게 한다. Linux에서 `C:368-385`의 direct 구현을 사용하되 일반 인증과 `from_registered_node`를 대체하지 않는다. 실제 라우터를 통과하는 시험은 구판에서도 컴파일되는 재현부터 만든다. 도착 전 인증·대상 해석 실패와 해당 409를 구분하고, 새 기능을 요구하는 두 시험은 구현 뒤에만 평가한다. 원장이나 큐를 손으로 고쳐 성공시키지 않는다. 기존 시험 파일에서만 추가하며 새 단언은 결과 수준에 둔다.

함께 볼 기존 시험은 다음과 같다.

- 맥 간 전송·기본값·스레드에 `idle_handback_accepts_a_legacy_peer_but_rejects_a_bad_delivery_header_pg`, `receiver_accepts_the_family_the_gateway_sends_pg`, `archived_thread_keeps_its_screen_preference_when_parent_moves_pg`, `busy_child_blocks_parent_then_reopens_at_inherited_home_pg`, `registered_external_thread_blocks_parent_movement_before_discovery_pg`.
- 미시작·로그인 대기·전송 중인 답에 `refused_handback_keeps_login_wait_through_timeout_and_restart_pg`, `forwarded_handback_releases_only_after_commit_pg`, `windows_handback_preserves_parent_until_unsent_thread_retires_pg`.
- 비우기·소유권에 `text_and_slash_clear_reach_the_remote_owner_and_reply_once_pg`, `first_thread_command_clears_on_the_moved_parent_worker_pg`, `direct_home_receives_the_first_clear_without_a_thread_owner_pg`, `slash_clear_discards_v2_queue_and_retained_with_an_exact_count_pg`, `owner_choice_controls_the_session_once_pg`, `local_active_owner_ignores_configured_remote_but_not_recorded_execution_pg`, `clear_ignores_retired_execution_of_an_online_former_node_pg`.
- 인증·종료에 `forwarded_headers_never_replace_socket_proof`, `force_kill_audits_the_resolved_target_and_verified_actor_once_pg`, `a_held_hosted_threads_clear_ends_its_stored_row_not_a_guessed_tmux_pg`.

### 배포 뒤 시험 채널 세 곳에서 확인할 순서

1. 각 제공자 전용 시험 채널 하나씩만 쓴다. 시작 전 `/node`와 `/status`에서 현재 설정·실행 위치·대기 글을 기록한다. 두 맥과 윈도우의 배포 버전 및 수신 준비 여부를 제품 API로 확인한다. 일반 채널과 기존 사용자 대화는 건드리지 않는다.
2. **Claude**에서 맥 둘 사이를 왕복하고 원격 `/clear`를 확인한다. 부모에서 Stream을 선택해 윈도우로 보낸다. 부모와 새 시험 스레드에 서로 다른 표식을 보내 답을 확인한다. 부모 `/clear`와 자식 `!clear`를 차례로 실행해 각 안내 한 번, 다른 대화와 배정 보존을 본다. 부모에서 맥을 직접 선택해 돌아온 뒤 두 곳의 다음 답이 맥에서 한 번씩 오는지 확인한다.
3. **Codex**에서 Stream으로 윈도우에 보낸 뒤 자식이 답하는 사이 부모 복귀를 눌러 자식과 이유가 표시되고 배정이 유지되는지 본다. 답이 끝나면 자동 선택으로 돌아온다. `/node`의 저장 설정과 다음 글의 실제 실행 위치를 각각 확인한다. 새 스레드에서 첫 명령으로 비우기도 확인한다.
4. **agy** 전용 시험 채널의 자기 스레드에서 릴레이 답을 확인한다. 이동 선택만 전용 부모에서 한다. 통제된 미시작 글을 하나 두고 복귀한 다음 원래 글과 후속 글의 순서, 중복 답·중복 로그인 안내 부재를 확인한다. 대기 상태를 안전하게 만들 수 없으면 이 항목은 미확인으로 적고 장애 주입은 격리 시험에서만 한다.
5. 각 시험 뒤 원래 배정·모드를 제품 명령으로 되돌린다. 요청별 판정·부분 종료·이전/이후 설정·실제 답 횟수만 남긴다. 운영 노드 강제 종료, 네트워크 변경, 수동 DB 수정은 하지 않는다. 실패 시 같은 명령을 반복하기 전에 최신 배정과 실행 상태부터 확인한다.
