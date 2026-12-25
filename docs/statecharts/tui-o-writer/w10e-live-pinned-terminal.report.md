# W10e 라이브 pinned 완료 본문 상태 차트 보고서

<!-- doc-path-refs: removed src/services/discord/tui_direct_pending_start.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/completion_delivery.rs src/services/discord/recovery_engine/idle_captured_response.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs src/services/discord/recovery_engine/unadopted_answer.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/host_locator.rs src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs -->
<!-- doc-path-refs: removed src/services/discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs src/services/discord/turn_bridge/completion_postlude.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/finalize_epilogue.rs src/services/discord/turn_bridge/stream_loop/types.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/terminal_outcome_delivery.rs -->

범위는 `docs/design/i7651/b-plan.md:19`의 W10e 중 라이브 완료 본문이다. 확인된 Claude·Codex TUI 답이 O 게시 권위 없이 `run_terminal_outcome_delivery`에 도달하면 짧은 답과 긴 답 모두 `dispatch_pinned_terminal!`에 들어가지 않고 기존 미정산 보존 경로로 간다. D08 완료 전이 `D08TerminalLong(retired)`을 재사용한다. W10e 게시는 `retired = FALSE`의 `lp' = lp + 1`이고, 제거 뒤(`retired = TRUE`)에는 미채택 답의 완료 전이가 막혀 행이 남는다. 남은 행은 After에만 둔 `D08RetainedRecovery`가 receipt 한 건(`attempts' = 1`)으로 정산한다.

## 모델 전이와 코드 좌표

| 모델 전이 | 코드 좌표 | 의미 |
|---|---|---|
| `D08CohortInit`, `D08FreshAdopt` | `src/services/tui_o/channel_policy.rs:258,299`, `src/services/tui_o/writer/activation.rs:54,67,90` | 기존 O store 또는 출력 전 fresh activation |
| `Input` | `src/services/discord/router/intake_dispatch.rs:174,393,403` | TUI 채널 턴 시작 |
| `D08TerminalLong(TRUE)`, `Answer = "owned"` | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:454,543` | O 게시 권위 확인 시 기존 O 위임과 정산 |
| `D08TerminalLong(FALSE)`, `Answer = "legacy"` | 제거 전 `terminal_outcome_delivery.rs:591` → `src/services/discord/turn_bridge/stream_loop/types.rs:311-386` → `types.rs:71-125` | W10e 라이브 PATCH·청크 게시 (`lp' = lp + 1`) |
| `D08TerminalLong(TRUE)`, `Answer = "legacy"` 불가 | `terminal_outcome_delivery.rs:589-597`, `src/services/discord/inflight/host_locator.rs:152` | `unowned_tui_answer`가 짧은·긴 답 모두 `preserve_inflight_for_cleanup_retry`를 세우고 라이브 pinned 게시를 건너뜀 |
| `RowEventuallySettled`, `D08OwnedTurnSettles` | `src/services/discord/turn_bridge/completion_postlude.rs:216,805-819`, `src/services/discord/turn_bridge/finalize_epilogue.rs:69-77` | 보존된 행은 postlude가 identity 확인 뒤 다시 저장하고, 대기 입력은 QUEUE-GUARD가 꺼내지 않음 |
| `D08RetainedRecovery` | `src/services/discord/tui_prompt_relay/claude_idle_runtime.rs`의 `relay_claude_inputs_and_recovery`, `src/services/discord/tui_prompt_relay/codex_idle_rollout.rs`의 `replay_and_recover_codex_sources` → `src/services/discord/recovery_engine/idle_captured_response.rs`의 `recover_idle_partial_response` → `src/services/discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs`의 `capture_dormant_partial` | 두 공급자의 idle relay가 같은 `recover_idle_partial_response`로 보존 행을 한 번 게시하고 정산 |
| `D08LateAdopt` | [당시 미룸 경로](https://github.com/itismyfield/AgentDesk/blob/02a5e98bafb5f9a02677d0912cc57dd7c7635216/src/services/tui_o/writer/deferred.rs)의 `attempt` → `src/services/tui_o/writer/adoption.rs`의 `pin` | 정산된 턴 뒤 현재 바인딩과 닫힌 EOF, 게시 fence를 확인해 채택(`oStart = "EOF"`, 정산된 답을 O가 다시 게시하지 않음) |
| `Restart` | `src/services/discord/recovery_engine/restore_inflight.rs:89,111` | 보존 행이 재시작 복구 대상 |
| `D08TerminalLong(TRUE)`, `Mut = "uncaptured"` | `terminal_outcome_delivery.rs:592-595`, `src/services/discord/inflight/save_store/identity_gate/runtime_stamp/captured_terminal_admission.rs:3-48` | source file identity 없이 admitted된 Codex 답(verified tail `hold_reason=source_identity_mismatch`, `captured_source: None`)은 고정 행이 아니어서 기존 라이브 게시로 간다 |
| `D08RetainedRecovery`, Discord 입력 턴 | `src/services/discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs`의 `capture_dormant_partial` | Discord 입력 턴의 보존 행에 이미 활성 mailbox 토큰이 있으면 그 턴의 토큰(`active_user_message_id`와 `turn_nonce`가 둘 다 같을 때만)을 증거로 복구 |
| QUEUE-GUARD | `src/services/discord/mailbox_ops.rs:68-70` | 고정된 보존 행이 정산되기 전에는 다음 턴이 mailbox를 가져가지 않음 |
| `HeadlessTerminal` | `terminal_outcome_delivery.rs:596` | 실패·빈 응답 안내와 비TUI는 기존 매크로 경로 |

## 진입점 전수표

| 진입점 | 좌표 | 확인된 TUI 답, O 미확정 | 실패·빈 응답 안내, 비TUI |
|---|---|---|---|
| 라이브 pinned 완료 | `terminal_outcome_delivery.rs:596` → `stream_loop/types.rs:311` | 미도달, 행 보존 | 기존 경로 |
| 라이브 W10c·W10d 긴 답 | `terminal_outcome_delivery.rs:598-704` | 미도달 (D08) | 기존 경로 |
| O 위임 | `terminal_outcome_delivery.rs:543` | O 권위 확인 시만 | 해당 없음 |
| 별도 retained recovery | `stream_loop/types.rs:160`, `src/services/discord/recovery_engine/completion_delivery.rs:231` | 범위 밖 (D19), 공유 `PinnedTerminalTransport` 유지 | 범위 밖 |

## TLC

| cfg | 규칙 | 결과 |
|---|---|---|
| `WriterAdoptionD08LongBefore.cfg` | `NoLegacyBodyOnTui` | 위반: W10e 라이브 게시가 있는 제거 전 상태 |
| `WriterAdoptionD08LongAfter.cfg` | `NoLegacyBodyOnTui`, `W21AnswerAtMostOnce`, `D08SettledHasReceipt`, `D08NoQueueGuardStall` | 통과 |
| `WriterAdoptionD08LongAfter.cfg` | `D08OwnedTurnSettles`, `RowEventuallySettled`, `HeldTurnAnswered`, `D08QueueUnblocked`, `D08DispatchSettled`, `AdoptionSettles` | 통과 |

| cfg | 규칙 | RED | GREEN |
|---|---|---|---|
| `WriterAdoptionD08LongAfterUncaptured.cfg` | `AdoptionSettles`, `D08QueueUnblocked`, `D08DispatchSettled` | A1 전: W10e가 uncaptured admitted 답도 보존하고 retained recovery는 고정되지 않은 행을 받지 않아 턴이 `running`에 남음 | A1: uncaptured 답은 `D08TerminalLong`의 라이브 게시, 위반은 `NoLegacyBodyOnTui`(예외) 하나 |
| `WriterAdoptionD08LongAfter.cfg` | `D08QueueUnblocked`, `D08DispatchSettled` | `D08RetainedRecovery` 없음: activation 전 `Input`의 `Answer = "legacy"` 턴이 `running`에 남음 | `D08RetainedRecovery` 추가 |
| `WriterAdoptionD08LongAfter.cfg` | `AdoptionSettles` | `D08LateAdopt` 없음: 턴이 `done`이 된 뒤 `D08FreshAdopt`(`turn = "none"`만)가 열리지 않아 `adopt = "Deferred"`에 남음 | `D08LateAdopt` 추가 |

`AdoptionSettles` 반례는 After 모델이 턴 하나만 두어 정산 뒤 채널이 다시 채택될 길이 없었던 모델 과잉 가정이다. 코드는 [당시 미룸 경로](https://github.com/itismyfield/AgentDesk/blob/02a5e98bafb5f9a02677d0912cc57dd7c7635216/src/services/tui_o/writer/deferred.rs)의 `attempt`에서 idle 채널을 EOF로 채택한다.

`D08RetainedRecovery`를 넣기 전 After는 `D08QueueUnblocked`, `D08DispatchSettled`를 위반했다. 반례는 `store = "none"`, `bound = "fresh"`, `adopt = "Deferred"`에서 activation 전에 `Input`이 들어와 `Answer = "legacy"` 턴이 남는 것이다. late-adopt 수리(PR #8990) 뒤에도 같은 반례가 남았다. 정산 근거에 recovery receipt가 더해져 `RowClearedHasEvidence`, `NoEarlyDispatch`는 `D08SettledHasReceipt`로, `AnswerAtMostOnce`는 `W21AnswerAtMostOnce`로 바꿨다.

## `NoLegacyBodyOnTui` 예외

uncaptured admitted Codex 답은 legacy 라이브 게시로 간다. 이 행은 Codex source file identity가 없어 `requires_pinned_terminal_recovery()`가 거짓이고(`src/services/discord/inflight/save_store/identity_gate/runtime_stamp.rs:63-65`), 재시작 복구도 미채택 TUI 행의 고정되지 않은 답을 보내지 않는다(W31, `src/services/discord/recovery_engine/unadopted_answer.rs:27-31`). 보존하면 답이 영영 나가지 않으므로 W10e 보존 조건은 `unowned && (long || (admitted.is_some() && row.requires_pinned_terminal_recovery()))`다. `WriterAdoptionD08LongAfterUncaptured.cfg`(`Mut = "uncaptured"`)는 이 경우를 `D08TerminalLong`의 라이브 게시로 두고, `expected.tsv`에 `NoLegacyBodyOnTui` 위반을 기대값으로 적는다. 이 legacy 갈래는 tui_o가 이 경우를 캡처하기 전에는 지울 수 없다(L1①c 선행 조건).

## 증명 범위

미채택 TUI 답에 legacy 본문이 0건이고(`NoLegacyBodyOnTui`), O가 소유한 턴은 정산되며(`D08OwnedTurnSettles`), O 미채택 턴도 retained recovery로 정산되어 다음 입력이 진행된다(`D08QueueUnblocked`, `D08DispatchSettled`). 코드의 막힘 지점과 수리는 다음과 같다.

| 막힘 | 코드 좌표 | 수리 |
|---|---|---|
| Codex idle relay가 보존 행 복구를 부르지 않음 | `src/services/discord/tui_prompt_relay/codex_idle_rollout.rs` | Claude(`claude_idle_runtime.rs:110`)와 같은 `recover_idle_partial_response` 호출 |
| 대기 입력 worker가 채널 lock을 쥔 채 앞 턴 정산을 기다림 | `src/services/discord/tui_direct_pending_start.rs`, `src/services/discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs`의 `capture_dormant_partial`(`serial.is_none() && !retained`) | 보존된 pinned 행은 채널 lock을 얻지 못해도 복구 |
| 살아 있는 relay producer, 다른 턴의 external-input lease | `src/services/discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs`의 `capture_dormant_partial`(`!retained`·`foreign` 분기) | 보존된 pinned 행은 거부하지 않고, 다른 턴의 lease는 덮어쓰지 않음 |
| pane 입력 준비 판정 | `src/services/discord/recovery_engine/idle_captured_response.rs:70-76` | 보존된 pinned 행은 완료 범위가 고정돼 있어 판정을 건너뜀 |

## 시험

- `synthetic_terminal_duplicate_finalizer_preserves_same_nonce_recovery_actor` (기존 시험, 범주 ②): 실제 Claude TUI reader 경로에서 라이브 본문 없이 행이 보존되고, retained recovery가 A를 한 번 정산한 뒤 같은 nonce의 복구 actor B가 A의 중복 finalizer에도 살아남는다.
- `codex_model_turn_queued_eight_ms_after_completion_delivers_both_answers` (기존 시험, 범주 ②): A 완료 8ms 뒤 B가 들어와도 수동 복구 없이 A·B 답이 순서대로 각 anchor에 한 번씩 게시되고 행과 mailbox가 풀린다. 수리 전 30초 동안 A 행 보존, B 대기로 실패했다.
- `i7651_live_pinned_terminal_keeps_unowned_answer_pg` (범주 ②): 실제 `run_terminal_outcome_delivery`에 소스 범위가 고정된 Codex TUI 짧은·긴 답을 넣고 O 미확정에서 본문 POST·PATCH 0, 행·완료 근거·대기 입력 보존을 단언한다.
- `discord_retained_recovery_needs_both_mailbox_message_and_turn_nonce` (범주 ②): 고정된 Discord 입력 Codex 행에서 mailbox의 `turn_nonce`가 다르거나 `active_user_message_id`가 다르면 복구가 행·mailbox·게시를 건드리지 않고, 둘 다 같으면 그 턴의 토큰으로 한 번 게시하고 정산한다.
- `codex_clear_relaunch_tests` (기존 시험, 범주 ②): verified tail이 `source_identity_mismatch`로 잡아 uncaptured로 admitted된 Codex 완료 답이 A1로 라이브 게시되고 Q2가 provider에 닿는다. A1 전에는 [T3 이전 absent launch tests](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/commands/control/codex_clear_relaunch_tests/absent_launch_tests.rs#L597), [T3 이전 auxiliary tests](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/commands/control/codex_clear_relaunch_tests/absent_launch_tests/auxiliary_tests.rs#L668)에서 실패했고 A1 뒤 24개 모두 통과했다.
- `exact_receipt_rowless_terminal_uncovered_or_stale_still_publishes_5521` (기존 시험, 범주 ②): source file identity가 없는 admitted 행은 main과 같이 legacy 라이브 게시와 commit을 유지한다.
