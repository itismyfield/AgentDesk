# 연결한 스레드의 첫 글과 서버 재시작 뒤의 글

[연결 수명](../../design/i11414-bind-session.design.md) · [세션 시작 차트](AttachedThreadStart.chart.mmd) · [모델](AttachedThreadStart.tla)

직접 연 대화의 작업 폴더와 부모 채널의 폴더가 다르다고 가정한다. 첫 글을 처리하고 나면 이동 요청은 사라진다. 다음 글에서도 등록 때 저장한 `sessions.cwd`가 시작 폴더다. 실행 중인 창이 있으면 같은 실행을 쓰고, 종료됐다면 공급자가 검증한 대화 번호로 재개한다.

## 모델 전이와 코드

경로는 저장소 루트 기준이다. 표에서 D는 `src/services`, M은 `src/services/chat/input/start`를 뜻한다.

| 전이 | 조건과 결과 | 코드 |
|---|---|---|
| Init | 부모와 다른 폴더를 쓰는 외부 대화, 일반 자식, 설정 폴더를 바꾼 채널 중 하나 | D/chat/session/adopt/binding.rs:163, M/provider_isolation.rs:72, D/chat/session/runtime/restore_cwd.rs:13 |
| Register | 원래 대화의 번호와 폴더, 스레드 등록, 첫 이동 요청을 함께 저장 | D/chat/session/adopt/binding.rs:230,255, src/db/dispatched_sessions/hosted_execution/external.rs:159,175 |
| TakeOver | 원래 창이 끝난 뒤 첫 전달에 성공하면 관리 중으로 전환하고 이동 요청 삭제 | D/chat/session/adopt/wait.rs:12, M/intake_turn.rs:616, src/services/runtime_store/channel_prefs.rs:147, src/db/dispatched_sessions/hosted_execution/external.rs:235 |
| Restart | 이동 요청을 복원하고 실행이 살아 있는지 확인한다. 관리 중인 스레드는 이동 요청이 이미 없어도 연결을 유지한다 | src/services/session_host/terminal_switch.rs:34,91, D/chat/recovery/session_reader.rs:144,528,587 |
| Resolve | 준비 단계가 부모 작업 트리나 다른 실행의 위치로 연결 폴더를 바꾸지 않는다 | src/services/session_host/host_decision.rs:106, D/chat/session/runtime/restore_cwd.rs:383, src/db/dispatched_sessions/provider_session_selector.rs:110,138 |
| Resolve | 부모 정보가 없어도 스레드·공급자·봇이 맞는 저장 폴더를 읽고 캐시 경로와 대조한다. 해제 예약 중에도 경로를 보호한다. 일반 자식과 일반 채널은 기존 선택 순서를 따른다 | src/db/dispatched_sessions/hosted_execution/external.rs:182, M/intake_turn.rs:127,146,175,256,616,641,655, M/headless_turn.rs:337,347, M/provider_isolation.rs:72,177 |
| Refuse | 폴더가 없으면 부모로 재시도하지 않는다. 대기열에서는 미전달 안내를 보내고 직접 입력은 폴더 안내를 쓴다. 자동 실행은 전환 잠금과 예약을 풀고 대기열 소유자에게 실패 사유를 넘긴다 | D/chat/session/runtime.rs:51,100, M/intake_turn.rs:157,294,297, M/provider_dispatch/owner_input.rs:1156, D/chat/queue/retained_notice.rs:127, M/headless_turn.rs:361–372 |
| Dispatch | 선택한 폴더로 전달한다. Codex의 실행 조건 비교와 이전 대화 검증, Claude의 기록 확인을 유지한다 | M/intake_turn.rs:791,1228,1319, M/provider_dispatch.rs:111,327,373, src/services/codex/hosted_turn/replacement.rs:29,69, src/services/codex/hosted_turn/restart_intent.rs:211, src/services/claude/hosted_turn/handoff.rs:183, D/chat/answer/agy/producer.rs:1331 |

## 시작 경계의 전체 호출부

| 경계 | 직접 호출부 | 도착 지점 |
|---|---|---|
| 일반 입력 전 복원 | D/discord/receive.rs의 `handle_event` | D/discord/receive/forwarded_attachment.rs의 `restore_thread_session` → D/chat/session/runtime.rs:338,355 |
| 첨부 준비 전 복원 | D/discord/receive/forwarded_attachment.rs:80 | 같은 복원과 자식 초기화 판정 |
| 로컬 입력 | D/chat/input/start.rs:150 | M/intake_turn.rs:30 → 126 → 364 |
| 재시작 중 수신한 글 | D/discord/catch_up/api.rs:128 | D/chat/queue/turn_admission.rs:147,181 → 대기열 선두 |
| 저장된 대기열 복구 | D/chat/queue/input_owner/ingress.rs:439,452 | 대기열 선두 |
| 다른 노드에서 전달한 글 | M/intake_turn/worker_entry.rs:6,38 | 소유자가 있으면 대기열 선두, 직접 경로는 같은 파일 43행 → M/intake_turn.rs:30 |
| 대기열 선두 | D/chat/input/dispatch/queued.rs:81,106 | D/chat/input/dispatch/local_turn.rs:22 → D/chat/input/start.rs:150 → M/intake_turn.rs:124,362 |
| 준비한 사람 입력 | M/headless_turn.rs:24 | M/headless_turn.rs:45 → 179 → 415 |
| 예약된 자동 입력 | M/headless_turn/entrypoints.rs:18 | M/headless_turn.rs:45 → 179 → 415 |
| 대기열 소유자가 재개한 자동 입력 | M/headless_turn/entrypoints.rs:61 | M/headless_turn.rs:45 → 179 → 415 |
| 공급자 실행 | M/intake_turn.rs:1152 | agy 기록 입력은 M/intake_turn.rs:1228, 터미널 입력은 M/intake_turn.rs:1319 → M/provider_dispatch.rs:111 |

## 검증 범위

`Legacy`가 참인 [수정 전 설정](Before.cfg)에서는 이동 요청이 끝나면 캐시나 부모 폴더를 쓴다. TLC의 `Continuity` 반례는 원래 폴더가 존재하고 Codex 실행이 살아 있는데도 빈 캐시에서 부모 폴더를 선택하여 실행을 교체하는 경우다.

[수정 후 설정](AttachedThreadStart.cfg)에서 `First`는 첫 인수와 이동 요청 소비, `Attached`는 저장 폴더 선택과 폴더 부재 시 중단, `Ordinary`는 일반 채널과 스레드의 선택을 검사한다. 캐시는 비어 있거나 부모 또는 저장 폴더를 가리킬 수 있다. `Sent`와 `Stopped`는 관찰 종료 상태다.

모델은 첫 답이 끝났고 이전 대화 번호가 유효하며 초기화나 해제 요청이 없는 경우로 한정한다. 공급자별 기록 확인과 실제 Discord 전달은 추상화한다. 실행 경계는 `attached_thread_keeps_its_conversation_after_restart_pg`에서 Claude와 Codex에 대해 검사한다. agy는 공통 폴더 선택까지 모델에 포함한다.

`recovered_and_forwarded_inputs_start_in_the_attached_folder_pg`는 복구, 대기열 재개, 작업 노드 전달을 거친 뒤 실제 시작에 선택한 폴더를 비교한다. `missing_attached_folder_keeps_each_input_and_releases_the_queue_pg`는 폴더가 사라졌을 때 자동 요청과 뒤따르는 글의 원문 보관과 안내를 검사한다. `thread_launch_decision_table_pg`는 등록 전후의 부모 작업 트리 생성 허용 여부와 해제 예약 중의 폴더를 비교한다.
