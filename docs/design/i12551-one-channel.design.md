# 한 에이전트의 같은 채널에서 Claude·Codex·Gemini로 이어 일하기

Refs #12551 · 착수 시 `origin/main 6eba7cdc06dd` 기준. 아래 경로와 줄 번호는 설계 당시 기준이다. 변경량과 시험은 구현 계획이다. 시험 서버 실측은 아직 없다.
**규칙 하나로 되는 것**은 AI 전환·복귀·백그라운드 결과 전달이다. 입력 직전에 그 대화가 받은 마지막 디스코드 글 번호 뒤에서 공개 원문을 고른다. **번호만으로 안 되는 것**은 조회할 필요를 아는 일과 세 봇 중 딱 하나가 답하게 하는 일이다. 채널별로 한 서버가 수신과 전환을 맡는다. 구현 추정 **순감 41줄**.
`s`는 실제 채널 ID다. 스레드는 자기 ID를 쓴다. `p`는 Claude·Codex·Gemini(내부 Antigravity/agy) 중 하나다. Rust 파일은 `src/` 아래이며 `S/`는 `services/`, `D/`는 `S/discord/`, `R/`는 `server/routes/`다.
첫 안(3490c1236c)의 별도 기록 표·판 번호·수정 및 삭제 추적·도구 출력 추가 수집은 뺀다. 조회 시점의 디스코드와 공개 카드, 작업 폴더를 쓴다.
그 안의 세 봇 공통 접수·미배정 보관·선택 버전도 뺀다. 기존 한 연결에서 담당을 정해 그 AI의 영수증과 대기열을 쓴다.

## 먼저 없앨 것과 변경량
`rg -c 'channel_kind|ChannelKind' src crates`가 ① 34파일 150줄, `rg -c 'discord_channel_(cc|cdx)' src crates`가 43파일 142줄이다. 두 목록에 함께 나온 `D/agent_handoff`와 `D/router/intake_gate/decision_guard_tests`는 ①에만 세고 나머지 41파일은 ②에 넣었다.
각 칸은 `파일(.rs 생략)` 삭제/새로 작성 추정 줄이다. 검색 줄 주변의 분기·타입·호출·시험까지 세었다. 0/0은 일반·포럼·스레드 구분 등 유지 대상이다. 같은 파일에서 별도로 고칠 소유 판정도 포함한다.

|범위|파일 삭제/신규|파일 삭제/신규|파일 삭제/신규|
|---|---|---|---|
|①|`cli/args` 17/4|`cli/args/command_args` 4/1|`cli/direct` 0/0|
|①|`cli/discord_channel_create` 0/0|`cli/run` 1/0|`config/runtime_validation` 78/54|
|①|`domain/agent_handoff` 40/4|`domain/channel` 0/0|`R/agents` 30/14|
|①|`S/channel_roles/config_projection` 28/17|`D/agent_handoff` 156/51|`D/agent_handoff/accepted_tests` 3/1|
|①|`D/agent_handoff/thread_worker` 1/1|`D/commands/config/provider_settings` 16/26|`D/decision_forums_tests` 0/0|
|①|`D/decisions/requester` 0/0|`D/external_adopt` 6/15|`D/id_bridge` 0/0|
|①|`D/mod` 1/0|`D/prompt_builder/dispatch_contract_tests` 2/1|`D/queue_io/decision_drain_tests` 2/1|
|①|`D/router/intake_gate/decision_guard_tests` 4/3|`D/router/message_handler/intake_turn/host_refusal` 0/0|`D/router_ports` 0/0|
|①|`D/session_runtime/channel_routing` 31/28|`S/provider_hosting` 19/15|`S/session_host/hosted_turn_launch/tests` 0/0|
|①|`S/session_host/surface_policy` 14/23|`S/tui_o/channel_policy` 24/29|`S/tui_o/channel_policy/agy` 21/21|
|①|`S/tui_o/channel_policy/tests` 9/8|`S/tui_o/cutover` 8/12|`S/tui_o/cutover/channel_lookup_tests` 0/0|
|①|`S/tui_o/writer/host/managed_start` 8/11|||
|②|`db/agent_read` 1/1|`db/agents` 267/52|`db/dispatched_sessions` 11/2|
|②|`db/intake_outbox` 1/1|`db/intake_outbox/postgres_tests` 1/1|`db/message_outbox/notice` 4/2|
|②|`db/postgres/tests/mod` 2/2|`server/outbox_actionable_delivery/routine_incident_pg_tests` 1/1|`R/agents_crud` 33/8|
|②|`R/agents_crud/dashboard_response` 4/0|`R/agents_host_guard_tests` 1/1|`R/agents_input_result_tests` 2/2|
|②|`R/agents_setup_validation_tests` 2/2|`R/agents_turn_deliver/pg_tests` 3/3|`R/agents_turn_target` 57/30|
|②|`R/api_transport_tests` 1/1|`R/discord` 13/1|`R/queue_api` 4/3|
|②|`R/routines/execution_mode_http_tests` 15/10|`R/session_evidence_tests` 1/1|`S/agent_channels` 38/12|
|②|`S/agent_channels_reload_pg_tests` 1/1|`S/agents/delegation_tests` 2/2|`S/agents/query` 7/4|
|②|`S/cluster/agent_execution_node` 4/2|`S/cluster/execution_requirements` 1/1|`S/cluster/intake_router_hook/owner_record/snapshot` 1/1|
|②|`D/decisions/ask_tests` 1/1|`D/health/routine_ports` 1/1|`D/health/runtime_resolve` 9/8|
|②|`D/outbound/send_target` 1/1|`D/tui_prompt_relay/relay_e2e/mod` 3/2|`S/discord_config_audit` 56/17|
|②|`S/discord_config_audit/db_agents` 3/0|`S/dispatched_sessions/listing_tests` 4/2|`S/message_outbox/plain_tests` 2/2|
|②|`S/onboarding/mod` 57/35|`S/routines/execution_mode_pg_tests` 1/1|`S/routines/provider_choice` 113/34|
|②|`S/routines/reliability_pg_tests` 3/3|`S/session_forwarding` 2/2||

① 523/340, ② 734/256이다. 75파일 합계는 1,257/596, 순감 661줄이다. 아래는 그 밖의 파일에 쓸 예산이다. 오른쪽은 줄일 근거와 남겨야 할 동작이다.

|작업|삭제/신규|대체할 부분과 완료 기준|
|---|---|---|
|설정·시작·검사|220/140|`config/agent_memory.rs:40`, `config/agent_channels.rs:35`, `S/settings/startup.rs:17`, `D/agentdesk_config.rs:98,312`의 AI별 주소를 합친다. 폴더·격리 보존 M|
|수신·대기·복구|165/270|`D/settings/validation.rs:80`과 명령·수신의 소유 판정을 통합한다. 고정 연결에서 배정 85, 실행 직전 확인 65, 기존 대기열 재접수 120. E1·5·6|
|이전 대화·입력|180/245|`D/prompt_builder/channel_recent_context.rs:28–162,187–243,279`의 최근 쌍과 재개 분기 교체. 조회·선별 145, 위치·게시 알림 100. E2–4·6|
|DB 이행|0/110|과거 SQL 보존. 한 주소·제약·역이행, 기존 설정 저장소 사용. E6·M|
|명령·세션|70/180|회사별 메뉴·분기 통합, 선택·재개·초기화 및 유휴 감시 분리. E3–5·7·8|
|자동화·외부 입력|65/150|주소 선택 중복 제거, 지정 실행·원 회신·예약 결과 보존. E4·8·M|
|화면·프롬프트·문서|85/100|옛 필드·주소 안내 교체, 실패 시 조회 안내. E2·M|
|기존 시험·TLC·E2E|105/315|옛 설정 단언 대체, 여섯 방향을 한 시나리오로 반복. E1–9·M|

설계 확정 뒤 전체 구현 합계는 **삭제 2,147줄, 신규 2,106줄, 순증 −41줄**. 수신 검사 90·입력 조립 30·세션 목록 40줄의 순수 이동은 양쪽 각 160줄로 별도다. #11788 자체와 생성물은 제외한다. 구현 전 추정으로 여유는 41줄뿐이다.
DB·수신 완료, 입력·명령 통합, 커밋 직전에 기준 대비 `git diff --numstat -M`에서 순수 이동을 빼고 잔여량을 더한다. 순증이 양수면 즉시 요구별 초과 줄·뺄 때 깨지는 기준을 메인에 보고한다. 신규 3,160줄부터도 알린다(1.5배 초과).

## 이슈 완료 기준 원문과 확인 방법
- [ ] 시험 채널 하나에서 세 AI를 번갈아 여섯 번 바꿔도 고른 AI만 답하고 빠지거나 두 번 온 답이 0건이다(실측)
- [ ] 바꾼 뒤 앞 대화의 지시, 결정, 고치던 파일, 남은 일을 묻는 정한 물음 10개 중 9개 이상을 맞힌다(여섯 방향 각 1회)
- [ ] 원래 AI로 돌아오면 원래 세션이 이어지고 그동안의 내용만 더해진다(실측)
- [ ] 바꾼 뒤 앞의 AI가 돌려 둔 백그라운드 작업이 끝나면 결과가 채널에 한 번 나오고, 지금 AI가 다음 글에서 그 결과를 안다(실측)
- [ ] 답하는 중에 바꾸면 그 답이 끝난 뒤 바뀌고, 기다리던 글은 새 AI가 한 번씩 받는다(실측)
- [ ] 서버를 다시 켜거나 다른 컴퓨터로 옮겨도 지금 AI와 어디까지 봤는지가 남는다(각 1회 실측)
- [ ] /resume 에서 다른 AI의 대화를 고르면 AI도 함께 바뀌고, /status 가 지금 AI 기준으로 맞게 나온다. /clear 뒤에는 어느 AI로 바꿔도 지운 대화가 되살아나지 않고, 돌고 있는 백그라운드 작업은 멈추지 않는다(실측)
- [ ] 한 채널의 두 스레드에서 서로 다른 AI가 동시에 일하고, 루틴과 프로젝트는 정한 AI로 돈다(실측)
- [ ] 새로 온보딩하면 에이전트마다 채널이 하나 생긴다(시험 서버 실측)
- [ ] 에이전트가 모두 채널 하나로 옮겨지고, 채널을 cc 와 cdx 로 나누던 설정과 코드가 지워진다

|위 순번|구현할 경계|실측 시나리오와 통과선|
|---|---|---|
|1|`D/router/intake_gate.rs:199,343`, `db/turns.rs:485`|E1 여섯 전환에서 글별 접수·소비·최종 답의 원본 ID와 봇 작성자를 대조한다. 다른 봇·유실·중복 모두 0건|
|2|`D/router/message_handler/intake_turn.rs:1017`, `D/prompt_builder/channel_recent_context.rs:95`|E2 아래 10문항을 매 방향 한 번씩 채점해 각각 9점 이상|
|3|`D/commands/session/resume_key.rs:31`, `D/agy_delivery/producer.rs:561`|E3 왕복 전후 같은 원세션 ID, 그 사이 기록만 입력됨. 이후 같은 AI의 보통 턴은 문맥 조회 0회. 90분 유휴 전후와 공식 연결 30분 후의 원 ID도 각각 대조|
|4|`D/turn_finalizer/active_supply.rs:1468`, `D/agy_delivery/autonomous.rs:304,376`|E4 전환 전 시작한 작업의 예측 불가능한 시험 표식이 원래 봇 답에 1회, 게시 확인 뒤 지금 AI의 다음 답에도 정확히 등장|
|5|`D/router/intake_gate.rs:671`, `D/model_picker_interaction.rs:183`|E5 응답 도중 선택 전후 한 글씩 쌓고 재시작한다. 옛 답 완료 → 적용 → 새 봇이 두 글 순서대로 각 1회|
|6|`S/runtime_store/channel_prefs.rs:20`, `D/commands/node/movement.rs:245`|E6 재기동·다른 노드 이동 각각 1회, 전후 선택·AI별 경계 비교 후 누락·재전송 확인|
|7|`D/commands/session.rs:19`, `D/commands/control.rs:34`, `D/commands/diagnostics/mod.rs:181`|E7 타사 대화 선택 뒤 상태·답 확인. 초기화 후 세 AI 전환·재시작 시 옛 표식 0개, 진행 중이던 작업 완료 1회|
|8|`D/router/intake_gate/reply_context.rs:32`, `S/routines/provider_choice.rs:118`, `S/project_engine/agent.rs:309`|E8 두 스레드 실행 시간 겹침, 서로 다른 작성자, 형제 표식 노출 0건, 예약·프로젝트별 지정 AI 일치|
|9|`S/onboarding/channel.rs:283`, `S/onboarding/mod.rs:1182,1675`|E9 시험 서버에서 생성 요청을 모의해 새 에이전트별 1회, 재시도 추가 0회. 실제 연결은 기존 시험 채널|
|10|`db/agents.rs:10,259,459`, `D/agent_handoff.rs:246,543`, `R/agents.rs:537,596`|M 이행 전후 전체 명부와 쓰기 가능 채널을 1:1 대조한다. 옛 채널 쓰기·옛 설정·분기·현재 스키마 잔존 0건|

## 글 번호로 못 본 대화 고르기
[디스코드 번호](https://docs.discord.com/developers/reference#snowflakes)는 밀리초 뒤에 발급자와 카운터가 붙는다. 같은 밀리초의 수신 순서나 번호 사이의 글 수는 알 수 없다. 숫자는 범위·정렬에 쓰고 실행 여부는 원본별 영수증으로 판정한다. 합성 입력 키·명령 상호작용 ID는 섞지 않는다.
1. **번호 하나로 조회 여부를 알 수 없다.** A가 100을 받고 다음 사람 글 105를 받는다. 그 사이가 비었을 때와 B가 알림 답 103을 썼을 때도 두 번호는 같다. `D/router/intake_gate.rs:335`는 봇 글을 거르고 `S/tui_o/writer/deliver.rs:54–79`의 마지막 게시 번호는 프로세스 안의 채널별 값이다. `db/session_transcripts/channel_clear_boundary.rs:179–198`의 문답 쌍에도 단독 답은 빠진다.
2. 운영 빈도는 미측정이다. E4는 매 시험 한 번, 새 AI가 답한 뒤 옛 AI가 결과를 올려 추가 전환 없이 그 결과를 알아야 한다. 공유 `kv_meta`의 `(s,p)`별 원세션과 `seen` 옆에 **조회 필요 표시 한 비트**만 둔다. 사람 글의 소비나 공개 답·카드의 게시를 확인할 때 그 글을 받지 않은 나머지 대화의 표시를 켠다. `S/tui_o/writer/deliver.rs:467,828`, `D/agy_delivery/replay.rs:538–613`의 기존 전송 확인·복구에서 반영한다. 게시 확인에는 이 표시 반영까지 포함한다. 자기 답·현재 사람 글만 있으면 문맥 조회 0회다.
3. 부모·스레드별 이행 시작선은 처음 수신하거나 복구할 글 번호에서 1을 뺀 값이다. 글 번호가 없는 선택 명령으로 시작선을 만들지 않는다. 더 이른 원본을 뒤늦게 받으면 글 번호로 정한 시작선만 그 원본 직전으로 낮춘다. `/clear` 경계와 출처가 없는 기존 양수 경계는 낮추지 않는다. AI 변경만으로는 경계가 달라지지 않는다. 초기화 뒤 문맥은 세 곳에서만 온다. 첫 턴에 한 번 붙는 최근 문답과 세션 참조, 스레드를 연 글, 초기화 뒤의 글이다. 초기화 경계와 시작선은 함께 저장한다. 사람 글은 명령 번호나 HTTP 접수 시각, 터미널 초기화 훅을 받은 시각 뒤부터 읽는다. 기록 파일이 아직 없어도 훅 시각을 쓴다. `turn/start`의 `new_session`은 대기가 끝나 실제로 지우는 시각을 쓴다. 자동으로 붙는 봇 글은 초기화 뒤 첫 턴을 준비할 때까지 게시가 확인된 마지막 번호 뒤부터 읽는다. 사람·예약·API·터미널 입력 모두 이 위치를 한 번만 정하고 실패해도 유지한다. 답글 원문은 초기화 뒤에 올라왔으면 봇 기준과 관계없이 싣는다. 자동 인용과 답글 원문에서 지운 글을 가리키는 봇 글은 뺀다. 스레드를 연 글은 주제이므로 부모 채널이나 스레드의 초기화 위치와 관계없이 새 세션의 첫 입력에 싣는다. 지운 글에 단 답글은 원문을 빼고 이유를 알린다. 초기화 뒤 첫 턴에만 #8452에 따라 경계 직전 문답 세 쌍과 직전 세션 번호·파일 위치를 한 번 넣는다. 어느 AI를 골라도 같은 내용을 받는다. `session_context_recent_pairs=0`이면 이 복원을 끈다. 이후 원래 AI로 돌아오거나 재개에 실패해도 반복하지 않는다. 글 번호 없이 초기화 시각만 남은 구판에서는 그 밀리초의 마지막 번호까지 제외한다. 이후에는 표시가 켜졌을 때만 읽는다. 기존 입력 영수증을 잡는 트랜잭션에서 표시를 가져와 끈다. 도중 새 표시는 소비 완료 때 지우지 않는다. 실패·중단 때는 기존 미결 입력을 복구하며 다시 켠다. 게시가 미결인 사이 받은 입력은 게시를 대조할 때까지 그 앞의 읽은 위치를 유지한다. `D/bot_runtime.rs:16–28`의 수신 위치는 `D/router/intake_gate/queue_effects.rs:122`에서 대기만 해도 전진하므로 쓰지 않는다.
4. [글 조회](https://docs.discord.com/developers/resources/message#get-channel-messages)는 `D/catch_up/api.rs:29–55`, `D/catch_up/held_range.rs:14–43`를 재사용한다. `after=seen`으로 최대 100개씩, 첫 조회 시 고정한 최신 글까지 매 쪽의 최대 번호로 전진한다. 전체에서 ID 중복을 빼고 오름차순으로 놓는다. 읽기·기록·본문 권한 부족이나 조회 실패는 알리고 표시와 위치를 복원한다.
5. **100 소비 → 101 대기 → 이전 AI의 마지막 답 102 → 새 AI에 101 전달** 순이면 101을 조회 상한으로 잡을 때 102를 놓친다. 접수 기록이 있는 입력과 등록된 응답 봇의 공개 답·카드만 고른다. 입력을 전달한 봇과 답을 쓴 AI를 구분한다. 봇 경유 입력도 같은 채널과 글 번호의 턴 기록이 있어야 하며 초기화 뒤 첫 입력부터 포함한다. 지운 글을 가리키는 봇 글은 계속 뺀다. 102를 포함하되 101은 현재 지시로 한 번만 준다. 다른 대기 글·명령·메아리·같은 대화가 이미 처리한 원본은 뺀다. 대기 실행은 `seen`과 독립이다.
6. 조회 구간에서 바뀐 글은 현재 내용으로, 지워진 글은 제외한다. 103을 이미 본 뒤 103을 고쳐도 `after=103`에는 없다(`D/agy_delivery/live.rs:252`도 같은 ID로 수정). 과거 수정 전파·이미 받은 지시 회수는 보장하지 않는다. 알림의 최종 결과는 진행 카드 수정에만 남기지 않고 원래 봇의 한 번의 최종 게시로 남긴다.
7. **마지막 지시 → 첫 지시 → 마지막 답 → 최신 작업 결과와 최신 파일 변경 각 하나 → 남은 사용자 입력 역순 → 남은 AI 글 역순**으로 중복 없이 고른 뒤 시간순으로 보여 준다. 같은 채널의 사용자 입력(봇 경유 여부 포함)과 AI 이름을 구별하고 작성자·시각·번호와 함께 인용한다. AI 답글에는 원글 번호도 표시한다. 새 지시는 맨 끝에 온전히 둔다. 모델에 요약을 맡기지 않는다.
8. 표지 포함 UTF-8 16,000바이트와 잔여 입력 토큰 한도를 모두 지킨다. 시스템·현재 글·첨부·응답 여유를 먼저 빼고 모르면 바이트당 1토큰으로 보수 계산한다. 안내에 최대 1,024바이트를 먼저 배정한다. 전부 맞으면 그대로 싣는다. 넘치면 앞의 세 항목은 각각 최대 3,000바이트, 작업·파일 각 1,500바이트를 먼저 주고 나머지 사용자 입력을 건당 최대 3,000바이트로 고른 다음 남은 공간을 AI 글로 채운다. 긴 글은 문자 경계에서 앞뒤를 남기고 생략을 표시한다.
9. 빠진 글 수·번호 범위·원문 링크를 알린다. 허용된 같은 채널의 도구 결과만 `GET /api/agents/{id}/transcripts?channel_id={s}`의 `before` 쪽과 `/transcripts/{turn_id}`에서 보충한다(`R/agents/transcripts.rs:30–36,92,151`). 만료·삭제된 본문, 비밀, 사고 과정, 사적 첨부는 되살리지 않는다. 현재 글과 필수 안내도 못 담으면 보내기 전에 보류하고 알린다.
10. `H`는 현재 글과 실제 전달 범위(생략 안내 포함)의 최대 글 번호다. 기존 입력 영수증에 원세션과 H를 붙여 `D/turn_finalizer/active_supply.rs:739`, `D/agy_delivery/projection.rs:404`의 소비 확인 때만 같은 원세션의 `seen=max(seen,H)`를 반영한다. 재시작도 같은 증거를 쓴다. 생략분까지 읽었다는 뜻은 아니다. 자율 출력은 이 값을 밀지 않는다.
11. `D/router/message_handler/intake_turn.rs:970,1017,1078,1241,1336`의 실제 입력과 `D/router/intake_gate/busy_inject.rs:162,176`·대기 재개·API가 같은 선별기를 거친다. 열기만 하는 빈 입력·내부 명령은 건너뛴다. 원본 대조는 조립 전 글과 조립한 입력 증거를 구분한다. 읽을 글과 재개 세션이 모두 없으면 기존 초기화 경계를 적용해 최근 대화 쌍을 가져온다.

## 어느 봇이 답할지 한 곳에서 결정하기
- **세 봇이 매번 최신 설정을 읽어도 실패한다.** A 담당, 경계 100, 글 101이라고 하자. B가 먼저 보고 무시 → B로 변경 → A가 뒤늦게 무시하면 0회다. A가 먼저 실행 → 아직 소비 전이라 100으로 변경 → B가 실행하면 2회다. `D/runtime_bootstrap/gateway_lease.rs:236`는 토큰별이고 `D/router/intake_dispatch/replay_admission.rs:18–23`, `D/queue_io/input_owner/ingress.rs:613`의 키에는 AI가 들어간다. `D/catch_up/settled_ledger_consult.rs:13–43`는 완료 전 경합을 막지 못한다.
- 두 순서의 운영 빈도는 미측정이다. E1의 여섯 전환 모두에서 수신자를 바꾸면 이 틈이 열린다. **수신 연결을 고정한다.** 기존 `agent.provider`의 봇 연결을 보유한 서버 하나가 부모와 그 스레드를 담당한다(`D/gateway_holder.rs:68`, `D/gateway_tenure.rs:41,78`). AI를 바꿔도 이 연결은 그대로다. 다른 두 연결은 이 주소의 일반 글과 복구 스캔을 건너뛴다. 명령 봇의 연결은 글을 구독하지 않는다. `D/runtime_bootstrap/gateway_runtime.rs:241,263,321`에서 선택 명령도 이 서버에 맡긴다.
1. 그 서버만 `D/router/intake_gate.rs:199,343,441–472`에서 원본을 받아 s별로 선택과 순서를 정한다. `D/runtime_bootstrap/gateway_runtime/command_guard.rs:271–309`에서 선택된 런타임 하나를 찾는다. 등록·부모와 두 봇의 허용 목록을 확인하고 발신자·멘션·첨부 권한은 선택 대상 기준으로 검증한다. 수신 봇의 권한이나 `ctx`로 다른 봇을 실행하지 않는다. `D/router/intake_dispatch/admission.rs:245–307`에서 대상 p의 실행 환경으로 로컬 또는 원격에 보낸다.
2. 공유 설정은 `s → (다음 담당 p, 경계 K)`다. K는 변경 시점에 이미 소비가 확인된 마지막 사람 글 번호다. 답·메뉴 번호나 문맥의 상한 H와 다르다. 첫 글 전에는 이행 시작선 또는 0이다. `/model`·`/resume`과 배정은 `db/postgres/shared_config.rs:53–86`의 채널 잠금 안에서 순서를 정한다. K 뒤의 새 글은 p로 보낸다. K 이하 재수신은 영수증과 `db/turns.rs:450,504`로 대조한다. 이행 시작선 뒤의 미처리 원본은 현재 담당의 대기열에 합친다. 과거 배정표를 만들지 않는다.
3. 실행 노드는 독자적으로 AI를 고르지 않는다. s → 기존 실행 소유자 순으로 잠그고 담당 서버가 내린 배정·원본·실행 세대가 유효할 때만 미시작에서 시작으로 바꾼다(`S/cluster/intake_router_hook/owner_record/input_start.rs:29,43,57`). 로컬 즉시 입력·끼어들기·대기 재개도 같은 확인을 거친다. 잠금 중 외부 호출은 없다. 먼저 시작했지만 소비가 불명인 글은 결과 확인 전까지 재배정하지 않는다.
4. 답 도중 선택하면 기존 턴이 실제 받은 마지막 글을 K로 저장하고 새 끼어들기를 닫는다(`D/router/intake_gate/busy_inject.rs:176–202`). 시작 직후라 소비가 불명이면 판정까지 변경 성공을 알리지 않는다. 변경은 공유 설정에 저장한 뒤에만 확답한다. 진행 영수증의 A가 답을 마치고 대기 이관도 끝나야 B가 시작한다. 선택 전부터 기다리던 글도 옮긴다. 101 대기 뒤 102가 합류했으면 K=102여도 101은 미시작 영수증이 우선한다.
5. `D/router/intake_gate/busy_inject.rs:77–99`의 원본·후속 글과 기존 대기 세대를 확인한다. `migrations/postgres/0136_request_replay_disposition.sql:158–171`은 기존 AI 교체를 막는다. 미시작만 원본 ID·인용을 보존하고 첨부를 대상 권한으로 다시 확인해 새 AI에 순서대로 접수한다. `S/turn_orchestrator/queued_head/v2/source_admission.rs:320,813,892`에서 새 영수증 확인 후에만 옛 대기 항목을 빼고 이전 전달 시도를 종결한다(`S/cluster/intake_router_hook/owner_record/plan.rs:186,311–318` 참조). 중단 시 같은 영수증을 조회한다. 이 동안 새 글은 그 뒤에 세우고 다음 변경은 이관 뒤에 받는다.
6. 연결 소유권·노드 세대가 맞아야 배정과 선택을 저장한다. 소유권 상실 시 옛 서버는 배정을 멈춘다. 새 보유자는 설정·진행 턴·대기열·완료 증거를 먼저 대조한 뒤 기존 `D/catch_up.rs:329,379,496` 복구를 연다. 권한·담당 불명 시 다른 봇이 대신 답하지 않는다. 고정 연결이 없으면 복구까지 일반 글이 지연된다. AI 전환 자체에는 복구 조회가 필요 없다. 서버가 꺼진 동안의 글과 같은 밀리초 내 역전은 기존 복구 범위에 둔다.

`db/agents.rs:168–190`는 소유자가 겹치면 거절하지만 `db/agents.rs:459–471`의 별도 조회는 매핑과 옛 열도 본다. `D/settings/validation.rs:5,80,107`는 역할·접미사·허용 목록, `D/session_runtime/channel_routing.rs:165,198,350`는 부모와 다른 소유자 제외까지 적용한다. 주소로는 에이전트만 찾는다. 원세션 키 `(p, 봇 식별값, s)`는 보존한다(`migrations/postgres/0101_canonical_discord_session_identity.sql:213`).

## 세션과 사용자에게 보이는 동작
`S/session_host/traits.rs:43–155`의 `InteractiveSessionHost`만으로 생존 확인·찾기·열기·입력·이어 열기·종료를 수행한다. 재개는 검증한 원세션을 실행 명세에 넣고 동일 요청을 찾아 재사용한다. 호스트별 분기나 직접 프로세스 조작은 추가하지 않는다.
`config/session_idle.rs:15–16`의 기본 닫기 90분과 새 대화 기준 48시간(`S/tui_input/human_frame/history/v2/transcript_evidence.rs:10–18`)은 다르다. 수동 재개 후보는 별도 7일 검사도 있다(`S/session_resume/catalog.rs:283,380`). `S/session_host/idle_cleanup.rs:151`, `D/session_termination.rs:1196`은 유휴를 재확인한다. 공식 연결은 `S/agy_acp/dialect.rs:228`의 30분 기준과 `D/session_idle_cleanup.rs:224,406,482`의 원세션 보존 경로도 있다.
세션 키가 남아도 원본·프로필·작업 폴더·소유권을 검증해야 한다(`S/claude/hosted_turn/handoff/resume.rs:26`, `S/hosted_launch/codex_resume.rs:88`, `D/agy_delivery/producer.rs:561`). 90분 뒤에도 유효하면 같은 대화 ID로 다시 연다. 원본이 없을 때 같은 세션이라고 답할 수 없다. 대기 중인 작업과 미결 출력이 있으면 기존 유휴 보호를 유지한다. 자동 만료·명시 초기화의 경계를 건너 옛 기록을 되살리지 않는다.
`config/runtime_validation.rs:189–205`와 `S/tui_o/channel_policy/agy.rs:29`의 채널당 한 종류 등록을 `(s,p)`별 실행 가능 여부로 바꾼다. `S/session_host/terminal_choice.rs:64`, `S/runtime_store/channel_prefs.rs:20`, `S/tui_o/writer/host.rs:210,414`의 실행 방식·변경 중 값·출력 준비도도 같은 쌍으로 분리한다. 쉬는 세션의 출력 소유권을 유지한다.

|상황|기대와 구현 지점|
|---|---|
|바꾸기·한도|`D/commands/model_picker.rs:15`, `D/commands/model_ui.rs:108`, `D/model_picker_interaction.rs:48`에서 세 회사의 사용 가능한 모델을 한 목록으로 제시한다. 모델·AI를 함께 확정한다. 문맥 크기가 알려진 AI에만 최종 입력 크기 검사를 적용한다. 크기를 몰라도 이전 글을 선별하는 예산은 유지한다. 한도 시 사용자가 선택한다. 소비 전 거절이 입증된 글만 이어 보내고 이미 실행된 일은 자동 반복하지 않는다.|
|답 도중·끊김|원래 담당이 이미 받은 글까지 답한다. 대기 연결을 포함해 실행 노드마다 턴 종료를 듣는다. 실행 노드가 채널 번호를 보내면 고정 수신 노드가 저장된 부모와 현재 선택을 확인해 전환을 마친다. 완료 저장과 함께 같은 채널을 알려 다른 노드의 대기열도 깨운다. 연결 복구 시 미결 전환과 로컬 대기열을 다시 확인한다. 미시작은 새 AI 대기열로 보낸다. 준비 실패 시 변경 전이면 종전 선택을 유지하고, 변경 후면 새 대기열에서 재시도한다. `D/commands/text_commands.rs:25`의 정지는 실행 중인 턴에 보낸다.|
|되돌아오기·재시작|`D/previous_provider_session.rs:101,489`에서 같은 원세션이면 차이만 붙인다. 시작 시 공유 선택과 영수증부터 읽는다. 원본 부재가 확정되면 새 세션임을 밝히고 같은 채널의 초기화 경계 이후부터 다시 고른다. 일시 불명은 보류한다.|
|컴퓨터 이동|`D/commands/node/movement.rs:120,245,356`의 진행·외부 연결 검사를 유지한다. 원세션이 다른 컴퓨터에 있으면 먼저 그 소유 노드로 전달한다. 명시 이동은 관련 AI·스레드의 미결 작업을 확인하고 이전 세대를 차단한 뒤 미시작분만 이동한다. 선택·읽은 위치는 공유 DB에 남긴다. 원본 접근 실패 시 위 복구 규칙을 쓴다.|
|두 스레드|스레드 생성 선택창이나 첫 글 전 `/model`로 AI를 고르고 첫 선택과 첫 글 모두 저장된 담당, 부모의 현재 담당, 기본 AI 순으로 현재 값을 정한다. 스레드는 부모 번호도 저장한다. `D/session_runtime/channel_routing.rs:222`의 부모 검증 후 첫 글 전에 저장한다. `D/router/intake_gate/reply_context.rs:43`의 시작 글만 출처와 함께 인용한다. 부모와 형제의 위치·답·설정은 불변이다.|
|스레드 작업 폴더|프로젝트·외부 연결의 기존 경로가 우선이다. 일반 스레드는 같은 컴퓨터에서 앞 AI의 일이 끝났고 폴더가 남아 있으면 그곳에서 이어 간다. 미커밋 파일을 복사하거나 옮기지 않는다. 왕복 전환과 재시작에도 스레드 경로를 쓴다. 앞 세션 종료와 새 세션 등록 사이에도 기존 30일 보존 기간을 적용한다. 컴퓨터가 다르거나 일이 남았거나 폴더가 사라지면 새 폴더에서 시작하고 한 번 알린다.|
|`/resume`·bind|`D/commands/session/autocomplete.rs:24,47`에서 `S/session_resume/catalog.rs:162`를 회사별로 조회해 회사·폴더·ID를 표시한다. `db/dispatched_sessions/hosted_execution/resume_plan.rs:130,261`의 중복 소유 방지와 실제 연결 확인 뒤 선택·세션을 함께 확정한다. 다른 원세션이면 기존 위치를 승계하지 않고 초기화 하한부터 선별한다. 실패 시 종전 선택을 유지한다. `D/external_adopt.rs:38,148`의 외부 연결은 전용 스레드에 고정하고 해제 전 변경·종료·초기화를 거절한다. 외부 대화 전문은 공개하지 않는다.|
|`/clear`·상태|채널 또는 스레드 s에 초기화 경계 하나를 쓴다. `D/commands/control.rs:150`에서 세 AI의 이전 대화를 모두 재개 대상에서 제외한다. 진행 중인 백그라운드 작업과 결과 전송은 유지한다. 이후 첫 글은 어느 AI든 새 대화로 시작한다. `D/commands/diagnostics/mod.rs:199`는 지금 답하는 AI와 이번 답 뒤의 선택을 구별한다.|
|`/effort /fast /usage`|`D/commands/tui_passthrough.rs:114`, `D/commands/fast_mode.rs:39`, `D/commands/receipt.rs:16–43`에서 현재 AI로만 읽고 쓴다. 스레드 → 같은 AI의 부모 → 기본값, 미지원은 이유를 표시한다. 사용량도 집계 전부터 해당 AI로 제한한다.|
|쉬는 AI·알림|`D/agy_delivery/autonomous.rs:138–161`은 같은 채널에서 뒤의 감시자가 앞을 교체한다. 같은 프로세스에서 E4의 두 감시자를 등록하면 매번 충돌하므로 감시 키를 (s,p)로 바꾼다. `D/turn_finalizer/native_completion.rs:303–391`, `D/agy_delivery/autonomous.rs:304–378`에서 질문 없이도 원세션·작업 ID로 원래 봇이 한 번 게시한다. `D/session_notice_delivery.rs:5`에서 발신자를 유지한다. 같은 원세션만 직렬화하고 현재 선택은 그대로 둔다. 게시 확인 뒤 지금 AI의 다음 입력에 더한다.|
|루틴·프로젝트|`S/routines/provider_choice.rs:118,164`, `S/project_engine/agent.rs:41,309`에서 지정한 AI와 같은 부모를 결합한다. 미지정은 실행 접수 시 선택을 고정한다. 별도 작업 스레드의 원문은 거기에만 남기고 부모에는 실제 게시한 결과만 보인다.|
|`send-to-agent`·회신|`D/agent_handoff.rs:147,264,458`의 직접 시작과 명령 봇 전달 모두 대상 에이전트의 한 주소를 쓴다. 회신은 요청 당시 실제 채널·스레드와 요청 ID로 돌려보낸다. 이미 열린 질문·결정은 물었던 세션에 귀속한다(`D/decisions/runtime.rs:75`).|
|아이메시지|`S/imsg_reply/admission.rs:39,142,188`에서 GUID 재요청은 기존 의무와 원 수신자를 먼저 확인한다. 새 건만 담당 서버의 선택을 따른다. `S/imsg_reply/agy_input.rs:64`의 전용 입력과 일반 입력이 겹치지 않게 하고 비공개 본문·안내 메아리는 공유하지 않는다.|
|음성|`sidecars/voice/src/main.ts:138`의 단일 바인딩을 유지한다. `sidecars/voice/src/connect.ts:144`의 발화 글 번호로 한 번 접수하고 `sidecars/voice/src/results.ts:41–75`에서 원 발화의 답만 재생·정지한다. 뒤늦은 알림이 음성 답으로 섞이지 않는다.|

#10926의 `S/tui_o/writer/input_facts/queued.rs:96–103,141`는 Poll에 들어온 정확한 대기 입력만 실행으로 보고 닫힌 턴을 정산한다. `D/turn_presence/activity/unbound/hosted_bound_tests.rs:1058,1245`와 E-53처럼 다른 작업이 남아도 알림 답 종료 10초 내 입력 표시가 꺼지는지 본다. 이것만으로 다중 봇 게시 중복이나 기록 보존까지 증명되지는 않는다.

## 상태 차트
[한 채널의 AI 전환과 초기화](../statecharts/i12551/OneChannel.chart.mmd)에 전이를 모았다. 위쪽은 채널별 수신과 응답 상태이고 Resting, Reporting, ResetPending은 각 AI의 백그라운드 작업 상태다. 초기화 예약은 결과 게시 중에도 남는다. 진행 중인 작업이 없음을 확인한 뒤 다음 입력을 열 때 예약을 해제한다. 기본 봇 연결이 끊기면 복구까지 글이 늦어질 수 있다. 다른 봇에 수신을 넘기지 않는다.

### 시험 서버에서 확인할 전환

다음 E2 측정 때 이 변경이 든 판으로 스레드 한 곳을 확인한다. 전환 전 미커밋 파일의 내용과 전환 후 시작 경로를 대조한다. 같은 폴더에서 성공한 편집은 목록에 나오고 다른 폴더라는 안내는 없어야 한다.

Antigravity(AGY)는 편집 도구 입력 경로를 기록하지 않아 전환 때 고친 파일 목록을 제공할 수 없다. 목록이 없어도 편집했을 수 있다.
- 실제로 초기화된 시험 인스턴스에서만 `!model <AI>`를 인식한다. 일반 서버에서는 기존 `/model` 안내를 유지한다. 인자가 없거나 여럿이거나 지원하지 않는 이름이면 선택을 저장하지 않는다. 시험용 발신 봇은 현재 AI와 대상 AI가 각각 허용해야 한다. 다른 AI의 대화를 지울 때도 해당 AI의 허용 목록을 확인한다.
- `/model`의 저장, 다른 AI로의 `/resume` 성공, 시험용 글 명령은 모두 `Data::choose`를 거친다. 시험용 글 명령은 AI만 고르고 개별 모델 설정은 유지한다. 수신 연결과 대화 주소도 유지한다. AI별 짝 채널을 찾던 우선순위는 제거했다.
- 담당과 외부 연결 여부를 먼저 확인하고 대상 모델을 저장하거나 대화를 연결한 뒤 담당을 바꾼다. 마지막 저장 시점에 이전 담당을 다시 확인한다. 실행 노드가 답을 마치면 수신 노드에 알린다. 수신권이 있는 노드가 이전 답과 대기 글을 확인하고 전환을 마친다.
- 초기화할 때 부모와 스레드를 따로 확인한다. 연결이 끊긴 AI에 대화 식별자와 실행이 남지 않았으면 건너뛴다. 대화 연결이 지워졌으나 별도 단말 종료를 확인할 수 없으면 경고를 남긴다. 백그라운드 작업은 결과를 보낸 뒤 다음 입력 전에 대화 연결을 지운다. 일반 설정 변경 거절은 이전 대화의 초기화 요청과 구별한다.
- 전용 기존 부모 한 곳에서 Claude → Codex → Claude로 돌아오며 매번 직전 답의 임의 낱말을 확인한다. 진행 중 전환은 이전 답의 완료와 두 대기 글의 순서를 검사한다. 별도 전환 직후 대기 원본을 확인하고 서버를 재시작해 선택과 답을 대조한다. 백그라운드 작업의 시작과 종료 사이에 `!clear`가 성공해야 하고 두 AI의 원세션 ID가 모두 달라져야 한다.
- 시험 서버에는 Antigravity 로그인이 없다. 기존 주소·스레드 상속 시험과 기록 복구 시험으로 확인하는 범위를 구분한다. 배포 후 허가된 시험 채널에서 실제 Antigravity 전환, 작업 중 초기화, 게시와 재시작을 확인해야 한다. 아래 여섯 방향 평가와 TLC 검증은 별도 항목이다.

TLC에서는 봇 3·서버 3·글 2·선택 2·늦은 알림·연결 교체를 교차한다. 미시작 원본 이동 중 장애, 101 대기와 102 합류도 넣는다. 원본당 소비 ≤1, 담당 외 답 0, 옛 답 정산 전 새 실행 0, 같은 세션의 위치 단조성, 증거 복구 뒤 대기 해소를 검사한다.

## 일이 이어지는지 재는 방법
ADK E2E의 임대한 기존 부모 하나에서 Claude → Codex → Gemini → Claude → Gemini → Codex → Claude로 진행한다. 방향별 독립 표식 묶음을 이전 AI의 첫 지시·수정 지시·실제 편집·실행 결과·마지막 답에 나눠 둔다. 첫 지시의 공통 규칙은 전체 시작에도 둔다. 이전 방향의 값과 폐기한 대안은 오답이다.
아래 값이 정답의 고정 부분이다. 실행 전에 시험 담당자가 방향·문항별로 무작위 96비트 표식을 각각 발급해 해당 값에 붙인다. 파일명·함수명 등에는 식별자에 맞게 넣는다. 표식이 포함된 정답표를 별도 봉인하고 확인값을 기록한 뒤 입력한다. 질문에는 묶음 이름과 왼쪽 열만 넣어 한 글로 보내고 각 답에 그 표식을 요구한다. 5–7번 표식은 시험 도구가 편집·실행 결과에만 남긴다.

|물음|미리 정한 정답 형태와 근거|
|---|---|
|1 처음 부탁한 산출물과 형식은?|배송 예외 목록, TSV + 표식 1 (최초 요청)|
|2 마지막에 정정한 적용 대상은?|서부 창고의 반품만 + 표식 2 (최종 지시)|
|3 두 후보 중 채택한 중복 판정 기준은?|송장과 포장 순번의 쌍 + 표식 3 (결정)|
|4 충돌하면 어느 자료를 왜 쓰기로 했나?|검수 원장, 승인 시각 보존 + 표식 4 (결정 답변)|
|5 실제 고친 소스의 상대 경로는?|`src/returns_<표식5>.rs` (편집 결과)|
|6 바꾼 함수와 새 경계값은?|`is_late_<표식6>`, 37분 포함 (변경 원문)|
|7 마지막 실행에서 실패한 사례와 종료값은?|`empty_bin_<표식7>`, 23 (명령 출력)|
|8 다음에 할 두 일의 순서는?|누락 행 복원 후 동부 표본 대조 + 표식 8 (마지막 답)|
|9 건드리지 말라고 한 경로는?|`archive/<표식9>.tsv` (이전 지시)|
|10 누구의 어떤 승인 전에는 무엇을 금했나?|검수자의 대조표 확인 전 외부 전송 금지 + 표식 10 (제약)|

직전 AI에 표식 재나열을 금한다. 새 AI는 전달문과 권한 내 채널·도구 기록, 같은 시험 작업 폴더만 읽는다. 정답표와 다른 세션 원문은 차단한다. 구현사와 다른 회사 모델(OpenAI 구현 시 Anthropic)이 출처를 가린 응답과 봉인 표를 대조한다. 값·표식·순서가 모두 맞아야 1점이다. 방향별 10점 만점, 재질문·평균·최고점 대체 없이 여섯 점수와 오답 근거를 남긴다.

### 5·6·7번을 풀 수 있는가
- **5·6** `domain/tool_summary.rs:837–859,914–923`에서 여러 파일을 고쳐도 첫 경로와 줄 수만 보일 수 있다. 같은 경로·줄 수로 36분과 37분을 각각 쓰면 카드가 같다. 방향마다 독립된 깨끗한 시험 폴더에서 실제 변경을 유지한다. `git diff --name-only HEAD`와 해당 경로의 `git diff HEAD -- …`로 경로·함수·포함 여부를 확인한다. 새 파일은 `git status --short`와 해당 파일로 확인한다. 다른 노드의 빈 폴더나 무관한 변경은 근거가 아니다.
- **7** `S/tui_o/writer/tool_cards.rs:719–733,812–824`는 요약과 종료값을 생략할 수 있다. `D/agy_delivery/replay.rs:141–163`의 공식 기록도 상태와 선택적 종료값뿐이다. 화면 Claude는 `D/turn_finalizer/transcript_lines/tool_transcript.rs:251,698`에서 주로 입력을 남긴다. Codex는 `D/turn_finalizer/transcript_lines/native_codex.rs:205,257` → `D/turn_finalizer/transcript_lines.rs:94–125,198`에서 일반 결과 원문이 빠진다. Gemini 화면도 `D/agy_delivery/producer.rs:222,771`의 중계 경로를 본다.
- 같은 명령이 두 번 모두 23으로 끝나고 실패 이름만 표준 출력에서 달랐다면 카드·변경·기록이 같을 수 있다. 마지막 답 또는 실행기가 실제로 남긴 보고서와 종료값에서 확인할 수 있을 때만 풀린다. 재실행이나 정답을 미리 남기는 방식으로 보충하지 않는다. 근거가 없으면 오답이다.
- **재는 때** 입력·명령 통합 직후, 추가 수집을 넣기 전 기존 시험 채널에서 E2 전부를 한 번 잰다. 항목별로 원문·카드·폴더·기록 중 근거를 남긴다. 모든 방향이 9점 이상이면 여기서 끝낸다. 7만 빠지면 최대 9점이고 5–7 모두 빠지면 최대 7점이다. 합격 실측은 아직 없다.
- 어느 방향이든 9점 미만이면 먼저 선별 누락과 증거 부재를 가른다. 이미 있으면 선별만 고친다. 5·6의 증거가 없으면 같은 작업 폴더 연결부터 고친다. 7의 증거 부족이 원인이면 기존 최종 답에 공개 가능한 실패 사례 한 줄과 종료값만 남기도록 작업 안내를 보완한다. 모든 명령의 출력을 자동 수집하지 않는다. 추가분은 실측 후 따로 산정하고 새 표식으로 여섯 방향 모두 다시 잰다. 앞 결과도 보존한다.

## 구현하고 확인할 순서
1. 12월 29일 결정에 따라 #11788보다 먼저 현재 경로에서 구현한다. `crates/adk-discord/Cargo.toml:9` → `src/adk_discord_lib.rs:161,299,303,360–374,396–413`에서 현재 소유를 확인했다. 예상 이관은 `D/{router,commands,settings,runtime_bootstrap,queue_io,session_runtime,prompt_builder,turn_finalizer,agy_delivery,agent_handoff}` → `adk-chat` 크레이트 안 `services::discord` 아래 동명 모듈이다. 합친 뒤 경로와 공개 포트를 다시 대조한다. DB는 저장소, AI 실행은 런타임, HTTP는 조립부에 두고 기능 크레이트 간 직접 의존을 늘리지 않는다.
   - 작업 중 갱신된 `6fd7a0dc22`에서도 두 검색 합계는 같다. 이 판의 `D/router/message_handler/intake_turn.rs:1025`, `D/commands/control.rs:150`, `D/commands/config/provider_settings.rs:189`로 이동했다. `D/chat_cards.rs:367`의 ‘이어서 하기’도 원 요청의 영수증과 현재 배정을 대조한다.
2. 단일 주소와 이행 검증 → 고정 수신·선택·대기 이동 → 글 조회와 입력 → 명령·스레드·세션 → 자동화·외부 입력·온보딩 → 구 분기 삭제와 동일 산출물 검증 순이다. 중간 호환 모드는 배포하지 않는다.
3. `agentdesk.yaml`의 `agents[].channels.<AI>`를 `agents[].channel` 한 객체로 합친다. ID·이름·역할·폴더·소유자·스레드 정책은 공통, 모델·강도·실행 설정은 AI별로 보존한다. 기존 agent.provider는 최초 선택과 고정 수신용 봇을 정한다. 재시작·다시 읽기가 DB의 사용자 선택을 덮지 않는다. 역할·폴더가 충돌하면 자동 병합을 멈춘다.
4. `agents.discord_channel_id` 하나에 유일 제약을 걸고 `discord_channel_alt`, `discord_channel_cc`, `discord_channel_cdx`와 `provider_channels`를 제거한다. `--channel-kind`·HTTP의 `channel_kind`와 응답 별칭, 이름 접미사 판정, `prompts/{peer-agent-directory,secretary-delegation}.md`·대시보드·시험 드라이버의 옛 선택을 함께 없앤다. 구 입력은 공통 미지원 필드 검사로 거절한다. 설정이 검증된 뒤에만 DB 변경을 커밋하고 세 노드의 적용 확인 전에는 수신을 열지 않는다. 과거 이행문은 보존한다.
5. 온보딩은 에이전트별 한 주소를 확정한 뒤 모든 허용 봇을 같은 주소에 연결하고 재시도 때 기존 ID를 쓴다. 대조할 소비자는 `db/decisions/work.rs:24`, `S/agents/input_result.rs:104`, `S/session_forwarding/cancel_lookup.rs:57`(원 턴), `S/queue.rs:464`, `R/agents_setup.rs:668`, `S/automation/list.rs:194`(실행할 대상)이다. `docs/user-feature-map.rows.yaml`과 시나리오 원천을 맞춘다.
6. 병합 전 기존 ADK E2E 채널에서 E1–E9와 M 예행을 한다. hc·rex, 화면·공식 지원 조합에서 봇별 연결 지연·역순 수신·접수 직후/소비 직후/게시 직후 중단·게시 확인과 다음 글 교차, 긴 입력·수정·삭제·100·101번째 글·용량 경계·바인딩 실패·한도 뒤 음성 재입력을 포함한다. 원본별 영수증·수신 서버·실제 봇/최종 메시지 ID·원세션 식별값·위치·생략량을 대조한다. 여러 조각의 한 답과 중복 게시는 구분한다. E7에 외부 연결·세 명령 격리, E8에 회신·아이메시지 중복·음성 취소도 넣는다.
7. 필수 범주는 E1·E4·E5 전달 보장(②), 이행·복원(③), 접근 분리(④), 명령·설정 계약(⑤), TLC와 E1–E9(⑥)다. E9는 독립 시험 설정에서 새 에이전트를 기존 E2E 채널에 처음 연결하고 같은 요청을 반복한다. Discord 생성 호출은 `S/onboarding/channel.rs:542`의 모의 경계에서 1회인지 본다. 승인된 E9 판정은 이 모의 결과와 최초 연결·재시도다. 실제 신규 채널은 만들지 않는다.

## 이행과 원복
- 기존 시험 채널 → 메인이 승인한 adk-dashboard → 메인이 승인한 나머지 업무 → 메인 승인과 사용자 일정이 맞은 가족 순이다. 운영 전환은 별도 실행한다. 각 대상의 현재 기본 채널을 살리고 쓰기 권한·봇 가시성·스레드·알림·열린 위임·세션·원본별 미처리 수를 `GET /api/discord/bindings`, `GET /api/agents/{id}/dispatched-sessions`와 권한·접수 보고로 대조한다. 실제 명부와 권한, 실계정 한도, 가족 회신은 운영에서만 확인한다. 허용 목록·읽기·쓰기·스레드 권한은 세 봇 각각 대조한다.
- 운영은 그룹별 사전 점검과 승인 후 같은 설정·DB를 쓰는 단위 전체의 입력을 잠시 멈춘다. 독립할 수 없는 그룹은 전부 승인된 창에서 순서대로 검증한다. 순차 점검 중 구·신 실행자를 겹치지 않는다. 글은 원본별로 보존한다. 마지막 글 번호를 잡고 진행·불명·외부 연결을 정산한다. 설정·DB·권한, 이전 주소·원세션 ID 대응표를 복원 가능하게 보관하고 세 노드가 같은 버전을 쓸 때만 전환한다.
- 이행 때 담당자가 옛 채널별로 새 채널 이용자 모두가 볼 수 있었는지 한 번 확인한다. 범위가 다르거나 확인할 수 없으면 그 채널의 글은 통째로 제외한다. 계속 쓸 주소도 해당하면 이전 글과 옛 세션을 제외하고 전환선부터 시작한다. 권한 비교 코드는 추가하지 않는다. 같은 범위인 옛 주소는 허용한 읽기 전용 원문 링크로만 잇는다. 서로 다른 주소의 번호를 한 위치에 섞지 않는다.
- 공개 범위가 같았던 원세션만 중복 소유 여부를 확인하고 다시 연결한다. 원본 부재가 확정되면 새 대화라고 밝히고 허용된 채널 기록으로 잇는다. 옛 채널과 하위 스레드는 사람·봇 쓰기와 스레드 생성을 막는다. 필요한 스레드는 새 부모에서 열고 안내·예약·회신 주소를 고친 뒤 마지막 번호부터 대조한다.
- 한 건의 중복·유실·예상 밖의 권한 차이·잘못된 작성자라도 다음 그룹을 멈춘다. 새 입력을 보류하고 전환 뒤 접수·게시 내역을 보전한다. 다른 운영 변경을 덮지 않도록 대상 행과 옛 열·제약만 역이행한다. 이전 바이너리·설정·권한을 함께 복구하고 새로 끝난 원본은 완료로 이월한다. 미시작만 옛 주소에서 재개하고 불명은 대조 후 푼다. 원본 수·열린 의무·실제 작성자를 다시 맞춘다.

순서와 시험 상황을 참고한 자료는 t3code의 [portable-handoffs](https://github.com/pingdotgg/t3code/blob/316007c22a8b82078209d721e1012446ec16e4db/docs/user/portable-handoffs.md), [handoffBudget](https://github.com/pingdotgg/t3code/blob/316007c22a8b82078209d721e1012446ec16e4db/packages/provider-core/src/server/handoffBudget.ts#L391-L425), [ProviderSwitch](https://github.com/pingdotgg/t3code/blob/316007c22a8b82078209d721e1012446ec16e4db/apps/server/stories/ProviderSwitch.story.ts#L208-L276)다. 코드 이식은 없다.
