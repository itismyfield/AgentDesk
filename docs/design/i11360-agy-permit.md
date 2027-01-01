# Antigravity로 바꾼 채널의 새 스레드 글이 다른 컴퓨터에서 답 없이 멈추는 결함

Refs #11360 · 설계만(제품 코드 없음) · 줄 번호 기준 `76f6abb08fbb51c8b774add5ea79228539b251b5`
`S/`=`src/services/`, `W/`=`S/cluster/intake_worker/`, `W.rs`=`S/cluster/intake_worker.rs`, `O/`=`S/tui_o/`, `B/`=`S/chat/recovery/boot/`, `G/`=`S/chat/answer/agy/`. "보낸 쪽"은 글을 받은 게이트웨이, "받은 쪽"은 실행을 맡은 컴퓨터다.

**결론.** 받은 쪽은 agy 실행 허가를 제대로 읽어 온다. 그런데 "이 스레드를 여기서 돌려도 되나"를 묻는 `BootChannels::child()`가 지금 AI(agy)가 아니라 설정 AI(claude)의 허가를 찾는다. 그래서 스레드가 접수 제외 목록에 남고, 글을 다시 꺼내지 않는다. `child()`의 조건 하나만 고친다.

## 1. 원인 경로
|순서|자리|일어나는 일|
|---|---|---|
|1 첫 접수|`W/o_input.rs:28` → `O/cutover/intake_route.rs:90`|`home_proof`가 **있는** 길(`routed_home_ready`)이다. 행의 `o_home`은 `mac-b`였다. 없는 길(`W/o_input.rs:10`)은 쓰이지 않았다. 스레드를 자식으로 등록하고 `configured_home`까지 통과한다|
|2 첫 거짓|`O/cutover/intake_route.rs:114`|agy 허가를 아직 읽지 않아 `execution_generation`이 `None`이다. "O home is waiting for its execution permit"(`W/o_input.rs:79`)을 남기고 글을 `pending`으로 돌린다. Claude·Codex도 겪는 정상 대기다|
|3 허가 읽음|`B/owner_execution.rs:345`, `:420`|2초 주기 갱신이 (스레드, antigravity) 허가를 읽는다. Claude로 설정한 부모의 자식도 대상이다|
|4 **잘못된 판정**|`O/channel_policy/children.rs:399`|집이 보낸 쪽이면 `execution(channel)`의 허가를 본다. 이 함수는 `pane_provider`(`O/channel_policy.rs:453`, `:473`)로 AI를 고른다|
|5 왜 claude인가|`S/session_host/surface_policy.rs:18`|`writer_kind`는 "선택 없음"과 "agy 선택"을 둘 다 `None`으로 낸다. `children.rs:414`가 이를 설정값 ClaudeTui로 채운다. 또 `B/owner_execution.rs:94`는 agy면 DB의 선택을 다시 읽지 않는다|
|6 영구 제외|`O/cutover.rs:304` → `O/cutover/intake_route.rs:318` → `W.rs:252`, `:266`|`Err(ChildHeld)`인 스레드가 제외 목록에 들어간다. 이후 접수 질의가 이 글을 빼므로 로그도 더 나오지 않는다|

- 과제의 가설 "허가 갱신 목록이 시작 때 설정으로 굳어 agy 스레드가 빠진다"는 **틀렸다**. 아래 출력에서 `permit=Some(Ok("mac-b"))`가 나온다.
- 부모 채널에 쓴 글은 자식이 아니라 4번을 거치지 않는다. 그래서 **새 스레드만** 멈춘다. 로그인 여부를 아는 것은 실행이 시작된 뒤다. 그 전에 멈추므로 로그인이 없어도 안내가 나오지 않는다.

**수정 전 실패 출력.** 임시 PG 시험(커밋 안 함). mac-a로 부팅해 `try_route_intake`로 보내고, mac-b로 다시 부팅해 `prepare`/`refresh`와 접수를 네 번 돌렸다. 아래는 설정 Claude, 지금 agy, 집 mac-a인 경우다. `channel_ai`와 표시 방식(stream)은 DB에 직접 넣었다.
```
tick 0: held=["8486040"] claimed ready=false proof=Some("mac-b")
  pane=Some("claude") permit=Some(Ok("mac-b")) child_ok=Some(false)
tick 1: held=["8486040", "8486050"] not claimed      (tick 2, 3과 재시작 뒤에도 같음)
test result: FAILED. 0 passed; 1 failed … finished in 18.78s
```
같은 시험에 2절의 고침을 임시로 넣으면 `child_ok=Some(true)`가 되고 tick 1에 `ready=true route=Gateway`로 바뀐다. 표의 "시작"은 접수 허가와 경로 판정이 모두 통과했다는 뜻이고, 실제 agy 실행과 디스코드 답까지는 보지 않았다.

|설정 → 지금 AI, 집|수정 전|고침 적용|
|---|---|---|
|Claude → agy / Codex → agy, 보낸 쪽|멈춤, 재시작해도 멈춤|tick 1 시작|
|Claude → agy, 받은 쪽|tick 1 시작|같음|
|Claude → Codex / Claude → Claude / agy → agy, 보낸 쪽|tick 1 시작|같음|
|Claude → agy → Claude(되돌림, 받은 쪽 재시작)|tick 1 시작, agy 접수 0|같음|
|agy → Claude, 보낸 쪽|멈춤|멈춤(7절, 별개 결함)|

## 2. 고칠 자리와 지울 자리
**고침 하나: `children.rs:399`.** `self.execution(channel)`의 허가 대신 `self.executions()`에서 채널이 같고 `permit`이 `Ok`인 것이 하나라도 있는지 본다. `site(parent)==Home` 조건은 그대로 둔다. 제품 코드 약 3줄 교체, 새 함수·설정·재시도·예외 목록은 없다.

- `child()`가 답할 질문은 "이 컴퓨터가 이 스레드를 맡았나"뿐이다. 어느 AI인지는 물을 필요가 없다. 설정 Claude, agy 허가, `child()` 통과라는 조합은 집이 받은 쪽인 컴퓨터에서 이미 정상으로 돈다(위 표 2행).
- **지금 AI만 허가하는 검사는 이미 한 곳에 있다.** `execution_writer`(`intake_route.rs:139`)가 글 행의 AI·컴퓨터·세대를 허가와 정확히 맞춘다. 행의 AI는 보낸 쪽이 `resolve_channel_ai`(`src/db/agents.rs:779`)로 공유 DB에서 정한다. 따라서 읽는 쪽과 검사하는 쪽이 같은 (채널, AI) 키를 쓴다.
- 받은 쪽은 그 뒤 `W.rs:333`에서 `shared_channel_providers`(`src/db/agents.rs:1003`)로 다시 대조한다. 이 함수를 허가 단계에도 넣으면 제외 목록을 만들 때마다 DB를 읽게 되고 결과는 같아서 넣지 않는다.
- 앞 AI가 답하는 중이면 지금 차례 규칙을 그대로 쓴다. `channel_ai.previous`가 남아 있는 동안 `S/runtime_store/channel_prefs.rs:105`는 앞 AI를 고르고 `shared_channel_providers`는 둘 다 돌려준다.

**지울 자리.** 통째로 지울 수 있는 코드는 찾지 못했다. 아래는 검토하고 버린 안이다.

|버린 안|이유|
|---|---|
|`pane_provider`가 agy를 돌려주고 `owner_execution.rs:94`의 조기 반환을 지움|`execution_candidates`(`:560`)에 kind가 Claude인 스레드가 agy 허가로 들어간다. `O/writer/host/managed_start.rs:159`가 그 허가로 **Claude 작성기를 띄울 수 있어** 거르는 코드가 더 필요하다|
|`kind()`를 agy일 때 `None`으로|`intake_route.rs:325`와 `:373`이 "no binding"으로 막아 집 컴퓨터까지 멈춘다|

## 3. 글 하나의 상태표
|상태(자리)|다음으로 가는 조건|못 가면|
|---|---|---|
|넘김: 보낸 쪽(`S/chat/input/dispatch/admission.rs:338`)|대상이 온라인이고 그 AI를 받을 수 있음(`S/cluster/intake_router_hook/owner_record/snapshot.rs:110`)|보낸 쪽이 처리하거나 기존 거절 안내|
|받음: `pending` → `claimed`(`W.rs:266`)|제외 목록에 없음|**결함 자리.** 고친 뒤에는 허가가 없을 때만 남는다|
|허가 대기(`W.rs:319`)|같은 AI·컴퓨터·세대의 허가|`pending`으로 돌아가고 약 2초 뒤 갱신에서 풀린다|
|담당 판정(`W.rs:333`)|지금 AI, 바꾸는 중인 앞 AI, 원래 묶인 AI 중 하나|`refuse_claim`으로 거절 기록|
|마지막 확인 → 수락 → 시작(`W.rs:383`, `:400`, `:430`)|허가가 그대로. agy는 릴레이로 실행(`surface_policy.rs:175`)|`pending`으로 돌아감. 로그인이 없으면 아래 행|

|경우|지금|고친 뒤(기대)|
|---|---|---|
|로그인 있음 / 서버를 켠 뒤 agy로 바꿈|답 0, 안내 0|답 1|
|로그인 없음|답 0, 안내 0|첫 시도에서 안내 1, 글은 대기열에 남음. 같은 글의 재시도는 안내 없이 대기|
|받은 쪽 서버를 다시 켬|첫 접수 한 번 뒤 다시 멈춤|허가를 읽은 다음 틱에 시작|
|Claude로 되돌림|답 1|답 1, agy 답 0|

**로그인 안내가 한 번인 근거(코드로만 확인).** `S/agy_acp/rpc.rs:119`의 문구를 `G/producer.rs:1070`이 알아본다. 대기열의 `wait_for_login`(`S/turn_orchestrator/queued_head/v2.rs:609`)은 처음이면 `Some(false)`를 줘 `G/producer.rs:1109`의 안내가 나가고, 같은 글이 다시 오면 `Some(true)`라 `G/producer.rs:1097`에서 조용히 끝난다. 이 표시는 대기열 기록에 저장된다.

**되돌린 뒤 두 번 답하지 않는 근거.** agy 작업자는 `provider='antigravity'` 행만 꺼낸다(`src/db/intake_outbox/worker_status.rs:135`). 되돌린 뒤의 글은 claude 행 하나이고 `execution_writer`가 claude 허가를 요구한다. 남은 agy 허가는 `child()`만 통과시킨다. 시험에서 agy 접수는 0, Claude는 한 번 시작했다. 재시작 없이 메모리에 옛 허가가 남은 경우는 5절 시험에 넣는다.

## 4. 세 AI가 같은 길을 쓰는가
접수, 허가 읽기, `execution_writer`, 담당 판정은 같다. 갈리는 곳은 `writer_kind`뿐이다. Codex는 자기 종류를 돌려줘 맞는 허가를 찾고, Claude는 설정값과 우연히 같으며, agy는 터미널 종류가 없어 설정값으로 돌아간다. 고치면 `child()`가 종류에 기대지 않아 셋이 같아진다.
진입점: 디스코드 글, API·예약 입력, 대기열 재개는 모두 `admission.rs:338` 한 곳에서 행이 된다. 놓친 글 되찾기는 `S/discord/catch_up/recovery.rs:496`에서 지금 AI를 정한 뒤 합류한다. 받은 쪽은 AI마다 작업자가 하나씩 있고 모두 `W.rs:252`부터 같은 함수를 쓴다.

**`agy_*`를 부르는 곳(시험 제외).** "설정"은 설정이 agy인 채널만 뜻하므로 그대로 둔다. "지금"은 `relay_target`을 거치며 `child()`가 맞으면 저절로 맞는다. 바꿀 호출부는 없다.

|분류|자리|
|---|---|
|지금 AI(`relay_target`, `agy.rs:80`)|`intake_route.rs:193`, `:513` · `S/chat/input/start/recorded_admission.rs:51` · `S/discord/connect.rs:205` · `S/discord/commands/tool_call.rs:81` · `S/chat/actions/move_node.rs:766` · `S/chat/session/previous.rs:1226` · `G/producer.rs:452` · `G/projection.rs:348` · `G/boot_recovery.rs:145`|
|설정(`agy_selected`, `agy_target`)|`O/cutover.rs:216` · `children.rs:313`, `:489` · `O/channel_policy.rs:232`, `:483` · `O/channel_policy/agy.rs:69`, `:112`, `:125`. `agy_target`: `O/cutover.rs:345` · `intake_route.rs:211`, `:228` · `children.rs:514` · `O/channel_policy.rs:477`, `:711` · `agy.rs:82` · `G/boot_recovery.rs:193`|
|설정(`agy_destinations`, `agy_channels`)|`B/owner_execution.rs:358`(바꾼 스레드는 앞의 `proactive_channels`가 이미 포함) · `O/channel_policy.rs:709` · `O/cutover.rs:357` · `intake_route.rs:180` · `S/discord/catch_up/o_threads.rs:70` · `G/boot_recovery.rs:257` · `src/server/routes/health_api/response.rs:70` · `src/server/routes/health_api/writer_readiness.rs:74`|

## 5. 시험(수정 전 실패)
새 파일 없이 기존 시험에 사례를 더한다. 가장 작은 단위 시험은 `O/channel_policy/children/tests.rs`에 둔다. 집이 다른 컴퓨터인 Claude 자식에 agy 허가만 넣으면 `child()`가 `Ok`, 허가가 `Err`면 `ChildHeld`여야 한다. 과제가 가리킨 `W/o_input/fallback_route_tests.rs`는 adk-runtime 크레이트라 adk-chat의 허가 갱신 함수를 **부를 수 없다**. 그래서 허가부터 접수까지 보는 시험은 `B/owner_execution/tests/mod.rs`에 둔다.

|시나리오|넣는 값|기대|수정 전|
|---|---|---|---|
|agy-switched-thread|설정 Claude·Codex, `channel_ai`=agy, 집 mac-a, 실행 mac-b|두 번째 틱에 `Gateway`|**실패**(확인함)|
|agy-login-notice|위와 같고 agy가 `AUTH_REQUIRED` 반환, 같은 글 두 번 시도|안내 1, 답 0, 글은 대기|**실패**(시작 전 멈춤, 미실행)|
|agy-configured|설정 agy|두 번째 틱에 `Gateway`|통과(확인함)|
|switch-back|agy 허가를 메모리에 둔 채 Claude로 되돌림|claude 시작 1, agy 접수 0|재시작한 경우만 통과 확인|
|codex-switched-thread|설정 Claude, 지금 Codex|두 번째 틱에 `Gateway`|통과(확인함)|

**외부 의존별 실패 경로**

|의존|기대 동작|시험 환경|실패하면|
|---|---|---|---|
|공유 PostgreSQL|허가와 선택을 읽음|CI의 PG, `--test-threads=1`|허가를 새로 통과시키지 않고 다음 틱에 다시 읽음|
|환경 변수 상속(`AGENTDESK_ROOT_DIR`)·임시 디렉터리|부모 서버 값과 지난 스레드가 섞이지 않음|공용 환경 잠금 + `tempdir`|실제 기록을 읽어 첫 틱 결과가 달라짐|
|디스코드 스레드 조회|부모를 돌려줌|`install_channel_lookup`|자식 등록 실패, `pending`으로 재시도|
|agy 릴레이 endpoint 없음|받지 않은 글로 남김|기록된 자리 없이 시작|`recorded_admission.rs:59`의 이유로 시작하지 않음|
|agy 로그인 없음|안내 한 번|가짜 RPC가 `AUTH_REQUIRED` 반환|`G/producer.rs:1070`에서 갈림|
|agy CLI 링크 없음|보내지 않은 글로 되돌려 재시도|없는 경로로 실행|`G/producer.rs:1092`의 `cli_launch_failed`. 지금 동작이며 바꾸지 않음|
|프로세스 수명|부팅 직후·허가 읽은 뒤·재시작·권한 잃음|부팅 사본을 새로 만듦|잃으면 `gate.current().epoch()`가 없어 대기|
|대상이 아닌 턴|부모 채널 글, 설정 agy 스레드, 자기 집 스레드, 휴면 스레드, `agy_acp` 꺼짐|기존 시험과 위 대조군|앞의 넷은 판정 불변. 꺼진 컴퓨터는 허가를 읽지 않아 보낸 쪽 능력 검사에서 빠져야 함|

## 6. 앞 고침 셋이 못 막은 이유
|고침|고친 곳|이번 자리와의 거리|
|---|---|---|
|#13177(`4cc97e4c`), #13240(`4b583d17`)|보낸 쪽이 대상을 고르는 `snapshot.rs`|글이 **도착하게** 했다. 받은 쪽은 그대로다|
|#13248(`306e70f5`, `585b8672`)|`/node`로 고른 컴퓨터 유지, 보류 글 재계획|행이 가는 곳만 바꾼다|
|#13299(`af3a0ef8`)|받은 쪽 담당 판정 `W.rs:333`|제외 목록(`:252`)과 허가 검사(`:319`) **뒤**라 도달하지 못한다|

추가된 시험은 각 단계를 따로 봤다. 허가를 실제로 읽은 **다음 틱에** 제외 목록을 다시 만드는 시험이 없어서, 첫 틱의 정상 대기와 영구 정지를 구분하지 못했다.

## 7. 남는 위험
- **별개 결함(범위 밖).** 설정이 agy인 채널을 Claude로 바꾸면 새 스레드가 다른 컴퓨터에서 계속 대기한다. 허가는 통과하지만 `managed_kind`가 없어 경로가 `Unselected`이고 `W/o_input.rs:94`이 매번 돌려보낸다. 고침 전후가 같았다. Claude 판정을 바꿔야 해서 따로 다룬다.
- 실제 agy 실행, 로그인 안내, 표시 방식이 터미널로 저장된 스레드, 윈도우 실기는 이 설계에서 확인하지 않았다. 구현 뒤 윈도우가 받은 새 스레드의 답 1건과 로그아웃 상태의 안내 1건을 본다.
