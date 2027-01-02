# 답변 중 받은 사람 입력과 agy 대기열 복구

[차트](AgyBoundFront.chart.mmd) · [모델](AgyBoundFront.tla) · [검사 설정](AgyBoundFront.cfg)

카드 선택과 넘겨받기 완료가 사람 입력 판정에서 빠져 대기열의 작성자가 합성 입력 기본값 1로 남았다. 대기열 소유자가 입력을 받는 채널에서는 일반 대기 함수보다 먼저 시작 예약을 거친다. 이때 원래 요청자의 번호를 보존해야 다시 읽은 원문과 접수 기록을 대조할 수 있다.

## 작업 중 글을 받는 순서

아래 표는 `src/services/` 기준이다. `입력/`은 `chat/input/`, `소유자/`는 `chat/input/start/provider_dispatch/owner_input/`을 가리킨다.

| agy의 상태 | 다음 동작 | 구현 |
|---|---|---|
| 쉬는 것처럼 보임 | 진행 중인 기록과 활성 턴이 없으면 기존 시작 절차를 밟는다. 시작 직전 예약 작업이 깨면 `timer_woken`으로 같은 글을 돌려놓는다. | `소유자/acp_input.rs:131`, `입력/start/intake_turn/replay_start.rs:178` |
| 예약 작업이나 사람의 요청을 처리하는 중 | 바로 받을 수 있는 일반 글 중 가장 먼저 온 글부터 한 건씩 전달한다. 무음·루틴·DISPATCH 등 별도 처리가 필요한 글은 대기열 안에서 서로의 순서를 유지한다. | `chat/queue/input_owner/drive.rs:610,870`, `소유자/acp_input.rs:57,74`, `turn_orchestrator/queued_head/v2.rs:266` |
| 인수 확인 중 | 같은 글의 합류 행만으로는 전달을 확정할 수 없다. 중계기 수락 기록, 화면 입력기의 수락 목록 또는 완료 기록을 확인한다. 확인이 되지 않으면 글을 남기고 즉시 전달 때와 같은 안내를 한다. | `agy_acp/actor/recorded_steering.rs:176,307`, `소유자/acp_input.rs:101,120` |
| 멈춤 | 새 인계를 막는다. 보내기 직전에도 정지 여부를 확인한다. 재개 시 남은 글 중 전달할 수 있는 첫 글부터 처리한다. | `chat/queue/input_owner/drive.rs:846`, `입력/busy_send/acp_steer.rs:67`, `agy_acp/steering.rs:55` |

| 입력 경로 | agy | Claude·Codex |
|---|---|---|
| Discord `discord/receive.rs`의 `handle_event` → `chat/input/queue_effects.rs`의 `finish_live_message` | 앞선 접수를 기다린 뒤 일반 글을 전달한다. | 첨부 없는 일반 글은 즉시 전달을 먼저 검토한다. |
| HTTP `입력/start/headless_turn/replay_start.rs:35,76` | 출처와 옵션을 확인한다. 대기 글에도 같은 기준을 쓴다. | 기존 출처와 옵션 검사를 유지한다. |
| iMessage `chat/status/turn_deliver/prepared.rs:230` | 원문과 발신자를 검증한 뒤 일반 글의 순서를 확인한다. | 이 경로를 사용하지 않는다. |
| 즉시 전달 `입력/busy_send/acp_steer.rs:39` | 앞서 온 일반 글을 대기열 소유자가 보낸 뒤 새 글을 제안한다. | 활성 턴에 바로 제안한다. |
| 대기열 `입력/start/provider_dispatch/owner_input.rs:281`, Windows `소유자/acp_input.rs:206` | 같은 대기열에서 선택한 글만 맡아 전달하고, 인수한 한 건만 정산한다. | 릴레이 실행 중에는 선두를 보류한다. |

운영 알림은 `chat/status/snapshot.rs:127`에서 사람이나 에이전트의 대기 글을 확인한다. 루틴만 남으면 5분을 세지 않는다. 배경 작업 중 미전달 알림은 agy에 적용한다. 화면의 작업 상태는 유지한다. 아래 TLC 결과는 기존 모델의 검사 범위에 한정한다.

## 진입점 전수표

경로 기준은 `src/`다. 아래에서 D는 `services/discord/`, C는 `services/chat/`, Q는 C 아래 `queue/input_owner/`, P는 C 아래 `input/start/provider_dispatch/`, V는 `services/turn_orchestrator/queued_head/v2/`를 가리킨다.

| 입력 또는 재진입 | 호출 위치 | 같은 판정을 쓰는 범위 |
|---|---|---|
| 단추와 선택 메뉴 | D `button_cards.rs:1186,1162,651,737` | 누른 사람, 채널, 현재 표시한 판본으로 선택을 확정한다. |
| 카드 양식 제출 | D `button_cards.rs:1140,1071,1134` | 단추와 같은 `commit`이 `a2ui-modal` 원본을 기록한다. |
| 카드 최초 전달 및 미완료 재개 | D `button_cards.rs:740,765,801,834,950` | `a2ui_card` 원문을 보낸다. 원격 전달도 승인한 원문만 사용한다. |
| 아이메시지 및 카드 HTTP 입력 | `server/routes/domains/runtime.rs:130`, `server/routes/agents_turn_deliver.rs:125,188,209,242` | 요청자, 대상과 출처를 확인하고 사람 입력 정보를 만든다. |
| 넘겨받기 완료 | `server/routes/desktop_handoff/mod.rs:321,653,658`, `server/routes/agents_turn_deliver.rs:201` | 서버의 완료 호출과 소유자 번호가 필요하다. |
| 원격 채널 소유자에게 보낸 카드 및 넘겨받기 | `server/routes/domains/runtime.rs:31`, `server/routes/agents_turn_deliver/card.rs:110,153` | 승인 기록을 찾아 같은 전달 함수로 합류한다. |
| 즉시 시작 및 답변 중 보관 | `server/routes/agents_turn_deliver/agy_input.rs:51,65,93`, C `status/turn_deliver.rs:141,199,222,304`, C `input/start/headless_turn.rs:301` | 시작 예약에 원본을 연결한다. 소유자가 받는 경로는 일반 `enqueue`의 `queue_entry`(C `status/turn_deliver.rs:246,343`)에 이르기 전에 처리한다. |
| 앞선 턴 종료, 대기열 깨우기 및 재시도 | Q `drive.rs:377,631,853`, P `owner_input.rs:131,276–330,888,985` | agy의 선두 처리는 위 상태 표를 따른다. Windows의 기록 입력은 P `owner_input/acp_input.rs:167,197`에서 별도 소유권과 기처리 여부를 확인한다. |
| 재시작 및 미완료 실패 기록 회수 | P `owner_input.rs:963`, P `owner_input/native_input.rs:250,309,325`, C `queue/waiting_inputs.rs:75`, Q `recovery.rs:29` | 보존 파일을 읽는다. 실패 기록이 남아 있으면 기존 정산 경로가 처리한다. |

## 모델의 전이와 구현

| 전이 | 구현 위치 | 효과 |
|---|---|---|
| Init | C `input/start/headless_turn/admission.rs:13`, Q `start.rs:24,76`, Q `origin.rs:52`, `services/turn_orchestrator/queued_head/v2.rs:90` | 일반 사람 입력은 요청자의 번호를 보존한다. 이전 파일에서 읽은 번호 1도 초기 상태에 포함한다. |
| EndTurn | C `queue/mailbox_finish.rs:130`, Q `drive.rs:862,894`, P `owner_input/acp_input.rs:57` | 실행 중인 턴이 끝나면 다음 입력을 시작할 수 있다. |
| Restart | V `actor.rs:54,77`, `services/turn_orchestrator/queued_head/v2.rs:246`, P `owner_input/native_input.rs:250,309,325` | 저장한 원문, 작성자와 미정산 기록을 복원하고 정산을 다시 시도한다. |
| Retry | P `owner_input/acp_input.rs:265,225`, `services/imsg_reply/agy_input.rs:58,267`, `services/session_host/thread_host.rs:135,150`, Q `drive.rs:715` | DB 조회 실패, 실행 위치 미확정 또는 작성기 준비 중에는 기존 보류와 재시도 경로를 쓴다. |
| Deliver | `services/imsg_reply/agy_input.rs:228,257,272`, P `owner_input.rs:1147`, P `owner_input/acp_input.rs:240`, V `control.rs:266` | 입력과 대상이 일치해야 넘긴다. 성공한 인계만 해당 원문을 소비한다. |
| Reject | `services/session_host/thread_host.rs:120`, `services/imsg_reply/agy_input.rs:71,269`, P `owner_input.rs:1128,853`, P `owner_input/acp_input.rs:230`, V `control.rs:250,274,287,302`, V `origin.rs:98` | 원문 대조가 실패하거나 기록한 부모의 로컬 배치가 없다고 확정되면 소유권을 확인해 맨 앞 한 건만 제거한다. 같은 파일에 실패 정산 의무를 남긴다. |
| NewerPress | D `button_cards.rs:781,862`, `db/chat_cards.rs:20,60,97` | 새 선택은 다른 원본 번호를 갖는다. 늦은 정산이 그 선택을 되돌리지 않는다. |
| DeferDrop | `services/queue/cancel_effects.rs:400,425,430,464-473` | 거절 뒤 DB가 끊겨 즉시, 250ms 뒤, 다시 1초 뒤의 세 시도가 모두 실패하면 정산 의무는 파일에 남는다. DB만 복구돼도 유휴 채널에서는 안내와 카드 복구가 계속 미뤄질 수 있다. |
| ChannelEvent | Q `drive.rs:744`, Q `notice.rs:132` | DB 복구 뒤 다음 채널 처리에서 정산 경로를 다시 호출한다. |
| CommitDrop | `services/queue/cancel_effects.rs:406,476,545`, `services/imsg_reply/agy_input.rs:195,212`, `db/chat_cards.rs:97` | 실패가 기록된 경우에만 같은 트랜잭션으로 유효한 원래 카드와 채널 안내를 갱신한다. 정산 성공 뒤에 파일의 의무를 지운다. |
| Redisplay | D `button_cards.rs:950,801,888` | 기존 복구 작업이 새 판본을 표시한다. 표시가 끝난 뒤 다시 누를 수 있다. |

## 검사 범위

모델은 세 출처, 답변 중과 유휴, 정상과 다섯 가지 불일치, DB 조회 장애와 작성기 미준비, 실행 위치 미확정을 조합한다. 원문 한 건과 그 뒤의 정상 입력 한 건을 둔다. 즉시 시작은 유휴 상태의 전달로, 거절 뒤 정산 중 일어난 DB 장애와 재시도 소진은 한 전이로 묶었다. 복구 후 재개한 정산은 성공한다고 가정한다. 약한 공정성은 내부 전이에만 적용한다. 채널 이벤트나 재시작이 반드시 일어난다고 가정하지 않는다. 유효 기간이 지난 카드, 영구적인 네트워크 단절과 실제 외부 화면은 검사 범위 밖이다.

`Safety`는 잘못된 원문의 인계와 순서 역전을 금지한다. `Progress`는 정산이 보류돼도 다음 입력이 진행되는지, `Settlement`는 정산이 재개되면 안내가 기록되고 해당 카드가 다시 표시되는지, `NewerSafe`는 새 선택이 보존되는지 검사한다. TLC 2.19에서 초기 144개, 생성 2,389개, 고유 978개 상태를 깊이 6까지 검사했고 위반이 없었다. 별도로 무조건 안내가 기록된다는 속성을 검사하자 다음 입력을 보낸 뒤 정산이 보류된 채 유휴 상태에 머무는 반례가 나왔다. 이 검사는 실제 서버 전달을 증명하지 않는다.
