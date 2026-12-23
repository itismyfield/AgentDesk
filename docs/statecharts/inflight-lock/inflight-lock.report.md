# Unix inflight 잠금 획득 (#8626)
<!-- doc-path-refs: removed src/services/discord/inflight/anchor_repost.rs src/services/discord/inflight/budget.rs src/services/discord/inflight/clear_store/abandon.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/clear_store/herdr_row_end.rs src/services/discord/inflight/removal/scoped_restore.rs src/services/discord/inflight/restart_mark_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/producer_resume.rs src/services/discord/recovery_engine/producer_resume/entry_tests.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/producer_resume/writer.rs -->
<!-- doc-path-refs: removed src/services/discord/relay_recovery/tests.rs src/services/discord/inflight/clear_store/operator_disposition.rs -->

기준 커밋은 `92c3b38422c9d2be1d20047016b4b9f5840df29f`이다. 아래 전이 좌표는 이 변경의
[`store.rs`](../../../src/services/discord/inflight/store.rs) blob
`3b7f4a1b0f08365f2632932b77ad17d67f451a11`을 가리킨다. 모델은 `fbb49f822fcffaab402e1ba04f060c992d7ee6e7`의 `RecordLock`을 바탕으로 작성했다.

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
현재 `store.rs`의 같은 시험에서 부팅 reaper가 오래된 sidecar를 제거한 뒤 경로가 비어 있는 경우도 두 획득 방식으로 검사한다. 아래 `Unlink`, `Recreate` 행은 현재 소스의 좌표를 사용한다.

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
| `Init` | `store.rs:138–146,165–168,181–184`에서 모드와 경로를 정하고 시도에 진입한다. |
| `Open` | `store.rs:185–186,228–238`에서 부모 디렉터리를 준비하고 파일을 열거나 생성한다. |
| `Unlink` | `store.rs:799,801`에서 첫 핸들을 연 뒤 부팅 reaper 또는 외부 호출이 경로를 삭제한다. |
| `Recreate` | `store.rs:166,802`에서 잠금 재시도 또는 외부 호출이 같은 경로에 새 파일을 생성한다. |
| `WaitForLock`, `BlockingLock` | `store.rs:188–190`의 `File::lock`이 경합 시 대기하고 배타 잠금을 획득한다. |
| `TryLock` | `store.rs:191–195`의 `File::try_lock`이 배타 잠금을 획득하거나 즉시 `Contended`를 반환한다. |
| `Verify` | `store.rs:198–202,217–225`에서 열린 파일과 경로의 장치·inode를 비교한다. |
| `Return` | `store.rs:203–207`에서 같은 핸들을 guard에 담아 반환한다. |
| `Reject` | `store.rs:203–209,222–223`에서 불일치 또는 경로 소실로 루프 본문이 끝나면 핸들이 닫힌다. |
| `Retry` | `store.rs:181–185,209`에서 시도 횟수가 남으면 다시 연다. |
| `Exhaust` | `store.rs:210–214`에서 상한 오류를 `Failed`로 반환한다. |
| `IoError` | `store.rs:185,188–200,220–225,228–238`에서 열기·잠금·메타데이터 오류를 `Failed`로 전달한다. |
| `Drop` | `store.rs:110–116`에서 잠금을 해제한 뒤 guard의 핸들이 닫힌다. |
| `Done` | 모델의 정지 전이. `store.rs:116,193–194,214`의 해제 또는 호출 종료에 대응한다. |

## 잠금 진입점 전수표

병합 커밋 `c3a92849a169eabf330e3bf10a05a6c0d82e0bfb`의 Rust 소스에서 직접 호출 117곳을 확인했다.
차단 함수 `lock_inflight_state_path`는 100곳이다.
비차단 함수 `try_lock_inflight_state_path`는 14곳이고,
내부 타입 반환 함수 `try_lock_inflight_state_path_typed`는 3곳이다.
문자열 반환 함수에서 내부 함수로 위임하는 호출 한 곳과 시험 호출을 포함한다.
정의, import, 재노출은 집계에서 제외했다.

| `src/services/discord/` 아래 파일 | 차단 | 비차단 | 비차단 내부 타입 |
| --- | --- | --- | --- |
| [`footer_retirement.rs`](../../../src/services/discord/footer_retirement.rs) | — | [46](../../../src/services/discord/footer_retirement.rs#L46) | — |
| [`footer_retirement_boot_tests.rs`](../../../src/services/discord/footer_retirement_boot_tests.rs) | [79](../../../src/services/discord/footer_retirement_boot_tests.rs#L79) | — | — |
| [`inflight.rs`](../../../src/services/discord/inflight.rs) | [747](../../../src/services/discord/inflight.rs#L747), [791](../../../src/services/discord/inflight.rs#L791), [2749](../../../src/services/discord/inflight.rs), [3118](../../../src/services/discord/inflight.rs) | — | [510](../../../src/services/discord/inflight.rs#L510) |
| [`inflight/anchor_repost.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/anchor_repost.rs) | [57](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/anchor_repost.rs#L57) | — | — |
| [`inflight/budget.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/budget.rs) | [62](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/budget.rs#L62) | — | — |
| [`inflight/circuit_removal.rs`](../../../src/services/discord/inflight/circuit_removal.rs) | [46](../../../src/services/discord/inflight/circuit_removal.rs#L46) | — | — |
| [`inflight/clear_store/abandon.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/clear_store/abandon.rs) | [175](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/clear_store/abandon.rs#L175) | — | — |
| [`inflight/clear_store/herdr_row_end.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/clear_store/herdr_row_end.rs) | [19](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/clear_store/herdr_row_end.rs#L19) | — | — |
| [`inflight/clear_store/identity.rs`](../../../src/services/discord/inflight/clear_store/identity.rs) | [26](../../../src/services/discord/inflight/clear_store/identity.rs#L26), [163](../../../src/services/discord/inflight/clear_store/identity.rs#L163), [290](../../../src/services/discord/inflight/clear_store/identity.rs#L290), [347](../../../src/services/discord/inflight/clear_store/identity.rs#L347), [463](../../../src/services/discord/inflight/clear_store/identity.rs#L463), [613](../../../src/services/discord/inflight/clear_store/identity.rs#L613) | — | [426](../../../src/services/discord/inflight/clear_store/identity.rs#L426) |
| [`inflight/clear_store/mod.rs`](../../../src/services/discord/inflight/clear_store/mod.rs) | [67](../../../src/services/discord/inflight/clear_store/mod.rs#L67), [253](../../../src/services/discord/inflight/clear_store/mod.rs#L253), [411](../../../src/services/discord/inflight/clear_store/mod.rs#L411), [523](../../../src/services/discord/inflight/clear_store/mod.rs#L523), [610](../../../src/services/discord/inflight/clear_store/mod.rs#L610), [681](../../../src/services/discord/inflight/clear_store/mod.rs#L681), [779](../../../src/services/discord/inflight/clear_store/mod.rs#L779), [841](../../../src/services/discord/inflight/clear_store/mod.rs#L841) | — | — |
| [`inflight/clear_store/operator_disposition.rs`](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/inflight/clear_store/operator_disposition.rs) | [70](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/inflight/clear_store/operator_disposition.rs#L70), [92](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/inflight/clear_store/operator_disposition.rs#L92) | — | — |
| [`inflight/clear_store/snapshot.rs`](../../../src/services/discord/inflight/clear_store/snapshot.rs) | [155](../../../src/services/discord/inflight/clear_store/snapshot.rs#L155) | — | — |
| [`inflight/destructive_commit`](https://github.com/itismyfield/AgentDesk/blob/6b63a1270ded232370de8b81e0bfe6d65e211d5e/src/services/discord/inflight/destructive_commit.rs) | [127](https://github.com/itismyfield/AgentDesk/blob/6b63a1270ded232370de8b81e0bfe6d65e211d5e/src/services/discord/inflight/destructive_commit.rs#L127) | — | — |
| [`inflight/episode_guard.rs`](../../../src/services/discord/inflight/episode_guard.rs) | [245](../../../src/services/discord/inflight/episode_guard.rs#L245), [260](../../../src/services/discord/inflight/episode_guard.rs#L260) | — | — |
| [`inflight/finalizer_identity.rs`](../../../src/services/discord/inflight/finalizer_identity.rs) | [41](../../../src/services/discord/inflight/finalizer_identity.rs#L41) | — | — |
| [`inflight/herdr_turn_evidence.rs`](../../../src/services/discord/inflight/herdr_turn_evidence.rs) | [42](../../../src/services/discord/inflight/herdr_turn_evidence.rs#L42) | — | — |
| [T3 이전 managed submission tests](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/inflight/managed_submission_tests.rs) | [274](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/inflight/managed_submission_tests.rs#L274) | — | — |
| [`inflight/orphan_relay_reclaim.rs`](../../../src/services/discord/inflight/orphan_relay_reclaim.rs) | [197](../../../src/services/discord/inflight/orphan_relay_reclaim.rs#L197), [370](../../../src/services/discord/inflight/orphan_relay_reclaim.rs#L370) | — | — |
| [`inflight/ownership_ops`](https://github.com/itismyfield/AgentDesk/blob/6b63a1270ded232370de8b81e0bfe6d65e211d5e/src/services/discord/inflight/ownership_ops.rs) | `clear_status_panel_if_current_in_root`, `clear_status_panel_if_owned_generation_in_root`, `clear_current_msg_if_matches_in_root` | — | — |
| [`inflight/rebind_reap.rs`](../../../src/services/discord/inflight/rebind_reap.rs) | [288](../../../src/services/discord/inflight/rebind_reap.rs#L288), [396](../../../src/services/discord/inflight/rebind_reap.rs) | — | — |
| [`inflight/receipt_boundary_tests.rs`](../../../src/services/discord/inflight/receipt_boundary_tests.rs) | [351](../../../src/services/discord/inflight/receipt_boundary_tests.rs#L351), [387](../../../src/services/discord/inflight/receipt_boundary_tests.rs) | — | — |
| [`inflight/removal.rs`](../../../src/services/discord/inflight/removal.rs) | [326](../../../src/services/discord/inflight/removal.rs), [531](../../../src/services/discord/inflight/removal.rs) | — | — |
| [`inflight/removal/boot_custody.rs`](../../../src/services/discord/inflight/removal/boot_custody.rs) | [67](../../../src/services/discord/inflight/removal/boot_custody.rs) | — | — |
| [`inflight/removal/scoped_restore.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/removal/scoped_restore.rs) | — | [31](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/removal/scoped_restore.rs#L31), [85](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/removal/scoped_restore.rs#L85) | — |
| [`inflight/restart_mark_tests.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/restart_mark_tests.rs) | [169](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/inflight/restart_mark_tests.rs#L169) | — | — |
| [`inflight/row_removed.rs`](../../../src/services/discord/inflight/row_removed.rs) | [42](../../../src/services/discord/inflight/row_removed.rs#L42) | — | — |
| [`inflight/row_removed_tests.rs`](../../../src/services/discord/inflight/row_removed_tests.rs) | [92](https://github.com/itismyfield/AgentDesk/blob/c3a92849a169eabf330e3bf10a05a6c0d82e0bfb/src/services/discord/inflight/row_removed_tests.rs#L92) (삭제됨) | — | — |
| [`inflight/save_store.rs`](../../../src/services/discord/inflight/save_store.rs) | [505](../../../src/services/discord/inflight/save_store.rs#L505), [693](../../../src/services/discord/inflight/save_store.rs#L693), [732](../../../src/services/discord/inflight/save_store.rs#L732), [786](../../../src/services/discord/inflight/save_store.rs#L786), [848](https://github.com/itismyfield/AgentDesk/blob/6b63a1270ded232370de8b81e0bfe6d65e211d5e/src/services/discord/inflight/save_store.rs#L806) | — | — |
| [`inflight/save_store/delivery_rewind.rs`](../../../src/services/discord/inflight/save_store/delivery_rewind.rs) | [44](../../../src/services/discord/inflight/save_store/delivery_rewind.rs#L44) | — | — |
| [`inflight/save_store/delivery_rewind/tests.rs`](../../../src/services/discord/inflight/save_store/delivery_rewind/tests.rs) | [119](../../../src/services/discord/inflight/save_store/delivery_rewind/tests.rs#L119) | — | — |
| [`inflight/save_store/durable_writers_tests.rs`](../../../src/services/discord/inflight/save_store/durable_writers_tests.rs) | [240](../../../src/services/discord/inflight/save_store/durable_writers_tests.rs#L240) | — | — |
| [`inflight/save_store/identity_gate.rs`](../../../src/services/discord/inflight/save_store/identity_gate.rs) | [122](../../../src/services/discord/inflight/save_store/identity_gate.rs#L122), [268](../../../src/services/discord/inflight/save_store/identity_gate.rs#L268), [400](../../../src/services/discord/inflight/save_store/identity_gate.rs#L400), [492](../../../src/services/discord/inflight/save_store/identity_gate.rs#L492), [596](../../../src/services/discord/inflight/save_store/identity_gate.rs#L596), [671](../../../src/services/discord/inflight/save_store/identity_gate.rs#L671), [749](../../../src/services/discord/inflight/save_store/identity_gate.rs#L749), [871](../../../src/services/discord/inflight/save_store/identity_gate.rs#L871) | — | — |
| [`inflight/save_store/identity_gate/bridge_entry.rs`](../../../src/services/discord/inflight/save_store/identity_gate/bridge_entry.rs) | [87](../../../src/services/discord/inflight/save_store/identity_gate/bridge_entry.rs#L87) | — | — |
| [`inflight/save_store/identity_gate/captured_nonce.rs`](../../../src/services/discord/inflight/save_store/identity_gate/captured_nonce.rs) | [38](../../../src/services/discord/inflight/save_store/identity_gate/captured_nonce.rs#L38) | — | — |
| [`inflight/save_store/identity_gate/completion_preserve.rs`](../../../src/services/discord/inflight/save_store/identity_gate/completion_preserve.rs) | [54](../../../src/services/discord/inflight/save_store/identity_gate/completion_preserve.rs#L54) | — | — |
| [`inflight/save_store/identity_gate/heartbeat.rs`](../../../src/services/discord/inflight/save_store/identity_gate/heartbeat.rs) | — | [29](../../../src/services/discord/inflight/save_store/identity_gate/heartbeat.rs#L29) | — |
| [`inflight/save_store/identity_gate/runtime_stamp.rs`](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs) | [138](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs#L138), [471](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs#L471), [575](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs#L575) | — | — |
| [`inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs`](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs) | [140](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs#L140) | — | — |
| [`inflight/save_store/identity_gate/runtime_stamp/claude_terminal_tests.rs`](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/claude_terminal_tests.rs) | [60](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/claude_terminal_tests.rs#L60) | — | — |
| [`inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs`](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs) | [79](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs#L79), [184](../../../src/services/discord/inflight/save_store/identity_gate/runtime_stamp/herdr_terminal_admission.rs#L184) | — | — |
| [`inflight/save_store/identity_gate/stream_loop_patch.rs`](../../../src/services/discord/inflight/save_store/identity_gate/stream_loop_patch.rs) | [463](../../../src/services/discord/inflight/save_store/identity_gate/stream_loop_patch.rs#L463), [550](../../../src/services/discord/inflight/save_store/identity_gate/stream_loop_patch.rs#L550) | [153](../../../src/services/discord/inflight/save_store/identity_gate/stream_loop_patch.rs#L153) | — |
| [`inflight/store.rs`](../../../src/services/discord/inflight/store.rs) | `b2_off_lock_error_detail_and_representative_writer_results_are_unchanged` | `b2_off_lock_error_detail_and_representative_writer_results_are_unchanged` | [146](../../../src/services/discord/inflight/store.rs#L146) |
| [`inflight/terminal_receipt_stamp.rs`](../../../src/services/discord/inflight/terminal_receipt_stamp.rs) | [32](../../../src/services/discord/inflight/terminal_receipt_stamp.rs#L32) | — | — |
| [`inflight/watcher_state`](https://github.com/itismyfield/AgentDesk/blob/6b63a1270ded232370de8b81e0bfe6d65e211d5e/src/services/discord/inflight/watcher_state.rs) | [153](https://github.com/itismyfield/AgentDesk/blob/6b63a1270ded232370de8b81e0bfe6d65e211d5e/src/services/discord/inflight/watcher_state.rs#L153), [285](https://github.com/itismyfield/AgentDesk/blob/6b63a1270ded232370de8b81e0bfe6d65e211d5e/src/services/discord/inflight/watcher_state.rs#L285), [402](https://github.com/itismyfield/AgentDesk/blob/6b63a1270ded232370de8b81e0bfe6d65e211d5e/src/services/discord/inflight/watcher_state.rs#L402) | — | — |
| [`recovery_engine/producer_resume.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/producer_resume.rs) | — | [226](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/producer_resume.rs#L226) | — |
| [`recovery_engine/producer_resume/entry_tests.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/producer_resume/entry_tests.rs) | — | [`r6_contention_retains_event_order_and_clear_blocks_old_output`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/producer_resume/entry_tests.rs), [`r8_http_failure_keeps_original_actor_until_receipt_commit`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/producer_resume/entry_tests.rs), [`r11_incident_shaped_pending_row_still_rejects_whole_rebind_without_mutation`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/producer_resume/entry_tests.rs) | — |
| [`recovery_engine/producer_resume/writer.rs`](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/producer_resume/writer.rs) | — | [41](https://github.com/itismyfield/AgentDesk/blob/b4f54ddbe52c5aa4d4073c0ae464386c63472d77/src/services/discord/recovery_engine/producer_resume/writer.rs#L41) | — |
| [`relay_recovery/tests.rs`](https://github.com/itismyfield/AgentDesk/blob/6443abf17a699de04704afb66a8c45b4b9881c47/src/services/discord/relay_recovery/tests.rs) | [717](https://github.com/itismyfield/AgentDesk/blob/6443abf17a699de04704afb66a8c45b4b9881c47/src/services/discord/relay_recovery/tests.rs#L717) | — | — |
| [T3 이전 owner start failure tests](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/router/message_handler/provider_dispatch/owner_start_failure_tests.rs) | [378](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/router/message_handler/provider_dispatch/owner_start_failure_tests.rs#L378) | — | — |
| [`status_panel_orphan_store.rs`](../../../src/services/discord/status_panel_orphan_store.rs) | [312](../../../src/services/discord/status_panel_orphan_store.rs#L312), [427](../../../src/services/discord/status_panel_orphan_store.rs#L427) | — | — |
| [`status_panel_singleton_store.rs`](../../../src/services/discord/status_panel_singleton_store.rs) | [82](../../../src/services/discord/status_panel_singleton_store.rs#L82), [115](../../../src/services/discord/status_panel_singleton_store.rs#L115), [356](../../../src/services/discord/status_panel_singleton_store.rs#L356) | — | — |
| [기존 턴 정리](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/tui_direct_pending_start/turn_retirement.rs) | [111](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/tui_direct_pending_start/turn_retirement.rs#L111) | — | — |
| [Codex 턴 정리 시험](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/tui_direct_pending_start/turn_retirement/codex_tests.rs) | [74](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/tui_direct_pending_start/turn_retirement/codex_tests.rs#L74) | — | — |
| [공통 턴 정리 시험](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/tui_direct_pending_start/turn_retirement_tests.rs) | [49](https://github.com/itismyfield/AgentDesk/blob/92c3b38422c9d2be1d20047016b4b9f5840df29f/src/services/discord/tui_direct_pending_start/turn_retirement_tests.rs#L49) | — | — |
