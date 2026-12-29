# 한 에이전트의 같은 채널에서 Claude·Codex·Gemini로 이어 일하기

Refs #12551 · 설계만 · 착수 시 `origin/main 6eba7cdc06dd` 기준. 아래 경로는 현재 코드, 숫자는 줄 번호, 변경량과 시험은 구현 계획이다. 시험 서버 실측은 아직 없다.
**결정** 한 채널의 공개 기록을 정본으로 삼는다. 입력을 실제로 넘길 때마다 그 대화에서 해당 AI가 아직 받지 않은 기록을 앞에 붙인다. 다른 AI를 고르는 순간에는 기록을 복사하거나 세션을 닫지 않는다.
`s`는 실제 채널 ID다. 스레드는 자기 ID를 쓴다. `p`는 Claude·Codex·Gemini(내부 Antigravity/agy) 중 하나다. Rust 파일은 `src/` 아래이며 `S/`는 `services/`, `D/`는 `S/discord/`, `R/`는 `server/routes/`다.
- AI별 주소와 전환 때마다 만드는 요약은 회신 오류를 남기고 원문을 잃으므로 버린다.
- 모든 세션에 매번 보내는 방식은 쉬는 AI를 깨우고 같은 일을 다시 실행할 수 있어 버린다.
- 봇별 현재 설정 검사만으로 보내는 방식은 변경 전후 수신 시차가 생기므로 버린다.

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

① 523/340, ② 734/256이다. 75파일 합계는 1,257/596, 순감 661줄이다. 목록 밖 예상치를 더한다.
- 설정·시작·검사 220/140 (`config/agent_memory.rs:40`, `config/agent_channels.rs:35`, `S/settings/startup.rs:17`, `D/agentdesk_config.rs:98,312`). 프로젝트 경로와 격리 설정은 명시적으로 보존한다.
- 수신·복구 165/470, 기록·선별·조회 90/530, DB 이행 55/310, 명령·세션 70/295, 예약·회신·외부 입력 65/215, 대시보드·프롬프트·문서 85/100, 기존 시험 적응·E2E 105/425.
- 합계 **삭제 2,112, 새 작성 3,081, 순증 969줄**. 별도로 수신 검사 90·공통 입력 조립 30·세션 목록 40줄 이동 예상(양쪽 각 160, 순증 0). #11788 자체 이동과 자동 생성물은 제외한다.
- DB·접수 완료 시와 입력·명령 통합 시, 커밋 직전에 기준과 `git diff --numstat -M`을 대조해 순수 이동을 빼고 남은 작업의 예상치를 더한다. 신규 4,622줄 또는 순증 1,454줄부터(예상의 1.5배 초과) 즉시 메인에 원인과 실측·잔여량을 알린다.

## 이슈 완료 기준 원문과 확인 방법
- [ ] 시험 채널 하나에서 세 AI를 번갈아 여섯 번 바꿔도 고른 AI만 답하고 빠지거나 두 번 온 답이 0건이다(실측)
- [ ] 바꾼 뒤 앞 대화의 지시, 결정, 고치던 파일, 남은 일을 묻는 정한 물음 10개 중 9개 이상을 맞힌다(여섯 방향 각 1회)
- [ ] 원래 AI로 돌아오면 원래 세션이 이어지고 그동안의 내용만 더해진다(실측)
- [ ] 바꾼 뒤 앞의 AI가 돌려 둔 백그라운드 작업이 끝나면 결과가 채널에 한 번 나오고, 지금 AI가 다음 글에서 그 결과를 안다(실측)
- [ ] 답하는 중에 바꾸면 그 답이 끝난 뒤 바뀌고, 기다리던 글은 새 AI가 한 번씩 받는다(실측)
- [ ] 서버를 다시 켜거나 다른 컴퓨터로 옮겨도 지금 AI와 어디까지 봤는지가 남는다(각 1회 실측)
- [ ] /resume 에서 다른 AI의 대화를 고르면 AI도 함께 바뀌고, /clear 와 /status 가 지금 AI 기준으로 맞게 나온다(실측)
- [ ] 한 채널의 두 스레드에서 서로 다른 AI가 동시에 일하고, 루틴과 프로젝트는 정한 AI로 돈다(실측)
- [ ] 새로 온보딩하면 에이전트마다 채널이 하나 생긴다(시험 서버 실측)
- [ ] 에이전트가 모두 채널 하나로 옮겨지고, 채널을 cc 와 cdx 로 나누던 설정과 코드가 지워진다

|위 순번|구현할 경계|실측 시나리오와 통과선|
|---|---|---|
|1|`D/router/intake_gate.rs:199,343`, `db/turns.rs:485`|E1 여섯 전환에서 글별 접수·소비·최종 답의 원본 ID와 봇 작성자를 대조한다. 다른 봇·유실·중복 모두 0건|
|2|`D/router/message_handler/intake_turn.rs:1017`, `D/prompt_builder/channel_recent_context.rs:95`|E2 아래 10문항을 매 방향 한 번씩 채점해 각각 9점 이상|
|3|`D/commands/session/resume_key.rs:31`, `D/agy_delivery/producer.rs:561`|E3 왕복 전후 같은 원세션 ID, 그 사이 기록만 입력됨. 90분 유휴 전후와 공식 연결 30분 후의 원 ID도 각각 대조|
|4|`D/turn_finalizer/active_supply.rs:1468`, `D/agy_delivery/replay.rs:403`|E4 전환 전 시작한 작업의 예측 불가능한 시험 표식이 원래 봇 답에 1회, 다음 AI의 첫 답에도 정확히 등장|
|5|`D/router/intake_gate.rs:671`, `D/model_picker_interaction.rs:183`|E5 응답 중 앞뒤로 쌓인 두 글과 선택 명령을 섞고 재시작한다. 옛 답 완료 → 적용 → 새 봇이 두 글 순서대로 각 1회|
|6|`S/runtime_store/channel_prefs.rs:20`, `D/commands/node/movement.rs:245`|E6 재기동·다른 노드 이동 각각 1회, 전후 선택·AI별 경계 비교 후 누락·재전송 확인|
|7|`D/commands/session.rs:19`, `D/commands/control.rs:34`, `D/commands/diagnostics/mod.rs:181`|E7 타사 대화 선택 뒤 상태·답·초기화 범위를 대조하고 나머지 두 세션도 다시 확인|
|8|`D/router/intake_gate/reply_context.rs:32`, `S/routines/provider_choice.rs:118`, `S/project_engine/agent.rs:309`|E8 두 스레드 실행 시간 겹침, 서로 다른 작성자, 형제 표식 노출 0건, 예약·프로젝트별 지정 AI 일치|
|9|`S/onboarding/channel.rs:283`, `S/onboarding/mod.rs:1182,1675`|E9 시험 서버에서 새 에이전트별 할당 1개, 재시도 추가 0개. 아래의 실제 생성 제약을 적용|
|10|`db/agents.rs:10,259,459`, `D/agent_handoff.rs:246,543`, `R/agents.rs:537,596`|M 이행 전후 전체 명부와 쓰기 가능 채널을 1:1 대조한다. 옛 채널 쓰기·옛 설정·분기·현재 스키마 잔존 0건|

## 현재 기록만으로는 작업 결과가 부족하다
- `db/session_transcripts.rs:9,25,488,607–627`는 90일 보관, 턴별 질문·답·이벤트를 저장하나 같은 턴을 덮어쓰거나 대체한다. `db/session_transcripts/event.rs:8–52`에는 도구 종류가 있지만 파일 변경 전용 항목은 없다.
- `db/session_transcripts/channel_clear_boundary.rs:122,179–198`는 채널 전체 경계와 양쪽 글이 있는 최근 쌍을 사용한다. `D/prompt_builder/channel_recent_context.rs:105–136`는 재개 시 통상 생략한다. 답만 있는 알림과 늦게 고친 답이 빠지므로 글 번호·턴 ID·시각·기존 행 번호 어느 것도 단독 경계로 쓸 수 없다.
- 화면 Claude는 `D/turn_finalizer/transcript_lines/tool_transcript.rs:251,698`에서 사용량과 도구 입력을 얻는다. Codex는 `D/turn_finalizer/transcript_lines/native_codex.rs:84,146,205,257`에서 일부 작업 시간과 결과를 변환해도 `D/turn_finalizer/transcript_lines.rs:94–125,198`에서 일반 user/tool_result 원문을 저장하지 않는다. `D/turn_finalizer/native_completion.rs:573–612`도 빈 답은 건너뛴다.
- 공식 방식 세 회사는 `S/agy_acp/dialect.rs:49`, `D/agy_delivery/replay.rs:140–203`에서 도구명·상태·종료 코드 중심이다. Gemini 화면은 같은 중계기의 화면 실행을 쓴다(`S/session_host/surface_policy.rs:49`, `D/agy_delivery/producer.rs:222,771`). `D/agy_delivery/projection.rs:319–354`는 출처와 이벤트가 있어야 쓴다. 어느 쪽도 모든 도구 출력과 실제 파일 변경을 복원하지 못한다.
- 두 수집기에서 성공이 확인된 편집의 상대 경로·동작·변경 원문 일부, 명령의 종료값·결과 원문 일부를 도구 호출 ID와 묶어 같은 이벤트 형식으로 보강한다. 명령 인자만으로 성공을 추정하지 않는다. 결과가 없는 경우 ‘미관측’과 권한 내 확인 경로를 남긴다. 다른 작업의 변경이 섞이는 전체 작업 폴더 비교는 쓰지 않는다.

### 저장과 전달 규칙
1. 공유 DB의 `channel_choice(s)`에 지금 AI와 설정 버전, `channel_seen(s,p)`에 마지막으로 전달한 기록 위치 하나를 둔다. 위치는 원세션 ID·초기화 세대에 귀속한다. 기존 초기화 하한은 (s,p)별로 나눠 새 세션에서도 유지한다. 채널·역할은 에이전트에, 실제 세션은 종전 `(p, 봇 식별값, s)`에 둔다(`migrations/postgres/0101_canonical_discord_session_identity.sql:213`). 봇 교체가 새 화자로 오인되지 않게 선택은 봇과 분리한다.
2. 정본은 채널에 공개된 원문과 그 턴에서 공유 가능한 작업 증거다. 기존 transcript 저장 트랜잭션에 `channel_history(s,seq,origin,revision,part,turn,source_session,kind,본문 또는 불변 참조)`를 붙인다. 같은 s의 선택 행을 잠근 뒤 번호를 발급해 커밋 순서를 보존한다. `(s,origin,revision,part)` 유일, 재시도는 같은 내용만 허용한다. 수정 가능한 행만 참조하면 과거 판을 잃는다. 보관·삭제 기한은 원문과 같다. 본문이 만료돼도 순번은 재사용하지 않는다.
3. 대기 글은 접수함에만 둔다. 소비가 확인된 원래 입력, 게시가 확인된 답·도구 증거를 각각 한 번 기록한다. 입력에 앞서 붙인 기록은 다시 저장하지 않는다. 게시와 DB 사이 장애는 기존 전송 영수증으로 보완한 뒤 다음 입력을 연다. 실패·중단은 실제 공개된 부분과 결과만 표시한다. 알림처럼 질문 없는 답도 독립 항목이다. 원문 참조가 없는 결과도 같은 이력에 쓴다.
4. 전달 직전 같은 s에서 읽은 상한 H를 고정한다. 처음이면 초기화 하한(없으면 0)에서 시작한다. `(seen,H]`에서 현재 원본, 이미 그 원세션이 직접 받은 입력·생성한 답, 중복 인용을 뺀다. 타 세션이 쓴 같은 회사 답은 남긴다. 같은 세션이라도 직접 보지 못한 수정·삭제는 원문 대신 최신 정정·삭제 표시를 쓴다. 늦은 기록은 H 뒤에 남는다.
5. **마지막 지시 → 마지막 답 → 첫 지시 → 최신 작업 결과와 최신 파일 변경 각 하나 → 최근 대화 역순 → 남은 작업 역순**으로 중복 없이 고른 뒤 시간순으로 보여 준다. 작성자·시각·번호와 함께 과거 인용으로 구획하고 새 지시는 맨 끝에 온전히 둔다. 모델에 요약을 맡기지 않는다.
6. 표지 포함 UTF-8 16,000바이트와 잔여 입력 토큰 한도를 모두 지킨다. 시스템·현재 글·첨부·응답 여유를 먼저 빼고 모르면 바이트당 1토큰으로 보수 계산한다. 안내에 최대 1,024바이트를 먼저 배정한다. 전부 맞으면 그대로 싣는다. 넘치면 앞의 세 항목은 각각 최대 3,000바이트, 작업·파일 각 1,500바이트를 먼저 주고 남은 몫을 역순으로 채운다. 긴 글은 문자 경계에서 앞뒤를 남기고 생략을 표시한다.
7. 빠진 수·범위와 `GET /api/agents/{id}/transcripts?channel_id={s}&after_seq={n}&through_seq={H}`의 다음 쪽, 개별 `/transcripts/{turn_id}` 읽는 법을 붙인다(`R/agents/transcripts.rs:92,151` 확장). 새 범위 인자와 상세 모두 같은 채널·에이전트·접근권·삭제·초기화 경계를 서버에서 검증한다. 원시 도구 인자, 비밀, 사고 과정, 사적 첨부·타 채널 원문은 제외한다.
8. `seen`은 원문 또는 생략 안내를 **전달한 범위**다. 생략분을 실제로 읽었다는 뜻은 아니다. 원문 전부를 읽었는지 한 숫자로 표현할 수 없다. 현재 글·필수 안내조차 안 맞으면 전달 전 보류하고 알린다. 만료 구간은 복구 불가로 밝힌다.
9. 기존 입력 영수증에 `(s,p,세대,원세션,origin,H,선택한 버전들)`을 결속한다. 호스트 쓰기·전송 성공만으로 전진하지 않는다. 같은 입력의 소비 증거와 함께 같은 세대의 위치만 `max(seen,H)`로 갱신한다. 소비 전 실패는 위치를 유지하고 불명은 대조까지 보류한다. 재시작 때 같은 영수증을 재적용한다. 자율 턴이 생겼다고 위치를 끝으로 옮기면 그 앞의 타사 답이 빠진다.
10. `D/router/message_handler/intake_turn.rs:970,1017,1078,1241,1336`의 실제 입력과 `D/router/intake_gate/busy_inject.rs:162,176`·대기 재개·API가 같은 선별기를 거친다. 열기만 하는 빈 입력·내부 명령은 건너뛴다. 원본 대조는 조립 전 글과 조립한 입력 증거를 구분한다. 기존 최근 쌍 주입을 대체한다.

예를 들어 Claude가 20까지 받은 뒤 Codex의 답이 21, 쉬던 Claude의 결과가 22가 되면 Claude는 돌아와 21만 받는다. Codex는 다음 글에서 22를 받는다. 22가 상한을 잡은 뒤 확정됐다면 다음 입력 차례에 붙는다. 상한에서 빠진 결과는 조회 전까지 내용을 안다고 볼 수 없다.

## 세 봇과 세 컴퓨터가 같은 글을 볼 때
`db/agents.rs:168–190`는 소유자가 겹치면 거절하지만 `:459–471`의 별도 조회는 매핑과 옛 열도 본다. `D/settings/validation.rs:5,80,107`는 역할·접미사·허용 목록, `D/session_runtime/channel_routing.rs:165,198,350`는 부모와 다른 소유자 제외까지 적용한다. `D/runtime_bootstrap/gateway_runtime/command_guard.rs:271–309`는 두 후보가 맞으면 명령을 거절한다. 명령 봇도 같은 선택 행으로 런타임 하나를 찾아 그 봇의 허용 목록과 호출자 권한을 검증한다.
`D/runtime_bootstrap/gateway_lease.rs:236`는 연결 토큰별 잠금이다. `domain/intake_identity.rs:15,30`, `D/router/intake_dispatch/replay_admission.rs:18`, `D/queue_io/input_owner/ingress.rs:613`은 AI별이다. 옛 봇이 변경 전, 새 봇이 변경 후 읽으면 둘 다 통과한다. 반대 순서면 둘 다 무시한다. 개별 연결의 재수신·실행 노드 교체도 이 틈을 만든다.
`db/intake_outbox.rs:139`의 시도 번호 중복 방지와 열린 경로 제한, `D/catch_up/settled_ledger_consult.rs:13`의 완료 확인만으로는 로컬 즉시 입력과 서로 다른 AI의 미완료 실행을 막지 못한다. 관찰·배정·실행을 분리한다.

1. **접수** `D/router/intake_gate.rs:199–343,441–472`에서 등록·부모·발신자·권한·출처를 검증한다. 기존 AI 불일치·원격 담당 조기 반환을 공통 접수 뒤로 옮긴다. 세 연결 모두 관찰 가능하되 `(s,입력 출처,원본 ID)` 하나로 공유 DB에 먼저 넣는다. Discord는 세 봇·재수신·과거 조회 모두 출처가 discord다. 첨부는 이 키로 보존하고 배정 후 해당 AI의 접근권을 확인한다. 봇 답·작업 카드·메아리는 다시 받지 않고, 허가된 명령 봇의 전달만 원 요청 ID로 받는다. 서로 다른 수신자별 권한을 합치지 않는다.
2. **보관** `migrations/postgres/0136_request_replay_disposition.sql:33–38`, `migrations/postgres/0164_intake_routing_custody.sql:1–19`의 영수증을 확장한다. 아직 배정하지 않은 글·설정 요청을 기존 접수함에 보관한다. 이 유형에만 실행자·AI 미정이 가능하도록 제약과 복구 조회를 함께 바꾼다. 원본별 유일 키와 묶음의 각 원본을 보전한다. 후속 전달 시도는 같은 영수증을 참조한다.
3. **실행** `D/router/intake_dispatch/admission.rs:90,322`에서 s 행 → 현 AI의 소유 행(`S/cluster/intake_router_hook/owner_record/input_start.rs:29`) 순으로 잠근다. 미실행 맨 앞 글 하나만 선택 버전·p·담당 노드 세대·턴 번호와 결속한다. s당 진행 중인 일반 턴 한 건만 허용한다. 끼어들기는 같은 턴에 소비가 확인된 경우만 합류한다. 커밋 뒤 그 봇의 실행자만 시작한다. 잠금 중 외부 호출을 하지 않는다. 타 노드와 로컬은 같은 절차를 쓰고 보낸 연결로 되돌아올 필요가 없다.
4. `D/turn_finalizer/native_prepare.rs:9–41`과 `D/agy_delivery/producer.rs:1256`에서 권한·세대·원본을 재확인하고 실행 직전 배타적으로 시작을 기록한다. 이미 시작한 턴의 재배정은 금지한다. 미시작 예약은 선택과 같은 잠금 아래 취소하고 미배정으로 돌린다. 취소된 작업자가 뒤늦게 시작할 수 없어야 한다.
5. `/model` 요청은 같은 잠금 아래 한 번 저장한다. 진행 중이면 ‘이번 답 뒤 적용’으로 표시하고 새 끼어들기·합치기를 막는다. 이미 소비한 추가 입력은 원래 턴이다. 아직 안 보낸 글은 선택 요청보다 앞서 왔어도 모두 기다린다. 현재 턴의 답 전송·정산 뒤 미처리 선택을 먼저 적용하고 글을 접수 순으로 하나씩 보낸다. 중복 클릭에는 같은 결과를 돌려준다. 접수 시 버전을 올려 오래된 선택을 거절하되 진행 중인 턴의 출력 권한은 그 턴의 소유 증거로 유지한다. 접수와 실행 사이 장애에도 의도를 잃지 않으려면 선택 요청이 남아야 한다.
6. 실행 중 표시·전송 대기는 기존 턴과 요청에서 계산한다. 별도 전환 상태나 AI 간 인계 작업을 만들지 않는다. `D/turn_finalizer/active_supply.rs:739`, `D/agy_delivery/projection.rs:194,307,404`의 일치 증거로 소비를 확정하고 기존 조각별 전송 기록(`migrations/postgres/0138_o_piece_delivery.sql:27`, `D/agy_delivery/replay.rs:538,625`)으로 게시를 대조한다.
7. 연결 소실·DB 실패 시 확인 전 읽기 위치를 전진시키지 않는다(`D/router/intake_gate.rs:742`). 접수 커밋 전에는 봇별 마지막 수신 번호도 갱신하지 않는다. 복구는 완료 증거 → 미완 접수 → Discord 빈 구간을 겹쳐 읽고 같은 키로 합친다. 이행 시 구 영수증도 대조한다. 세 봇 모두 연결이 끊기면 재접속 후 마지막 확정 번호까지 페이지를 거슬러 읽는다. 선택한 봇만 끊겨도 다른 봇이 대신 답하지 않는다. 게시 성공 여부가 불명확하면 메시지 ID·작성자·원본과 대조하고 불명인 동안 재송신을 막아 알린다.
8. `D/router/intake_gate.rs:199`의 생성 이벤트에 수정·삭제·일괄 삭제와 재접속 시 원문 대조를 더한다. 대기 중이면 최신 판으로 교체하거나 취소한다. 시작 뒤에는 행동을 되감지 않고 정정·삭제 사실을 새 순번으로 기록한다. 전달 직전 판이 바뀌면 다시 고른다. 삭제 표지는 수정·생성보다 우선하고, 수정은 더 늦은 판만 받는다. 삭제는 원문·참조·인용을 가리고 늦은 생성의 부활을 막는다. 이미 AI가 본 내용을 회수하거나 오프라인 동안 사라진 글을 복원할 수는 없다.

## 세션과 사용자에게 보이는 동작
`S/session_host/traits.rs:43–155`의 `InteractiveSessionHost`만으로 생존 확인·찾기·열기·입력·이어 열기·종료를 수행한다. 재개는 검증한 원세션을 실행 명세에 넣고 동일 요청을 찾아 재사용한다. 호스트별 분기나 직접 프로세스 조작은 추가하지 않는다.
`config/session_idle.rs:15–16`의 기본 닫기 90분과 새 대화 기준 48시간(`S/tui_input/human_frame/history/v2/transcript_evidence.rs:10–18`)은 다르다. 수동 재개 후보는 별도 7일 검사도 있다(`S/session_resume/catalog.rs:283,380`). `S/session_host/idle_cleanup.rs:151`, `D/session_termination.rs:1196`은 유휴를 재확인한다. 공식 연결은 `S/agy_acp/dialect.rs:228`의 30분 기준과 `D/session_idle_cleanup.rs:224,406,482`의 원세션 보존 경로도 있다.
세션 키가 남아도 원본·프로필·작업 폴더·소유권을 검증해야 한다(`S/claude/hosted_turn/handoff/resume.rs:26`, `S/hosted_launch/codex_resume.rs:88`, `D/agy_delivery/producer.rs:561`). 90분 뒤에도 유효하면 같은 대화 ID로 다시 연다. 원본이 없을 때 같은 세션이라고 답할 수 없다. 대기 중인 작업과 미결 출력이 있으면 유휴 종료를 미룬다. 자동 만료·명시 초기화의 경계를 건너 옛 기록을 되살리지 않는다.
`config/runtime_validation.rs:189–205`와 `S/tui_o/channel_policy/agy.rs:29`의 채널당 한 종류 등록을 `(s,p)`별 실행 가능 여부로 바꾼다. `S/session_host/terminal_choice.rs:64`, `S/runtime_store/channel_prefs.rs:20`, `S/tui_o/writer/host.rs:210,414`의 실행 방식·변경 중 값·출력 준비도도 같은 쌍으로 분리한다. 쉬는 세션의 출력 소유권을 유지한다.

|상황|기대와 구현 지점|
|---|---|
|바꾸기·한도|`D/commands/model_picker.rs:15`, `D/commands/model_ui.rs:108`, `D/model_picker_interaction.rs:48`에서 세 회사의 사용 가능한 모델을 한 목록으로 제시한다. 모델·AI를 함께 확정한다. 한도 시 사용자가 선택한다. 소비 전 거절이 입증된 글만 이어 보내고 이미 실행된 일은 자동 반복하지 않는다.|
|답 도중·끊김|위 접수 순서를 따른다. 적용 전 대상 준비 실패는 원 선택을 보존하고 대기 글을 유지해 재선택·취소를 안내한다. `D/commands/text_commands.rs:25`의 정지는 실행 중인 원래 턴을 가리킨다.|
|되돌아오기·재시작|`D/previous_provider_session.rs:101,489`에서 같은 원세션이면 차이만 붙인다. 시작 시 공유 선택과 영수증부터 읽는다. 원본 부재가 확정되면 새 세션임을 밝히고 그 AI의 초기화 경계 이후부터 다시 고른다. 일시 불명은 보류한다.|
|컴퓨터 이동|`D/commands/node/movement.rs:120,245,356`의 진행·외부 연결 검사를 유지한다. 원세션이 다른 컴퓨터에 있으면 먼저 그 소유 노드로 전달한다. 명시 이동은 관련 AI·스레드의 미결 작업을 확인하고 이전 세대를 차단한 뒤 미시작분만 이동한다. 선택·읽은 위치는 공유 DB에 남긴다. 원본 접근 실패 시 위 복구 규칙을 쓴다.|
|두 스레드|스레드 생성 선택창이나 첫 글 전 `/model`로 AI를 고르고 생략 시 부모의 현재 값을 한 번 복사한다. `D/session_runtime/channel_routing.rs:222`의 부모 검증 후 첫 글 전에 저장한다. `D/router/intake_gate/reply_context.rs:43`의 시작 글만 출처와 함께 인용한다. 부모와 형제의 위치·답·설정은 불변이다.|
|`/resume`·bind|`D/commands/session/autocomplete.rs:24,47`에서 `S/session_resume/catalog.rs:162`를 회사별로 조회해 회사·폴더·ID를 표시한다. `db/dispatched_sessions/hosted_execution/resume_plan.rs:130,261`의 중복 소유 방지와 실제 연결 확인 뒤 선택·세션을 함께 확정한다. 다른 원세션이면 기존 위치를 승계하지 않고 초기화 하한부터 선별한다. 실패 시 종전 선택을 유지한다. `D/external_adopt.rs:38,148`의 외부 연결은 전용 스레드에 고정하고 해제 전 변경·종료·초기화를 거절한다. 외부 대화 전문은 공개하지 않는다.|
|`/clear`·상태|`D/commands/control.rs:158–166`의 채널 전체 폐기 대신 현재 p만 종료·초기화하고 그 시점 순번을 하한으로 남긴다. 미배정 글과 다른 AI의 기록·세션은 건드리지 않는다. 이전 세대의 늦은 기록은 복원에서 제외한다. `D/commands/diagnostics/mod.rs:199`는 현재 AI·세션과 예약 변경을 구별한다.|
|`/effort /fast /usage`|`D/commands/tui_passthrough.rs:114`, `D/commands/fast_mode.rs:39`, `D/commands/receipt.rs:16–43`에서 현재 AI로만 읽고 쓴다. 스레드 → 같은 AI의 부모 → 기본값, 미지원은 이유를 표시한다. 사용량도 집계 전부터 해당 AI로 제한한다.|
|쉬는 AI·예약 알림|`D/turn_finalizer/native_completion.rs:303–391`의 사람 글 없는 실행처럼 원세션·작업 ID로 원래 봇이 한 번 게시한다. `D/session_notice_delivery.rs:5`에서 발신 AI를 현재 선택으로 바꾸지 않는다. 예약 실행과 자율 턴은 새 일반 글의 배정을 차지하지 않는다. 같은 원세션이 바쁘면 제출을 직렬화한다. 지금 AI는 게시 확정 뒤 다음 입력에서 본다. 알림이 새 질문이나 전환을 만들지 않는다. 도구 카드·알림 턴·재전송은 같은 실행과 작업의 결과 ID로 합친다.|
|루틴·프로젝트|`S/routines/provider_choice.rs:118,164`, `S/project_engine/agent.rs:41,309`에서 지정한 AI와 같은 부모를 결합한다. 미지정은 실행 접수 시 선택을 고정한다. 별도 작업 스레드의 원문은 거기에만 남기고 부모에는 실제 게시한 결과만 기록한다.|
|`send-to-agent`·회신|`D/agent_handoff.rs:147,264,458`의 직접 시작과 명령 봇 전달 모두 대상 에이전트의 한 주소를 쓴다. 회신은 요청 당시 실제 채널·스레드와 요청 ID로 돌려보낸다. 이미 열린 질문·결정은 물었던 세션에 귀속한다(`D/decisions/runtime.rs:75`).|
|아이메시지|`S/imsg_reply/admission.rs:39,142,188`에서 GUID 재요청은 기존 의무와 원 수신자를 먼저 확인한다. 새 건만 공통 선택을 적용한다. `S/imsg_reply/agy_input.rs:64`의 전용 입력과 일반 입력이 겹치지 않게 하고 비공개 본문·안내 메아리는 공유하지 않는다.|
|음성|`sidecars/voice/src/main.ts:138`의 단일 바인딩을 유지한다. `sidecars/voice/src/connect.ts:144`의 발화 글 번호로 한 번 접수하고 `sidecars/voice/src/results.ts:41–75`에서 원 발화의 답만 재생·정지한다. 뒤늦은 알림이 음성 답으로 섞이지 않는다.|

#10926의 `S/tui_o/writer/input_facts/queued.rs:96–103,141`는 Poll에 들어온 정확한 대기 입력만 실행으로 보고 닫힌 턴을 정산한다. `D/turn_presence/activity/unbound/hosted_bound_tests.rs:1058,1245`와 E-53처럼 다른 작업이 남아도 알림 답 종료 10초 내 입력 표시가 꺼지는지 본다. 이것만으로 다중 봇 게시 중복이나 기록 보존까지 증명되지는 않는다.

## 상태 차트와 반례
`docs/statecharts/i8834/ModeInputs.tla:4–31`의 방식 선택과 입력 대기를 채널별 AI 선택에도 적용한다. 동시 선택과 취소까지 한 실행 안에서 다룬다. `docs/statecharts/i11415/AgyAcpScreen.chart.mmd`의 Settled → Awaiting은 비선택 세션에도 허용한다. 아래 상태는 기존 실행·미결 요청에서 계산한다.

```mermaid
stateDiagram-v2
    Idle --> Running: 첫 글 배정 D/router/intake_dispatch/admission.rs:322
    Idle --> Idle: 선택 확정 D/model_picker_interaction.rs:48
    Running --> Draining: 변경 요청 D/model_picker_interaction.rs:183
    Draining --> Draining: 글 보관 D/router/intake_gate.rs:671
    Running --> Idle: 답 확인 D/turn_finalizer/writer_completion.rs:226
    Draining --> Idle: 답 확인 뒤 선택 확정 D/agy_delivery/projection.rs:404 또는 위 완료 경계
    Draining --> Held: 대상 준비 실패 D/commands/config/provider_settings.rs:210
    Held --> Idle: 재선택 또는 명시 취소 D/model_picker_interaction.rs:183
    Running --> Recovering: 연결 상실 D/router/intake_dispatch/replay_admission.rs:68
    Draining --> Recovering: 재시작 D/catch_up/settled_ledger_consult.rs:13
    Recovering --> Running: 진행 증명 D/turn_finalizer/native_prepare.rs:18
    Recovering --> Draining: 진행과 예약 복원 D/queue_io/input_owner/admission.rs:65
    Recovering --> Idle: 완료 또는 미시작 증명 db/turns.rs:395
    Resting --> Reporting: 자율 작업 D/turn_finalizer/active_supply.rs:1468
    Reporting --> Resting: 게시 확인 D/agy_delivery/replay.rs:403 또는 D/turn_finalizer/native_completion.rs:390
```
마지막 두 상태는 세션별 독립 흐름이다. 복구 후 미결 선택은 글보다 먼저 처리한다. `Running`에서도 새 글이 기다릴 수 있다. TLC에서 봇 3·노드 3·글 2·선택 2·늦은 알림·중간 장애를 교차한다. 원본당 소비 ≤1, 담당 외 답 0, 선택 전후 순서·위치 단조성, 연결과 증거가 복구되면 대기 해소를 검사한다.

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

직전 AI에는 표식 재나열을 금한다. 새 AI는 전달문과 허용된 누락분 조회만 사용한다. 정답 파일·작업 폴더·다른 세션 조회는 차단한다. 구현사와 다른 회사의 모델(OpenAI 구현 시 Anthropic)이 출처를 가린 응답과 봉인 표를 대조한다. 값·표식·순서 전부 일치해야 1점이다. 방향별 10점 만점, 재질문·평균·최고점 대체 없이 여섯 점수와 오답 근거를 남긴다.

## #11788 뒤 한 묶음으로 구현하고 확인할 순서
1. [U] 기준 커밋과 원격 `docs/design/`에는 #11788 설계가 없다. `crates/adk-discord/Cargo.toml:9` → `src/adk_discord_lib.rs:161,299,303,360–374,396–413`에서 현재 소유를 확인했다. 예상 이관은 `D/{router,commands,settings,runtime_bootstrap,queue_io,session_runtime,prompt_builder,turn_finalizer,agy_delivery,agent_handoff}` → `adk-chat` 크레이트 안 `services::discord` 아래 동명 모듈이다. 합친 뒤 경로와 공개 포트를 다시 대조한다. DB는 저장소, AI 실행은 런타임, HTTP는 조립부에 두고 기능 크레이트 간 직접 의존을 늘리지 않는다.
   - 작업 중 갱신된 `7e90fe320e`에서도 두 검색 합계는 같다. 이 판의 `D/router/message_handler/intake_turn.rs:1025`, `D/commands/control.rs:150`, `D/commands/config/provider_settings.rs:189`로 이동했다. `D/chat_cards.rs:367`의 ‘이어서 하기’도 원 요청과 선택 버전을 대조한다.
2. 단일 주소·선택·기록 스키마와 이행 검증 → 접수·선택·복구 → 기록 수집과 공통 입력 → 명령·스레드·세션 → 자동화·외부 입력·온보딩 → 구 분기 삭제와 동일 산출물 검증 순이다. 중간 호환 모드는 배포하지 않는다.
3. `agentdesk.yaml`의 `agents[].channels.<AI>`를 `agents[].channel` 한 객체로 합친다. ID·이름·역할·폴더·소유자·스레드 정책은 공통, 모델·강도·실행 설정은 AI별로 보존한다. 기존 agent.provider는 최초 선택 기본값이다. 재시작·다시 읽기가 DB의 사용자 선택을 덮지 않는다. 역할·폴더·접근권이 충돌하면 자동 병합을 멈춘다.
4. `agents.discord_channel_id` 하나에 유일 제약을 걸고 `discord_channel_alt`, `discord_channel_cc`, `discord_channel_cdx`와 `provider_channels`를 제거한다. `--channel-kind`·HTTP의 `channel_kind`와 응답 별칭, 이름 접미사 판정, `prompts/{peer-agent-directory,secretary-delegation}.md`·대시보드·시험 드라이버의 옛 선택을 함께 없앤다. 구 입력은 공통 미지원 필드 검사로 거절한다. 설정이 검증된 뒤에만 DB 변경을 커밋하고 세 노드의 적용 확인 전에는 수신을 열지 않는다. 과거 이행문은 보존한다.
5. 온보딩은 역할별 한 주소를 확정한 뒤 모든 허용 봇을 같은 주소에 연결하고 재시도 때 기존 ID를 쓴다. 대조할 소비자는 `db/decisions/work.rs:24`, `S/agents/input_result.rs:104`, `S/session_forwarding/cancel_lookup.rs:57`(원 턴), `S/queue.rs:464`, `R/agents_setup.rs:668`, `S/automation/list.rs:194`(실행할 대상)이다. `docs/user-feature-map.rows.yaml`과 시나리오 원천을 맞춘다.
6. 병합 전 기존 ADK E2E 채널에서 E1–E9와 M 예행을 한다. hc·rex, 화면·공식 지원 조합에서 봇별 연결 지연·역순 수신·접수 직후/소비 직후/게시 직후 중단, 긴 입력·수정·삭제·용량 경계·바인딩 실패·한도 뒤 음성 재입력을 포함한다. 원본별 영수증·실제 봇/최종 메시지 ID·원세션 식별값·위치·생략량을 대조한다. 여러 조각의 한 답과 중복 게시는 구분한다. E7에 외부 연결·세 명령 격리, E8에 회신·아이메시지 중복·음성 취소도 넣는다.
7. 필수 범주는 E1·E4·E5 전달 보장(②), 이행·복원(③), 접근 분리(④), 명령·설정 계약(⑤), TLC와 실제 E1–E9(⑥)다. E9는 독립 시험 설정에서 새 에이전트를 기존 E2E 채널에 처음 연결하고 같은 요청을 반복한다. Discord 생성 호출은 `S/onboarding/channel.rs:542`의 모의 경계에서 1회인지 본다. 실제 신규 채널은 만들지 않으며 생성 실측은 미충족으로 기록한다.

## 이행과 원복
- 기존 시험 채널 → 메인이 승인한 adk-dashboard → 메인이 승인한 나머지 업무 → 메인 승인과 사용자 일정이 맞은 가족 순이다. 운영 전환은 별도 실행한다. 각 대상의 현재 기본 채널을 살리고 쓰기 권한·봇 가시성·스레드·알림·열린 위임·세션·원본별 미처리 수를 `GET /api/discord/bindings`, `GET /api/agents/{id}/dispatched-sessions`와 권한·접수 보고로 대조한다. 실제 명부와 권한, 실계정 한도, 가족 회신은 운영에서만 확인한다. 허용 목록·읽기·쓰기·스레드 권한은 세 봇 각각 대조한다.
- 운영은 그룹별 사전 점검과 승인 후 같은 설정·DB를 쓰는 단위 전체의 입력을 잠시 멈춘다. 독립할 수 없는 그룹은 전부 승인된 창에서 순서대로 검증한다. 순차 점검 중 구·신 실행자를 겹치지 않는다. 글은 원본별로 보존한다. 마지막 글 번호를 잡고 진행·불명·외부 연결을 정산한다. 설정·DB·권한, 이전 주소·원세션 ID 대응표를 복원 가능하게 보관하고 세 노드가 같은 버전을 쓸 때만 전환한다.
- 원본 ID·작성자를 보존해 같은 권한의 옛 공개 기록만 시간·원본 ID 순으로 색인한다. 과거 글은 다시 게시하지 않는다. 원세션은 중복 검증 뒤 새 주소로 재결속하고 확실한 연속 범위만 읽음 처리한다. 옛 스레드가 계속 필요하면 새 부모 아래에서 원문 링크로 잇는다. 옛 채널과 하위 스레드는 사람·봇 쓰기 및 새 스레드 생성을 막고 읽기 전용으로 남긴다. 안내·예약·회신 주소를 바꾸고 마지막 번호부터 재대조한다.
- 한 건의 중복·유실·권한 차이·잘못된 작성자라도 다음 그룹을 멈춘다. 새 입력을 보류하고 전환 뒤 접수·게시 내역을 보전한다. 다른 운영 변경을 덮지 않도록 대상 행과 옛 열·제약만 역이행한다. 이전 바이너리·설정·권한을 함께 복구하고 새로 끝난 원본은 완료로 이월한다. 미시작만 옛 주소에서 재개하고 불명은 대조 후 푼다. 원본 수·열린 의무·실제 작성자를 다시 맞춘다.

## 결정이 필요한 두 가지
1. 이전 세션 원본이 정말 없을 때는 안내 후 새 세션에서 기록으로 이어가기를 권한다. 같은 세션을 보장할 수 없고 글을 무기한 보류하는 것보다 작업을 계속할 수 있다.
2. 채널마다 접근 범위가 다르면 공통 공개가 허용된 기록만 옮기고 나머지는 기존 권한으로 옛 채널에 남기기를 권한다. 과거 글의 열람 범위를 넓히지 않는다.

순서와 시험 상황을 참고한 자료는 t3code의 [portable-handoffs](https://github.com/pingdotgg/t3code/blob/316007c22a8b82078209d721e1012446ec16e4db/docs/user/portable-handoffs.md), [handoffBudget](https://github.com/pingdotgg/t3code/blob/316007c22a8b82078209d721e1012446ec16e4db/packages/provider-core/src/server/handoffBudget.ts#L391-L425), [ProviderSwitch](https://github.com/pingdotgg/t3code/blob/316007c22a8b82078209d721e1012446ec16e4db/apps/server/stories/ProviderSwitch.story.ts#L208-L276)다. 코드 이식은 없다.
