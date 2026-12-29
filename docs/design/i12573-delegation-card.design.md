# #12573 위임 진행과 결과를 한 카드에서 보기

부탁한 곳에서 첫 카드를 편집한다. 답이 필요한 위임은 맡긴 세션이 결과를 받아 대화를 잇는다. 첫 PR은 진행 카드 6종을 다룬다. 아래 체크 목록은 이슈 전체 기준이다. 실물 관찰을 마쳐야 해당 항목을 닫는다.

## 이슈 완료 기준 원문
- [ ] 위임하면 부탁한 채널에 카드가 하나만 생기고 끝날 때까지 그 카드만 바뀐다(실제 화면 사진).
- [ ] 대기, 작업 중, 끝남, 실패, 중단과 걸린 시간이 누르지 않아도 카드에 보인다.
- [ ] 맡은 에이전트가 글을 내면 15초 안에 카드의 마지막 2줄이 바뀐다(두 맥에서 각 1회 실측).
- [ ] 맡긴 일이 아닌 다른 대화의 내용은 카드에 나오지 않는다.
- [ ] 서버를 재시작해도 카드가 이어서 바뀌고, 끝난 위임은 끝남으로 남는다(실측 1회).
- [ ] 카드 갱신을 위해 새로 도는 확인이 0개다. 내용이 바뀔 때만 카드를 고친다.
- [ ] 백그라운드 서브에이전트 글이 같은 모양의 카드로 보인다(실제 화면 사진).
- [ ] 실행하지 못한 글과 AI 오류 안내가 카드로 나오고, 누르면 다시 보내진다(각 1회 실측).
- [ ] 서버가 직접 올리는 글의 목록이 있고, 글로 남긴 것마다 이유가 적혀 있다.
- [ ] 위임이 끝나면 맡긴 세션이 결과를 받아 그 채널에서 스스로 답한다(cc, cdx, agy 각 1회 실측).
- [ ] 백그라운드 작업을 남기고 답이 끝나면 기다리는 중으로 보이고, 다 끝난 뒤 한 번만 알린다(실측 1회).
- [ ] 옛 글 조립 코드를 지우고 제품 코드 순증을 PR에 적는다.

## 카드에 보이는 것

아래 좌표에서 S는 `src/services`, D는 `src/services/chat`, R은 `src/server`, A는 `src/services/agents/delegation.rs`다. 구현은 [상태 모델](../statecharts/i11415/AgyAcpScreen.tla)과 [전이도](../statecharts/i11415/AgyAcpScreen.chart.mmd)를 따른다.

|종류|표시와 조작|구현|
|---|---|---|
|P01 접수와 진행|제목, 요청 위치와 작업 위치, 상태, 시작 시각, 최근 두 줄, 작업 보기와 중단을 표시하고 맡긴 내용을 접는다|S/discord/delegation_card.rs 36, 140, 162|
|P02 결과|같은 카드에 끝남·일부 완료·실패·중단·보관, 소요 시간과 요약에서 빈 줄을 뺀 마지막 두 줄을 남긴다. 긴 결과는 접고 실패·중단 사유와 다음에 할 일은 밖에 둔다|S/discord/delegation_card.rs 36, 205 · A 1290|
|P03 이관 보류|앞선 실행의 중단이 확인되지 않으면 새 위임을 막고 원래 카드에서 중단 확인을 요청한다|A 298 · S/discord/delegation_card.rs 28 · R/routes/agents.rs 629|
|P04 기한 경과|남은 작업을 기다리는 카드에도 기한 경과를 표시한다. 시간만으로 종료하지 않는다|A 1238 · S/discord/delegation_card.rs 37|
|P05 서브에이전트|제목과 상태를 공통 컨테이너에 넣고 연결 단추와 복구용 표지를 유지한다|S/discord/subagent_card.rs 362 · S/discord/status_panel_orphan_store.rs 280|
|P06 백그라운드 작업|본문이 있는 완료 알림에 요약·결과·사용량과 상태 색을 넣는다. 모니터와 요약 한 줄은 원래 글로 남긴다. 게시와 편집은 기존 전송 제한과 중복 확인을 거친다|S/tui_task_card/completion_card.rs 6 · D/cards/card_render.rs 17, 47 · S/discord/outbound/transport.rs 261, 279, 345|

상태, 최근 출력 두 줄, 실패 사유와 사람이 할 일은 항상 펼쳐 둔다. S/discord/delegation_card.rs의 `card`는 요청 전문 카드와 같은 접는 칸에 맡긴 내용과 두 줄로 다 보이지 않는 결과를 넣는다. 접은 글까지 합쳐 UTF-16 4,000단위를 넘기면 앞부분과 링크를 남긴다. 성공한 답의 메시지 번호를 확인하면 그 글로, 번호가 없으면 작업 채널이나 스레드로 간다. 펼친 상태를 유지할지는 Discord가 정한다.

작업을 접수할 때 회신 안내를 붙이기 전의 요청에서 민감한 값을 가리고 위임 기록에 제목과 함께 남긴다. 첫 카드와 이후 편집, 맡긴 세션을 깨우는 글은 같은 위임의 첫 기록을 쓴다. 깨우는 글에는 카드 길이 한도를 적용하지 않는다. 제목만 남은 이전 기록은 그 제목을 쓴다. 턴을 시작하지 않는 명령은 요청 카드에 발신·수신 에이전트를 표시하고 발신 채널을 확인했을 때만 채널을 덧붙인다.

## 전이와 소유권

|전이|근거와 효과|코드 좌표|
|---|---|---|
|Idle → Assigned|요청을 받은 서버가 요청자 스레드와 부모 턴, 재위임 가능 여부를 확인한다. 원격 담당에게는 원본 번호와 검증한 요청 정보를 담아 승인한 작업을 한 번 넘긴다. 작업 서버는 승인과 담당을 확인하고 턴을 접수해 대상을 기록한다. 요청을 받은 서버가 작업 채널 번호로 접수 카드를 올리고 첫 메시지 번호를 보관해 재사용한다|R/routes/agents.rs 630, 646, 669, 674, 761, 768, 783, 815, 881 · R/routes/agents/handoff.rs 81, 87, 109, 141 · R/routes/agents_turn_deliver/card.rs 17 · D/handoff.rs 301, 431 · D/handoff/thread_worker.rs 62 · A 519, 616, 647|
|Assigned → Working, Working → Working|위임 원본·참조와 실제 작업 채널을 맞춘 뒤 빈 줄을 뺀 마지막 두 줄을 기존 가림 함수로 처리한다. 저장한 전체 원본에 다른 입력이 있거나 직접 입력 신호가 보이면 카드와 회신에서 답과 후속 조치를 빼고 작업 위치만 알린다|D/finish/live_turn.rs 178, 366 · D/finish/native_completion.rs 259, 378 · D/answer/agy/live.rs 43 · src/db/turns.rs 308 · A 871, 886, 1141|
|Assigned → Stopped 또는 Failed|원래 위치·요청자 권한과 저장한 대상을 대조한 후 실제 담당에게 해당 입력의 취소를 요청한다. 다른 입력을 취소하지 않는다. 원래 턴이 끝났으면 남은 작업은 작업 채널에서 멈추도록 안내한다|A 366, 770, 1118 · S/agents/input_result.rs 324|
|Working → Done|담당자와 작업 위치가 일치하는 종료 기록을 찾고 결과 기록의 도착을 기다린다. Codex는 성공한 결과가 하나이고 그 뒤에 작업이 없으면 직전의 유효한 최종 답을 사용한다. 중간 글을 합친 문자열은 비교하지 않는다. 남은 작업이 없으면 바로 확정한다|A 1118, 1171 · S/agents/input_result.rs 257, 330 · src/db/session_transcripts/event.rs 125, 184|
|Working → Waiting|성공한 비동기 결과로 확인한 번호와 접수한 자식 위임을 모은다. 거절된 요청은 미결에 넣지 않는다. 구버전의 최상위 백그라운드 호출은 같은 번호의 종결을 기다린다. agy 화면은 위임일 때만 명령 종료를 기다린다. 직접 입력의 종료 조건은 유지한다|A 1123, 1309 · D/finish/transcript_lines/tool_transcript.rs 775 · S/agy_acp/relay/recorded_turn.rs 57, 653, 681 · D/answer/agy/producer.rs 1507 · D/answer/agy/recovery.rs 555|
|Waiting → Waiting|다른 번호는 무시한다. 한 작업을 닫는 턴이 시작한 작업도 센다. 다시 맡긴 일은 중간 담당이 결과를 받아 답한 턴까지 추적한다|A 1054, 1209, 1316 · D/finish/transcript_lines/native_codex.rs 182|
|Waiting → Done|Claude는 같은 턴에서 끝난 번호를 빼고 같은 세션·채널의 후속 기록에서 남은 번호를 찾는다. 후속 기록이 먼저 저장돼도 인정한다. 도구의 실패·중단과 자식의 실패는 담당자가 남긴 마지막 답과 상태를 바꾸지 않는다. Codex는 명령별 완료를 확인한다. 두 제공자 모두 원래 실행의 종료·교체나 대화 지우기가 확인되면 남은 작업은 일부 완료로 닫는다|src/db/session_transcripts.rs 815 · D/finish/transcript_lines/tool_transcript.rs 295, 346 · D/finish/native_completion.rs 157 · A 1101, 1250, 1375|
|Done, Stopped, Failed → Silent 또는 Sent|회신 생략은 카드만 고친다. 그 밖에는 기존 RequesterWaker의 다음 턴 접수로 전달한다|A 930, 1480 · R/routes/agents_turn_target.rs 380, 400|
|Sent → Sent|담당과 전송 상태를 잠금 안에서 다시 확인한다. 접수 증거가 없으면 복구 완료·소유 변경·기존 재확인 때 같은 번호로 시도한다. 같은 오류는 한 번만 경고한다. 첫 일시 오류 뒤에는 바로 다시 시도할 수 있다. 연속 실패하면 60초 이상 간격을 둔다|A 904, 930, 1400, 1548 · R/routes/agents_turn_target.rs 400 · D/status/headless_turn.rs 139 · D/state/bot_runtime.rs 128|
|Sent → 거절 확정|요청 대상 조회가 403 또는 404로 끝나고 소비·대기 증거도 없으면 거절로 기록해 재제출을 멈춘다. 조회 뒤 시작 검사에서 잠금이나 서버별 정책으로 막힌 경우에는 다시 확인한다. 부모가 받을 수 없는 회신은 일부 완료로 닫는다|R/routes/agents_turn_target.rs 406 · A 951, 1015, 1036, 1316, 1415|
|Sent → Woken|현재·보관 턴의 소비 기록 또는 담당의 영속 입력 대기열에 같은 번호가 확인되면 재제출을 멈춘다. 바쁜 세션은 대기열에서 다음 턴으로 넘긴다. 게이트웨이 없는 담당도 자기 봇의 HTTP로 대기열의 선두를 시작한다. 루틴은 접수와 시작 시점의 담당이 같아야 한다. 전송 예약 전 확인이 잠시 안 되면 같은 입력을 보류한다. 폐지한 DM·원격 전용 대상·제공자 불일치가 확정되면 원문을 보관하고 다음 입력을 처리한다|D/input/start/headless_turn.rs 62, 101, 181 · D/input/start/provider_dispatch/owner_input.rs 1180 · A 969, 1020 · D/status/turn_deliver/prepared.rs 11 · D/state/parts.rs 401 · S/turn_orchestrator/queued_head/v2/origin.rs 175 · S/agy_acp/steering.rs 212|
|늦은 답|빈 부분 결과로 이미 닫힌 뒤 검증된 답이 새로 도착한 경우만 한 번 추가로 알린다. 보통의 작업 대기에는 이 경로를 쓰지 않는다|A 946, 1179, 1267|

깨우기 번호는 `dlg-wake:`와 원본 번호의 고정 해시다. 같은 번호의 확인과 제출은 잠금 안에서 한다. 뒤늦은 답 한 번에만 별도 접미사를 붙인다. 별도 시도 표나 전달 대기열은 만들지 않는다. 모델의 `WaitForOwnJob`은 다른 번호의 완료로 위임을 닫지 못하게 하고 `RecordedOnce`는 확인 또는 생략 뒤 재제출을 막는다. 모델은 후속 작업, 자식 위임, 회신 턴과 무관한 번호를 구별한다. 실제 전송 간격이나 장애 복구 시간은 모델 밖에서 검증한다.

자식은 저장된 요청자·요청 채널·제공자를 대조하고 부모 턴 번호로 연결한다. 부모 번호가 비어 있고 자기 작업이 끝나서 시작한 `claude-run:` 턴에 한해 자식의 접수 시각이 그 턴의 시작 시각 이상, 종료 시각 이하인지 대조한다. 회신 생략 자식은 종료만 확인한다. 다른 자식은 중간 담당이 깨움 입력을 소비한 턴과 거기서 연 작업까지 확인한다. 자식의 답을 상위 요청자에게 복사하지 않는다.

Claude의 새 기록에서는 백그라운드를 요청한 도구 호출을 `in_progress`로 표시하고 실제 시작이 확인된 `task/running`만 센다. 이전 기록에서 `running` 또는 상태 생략으로 남은 최상위 `tool_use`에 `run_in_background=true`가 있으면 보수적으로 기다린다. 같은 호출에 두 형식이 있으면 실제 시작 기록이 우선이다.

사람의 턴에서도 같은 작업의 종료 번호를 확인한다. 그 턴의 새 작업과 답은 가져오지 않고 요청자에게 작업 위치만 알린다. 직접 중단은 성공한 결과에서 대상 번호를 확인한다. 같은 실행으로 서버만 다시 시작했거나 실행 정보를 읽을 수 없으면 계속 기다린다.

Claude 위임은 첫 요청 행 다음부터 읽기도 한다. 각 행의 시작 위치를 요청 행 위치와 비교해 진행 중 첫 추가 입력부터 본문 없는 신호를 남긴다. 기록 번호가 빠진 입력도 같은 방식으로 처리한다. S/tui_o/writer/input_facts/native.rs 81에서 메타 알림·자동 압축 요약·하위 대화는 제외한다. 별도 번호표가 없는 후속 작업의 첫 입력에도 같은 기준을 적용한다.

## 한 장만 편집하는 방법

- R/worker_registry.rs 261과 R/worker_registry/registry.rs 261에서 기존 결과 일꾼을 노드마다 돌린다. 시작·연결 복구·위임 변경·소유 변경과 기존 60초 확인에서 읽는다. 다른 노드가 요청 세션을 맡았거나 전체 중지 중이면 건너뛴다.
- A 858, 1194, 1276에서 첫 기록의 바뀐 값만 알린다. 위임별 잠금 안에서 다시 대조한 뒤 편집에 성공하면 DB 시각을 기록해 10초 간격을 지킨다. 실패한 노드는 다른 노드의 편집 시간을 소진하지 않는다. 미확인 회신은 노드마다 최대 두 건씩 카드 편집과 별도로 처리한다. 편집이 보류됐거나 회신을 시도했으면 기존 일꾼이 5초 안에 다시 확인한다. 회신 작업이 비정상 종료돼도 끝난 작업의 번호를 회수해 같은 원본 번호로 재시도한다. 성공한 편집과 현재 내용이 일치할 때만 미반영 표시를 지운다. 거절이 확정된 회신은 제외하고 미종결·미편집·회신 미확인 건은 7일이 지나도 복구한다. 누락된 답의 추가 확인에만 7일을 적용한다. 카드 변경이 있으면 먼저 편집을 시도하며, 편집이 실패하거나 제한 시간 안에 끝나지 않아도 회신은 진행한다.
- S/discord/outbound/send_gate.rs 133, 176에서 기존 봇, 서버, 채널 종류를 확인한다. 스레드는 저장한 부모도 일치해야 한다. S/discord/delegation_card.rs 147에서 삭제가 확인된 카드는 다시 만들지 않는다. S/discord/task_card.rs 207은 기존 글과 카드 내부 본문 모두로 전송을 대조한다.
- `migrations/postgres/20261229120000_delegation_progress.sql` 1, 19, 24에서 새 위임의 종료와 함께 구 게시자가 건너뛰는 `(turn …)` 표지를 남긴다. 기존 프로젝트 알림을 보존하고 작업이 끝나거나 후속 답 기록이 추가·수정되면 같은 일꾼을 깨운다. 이전 판이 원본 위치를 남기지 않은 과거 카드는 복원 대상에서 제외한다.

## 확인 방법

|이슈 순서|관찰할 결과|회귀 시험 또는 실측|
|---|---|---|
|1, 2, 3, 5, 6|첫 번호, 두 줄 변경과 최종 상태, 편집 간격, 재시작 전후|`remote_delegation_edits_one_card_and_flushes_the_last_state_pg`, `thread_worker_dispatch_and_recursion_guard_pg`, `thread_worker_live_origin_lookup_and_stop_pg`, `failed_non_owner_node_does_not_lock_out_capable_node_edit_or_wake_pg`, 두 컴퓨터의 화면과 시각|
|4|다른 대화·다른 작업을 제외하고 답이 도착할 때만 옮긴다|`ticketed_claude_turn_marks_first_mid_turn_input_after_opener`, `mixed_delegations_never_relay_another_answer_pg`, `claude_followup_keeps_terminal_notice_and_marks_direct_input_without_storing_it`, 혼합 입력 실측|
|7|서브에이전트와 작업 결과의 공통 모양, 연결 복구|`background_subagent_card_completes_and_resume_reuses_its_thread`, `task_inline_and_completion_payloads_reach_discord_in_their_own_format`와 화면|
|8, 9|서버 안내와 원문 유지 근거|아래 목록과 후속 PR의 실측|
|10, 11|일반·바쁨·재시작·작업 대기에서 최종 회신 수|`failed_requester_wakes_retry_without_another_notification_pg`, `delegation_retries_the_same_unconfirmed_result_without_another_post_pg`, `background_delegation_waits_for_its_own_last_tool_and_reply_pg`, `claude_background_followup_closed_before_parent_persist_completes_delegation_pg`, `codex_completion_without_timing_keeps_the_final_answer`, `agy_thread_delegation_accepts_its_wake_origin_once_pg`, 세 실행 방식의 실측|
|10, 11|연쇄 작업과 중간 담당의 최종 답, 다른 턴의 종료, 실행 소멸|`claude_delegation_waits_for_background_started_by_followup_pg`, `parent_delegation_waits_for_the_workers_reply_to_its_child_pg`, `discord_turn_closes_only_its_own_delegated_task_pg`, `cleared_or_retired_execution_releases_waiting_delegation_pg`|
|10, 11|다른 서버에서 중단, 루틴 담당 교체, 전송 전 실패|`delegation_card_cancels_only_the_remote_waiting_input_pg`, `routine_starts_on_standby_and_rejects_a_replaced_owner_pg`, `unsubmitted_headless_input_resumes_before_the_next_message_pg`|
|12|제품 코드 순증과 기존 결과 게시 제거|기준 브랜치와 커밋 차이 측정|

## 다음 PR

안내 카드 N07~N32는 서버가 글을 보내는 공통 출구 한 곳에서 변환한다. 원문을 그대로 보내야 하는 대화와 파일, 기존 조작 카드는 아래 이유에 따라 유지한다. 전체 글 목록은 이 문서의 이전 판 `0dae23313e`에서 확인할 수 있다.

다시 보내기 단추와 안내 문장, 감시 스크립트 판정은 같은 후속 PR에서 함께 바꾼다. 실행 거절과 AI 오류 각각에서 한 번의 조작으로 원래 입력 하나가 다시 접수되는지 실측한다.

## 글을 그대로 두는 이유

아래 조사 위치는 목록을 작성한 `63101cf089` 기준이다. 접두사가 없는 파일은 D 아래에 있다.

|글을 올리는 자리|지금 모양|판정|이유|
|---|---|---|---|
|subagent_card.rs:129,148|연결 스레드의 출력과 도구 줄|둠|원문 흐름과 도구별 편집 대상이다|
|task_notification_delivery/footer_only_marker.rs:37 · tui_prompt_relay/task_notification_prompt.rs:43|끝줄로 처리하는 작업 알림 기록|둠|본문과 중복되는 카드 생성을 막는다|
|S/tui_o/writer/deliver.rs:682,873 · agy_delivery/live.rs:990 · agy_delivery/replay.rs:380,392|일반 답·생각·도구 한 줄·끝줄|둠|순서와 원문, 기존 편집 및 수신 확인을 유지한다|
|S/agy_acp/relay/output.rs:392,623,814 · agy_delivery/live.rs:635,643,703,990|할 일 진행, 답 길이 한도, 압축 완료, 함께 끝난 작업|둠|도구 활동·본문 끝·명령 확인의 일부라 원래 순서와 편집 단위를 유지한다|
|outbound/o_writer_io.rs:378 · outbound/o_writer_io/agy.rs:115 · outbound/o_writer_repost_io.rs:343|첨부·보관한 출력 재게시|둠|파일과 원래 출력이 전달 대상이다|
|S/tui_o/writer/input_notices.rs:133 · tui_prompt_relay/synthetic_start_wiring.rs:93,151 · tui_prompt_relay/notice_gateway.rs:10|직접 입력·추가 입력·주입 표시|둠|어느 입력에 답했는지 알려 주는 짧은 대화 기록이다|
|R/routes/imessage_input_notice.rs:88,97|외부에서 받은 입력 사본|둠|사용자가 쓴 원문이다|
|router/message_handler/pre_admission_control.rs:98,107 · tui_prompt_relay.rs:185|로컬·미지원 명령 안내|둠|입력 명령에 대한 짧은 교정이다|
|outbound/reaction_control.rs:50 · turn_finalizer/native_effects.rs:552|반응 실패 시 접수 대체 글·철회 확인|둠|한 줄의 원문별 수신 확인이다|
|S/cluster/intake_router_hook/owner_record/fallback/notice.rs:61,66,71 · R/outbox_actionable_delivery/routing_notice.rs:45|담당 컴퓨터 전환·복귀|둠|새 대화가 시작되는 지점에 한 줄이면 충분하다|
|decisions/project.rs:42,241,351 · decisions/publication.rs:140,188,380,529|자율 프로젝트 및 일반 결정 포럼 질문·첨부·선택·종결|둠|이미 선택 카드이며 결정 기록과 연동된다|
|S/routines/channel_input.rs:174,192,231 · health/routine_delivery.rs:137,139|루틴 시작·프롬프트·감지 카드|둠|시작 표지와 원문이고 감지는 이미 카드다|
|chat_cards.rs:157,170,725,774 · session_choice.rs:722 · safety_refusal_card.rs:62|요청한 UI·차트·질문·권한·안전 거부|둠|이미 조작 가능한 카드다|
|user_pairing.rs:97,146|기기 확인 숫자·승인과 거절|둠|이미 확인 단추가 있는 보안 절차다|
|commands/text_commands.rs:39,50,55,63,72,86,105,109,165,176,218 · commands/text_commands/native_stop.rs:33 · commands/restart.rs:70,97,140|정지·초기화·재시작 답글|둠|명령 한 건의 짧은 성공 또는 거절이다|
|commands/fast_mode.rs:45 · commands/tuimode.rs:52 · commands/tui_passthrough.rs:51,83,105,148 · commands/session.rs:49|설정·터미널 명령·이어받기 응답|둠|명령 확인 한 줄과 기존 응답 범위를 유지한다|
|commands/skill.rs:111,139,172,212 · commands/tool_call.rs:116 · commands/system_prompt.rs:107,131,135,160 · commands/usage_footer.rs:33|실행 거절·호출 결과·프롬프트·개인 설정 안내|둠|호출자에게 돌려줄 원문·파일·단문이다|
|commands/sidecar.rs:21,31 · sidecar_interaction.rs:499,565|기기 선택과 연결 결과|둠|이미 메뉴가 있는 조작 화면이다|
|runtime_bootstrap/gateway_runtime.rs:386,489 · picker_components.rs:22,38 · delegation_card.rs:119 · safety_refusal.rs:33 · decisions/discussion.rs:56|권한·만료·오류 또는 단추 응답|둠|누른 사람에게만 보이는 확인이다|
|outbound/send_api.rs:64 · outbound/send_to_agent.rs:72 · outbound/manual_delivery.rs:377,395,398 · R/outbox_actionable_delivery.rs:212|API·중계로 받은 글과 긴 첨부|둠|서버가 내용을 정하지 않는 전달물이다|
