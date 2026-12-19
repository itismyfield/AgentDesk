# 재시작 복구 kickoff 식별자와 finalizer 가드

코드 기준: `9a12a379b93049c5849900c80795b5ddf446a65f`.

## 질문

시작한 턴은 결국 메일박스를 놓는가(PROPERTY `MailboxEventuallyReleased`: 어느 시점부터 토큰이 계속 없다).
`TurnFinalizer identity-guarded mailbox release skipped ... active_user_message_id=0`이 찍힌 뒤 메일박스가 풀리지 않는 경로를 찾는다.

## 모델

변수 `phase`(idle → live → down → recovered → finished), `token`, `active`(메일박스 `active_user_message_id`), `holder`, `wrong`, `staleDone`.

- `RowKind = "real"`: 행에 Discord 메시지 id가 있다(`user_msg_id = effective_finalizer_turn_id = 1`).
- `RowKind = "zero"`: `user_msg_id = 0`(TUI 직접 입력, turn/deliver 주입 입력). finalizer 키는 `effective_finalizer_turn_id`(주입 id·finalizer id·합성 id, 모델 값 2). `inflight/model.rs`의 `effective_finalizer_turn_id`
- `Policy = "before"`: 복구 kickoff가 `optional_message_id(row.user_msg_id)`로 메일박스를 잡는다(0 → None).
- `Policy = "after"`: 복구 kickoff가 행의 finalizer 키로 잡는다.
- `Policy = "weak"`: 버린 대안. guarded miss에서 active id가 0이면 채널 단위로 푼다.

| 전이 | 코드 |
|---|---|
| `Start` | `turn_orchestrator.rs:2018`(try_start_turn), TUI 직접 `synthetic_start/claim/admitted.rs:121` |
| `Restart` | 메일박스 actor 상태는 메모리, inflight 행은 디스크에 남는다 |
| `Reattach`(창 살아 있음) | `recovery_engine/runtime.rs:193`,`:325` → `turn_orchestrator.rs:2018` |
| `Kickoff`(창 없음) | `restore_inflight.rs`의 `restore_inflight_states` → `restore_inflight/kickoff_identity.rs`의 `reader_kickoff` → `queue_io/turn_admission.rs`의 `mailbox_recovery_kickoff` |
| `Finalize` | `turn_bridge/post_loop_finalize.rs:650` → `turn_finalizer/episode.rs:93` → `episode_identity.rs:345`, miss 로그 `turn_finalizer/finalize.rs:254` |
| `Stale` | 앞 턴의 늦은 terminal, `turn_finalizer/finalize.rs:188` |

## 런타임 형식 거절 (#8516)

운영 진입점 두 곳은 공통 부팅 복구로 합류한다.

| 진입점 | 경로 |
|---|---|
| Discord Gateway | `src/services/discord/runtime_bootstrap/framework_setup.rs:107` → `src/services/discord/runtime_bootstrap/recovery_flush.rs:45` |
| REST worker | `src/services/discord/runtime_bootstrap.rs:348` → `src/services/discord/runtime_bootstrap/queued_recovery.rs:16`, `:24` |
| 공통 부팅 복구 | `src/services/discord/runtime_bootstrap/queued_recovery.rs:31` → `:63` → `:216` → `src/services/discord/recovery_engine/restore_inflight.rs:93` → `:110` → `:115` |

| 모델 전이 | 구현 좌표와 동작 |
|---|---|
| `Start` | `src/services/discord/mailbox_ops.rs:162`에서 턴을 받고, `src/services/discord/inflight/model.rs`의 `InflightTurnState::new`에서 행의 턴 식별자를 만든다. |
| `Restart` | `src/services/discord/runtime_bootstrap/shared_data.rs:114`에서 메일박스 레지스트리를 초기화하고 `src/services/discord/recovery_engine/restore_inflight.rs:98`에서 디스크 행을 읽는다. |
| `Reattach` | `src/services/discord/recovery_engine/restore_inflight.rs`의 `restore_inflight_states` → `src/services/discord/recovery_engine/runtime.rs:325`에서 행의 finalizer 키로 메일박스를 다시 잡는다. |
| `Kickoff` | `src/services/discord/recovery_engine/restore_inflight.rs`의 `restore_inflight_states`가 `reader_kickoff`로 실행을 확인한 뒤 `src/services/discord/queue_io/turn_admission.rs`의 `mailbox_recovery_kickoff`에서 복구 리더의 메일박스를 잡는다. |
| `Finalize`, `Stale` | `src/services/discord/turn_bridge/post_loop_finalize.rs:649` → `src/services/discord/turn_finalizer/episode.rs:105` 또는 `src/services/discord/turn_finalizer/finalize.rs:182`에서 턴 키가 맞을 때 슬롯을 해제한다. |
| `RejectUnknown` | `src/services/discord/recovery_engine/restore_inflight.rs:233`–`:237`에서 미상 형식 또는 형식 필드가 없는 미래 버전 행을 거절한다. 공통 WARN은 `src/services/discord/recovery_engine/restore_inflight/runtime_kind_skip.rs:31`에 있다. |
| `RejectMissing` | `src/services/discord/recovery_engine/restore_inflight.rs:1686`–`:1699`의 추론 형식 FIFO 누락 분기가 같은 WARN을 남긴다. |
| `SettleRejected` | `src/services/discord/recovery_engine/restore_inflight/runtime_kind_skip.rs:37` → `src/services/discord/recovery_engine/restore_inflight/kickoff_identity.rs:142`에서 기존 메일박스 정산을 끝낸다. |
| `AdmitFollowing` | `src/services/discord/mailbox_ops.rs:162`로 후속 턴이 들어올 수 있다. 모델은 기존 정산이 끝난 뒤 안내 예약과 행 정리 사이에 이 전이를 허용한다. |
| `ReserveNotice` | `src/services/discord/recovery_engine/restore_inflight/runtime_kind_skip.rs:41`–`:59` → `src/services/discord/recovery_engine/analytics_transcript.rs:45`의 턴 키 및 `src/services/message_outbox.rs:234`, `:283`의 영속 중복 제거를 사용한다. `src/services/message_outbox/session_notice.rs:20`에서 세션 공지로 지정하고 `src/server/outbox_actionable_delivery/session_notice.rs:40`에서 전달한다. |
| `EnqueueFailed` | `src/services/discord/recovery_engine/restore_inflight/runtime_kind_skip.rs:60`–`:69`에서 outbox 실패를 WARN으로 남긴 뒤 기존 정리로 진행한다. |
| `ClearRejected` | `src/services/discord/recovery_engine/restore_inflight.rs:238`, `:1700` → `src/services/discord/inflight/clear_store/reconcile_gate.rs:135`에서 기존 식별자·세대 조건으로 행을 정리한다. |
| `ObserveAgain` | `src/services/discord/recovery_engine/restore_inflight.rs:98`에서 같은 행을 다시 읽으면 `src/services/message_outbox.rs:288`의 충돌 처리가 같은 예약을 돌려준다. |
| `Done` | `src/services/discord/recovery_engine/restore_inflight.rs:239`, `:1701`에서 이 행의 처리를 끝낸다. |

현재 FIFO 누락 분기는 방어 분기다. `src/services/discord/inflight/model.rs`의 `runtime_kind_for_recovery`에서 FIFO가 필요한 형식은 비어 있지 않은 FIFO 경로가 있을 때만 추론한다. `src/services/discord/recovery_engine/restore_inflight.rs:954`–`:971`도 세션 이름이 있으면 대체 경로를 만든다. PG 회귀 시험은 실제 진입점에서 미상 형식 및 미래 버전 행, 동일 턴 재관측, 같은 채널의 별도 메시지 없는 턴, 정상 구버전 재부착을 검증한다.

모델은 부팅 정산이 빈 메일박스에서 시작하는 경우를 다룬다. 이후 후속 턴이 메일박스를 잡으면 안내 예약, 예약 실패, 행 정리가 그 슬롯을 해제할 수 없다. 부팅 정산에 앞서 이미 다른 턴이 같은 채널의 슬롯을 잡은 경우는 이 모델의 검증 범위 밖이다. 중복 예약은 기존 outbox에서 pending 또는 sent 상태로 유지되는 행을 기준으로 한다.

## 결과 (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

| cfg | 깨진 규칙 | 뜻 |
|---|---|---|
| `BeforeZero` | `MailboxEventuallyReleased` | 반례: Start → Restart → Kickoff(active 0) → Finalize miss → 토큰 영구 보유 |
| `BeforeReal` | - | 메시지 id가 있는 행은 수정 전에도 풀린다 |
| `AfterZero` | - | kickoff가 finalizer 키로 잡으면 풀린다 |
| `AfterReal` | - | 수정 후에도 그대로 |
| `WeakZero` | `NoWrongRelease` | 채널 단위 대안은 liveness는 지키지만 앞 턴의 늦은 terminal이 복구된 턴의 토큰을 푼다 |

`AfterReal`과 `AfterZero`에서 거절된 턴의 안내 예약은 최대 1회이고 복구 본문 게시와 후속 메일박스 해제는 0회다. 수정된 모델의 5개 설정 모두 기대 결과와 일치했다.

배포 후 err-watch 확인은 대기 중이다. 배포한 리비전에서 `recovery_runtime_kind_unknown_skip` 또는 `recovery_runtime_kind_missing_skip` WARN이 관측되면 채널·provider·사유 및 관측 시각을 기록한다.

## 범위 밖

- active id 0 로그의 다른 상태(메일박스가 이미 비어 토큰도 없음)는 중복 finalize이며 미해제가 아니다. 모델은 토큰을 쥔 채 active id가 0인 상태만 다룬다.
- watchdog·lease 세대는 모델에 없다.
