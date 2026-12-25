# D18 부팅 복구의 TUI 리더 호출 절단
<!-- doc-path-refs: removed src/services/discord/recovery_engine/completion_delivery.rs src/services/discord/recovery_engine/o_recovery_cut_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restart_notice.rs src/services/discord/recovery_engine/restore_inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight/kickoff_identity.rs src/services/discord/recovery_paths/restart.rs -->

[분류표 D18](b-plan.md)의 generic reader 진입만 바꾼다. 아래 Rust 경로의 기준은 `src/services/discord/`다. 모델은 이 작업 나무의 기준 커밋 `b8176377ae`에 있는 `docs/statecharts/input-single-path/`를 사용했다.

## 운영 진입점 전수표

| 진입점 | 공통 복구까지의 호출 |
|---|---|
| Gateway 일반 봇 | `runtime_bootstrap/framework_setup.rs:107` → `runtime_bootstrap/recovery_flush.rs:45` |
| Gateway 없는 REST worker | `runtime_bootstrap.rs:360` → `runtime_bootstrap/queued_recovery.rs:25` |
| 두 경로의 합류 | `runtime_bootstrap/queued_recovery.rs:32,38,227` → `recovery_engine/restore_inflight.rs:89,106,111` |

`restore_inflight_states`를 직접 부르는 운영 경로는 `restore_inflight_turns` 하나다. Gateway utility 봇은 복구를 건너뛴다. D11 watcher 재시도와 D17의 전달 완료 앵커 처리는 이 호출의 진입점이 아니다.

## 전이 대조

| 전이 | 구현과 관측 범위 |
|---|---|
| 부팅 → 실행 증거 | `recovery_engine/restore_inflight.rs:1554,1773`에서 세션 존재와 pane 생존을 각각 확인한다. `recovery_engine.rs`의 판정 보류는 행을 보존한다. 살아 있으면 `restore_inflight.rs:1778`의 기존 경로로 간다. |
| 종료 확인 → 중단 안내 | `recovery_engine/restore_inflight.rs`의 `restore_inflight_states` → `recovery_engine/restore_inflight/kickoff_identity.rs`의 `reader_kickoff`. 요청자가 없으면 기존 처분을 유지한다. `recovery_engine/restart_notice.rs`의 `confirmed_provider`가 확인한 ClaudeTui·CodexTui만 안내로 전환한다. 안내로 전환되지 않은 실행은 기존 `mailbox_recovery_kickoff`, `RestoredOutput::stream`, `spawn_turn_bridge` 경로를 유지한다. |
| `RecoverNotice` → `Prepare` → `Create` | `recovery_engine/completion_delivery.rs:467,490` → `recovery_engine/restart_notice.rs:20,35,47`. 채널·제공자·nonce·생성 세대가 명확한 턴의 발송 기회를 내구적으로 한 번 예약하고 본문 없는 안내를 비동기로 보낸다. 응답 불명은 새 발송 권한을 주지 않는다. |
| `CBCloseRow` → `CBCloseBarrier` | `recovery_engine/restore_inflight/kickoff_identity.rs:30` → `recovery_paths/restart.rs:83,108,116,124`. 기존 정산이 mailbox를 끝내고 행 삭제에 성공한 뒤 NoticeOnly의 wake를 요청한다. Discord 응답을 기다리지 않는다. |
| wake → `CBLook` → `CBPaste` → `CBSettle` | `queue_io/input_owner/closed.rs:42` → `queue_io/backstop.rs:236,812` → `router/message_handler/provider_dispatch/owner_input.rs:717` → `queue_io/input_owner/drive.rs:145,443,575`. 부팅 후 파일에서 소유자를 복구하는 기존 경로도 `runtime_bootstrap/queued_recovery.rs:63`에 남는다. |

## 검증

TLC 1.7.4로 `I7651Restart.tla`와 `I7651RestartAfter.cfg`를 코드 변경 전후에 각각 실행했다.

| 시점 | 생성 / 고유 상태 | 깊이 | NoticeAtMostOnce | NoInputLoss | NextInputEventuallyProcessed |
|---|---|---|---|---|---|
| 변경 전 | 403,972 / 99,900 | 26 | 통과 | 통과 | 통과 |
| 변경 후 | 403,972 / 99,900 | 26 | 통과 | 통과 | 통과 |

모델은 기존 boot 안내와 대기열을 독립적으로 전개한다. 실행 종료와 정산 및 큐 진행의 공정성을 전제하며, 발송 결과가 불명인 경우에도 다음 입력은 진행한다. 구 reader의 기동 여부와 Rust 호출 순서는 모델이 구별하지 않는다. 이번 변경은 기존 전이에 연결하므로 모델을 수정하지 않았다.

`recovery_engine/o_recovery_cut_tests.rs:510`의 `boot_tui_recovery_skips_legacy_reader_pg`가 두 TUI에 대해 부팅 복구를 통과한다. 세션이 존재하고 pane이 끝난 상황에서 구 bridge 등록, 재스캔까지의 안내와 본문, 행 정산, 재개방한 V2 큐의 입력과 행 삭제 후 wake를 관측한다. 실제 제공자에 다음 입력을 보내는 단계는 이 시험 범위 밖이다.
