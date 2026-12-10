# W10e 라이브 pinned 완료 본문 상태 차트 보고서

범위는 `docs/design/i7651/b-plan.md:19`의 W10e 중 라이브 완료 본문이다. 확인된 Claude·Codex TUI 답이 O 게시 권위 없이 `run_terminal_outcome_delivery`에 도달하면 짧은 답과 긴 답 모두 `dispatch_pinned_terminal!`에 들어가지 않고 기존 미정산 보존 경로로 간다. 새 전이는 두지 않고 D08 완료 전이 `D08TerminalLong(retired)`을 재사용한다. W10e 게시는 `retired = FALSE`의 `lp' = lp + 1`, 제거 뒤는 `retired = TRUE`에서 미채택 답의 완료 전이가 막혀 행과 dispatch가 남는 것으로 대응한다.

## 모델 전이와 코드 좌표

| 모델 전이 | 코드 좌표 | 의미 |
|---|---|---|
| `D08CohortInit`, `D08FreshAdopt` | `src/services/tui_o/channel_policy.rs`, `src/services/tui_o/writer/activation.rs` | 기존 O store 또는 출력 전 fresh activation |
| `Input` | `src/services/discord/router/intake_dispatch.rs` | TUI 채널 턴 시작 |
| `D08TerminalLong(TRUE)`, `Answer = "owned"` | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:454,543` | O 게시 권위 확인 시 기존 O 위임과 정산 |
| `D08TerminalLong(FALSE)`, `Answer = "legacy"` | 제거 전 `terminal_outcome_delivery.rs:591` → `src/services/discord/turn_bridge/stream_loop/types.rs:311-386` → `types.rs:71-125` | W10e 라이브 PATCH·청크 게시 (`lp' = lp + 1`) |
| `D08TerminalLong(TRUE)`, `Answer = "legacy"` 불가 | `terminal_outcome_delivery.rs:589-597`, `src/services/discord/inflight/host_locator.rs:152` | `unowned_tui_answer`가 짧은·긴 답 모두 `preserve_inflight_for_cleanup_retry`를 세우고 라이브 pinned 게시를 건너뜀 |
| `RowEventuallySettled`, `D08OwnedTurnSettles` | `src/services/discord/turn_bridge/completion_postlude.rs:216` | 보존된 행은 postlude가 지우지 않고 대기 입력도 꺼내지 않음 |
| `Restart` | `src/services/discord/recovery_engine/restore_inflight.rs` | 보존 행이 재시작 복구 대상 |
| `HeadlessTerminal` | `terminal_outcome_delivery.rs:596` | 실패·빈 응답 안내와 비TUI는 기존 매크로 경로 |

## 진입점 전수표

| 진입점 | 좌표 | 확인된 TUI 답, O 미확정 | 실패·빈 응답 안내, 비TUI |
|---|---|---|---|
| 라이브 pinned 완료 | `terminal_outcome_delivery.rs:596` → `stream_loop/types.rs:311` | 미도달, 행 보존 | 기존 경로 |
| 라이브 W10c·W10d 긴 답 | `terminal_outcome_delivery.rs:598-704` | 미도달 (D08) | 기존 경로 |
| O 위임 | `terminal_outcome_delivery.rs:543` | O 권위 확인 시만 | 해당 없음 |
| 별도 retained recovery | `stream_loop/types.rs:160`, `src/services/discord/recovery_engine/completion_delivery.rs:231` | 범위 밖 (D19), 공유 `PinnedTerminalTransport` 유지 | 범위 밖 |

## TLC

| cfg | 결과 | 해석 |
|---|---|---|
| `WriterAdoptionD08LongBefore.cfg` | `NoLegacyBodyOnTui` 위반 | W10e 라이브 게시가 있는 제거 전 상태 |
| `WriterAdoptionD08LongAfter.cfg` | 불변식 전부 통과, `AdoptionSettles` 기존 반례 | `NoLegacyBodyOnTui`, `RowClearedHasEvidence`, `NoEarlyDispatch`, `D08OwnedTurnSettles`, `RowEventuallySettled` 통과 |

미채택 턴의 재시작 안내와 후속 입력의 진행은 이 단일 턴 모델과 이 조각의 범위 밖이며, 보존된 행은 기존 복구 의무를 따른다.

## 시험

- `i7651_live_pinned_terminal_keeps_unowned_answer_pg` (범주 ②): 실제 `run_terminal_outcome_delivery`에 소스 범위가 고정된 Codex TUI 짧은·긴 답을 넣고 O 미확정에서 본문 POST·PATCH 0, 행·완료 근거·대기 입력 보존을 단언한다.
