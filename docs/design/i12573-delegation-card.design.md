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
|P01 접수와 진행|제목, 요청 위치와 작업 위치, 상태, 시작 시각, 최근 두 줄, 작업 보기와 중단을 표시하고 맡긴 내용을 접는다|S/discord/delegation_card.rs:36,49,86,139|
|P02 결과|같은 카드에 끝남·일부 완료·실패·중단·보관, 소요 시간과 요약에서 빈 줄을 뺀 마지막 두 줄을 남긴다. 긴 결과는 접고 실패·중단 사유와 다음에 할 일은 밖에 둔다|S/discord/delegation_card.rs:39,68,182 · A:1447|
|P03 이관 보류|앞선 실행의 중단이 확인되지 않으면 새 위임을 막고 원래 카드에서 중단 확인을 요청한다|A:1452 · S/discord/delegation_card.rs:46|
|P04 기한 경과|남은 작업을 기다리는 카드에도 기한 경과를 표시한다. 시간만으로 종료하지 않는다|A:1460,1465|
|P05 서브에이전트|제목과 상태를 공통 컨테이너에 넣고 연결 단추와 복구용 표지를 유지한다|S/discord/subagent_card.rs:401,411,792 · S/discord/status_panel_orphan_store.rs:287,549|
|P06 백그라운드 작업|본문이 있는 완료 알림에 요약·결과·사용량과 상태 색을 넣는다. 모니터와 요약 한 줄은 원래 글로 남긴다. 게시와 편집은 기존 전송 제한과 중복 확인을 거친다|D/cards/card_render.rs:18,49 · D/cards/inline_delivery.rs:8|

상태, 최근 출력 두 줄, 실패 사유와 사람이 할 일은 항상 펼쳐 둔다. S/discord/delegation_card.rs의 `card`는 요청 전문 카드와 같은 접는 칸에 맡긴 내용과 두 줄로 다 보이지 않는 결과를 넣는다. 접은 글까지 합쳐 UTF-16 4,000단위를 넘기면 앞부분과 링크를 남긴다. 성공한 답의 메시지 번호를 확인하면 그 글로, 번호가 없으면 작업 채널이나 스레드로 간다. 펼친 상태를 유지할지는 Discord가 정한다.

작업을 접수할 때 회신 안내를 붙이기 전의 요청에서 민감한 값을 가리고 위임 기록에 제목과 함께 남긴다. 첫 카드와 이후 편집, 맡긴 세션을 깨우는 글은 같은 위임의 첫 기록을 쓴다. 깨우는 글에는 카드 길이 한도를 적용하지 않는다. 제목만 남은 이전 기록은 그 제목을 쓴다. 턴을 시작하지 않는 명령은 요청 카드에 발신·수신 에이전트를 표시하고 발신 채널을 확인했을 때만 채널을 덧붙인다.

### 예약 카드에서 하기로 한 일

1회·되풀이 예약은 실행 중과 끝남·실패·중단 카드 모두에서 처음에는 접힌 ‘무엇을 하기로 했나요’를 제공한다. builtin/prompt의 등록 지시문이 비어 있지 않으면 이를, 아니면 등록 설명을 쓴다. 둘 다 비어 있으면 이 칸을 만들지 않는다. AI에 전달하는 실행 글의 원문 링크, 지연 안내, 감지 내용이나 스크립트 실행 결과는 넣지 않는다. 등록한 내용에서 민감한 값을 가려 카드 기록에 남기며, 같은 카드의 재시도와 후속 편집에 그 내용을 쓴다. 위쪽 설명 미리보기는 그대로다.

긴 감지 내용도 있는 경우 하나의 접기 목록에 하기로 한 일, 감지 내용 순서로 넣는다. 각 접힌 글은 UTF-16 2,400 단위 이하이고, 카드 전체 길이와 숨은 전달 표지를 함께 계산하고, 끝난 시각과 실패 안내를 넣을 위쪽 여유를 처음부터 확보해 두 글의 예산을 나눈다. 생략한 끝에는 ‘…’를 표시한다.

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
|8, 9|서버 안내와 원문 유지 근거|아래 목록, `expired_and_failed_notices_resend_each_surviving_input_once_after_restart_pg`와 배포 후 사람 계정의 두 단추 실측|
|10, 11|일반·바쁨·재시작·작업 대기에서 최종 회신 수|`failed_requester_wakes_retry_without_another_notification_pg`, `delegation_retries_the_same_unconfirmed_result_without_another_post_pg`, `background_delegation_waits_for_its_own_last_tool_and_reply_pg`, `claude_background_followup_closed_before_parent_persist_completes_delegation_pg`, `codex_completion_without_timing_keeps_the_final_answer`, `agy_thread_delegation_accepts_its_wake_origin_once_pg`, 세 실행 방식의 실측|
|10, 11|연쇄 작업과 중간 담당의 최종 답, 다른 턴의 종료, 실행 소멸|`claude_delegation_waits_for_background_started_by_followup_pg`, `parent_delegation_waits_for_the_workers_reply_to_its_child_pg`, `discord_turn_closes_only_its_own_delegated_task_pg`, `cleared_or_retired_execution_releases_waiting_delegation_pg`|
|10, 11|다른 서버에서 중단, 루틴 담당 교체, 전송 전 실패|`delegation_card_cancels_only_the_remote_waiting_input_pg`, `routine_starts_on_standby_and_rejects_a_replaced_owner_pg`, `unsubmitted_headless_input_resumes_before_the_next_message_pg`|
|12|제품 코드 순증과 기존 결과 게시 제거|기준 브랜치와 커밋 차이 측정|

## 다시 보내기

하루가 지난 미처리 입력에는 원래 글에 답글로 보낸 ‘입력 만료’ 카드가 있다. ‘답변 확인’ 카드에는 다시 보낼 수 있을 때만 이미 시작한 일이 두 번 실행될 수 있다는 경고가 있다. 답글로 연결할 글 번호와 다시 보낼 글 번호는 따로 기록한다. 단추가 없는 안내도 기존 답글 연결과 카드 제목을 유지한다. 두 안내 모두 자동으로 다시 보내지 않는다.

‘다시 보내기’는 사람이 쓴 Discord 원문 하나를 확인할 수 있을 때만 붙인다. 오류는 한도, 모델 일시 오류, 인증, 연결, 기타 실패가 대상이다. 대화 길이, 안전 검토, 중단, 위임·루틴·카드 입력, 여러 글을 합친 턴과 출처가 불확실한 턴은 제외한다. ‘모델 확인’의 ‘이어서 하기’는 그대로다. Claude·Codex는 접수 기록에서 턴을 연 글 하나의 번호를 확정한 뒤 그 채널에서 원문을 읽는다. 원문의 채널과 글 번호가 일치하고 사람이 쓴 글이어야 한다. 원문을 확인할 수 없으면 단추 없이 안내를 보낸다. agy는 시작할 때 확인한 원문과 턴의 키를 대조한다. agy가 재시작으로 이 정보를 잃으면 해당 채널과 제공자의 접수 기록에서 사람이 쓴 원문 한 건인지 확인한다. 최근 글이나 마지막 답글에서 번호를 추측하지 않는다.

단추에는 원래 글 번호만 넣는다. 누르면 기존 카드 저장소에 원래 글마다 하나인 `(RESEND, 원문 번호)`를 등록한다. 채널·스레드, 누른 사람과 쓰기 권한을 확인하고 그 자리의 원문을 읽는다. 전달한 글을 펼치고 답글이 인용한 문맥을 붙인다. 원문을 읽을 수 없거나 첨부를 모두 복원할 수 없으면 이유를 알리고 입력을 보내지 않는다. 거절 뒤 하루가 지나도 아직 대기 중인 전송이 없는 열린 안내는 다시 누를 수 있다. agy도 담당 컴퓨터에 첨부를 복원한다. 중복 접수는 처음 요청한 글로 확인하고 재시작 뒤에는 복원한 파일 경로까지 포함해 대기열에 넣었던 글과 대조한다. 기존 카드의 접수·전달·확정과 재시작 복구를 거친다. 전달이 불확실하면 새 입력을 만들지 않는다. 접수가 확인되면 안내 본문을 남기고 단추만 ‘보냄’으로 닫는다.

## 서버가 직접 올리는 글

아래에서 G는 `S/discord`, W는 `S/tui_o/writer`, C는 `G/commands`, O는 `R/outbox_actionable_delivery/routing_notice.rs`다. 같은 안내가 여러 경로에서 나가면 문구를 정하는 곳과 공통 출구를 함께 적었다. 처리 칸은 모든 고정 알림에 대해 `카드`, `에이전트만`, `없앰`, `알림봇에 남김` 가운데 하나를 적고, 모양 칸에는 명령 응답·원문처럼 함께 남는 글도 표시한다. 알림봇에 남긴 안내도 같은 카드로 보낼 수 있다. 카드와 글을 함께 보내는 경우 마지막 칸에 글을 남기는 이유를 적었다.

|번호|안내|처리|모양|구현|표시와 이유|
|---|---|---|---|---|---|
|P01|위임 접수·진행·작업 대기|카드|카드|G/delegation_card.rs:36,49,86,139|상태와 최근 두 줄을 펼쳐 둔다|
|P02|완료·일부 완료·실패·중단·보관|카드|카드|G/delegation_card.rs:39,68,182 · A:1447|같은 글에서 결과와 걸린 시간을 확인한다|
|P03|이관 보류|카드|카드|A:1452 · G/delegation_card.rs:46|중단 확인을 요청한다|
|P04|기한 경과|카드|카드|A:1460,1465|진행 중인 위임의 상태에 표시한다|
|P05|서브에이전트 상태와 연결 복구|카드|카드|G/subagent_card.rs:401,411,792 · G/status_panel_orphan_store.rs:287,549|작업 스레드로 연결한다|
|P06|백그라운드 작업 완료|카드|카드·글|D/cards/card_render.rs:18,49 · D/cards/inline_delivery.rs:8|모니터·건수·한 줄 요약은 대화 흐름을 유지하고 완료 본문을 반복하지 않는다|
|N07|미처리 입력 만료|카드|카드|G/catch_up/recovery.rs:157 · G/catch_up/api.rs:157 · G/catch_up/restart_notice.rs:18 · G/http.rs:254|원문에 답글로 붙이고 `relay_dead_letter` 기록으로 재시작 뒤 중복 발송을 막는다|
|N08|AI 답변 오류|카드|카드·글|W/turn_summary.rs:448,461,603 · W/deliver.rs:627 · G/answer_port/agy.rs:130 · G/http.rs:554|Codex가 오류를 먼저 알렸으면 뒤의 시간 한 줄은 오류 안내를 되풀이하지 않는다|
|N09|Claude 모델 확인|카드|카드|G/answer_port.rs:277,290 · G/button_cards.rs:537|이어서 하기를 유지한다|
|N10|agy 화면 조작·권한·대기|카드|카드|D/answer/agy/autonomous/screens.rs:114|필요한 조작을 안내한다|
|N11|agy 대화 초기화와 자동 재실행 보류|카드|카드|D/input/start/intake_turn/replay_start.rs:164,189 · G/answer_port/agy/recovery.rs:25|복구 후의 상태를 알린다|
|N12|진행 정체·대기열 멈춤|카드|카드|D/watch/supervisor.rs:975 · D/watch/unknown_notice.rs:17|미확인 상태를 알린다|
|N13|agy 중단 미확인·창 종료·기록 중단|카드|카드|S/agy_acp/relay/recorded_turn.rs:1261 · D/answer/agy/live.rs:714|중단과 확인이 필요한 상황을 구분한다|
|N14|세션 시작 거절·작업 폴더 없음|카드|카드·글|D/input/start/intake_turn/host_refusal.rs:76 · D/session/runtime.rs:170,177|없는 폴더 경로와 담당 변경 명령을 복사할 수 있게 글로 둔다|
|N15|첨부 저장 성공·실패|카드|카드|G/receive/attachments.rs:68,88,95 · G/outbound/channel.rs:197|성공하면 크기와 저장 위치를 함께 표시한다|
|N16|입력 저장·추가 전달·원격 접수 미확인|카드|카드|G/receive.rs:52 · G/receive/remote_agent.rs:103|접수 여부를 알린다|
|N17|입력 보류·첨부 거절·시작 실패·추가 지시 미확인|카드|카드|D/input/dispatch/notice.rs:80,148,183 · D/input/dispatch/boot_custody.rs:41|입력이 멈춘 이유를 남긴다|
|N18|대기열 저장 실패·용량 초과·복구 실패|알림봇에 남김|카드|G/receive.rs:52 · D/queue/overflow.rs:16,56 · O:23,74 · D/input/start/provider_dispatch/start_failure.rs:212 · R/outbox_actionable_delivery/session_notice.rs:64–136|대기열이 가득 찬 안내는 담당 에이전트 봇이 멈췄을 때도 전달돼야 한다. 처리하지 못한 상황을 같은 카드로 알린다|
|N19|입력 보관·전달 지연·전달 완료|카드|카드|D/queue/input_owner/ingress.rs:139,140 · D/queue/input_owner/delay_notice.rs:134,136|전달 상태를 알린다|
|N20|입력 유지 사유·프로세스 종료·시작 미확인|알림봇에 남김|카드|D/queue/retained_notice.rs:175,242,254 · O:24–28,74–78 · R/outbox_actionable_delivery/session_notice.rs:64–136|글이 처리되지 못해 입력을 보관한 안내는 담당 에이전트 봇이 멈췄을 때도 전달돼야 한다. 보관 중인 이유를 같은 카드로 설명한다|
|N21|세션 이동·복구·전달 실패|알림봇에 남김|카드|D/finish/active_supply.rs:251 · G/button_cards.rs:167 · G/outbound/serenity_reference/recovery_notice.rs:48 · S/message_outbox/forward_exhausted.rs:9 · O:24,80–86 · R/outbox_actionable_delivery/session_notice.rs:64–136|전달 실패·다시 보내기 안내는 대화하던 봇이 우선 보내되 꺼졌거나 권한이 없으면 알림봇이 같은 카드로 한 번 보낸다. 미응답 글의 기존 다시 보내기를 유지한다|
|N22|담당 결정 대기·해제|알림봇에 남김|카드|S/cluster/intake_router_hook/owner_record/plan.rs:130,159,383 · O:29,30|담당 컴퓨터가 준비되지 않았거나 창 연결이 풀린 상태라 담당 봇에 기댈 수 없어 알림봇으로 처리를 맡을 컴퓨터를 알린다|
|N23|외부 에이전트 회신·실패·만료|카드|글·카드|S/remote_agent_mailbox/store.rs:239,270,275,280 · O:31–33|상대가 보낸 답은 원문을 보존한다. 실패와 만료는 카드로 보낸다|
|N24|재개 실패 후 새 대화·보관한 인계|알림봇에 남김|카드·글|S/claude/fresh_notice.rs:17,74 · O:34 · R/routes/agents_turn_target/rotation.rs:85,127|이전 대화를 잇지 못하거나 세션 전환이 밀린 상태라 담당 봇에 기댈 수 없어 알림봇으로 알린다. 보관한 인계의 값은 복사할 수 있도록 글로 둔다|
|N25|출력 실패·중단|알림봇에 남김|카드·글|S/tui_o/alarm.rs:457 · O:35–41,74 · R/outbox_actionable_delivery/session_notice.rs:64–136|답이 올라가지 않거나 출력이 중단된 안내는 담당 에이전트 봇이 멈췄을 때도 전달돼야 한다. 운영자에게 보내는 사건 번호와 진단 기록은 검색·복사를 위해 글로 둔다|
|N26|로그인 필요·사람의 답·담당이 풀지 못한 막힘|카드|카드|S/project_engine/planner.rs:1140–1162,1165–1192 · S/project_engine/tell.rs:56,110 · G/delegation_card.rs:257,356|같은 프로젝트에서 같은 제공자의 로그인을 기다리는 일감은 대표 하나만 표시한다. 담당 에이전트 봇이 할 일, 일감 제목, 프로젝트 이름과 단추를 보낸다. 담당 봇이 꺼졌거나 권한이 없으면 알림봇이 한 번 보낸다. Discord가 카드를 거절한 때만 글로 한 번 보낸다|
|N27|프로젝트 문제·확인 요청|카드|카드|S/project_engine/triage.rs:64–72 · S/project_engine/decision.rs:63,348 · D/decisions/project.rs:407 · G/decisions/publication.rs:141,568|결정 포럼의 카드에 모으고 별도 공지를 반복하지 않는다|
|N28|결정 미응답·의견·파일 제외·결과·장기 지연|카드|글·카드|G/decisions/followup.rs:164,185,238,414,447|스레드의 호출과 응답 번호를 보존한다. 하루를 넘긴 지연은 번호 없이 N26과 같은 카드로 알리고 ‘결정 보기’ 단추를 붙인다|
|N29|루틴의 멈춤·실패·연속 실패|카드|카드|S/routines/discord_log.rs:94,109 · S/routines/discord_log/presentation.rs:68 · S/routines/discord_log/failure_alert.rs:39 · O:62–72|담당 에이전트 봇이 카드로 보낸다. 시작·재개·분리와 직접 누른 멈춤은 N36처럼 없애 명령 응답으로만 알린다|
|N30|이슈 진행·완료|없앰|카드|S/issue_announcements.rs:61|담당 채널로 저절로 올리던 고정 공지는 없앴다. 이슈를 만들 때 알릴 채널을 직접 정한 요청만 알림봇 카드로 올리고 같은 글을 갱신한다|
|N31|화면 보기·만료·종료|카드|카드|R/routes/desktop_handoff/card.rs:78,94,106|사용 가능한 조작과 종료를 표시한다|
|N32|대화 지우기·설정 적용 시점과 거절|없앰|글|D/status/channel_clear.rs:194 · D/actions/control/provider_reset.rs:86,101|별도 고정 알림은 없앴다. 명령에 짧게 답하고 거절 사유를 복사할 수 있게 한다|
|N33|일감의 머지|카드|카드|S/project_engine/tell.rs:162 · G/delegation_card.rs:257,356|프로젝트마다 한국 날짜로 하루 한 장을 고쳐 가며 일감 제목과 PR 단추를 잇는다. 12개가 차면 새 카드로 잇는다|
|N34|일감의 실패·멈춤·시작 못 함·되돌아옴·앞 일감 빠짐|에이전트만|없음|S/project_engine/tell.rs:110–159,188–240|담당이 먼저 처리하도록 채널에 글을 올리지 않고 담당 에이전트만 깨운다. 담당이 해결하지 못한 막힘은 N26 카드로 알리고, 담당 깨우기가 꺼진 프로젝트만 바로 카드로 알린다|
|N35|끝난 일감의 작업 폴더 남김|없앰|없음|S/maintenance/jobs/worktree_orphan_sweep/finished.rs:118–135|커밋하지 않은 변경 때문에 폴더를 남긴 사실은 프로젝트 이력(`worktree_kept`)에만 기록하므로 채널에 다시 알리지 않는다|
|N36|저절로 다시 하는 중·프로젝트 완료·처리 컴퓨터 변경·설정 적용 중·루틴 시작/재개/분리/직접 멈춤|없앰|없음|S/project_engine/tell.rs:110 · S/project_engine/planner.rs:874|프로젝트 화면·이력·마지막 머지 카드·명령 응답으로 알 수 있어 별도 고정 알림을 없앴다|

## 글을 그대로 두는 이유

|출력|모양|구현|근거|
|---|---|---|---|
|서브에이전트 스레드의 답과 도구 출력|글|G/subagent_card.rs:129|세부 작업을 발생 순서대로 읽는다|
|완료 꼬리말과 작업 알림 표지|글|D/cards/footer_only_marker.rs:22 · D/terminal/task_notification_prompt.rs:30|이미 보낸 완료 본문을 반복하지 않는다|
|답변·생각·도구 한 줄·사용량|글|W/deliver.rs:726,916 · D/answer/agy/live.rs:1098 · D/answer/agy/replay.rs:642|대화 순서와 원래 글의 편집·전송 기록을 유지한다|
|agy 할 일·진행·길이 압축·백그라운드 출력|글|S/agy_acp/relay/output.rs:321 · D/answer/agy/live.rs:647,655,727|작업 흐름 안에서 해당 줄을 갱신한다|
|파일과 원래 답 재게시|글|G/answer_port.rs:373 · G/answer_port/agy.rs:111 · G/answer_port/repost.rs:314|파일과 원래 답의 형식을 유지한다|
|직접 입력·추가 입력·주입 알림|글|W/input_notices.rs:51 · D/terminal/synthetic_start_wiring.rs:80,118 · G/notice_gateway.rs:22|어떤 글이 입력됐는지 원문과 연결한다|
|외부 메시지 입력 사본|글|R/routes/imessage_input_notice.rs:66|외부 원문을 그대로 보여 준다|
|로컬·지원하지 않는 명령|글|D/input/start/pre_admission_control.rs:83,91|해당 명령에 바로 답한다|
|접수 반응 실패 시 대체 안내·철회 확인|카드·글|G/outbound/reaction_control.rs:50,56 · D/finish/native_effects.rs:556|반응을 남길 수 없을 때 카드를 보낸다. 철회 확인은 요청에 짧게 답한다|
|일반·프로젝트 결정 질문·선택·마감|카드·글|D/decisions/project.rs:407 · G/decisions/publication.rs:141,568|조작은 카드에 두고 첨부와 토론 맥락은 원문으로 남긴다|
|루틴 실행 입력과 감지 안내|글·카드|S/routines/channel_input.rs:174,231 · G/routine_delivery.rs:132,136|실행할 지시는 원문을 유지하고 감지 결과는 카드로 알린다|
|질문·선택·차트·권한·안전 검토|카드|G/button_cards.rs:284 · G/session_choice.rs:1283,1295 · G/safety_refusal_card.rs:62|각 조작의 기존 단추를 유지한다|
|사용자 연결 승인|카드|G/user_pairing.rs:45,53|승인 코드와 조작을 함께 보여 준다|
|중단·지우기·재시작 명령|글|C/text_commands.rs:33 · C/text_commands/native_stop.rs:27 · C/restart.rs:74,101|요청한 명령에 짧게 답한다|
|모드·세션·터미널 명령|글|C/fast_mode.rs:47 · C/tuimode.rs:46 · C/tui_passthrough.rs:39,71 · C/session.rs:51|현재 설정이나 터미널 출력을 그대로 읽는다|
|스킬·도구 거절·프롬프트·개인 설정|글|C/skill.rs:113 · C/tool_call.rs:116 · C/system_prompt.rs:111,135 · C/usage_footer.rs:33|호출자에게 원래 값과 파일을 돌려준다|
|기기 선택과 결과|카드·글|C/sidecar.rs:21,31 · G/sidecar_interaction.rs:287,315|선택은 메뉴에서 받고 결과는 짧게 답한다|
|누른 사람에게만 보이는 확인과 오류|글|G/connect/gateway_runtime.rs:484,595 · G/picker_components.rs:25,38 · G/delegation_card.rs:265 · G/safety_refusal.rs:33 · G/decisions/discussion.rs:56|누른 사람에게만 해당하는 응답을 채널에 남기지 않는다|
|API 중계·긴 글·파일|글|G/outbound/send_api.rs:17 · G/outbound/send_to_agent.rs:55 · G/outbound/manual_delivery.rs:190,207 · R/outbox_actionable_delivery.rs:108|보낸 사람이 정한 본문과 파일을 유지한다|
