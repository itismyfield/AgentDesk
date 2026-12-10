# W10e 라이브 pinned 완료 본문 상태 차트 보고서

범위는 `docs/design/i7651/b-plan.md:19`의 W10e 중 라이브 완료 본문이다. 확인된 Claude·Codex TUI 답이 O 게시 권위 없이 `run_terminal_outcome_delivery`에 도달하면 짧은 답과 긴 답 모두 `dispatch_pinned_terminal!`에 들어가지 않고 기존 미정산 보존 경로로 간다. 새 전이는 두지 않고 D08 완료 전이 `D08TerminalLong(retired)`을 재사용한다. W10e 게시는 `retired = FALSE`의 `lp' = lp + 1`, 제거 뒤는 `retired = TRUE`에서 미채택 답의 완료 전이가 막혀 행과 dispatch가 남는 것으로 대응한다.

## 모델 전이와 코드 좌표

| 모델 전이 | 코드 좌표 | 의미 |
|---|---|---|
| `D08CohortInit`, `D08FreshAdopt` | `src/services/tui_o/channel_policy.rs:258,299`, `src/services/tui_o/writer/activation.rs:54,67,90` | 기존 O store 또는 출력 전 fresh activation |
| `Input` | `src/services/discord/router/intake_dispatch.rs:174,393,403` | TUI 채널 턴 시작 |
| `D08TerminalLong(TRUE)`, `Answer = "owned"` | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:454,543` | O 게시 권위 확인 시 기존 O 위임과 정산 |
| `D08TerminalLong(FALSE)`, `Answer = "legacy"` | 제거 전 `terminal_outcome_delivery.rs:591` → `src/services/discord/turn_bridge/stream_loop/types.rs:311-386` → `types.rs:71-125` | W10e 라이브 PATCH·청크 게시 (`lp' = lp + 1`) |
| `D08TerminalLong(TRUE)`, `Answer = "legacy"` 불가 | `terminal_outcome_delivery.rs:589-597`, `src/services/discord/inflight/host_locator.rs:152` | `unowned_tui_answer`가 짧은·긴 답 모두 `preserve_inflight_for_cleanup_retry`를 세우고 라이브 pinned 게시를 건너뜀 |
| `RowEventuallySettled`, `D08OwnedTurnSettles` | `src/services/discord/turn_bridge/completion_postlude.rs:216,805-819`, `src/services/discord/turn_bridge/finalize_epilogue.rs:69-77` | 보존된 행은 postlude가 identity 확인 뒤 다시 저장하고, 대기 입력은 QUEUE-GUARD가 꺼내지 않음 |
| `Restart` | `src/services/discord/recovery_engine/restore_inflight.rs:89,111` | 보존 행이 재시작 복구 대상 |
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
| `WriterAdoptionD08LongAfter.cfg` | `NoLegacyBodyOnTui`, `RowClearedHasEvidence`, `NoEarlyDispatch`, `D08NoQueueGuardStall` | 통과 |
| `WriterAdoptionD08LongAfter.cfg` | `D08OwnedTurnSettles`, `RowEventuallySettled`, `HeldTurnAnswered` | 통과 |
| `WriterAdoptionD08LongAfter.cfg` | `AdoptionSettles` | 위반: 기존 반례 |
| `WriterAdoptionD08LongAfter.cfg` | `D08QueueUnblocked`, `D08DispatchSettled` | 위반: `store = "none"`, `bound = "fresh"`, `adopt = "Deferred"`에서 activation 전에 `Input`이 들어와 `Answer = "legacy"` 턴이 남는다. `D08FreshAdopt`는 `turn = "none"`에서만 열리므로 이 턴을 정산하는 전이가 없다. |

## 증명 범위

미채택 TUI 답에 legacy 본문이 0건이고(`NoLegacyBodyOnTui`), O가 소유한 턴은 정산된다(`D08OwnedTurnSettles`). O 미채택 턴이 정산되고 다음 입력이 진행된다는 성질(`D08QueueUnblocked`, `D08DispatchSettled`)은 After에서 위반으로 기록한다. 코드에서 같은 상태는 다음과 같다.

| 단계 | 코드 좌표 | 결과 |
|---|---|---|
| activation 전 입력 | `src/services/tui_o/writer/activation.rs:54,67,90` | 출력이 생긴 채널은 fresh 채택을 거부 |
| 라이브 완료 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:589-598` | 본문 게시 없이 행 보존 |
| 대기 입력 | `src/services/discord/turn_bridge/finalize_epilogue.rs:69-77` | QUEUE-GUARD가 보존 행 뒤에 대기 |
| Claude 실행 중 복구 | `src/services/discord/tui_prompt_relay/claude_idle_runtime.rs:94-111` | dormant recovery 호출 |
| Codex 실행 중 복구 | `src/services/discord/tui_prompt_relay/codex_idle_rollout.rs` | 보존 행 복구 호출 없음 |
| dormant capture | `src/services/discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs:683-745` | 살아 있는 relay producer나 다른 turn의 external-input lease가 있으면 거부 |

시험 `codex_model_turn_queued_eight_ms_after_completion_delivers_both_answers`는 같은 상태(A 보존, B 대기)를 고정한다. 이 성질은 i7651-late-adopt-frontier-zero의 채택 수리 또는 retained recovery 정산 전이에 달려 있다.

## 시험

- `synthetic_terminal_duplicate_finalizer_preserves_same_nonce_recovery_actor` (기존 시험, 범주 ②): 실제 Claude TUI reader 경로에서 라이브 본문 없이 행이 보존되고, retained recovery가 A를 한 번 정산한 뒤 같은 nonce의 복구 actor B가 A의 중복 finalizer에도 살아남는다.
- `i7651_live_pinned_terminal_keeps_unowned_answer_pg` (범주 ②): 실제 `run_terminal_outcome_delivery`에 소스 범위가 고정된 Codex TUI 짧은·긴 답을 넣고 O 미확정에서 본문 POST·PATCH 0, 행·완료 근거·대기 입력 보존을 단언한다.
