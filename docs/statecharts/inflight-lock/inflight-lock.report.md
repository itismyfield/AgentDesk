# Unix inflight 잠금 획득 (#8626)

기준 커밋은 `92c3b38422c9d2be1d20047016b4b9f5840df29f`이다. 아래 전이 좌표는 이 변경의
[`store.rs`](../../../src/services/discord/inflight/store.rs) blob
`bc6a1e27e98710d7288f77a351a36d0f92dc7cff`을 가리킨다. 모델은 `fbb49f822fcffaab402e1ba04f060c992d7ee6e7`의 `RecordLock`을 바탕으로 작성했다.

## TLC와 회귀 시험

TLC 1.7.4로 두 호출자의 차단·비차단 조합과 최대 8회 시도를 탐색했다. 서로 다른 상태 258,568개에서 각 규칙이 성립했다.

| 규칙 | 확인한 동작 |
| --- | --- |
| `OneValidGuard` | 현재 경로의 파일을 보유하는 guard는 최대 하나다. |
| `ReturnedVerifiedFile` | 반환된 guard는 잠금 후 경로 조회에서 확인한 파일을 보유한다. |
| `NonblockingNeverWaits` | 차단 호출만 잠금 해제를 기다린다. |
| `ImmediateTryContention` | 비차단 호출이 `WouldBlock`을 받으면 같은 전이에서 핸들을 닫고 경합을 반환한다. |
| `AttemptBound`, `ExhaustionEndsInError` | 8회째 불일치 시 더 열지 않고 상한 오류를 반환한다. |
| `NoDeadlock` | 모델에 교착 상태가 없다. |

[Mermaid 차트](inflight-lock.chart.mmd)는 한 호출자와 경로의 전이를 보여 준다. TLC의 자동 차트 한도는 500개 상태다.
차트에서는 두 호출자의 조합, I/O 오류와 경합의 최종 상태에서 멈추는 전이 `Done`을 생략했다.
모델의 inode 값은 장치·inode 쌍을 나타낸다. 열린 파일의 번호는 재사용하지 않는다.
경로 조회가 현재 파일을 관측하는 시점이 동일성 확인의 기준이다. 이 시점 뒤에 외부에서 파일을 강제로 지우면 기존 guard는 옛 파일을 계속 보유할 수 있다.
후속 정리 작업은 잠긴 sidecar를 보존해야 한다. 모델 범위는 Unix 잠금 획득과 해제이며, 차단 잠금의 대기 시간에는 상한을 두지 않는다.

`inflight_lock_reopens_replaced_sidecar` (범주 **①** 이슈 회귀, **②** 전달 불변식)는 각 방식에서 첫 `open` 직후 sidecar를 교체한다.
Mac mini에서 잠금 코드와 시험을 `rustc --test`로 격리 실행했다. 수정 전에는 기존 획득 동작에 주입 지점만 추가했으며 두 번째 핸들의 결과가 `[Ok(()), Ok(())]`로 실패했다.
수정 후 두 방식 모두 두 번째 핸들이 `WouldBlock`을 반환해 통과했다.

```sh
cd docs/statecharts/inflight-lock
JAVA=/opt/homebrew/opt/openjdk/bin/java \
TLA2TOOLS="$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar" \
  "$HOME/.codex/skills/statechart/scripts/statechart" InflightLock.tla \
  --config InflightLock.cfg --out "$(mktemp -d)"
```

## 전이와 코드 좌표

| 모델 전이 | 구현과 시험 |
| --- | --- |
| `Init` | `store.rs:139–147,166–169,182–185`에서 모드와 경로를 정하고 시도에 진입한다. |
| `Open` | `store.rs:186–187,229–238`에서 부모 디렉터리를 준비하고 파일을 열거나 생성한다. |
| `Unlink` | 외부 전이. `store.rs:358`에서 첫 핸들을 연 뒤 경로를 삭제한다. |
| `Recreate` | 외부 전이. `store.rs:359`에서 같은 경로에 새 파일을 생성한다. |
| `WaitForLock`, `BlockingLock` | `store.rs:189–191`의 `File::lock`이 경합 시 대기하고 배타 잠금을 획득한다. |
| `TryLock` | `store.rs:192–195`의 `File::try_lock`이 배타 잠금을 획득하거나 즉시 `Contended`를 반환한다. |
| `Verify` | `store.rs:199–204,218–224`에서 열린 파일과 경로의 장치·inode를 비교한다. |
| `Return` | `store.rs:204–208`에서 같은 핸들을 guard에 담아 반환한다. |
| `Reject` | `store.rs:204–210,223–224`에서 불일치 또는 경로 소실로 루프 본문이 끝나면 핸들이 닫힌다. |
| `Retry` | `store.rs:182–186,210`에서 시도 횟수가 남으면 다시 연다. |
| `Exhaust` | `store.rs:211–214`에서 상한 오류를 `Failed`로 반환한다. |
| `IoError` | `store.rs:186,189–201,221–225,229–238`에서 열기·잠금·메타데이터 오류를 `Failed`로 전달한다. |
| `Drop` | `store.rs:110–116`에서 잠금을 해제한 뒤 guard의 핸들이 닫힌다. |
| `Done` | 모델의 정지 전이. `store.rs:116,194–195,215`의 해제 또는 호출 종료에 대응한다. |

## 잠금 진입점 전수표

저장소의 Rust 소스에서 직접 호출 123곳을 확인했다.
차단 함수 `lock_inflight_state_path`는 106곳이다.
비차단 함수 `try_lock_inflight_state_path`는 14곳이고,
내부 타입 반환 함수 `try_lock_inflight_state_path_typed`는 3곳이다.
문자열 반환 함수에서 내부 함수로 위임하는 호출 한 곳과 시험 호출을 포함한다.
정의, import, 재노출은 집계에서 제외했다.

| `src/services/discord/` 아래 파일 | 차단 | 비차단 | 비차단 내부 타입 |
| --- | --- | --- | --- |
| [`footer_retirement.rs`](../../../src/services/discord/footer_retirement.rs) | — | [46](../../../src/services/discord/footer_retirement.rs#L46) | — |
| [`footer_retirement_boot_tests.rs`](../../../src/services/discord/footer_retirement_boot_tests.rs) | [79](../../../src/services/discord/footer_retirement_boot_tests.rs#L79) | — | — |
| [`inflight.rs`](../../../src/services/discord/inflight.rs) | [780](../../../src/services/discord/inflight.rs#L780), [824](../../../src/services/discord/inflight.rs#L824), [4459](../../../src/services/discord/inflight.rs#L4459), [5011](../../../src/services/discord/inflight.rs#L5011) | — | [547](../../../src/services/discord/inflight.rs#L547) |
| [`inflight/anchor_repost.rs`](../../../src/services/discord/inflight/anchor_repost.rs) | [57](../../../src/services/discord/inflight/anchor_repost.rs#L57) | — | — |
| [`inflight/budget.rs`](../../../src/services/discord/inflight/budget.rs) | [62](../../../src/services/discord/inflight/budget.rs#L62) | — | — |
| [`inflight/circuit_evidence_tests.rs`](../../../src/services/discord/inflight/circuit_evidence_tests.rs) | [248](../../../src/services/discord/inflight/circuit_evidence_tests.rs#L248) | — | — |
| [`inflight/circuit_removal.rs`](../../../src/services/discord/inflight/circuit_removal.rs) | [67](../../../src/services/discord/inflight/circuit_removal.rs#L67) | — | — |
| [`inflight/clear_store/abandon.rs`](../../../src/services/discord/inflight/clear_store/abandon.rs) | [175](../../../src/services/discord/inflight/clear_store/abandon.rs#L175) | — | — |
| [`inflight/clear_store/herdr_row_end.rs`](../../../src/services/discord/inflight/clear_store/herdr_row_end.rs) | [19](../../../src/services/discord/inflight/clear_store/herdr_row_end.rs#L19) | — | — |
| [`inflight/clear_store/identity.rs`](../../../src/services/discord/inflight/clear_store/identity.rs) | [26](../../../src/services/discord/inflight/clear_store/identity.rs#L26), [163](../../../src/services/discord/inflight/clear_store/identity.rs#L163), [290](../../../src/services/discord/inflight/clear_store/identity.rs#L290), [347](../../../src/services/discord/inflight/clear_store/identity.rs#L347), [463](../../../src/services/discord/inflight/clear_store/identity.rs#L463), [613](../../../src/services/discord/inflight/clear_store/identity.rs#L613) | — | [426](../../../src/services/discord/inflight/clear_store/identity.rs#L426) |
| [`inflight/clear_store/mod.rs`](../../../src/services/discord/inflight/clear_store/mod.rs) | [70](../../../src/services/discord/inflight/clear_store/mod.rs#L70), [256](../../../src/services/discord/inflight/clear_store/mod.rs#L256), [414](../../../src/services/discord/inflight/clear_store/mod.rs#L414), [526](../../../src/services/discord/inflight/clear_store/mod.rs#L526), [613](../../../src/services/discord/inflight/clear_store/mod.rs#L613), [684](../../../src/services/discord/inflight/clear_store/mod.rs#L684), [782](../../../src/services/discord/inflight/clear_store/mod.rs#L782), [844](../../../src/services/discord/inflight/clear_store/mod.rs#L844) | — | — |
| [`inflight/clear_store/operator_disposition.rs`](../../../src/services/discord/inflight/clear_store/operator_disposition.rs) | [69](../../../src/services/discord/inflight/clear_store/operator_disposition.rs#L69), [93](../../../src/services/discord/inflight/clear_store/operator_disposition.rs#L93) | — | — |
| [`inflight/clear_store/snapshot.rs`](../../../src/services/discord/inflight/clear_store/snapshot.rs) | [155](../../../src/services/discord/inflight/clear_store/snapshot.rs#L155) | — | — |
| [`inflight/destructive_commit.rs`](../../../src/services/discord/inflight/destructive_commit.rs) | [127](../../../src/services/discord/inflight/destructive_commit.rs#L127) | — | — |
| [`inflight/episode_guard.rs`](../../../src/services/discord/inflight/episode_guard.rs) | [245](../../../src/services/discord/inflight/episode_guard.rs#L245), [260](../../../src/services/discord/inflight/episode_guard.rs#L260) | — | — |
| [`inflight/finalizer_identity.rs`](../../../src/services/discord/inflight/finalizer_identity.rs) | [41](../../../src/services/discord/inflight/finalizer_identity.rs#L41) | — | — |
| [`inflight/herdr_turn_evidence.rs`](../../../src/services/discord/inflight/herdr_turn_evidence.rs) | [42](../../../src/services/discord/inflight/herdr_turn_evidence.rs#L42) | — | — |
| [`inflight/managed_submission_tests.rs`](../../../src/services/discord/inflight/managed_submission_tests.rs) | [274](../../../src/services/discord/inflight/managed_submission_tests.rs#L274) | — | — |
| [`inflight/orphan_relay_reclaim.rs`](../../../src/services/discord/inflight/orphan_relay_reclaim.rs) | [197](../../../src/services/discord/inflight/orphan_relay_reclaim.rs#L197), [370](../../../src/services/discord/inflight/orphan_relay_reclaim.rs#L370) | — | — |
| [`inflight/ownership_ops.rs`](../../../src/services/discord/inflight/ownership_ops.rs) | [127](../../../src/services/discord/inflight/ownership_ops.rs#L127), [229](../../../src/services/discord/inflight/ownership_ops.rs#L229), [291](../../../src/services/discord/inflight/ownership_ops.rs#L291), [342](../../../src/services/discord/inflight/ownership_ops.rs#L342) | — | — |
| [`inflight/rebind_reap.rs`](../../../src/services/discord/inflight/rebind_reap.rs) | [288](../../../src/services/discord/inflight/rebind_reap.rs#L288), [396](../../../src/services/discord/inflight/rebind_reap.rs#L396) | — | — |
| [`inflight/receipt_boundary_tests.rs`](../../../src/services/discord/inflight/receipt_boundary_tests.rs) | [613](../../../src/services/discord/inflight/receipt_boundary_tests.rs#L613), [719](../../../src/services/discord/inflight/receipt_boundary_tests.rs#L719), [830](../../../src/services/discord/inflight/receipt_boundary_tests.rs#L830) | — | — |
| [`inflight/removal.rs`](../../../src/services/discord/inflight/removal.rs) | [328](../../../src/services/discord/inflight/removal.rs#L328), [547](../../../src/services/discord/inflight/removal.rs#L547) | — | — |
| [`inflight/removal/boot_custody.rs`](../../../src/services/discord/inflight/removal/boot_custody.rs) | [67](../../../src/services/discord/inflight/removal/boot_custody.rs#L67) | — | — |
| [`inflight/removal/scoped_restore.rs`](../../../src/services/discord/inflight/removal/scoped_restore.rs) | — | [31](../../../src/services/discord/inflight/removal/scoped_restore.rs#L31), [85](../../../src/services/discord/inflight/removal/scoped_restore.rs#L85) | — |
| [`inflight/restart_mark_tests.rs`](../../../src/services/discord/inflight/restart_mark_tests.rs) | [253](../../../src/services/discord/inflight/restart_mark_tests.rs#L253) | — | — |
| [`inflight/row_removed.rs`](../../../src/services/discord/inflight/row_removed.rs) | [42](../../../src/services/discord/inflight/row_removed.rs#L42) | — | — |
| [`inflight/row_removed_tests.rs`](../../../src/services/discord/inflight/row_removed_tests.rs) | [73](../../../src/services/discord/inflight/row_removed_tests.rs#L73) | — | — |
| [`inflight/save_store.rs`](../../../src/services/discord/inflight/save_store.rs) | [820](../../../src/services/discord/inflight/save_store.rs#L820), [832](../../../src/services/discord/inflight/save_store.rs#L832), [963](../../../src/services/discord/inflight/save_store.rs#L963), [1164](../../../src/services/discord/inflight/save_store.rs#L1164), [1203](../../../src/services/discord/inflight/save_store.rs#L1203), [1270](../../../src/services/discord/inflight/save_store.rs#L1270), [1332](../../../src/services/discord/inflight/save_store.rs#L1332) | — | — |
| [`inflight/save_store/delivery_rewind.rs`](../../../src/services/discord/inflight/save_store/delivery_rewind.rs) | [44](../../../src/services/discord/inflight/save_store/delivery_rewind.rs#L44) | — | — |
| [`inflight/save_store/delivery_rewind/tests.rs`](../../../src/services/discord/inflight/save_store/delivery_rewind/tests.rs) | [300](../../../src/services/discord/inflight/save_store/delivery_rewind/tests.rs#L300) | — | — |
| [`inflight/save_store/durable_writers_tests.rs`](../../../src/services/discord/inflight/save_store/durable_writers_tests.rs) | [243](../../../src/services/discord/inflight/save_store/durable_writers_tests.rs#L243), [581](../../../src/services/discord/inflight/save_store/durable_writers_tests.rs#L581) | — | — |
| [`inflight/save_store/identity_gate.rs`](../../../src/services/discord/inflight/save_store/identity_gate.rs) | [122](../../../src/services/discord/inflight/save_store/identity_gate.rs#L122), [268](../../../src/services/discord/inflight/save_store/identity_gate.rs#L268), [400](../../../src/services/discord/inflight/save_store/identity_gate.rs#L400), [492](../../../src/services/discord/inflight/save_store/identity_gate.rs#L492), [596](../../../src/services/discord/inflight/save_store/identity_gate.rs#L596), [671](../../../src/services/discord/inflight/save_store/identity_gate.rs#L671), [749](../../../src/services/discord/inflight/save_store/identity_gate.rs#L749), [871](../../../src/services/discord/inflight/save_store/identity_gate.rs#L871) | — | — |
| [`inflight/save_store/identity_gate/bridge_entry.rs`](../../../src/services/discord/inflight/save_store/identity_gate/bridge_entry.rs) | [87](../../../src/services/discord/inflight/save_store/identity_gate/bridge_entry.rs#L87) | — | — |
| [`inflight/save_store/identity_gate/captured_nonce.rs`](../../../src/services/discord/inflight/save_store/identity_gate/captured_nonce.rs) | [38](../../../src/services/discord/inflight/save_store/identity_gate/captured_nonce.rs#L38) | — | — |
| [`inflight/save_store/identity_gate/completion_preserve.rs`](../../../src/services/discord/inflight/save_store/identity_gate/completion_preserve.rs) | [54](../../../src/services/discord/inflight/save_store/identity_gate/completion_preserve.rs#L54) | — | — |
| [`inflight/save_store/identity_gate/heartbeat.rs`](../../../src/services/discord/inflight/save_store/identity_gate/heartbeat.rs) | — | [29](../../../src/services/discord/inflight/save_store/identity_gate/heartbeat.rs#L29) | — |
| [`inflight/save_store/identity_gate/runtime_stamp.rs`](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs) | [138](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs#L138), [471](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs#L471), [575](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs#L575) | — | — |
| [`inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs`](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs) | [140](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs#L140) | — | — |
| [`inflight/save_store/identity_gate/runtime_stamp/claude_terminal_tests.rs`](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/claude_terminal_tests.rs) | [72](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/claude_terminal_tests.rs#L72) | — | — |
| [`inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs`](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs) | [79](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs#L79), [186](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs#L186) | — | — |
| [`inflight/save_store/identity_gate/stream_loop_patch.rs`](../../../src/services/discord/inflight/save_store/identity_gate/stream_loop_patch.rs) | [463](../../../src/services/discord/inflight/save_store/identity_gate/stream_loop_patch.rs#L463), [550](../../../src/services/discord/inflight/save_store/identity_gate/stream_loop_patch.rs#L550) | [153](../../../src/services/discord/inflight/save_store/identity_gate/stream_loop_patch.rs#L153) | — |
| [`inflight/store.rs`](../../../src/services/discord/inflight/store.rs) | [388](../../../src/services/discord/inflight/store.rs#L388), [480](../../../src/services/discord/inflight/store.rs#L480) | [389](../../../src/services/discord/inflight/store.rs#L389), [487](../../../src/services/discord/inflight/store.rs#L487) | [147](../../../src/services/discord/inflight/store.rs#L147) |
| [`inflight/terminal_receipt_stamp.rs`](../../../src/services/discord/inflight/terminal_receipt_stamp.rs) | [32](../../../src/services/discord/inflight/terminal_receipt_stamp.rs#L32) | — | — |
| [`inflight/watcher_state.rs`](../../../src/services/discord/inflight/watcher_state.rs) | [153](../../../src/services/discord/inflight/watcher_state.rs#L153), [285](../../../src/services/discord/inflight/watcher_state.rs#L285), [402](../../../src/services/discord/inflight/watcher_state.rs#L402) | — | — |
| [`recovery_engine/producer_resume.rs`](../../../src/services/discord/recovery_engine/producer_resume.rs) | — | [226](../../../src/services/discord/recovery_engine/producer_resume.rs#L226) | — |
| [`recovery_engine/producer_resume/entry_tests.rs`](../../../src/services/discord/recovery_engine/producer_resume/entry_tests.rs) | — | [919](../../../src/services/discord/recovery_engine/producer_resume/entry_tests.rs#L919), [942](../../../src/services/discord/recovery_engine/producer_resume/entry_tests.rs#L942), [1058](../../../src/services/discord/recovery_engine/producer_resume/entry_tests.rs#L1058) | — |
| [`recovery_engine/producer_resume/writer.rs`](../../../src/services/discord/recovery_engine/producer_resume/writer.rs) | — | [41](../../../src/services/discord/recovery_engine/producer_resume/writer.rs#L41) | — |
| [`relay_recovery/tests.rs`](../../../src/services/discord/relay_recovery/tests.rs) | [717](../../../src/services/discord/relay_recovery/tests.rs#L717) | — | — |
| [`router/intake_dispatch/tests/codex_turn_hold.rs`](../../../src/services/discord/router/intake_dispatch/tests/codex_turn_hold.rs) | [76](../../../src/services/discord/router/intake_dispatch/tests/codex_turn_hold.rs#L76) | — | — |
| [`router/message_handler/provider_dispatch/owner_input_turn_mode_tests.rs`](../../../src/services/discord/router/message_handler/provider_dispatch/owner_input_turn_mode_tests.rs) | [58](../../../src/services/discord/router/message_handler/provider_dispatch/owner_input_turn_mode_tests.rs#L58) | — | — |
| [`router/message_handler/provider_dispatch/owner_start_failure_tests.rs`](../../../src/services/discord/router/message_handler/provider_dispatch/owner_start_failure_tests.rs) | [378](../../../src/services/discord/router/message_handler/provider_dispatch/owner_start_failure_tests.rs#L378) | — | — |
| [`router/message_handler/provider_isolation_seed_save_tests.rs`](../../../src/services/discord/router/message_handler/provider_isolation_seed_save_tests.rs) | [147](../../../src/services/discord/router/message_handler/provider_isolation_seed_save_tests.rs#L147) | — | — |
| [`status_panel_orphan_store.rs`](../../../src/services/discord/status_panel_orphan_store.rs) | [312](../../../src/services/discord/status_panel_orphan_store.rs#L312), [427](../../../src/services/discord/status_panel_orphan_store.rs#L427) | — | — |
| [`status_panel_singleton_store.rs`](../../../src/services/discord/status_panel_singleton_store.rs) | [82](../../../src/services/discord/status_panel_singleton_store.rs#L82), [115](../../../src/services/discord/status_panel_singleton_store.rs#L115), [356](../../../src/services/discord/status_panel_singleton_store.rs#L356) | — | — |
| [`tmux_watcher/o_seed_install_tests.rs`](../../../src/services/discord/tmux_watcher/o_seed_install_tests.rs) | [94](../../../src/services/discord/tmux_watcher/o_seed_install_tests.rs#L94) | — | — |
| [`tui_direct_pending_start/turn_retirement.rs`](../../../src/services/discord/tui_direct_pending_start/turn_retirement.rs) | [111](../../../src/services/discord/tui_direct_pending_start/turn_retirement.rs#L111) | — | — |
| [`tui_direct_pending_start/turn_retirement/codex_tests.rs`](../../../src/services/discord/tui_direct_pending_start/turn_retirement/codex_tests.rs) | [74](../../../src/services/discord/tui_direct_pending_start/turn_retirement/codex_tests.rs#L74) | — | — |
| [`tui_direct_pending_start/turn_retirement_tests.rs`](../../../src/services/discord/tui_direct_pending_start/turn_retirement_tests.rs) | [49](../../../src/services/discord/tui_direct_pending_start/turn_retirement_tests.rs#L49) | — | — |
| [`tui_prompt_relay/tests/synthetic_terminal_ordering_tests.rs`](../../../src/services/discord/tui_prompt_relay/tests/synthetic_terminal_ordering_tests.rs) | [185](../../../src/services/discord/tui_prompt_relay/tests/synthetic_terminal_ordering_tests.rs#L185) | — | — |
| [`turn_bridge/before_start_stop_policy_tests.rs`](../../../src/services/discord/turn_bridge/before_start_stop_policy_tests.rs) | [1341](../../../src/services/discord/turn_bridge/before_start_stop_policy_tests.rs#L1341) | — | — |
| [`turn_bridge/before_start_stop_retry_tests.rs`](../../../src/services/discord/turn_bridge/before_start_stop_retry_tests.rs) | — | [75](../../../src/services/discord/turn_bridge/before_start_stop_retry_tests.rs#L75) | — |
| [`turn_bridge/before_start_stop_tests.rs`](../../../src/services/discord/turn_bridge/before_start_stop_tests.rs) | — | [904](../../../src/services/discord/turn_bridge/before_start_stop_tests.rs#L904) | — |
| [`turn_bridge/stream_tick/lock_liveness_tests.rs`](../../../src/services/discord/turn_bridge/stream_tick/lock_liveness_tests.rs) | [38](../../../src/services/discord/turn_bridge/stream_tick/lock_liveness_tests.rs#L38), [197](../../../src/services/discord/turn_bridge/stream_tick/lock_liveness_tests.rs#L197) | — | — |
