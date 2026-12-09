# D08 (`#7651`) W10c·W10d 상태 차트 보고서

범위: `docs/design/i7651/b-plan.md:20` D08 중 W10c(`BridgeLongController`)·W10d(`BridgeLongChunks`)에서 확인된 Claude·Codex TUI 긴 답(>2,000자)의 구 브리지 POST를 제거한다. 기존 pinned 분기(W10e), 짧은 답(W10/W10b), 취소·foreign terminal(W11/W13), agy·비TUI 본문, 실패/빈 응답 안내(`notice`), O receipt, 예약 발송 증거 및 큐·work dispatch·세션 완료 경계는 유지한다.

## 계약 전제 (옵션 1-a + 정산 유지)
- `b-plan.md:9` 코호트 전제(`store = "init" \/ (store = "none" /\ bound = "fresh")`): 삭제를 적용할 코호트는 기존 O store로 재부팅되거나 새 세션이 현행 `FreshAdopt`(`turn = "none"`)로 시작한다.
- 2026-11-17·2026-12-08 사용자 결정 및 `#8295` CLOSED: R1(`WarmAdoptF`)·새 인수 기계는 도입하지 않으며, 미전환 `Deferred`/`Pending`/`Released` TUI 긴 답은 구경로로 POST하지도, `preserve_inflight_for_cleanup_retry = true`로 보관해 `QUEUE-GUARD`에 쌓지도 않는다.
- 확인된 Claude·Codex TUI 긴 답이 W10c·W10d에 도달하면 `legacy_body_retired = true`를 설정하고 `terminal_delivery_committed = false`(가짜 전달 영수증·예약 발송 `turn_outcome='delivered'`·`response_sent_offset` 전진 0)·`preserve_inflight_for_cleanup_retry = false`(행 정리·후속 대기 입력 drain)를 유지한 채 `delivery_epilogue.rs`에서 durable placeholder·스트리밍 rollover 프리픽스 삭제, work dispatch 정산(`settle_terminal_dispatch`), `tv_done`, 세션 `IDLE` 게시 준비(`status_panel_terminal_committed = true`, `bridge_should_emit_completion = false`)를 실행한다.

## 모델 전이별 코드 좌표 (도달 가능한 `main` 실존 전이 전수 모델링)

| 모델 전이 (`WriterAdoption.tla`) | 코드 좌표 (`file:line`) | 동작 |
|---|---|---|
| `D08CohortInit` | `src/services/tui_o/channel_policy.rs:358-396,415-443`, `docs/design/i7651/b-plan.md:9` | home 노드의 선택된 TUI 채널이 기존 O store(`Committed`) 또는 `fresh` 시작(`Deferred`/`Pending`)으로 기동 |
| `Input` | `src/services/discord/router/intake_dispatch.rs:281-294` | TUI 채널 첫 입력 접수 및 턴 시작(`turn = "running"`) |
| `D08FreshAdopt` (`turn = "none" /\ FreshAdopt`) | `src/services/tui_o/writer/activation.rs:54-64,236-247,351-380`, `src/services/tui_o/writer/late_adopt.rs:182-186` | 출력이 쌓이기 전(`turn = "none"`)에만 `bound = "fresh"` 채널이 O로 채택됨(출력 발생 뒤에는 `already holds N bytes`로 거부되므로 사후 채택 없음) |
| `D08TerminalLong` (`Answer = "owned"`) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:546-550`, `src/services/discord/turn_bridge/terminal_outcome_delivery/delivery_epilogue.rs:181-360`, `src/services/discord/turn_bridge/completion_postlude.rs:213-248,890-1047` | O 소유(`Committed`) 시 placeholder 정리·O 위임·dispatch/세션 정산·행 정리·큐 진행(`lp = 0`) |
| `D08TerminalLong(FALSE)` (`Answer = "legacy"`, Before) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:591-698`, `src/services/discord/turn_bridge/terminal_controller_cutover.rs:375-481,557-659`, `src/services/discord/turn_bridge/terminal_delivery.rs:102-178` | 미채택(`Deferred`/`Pending`/`Released`) TUI 긴 답이 W10c/W10d로 구 브리지 POST(`lp' = lp + 1`) 및 `Pending -> Released` 해제, dispatch 정산 |
| `D08TerminalLong(TRUE)` (`Answer = "legacy"`, After) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:588-591,699`, `src/services/discord/turn_bridge/terminal_controller_cutover/o_body.rs:32-39`, `src/services/discord/inflight/host_locator.rs:144-169`, `src/services/discord/turn_bridge/terminal_outcome_delivery/delivery_epilogue.rs:116-360`, `src/services/discord/turn_bridge/completion_postlude.rs:213-248,551,890-1047` | 확인된 Claude·Codex TUI 긴 답은 W10c/W10d POST·단문 치환 fallthrough·가짜 영수증·예약 발송 성공 기록 없이 placeholder·rollover 프리픽스 삭제, `lp = 0`, `Pending` 무해제, `rowCleared = TRUE`·`waitMark = FALSE`, `dispatchSettled = TRUE`(work dispatch·세션 `IDLE`·`tv_done` 정산) |
| `D08QueueDrain` | `src/services/discord/turn_bridge/finalize_epilogue.rs:69-110` | 첫 턴 종료 후 `rowCleared /\ ~waitMark`일 때만 대기 큐의 두 번째 입력(`attempts' = 1`, `turn' = "running"`)을 진입시킴 |
| `Restart` | `src/services/discord/recovery_engine/restore_inflight.rs:93-105,2345-2381`, `src/services/tui_o/channel_policy.rs:285-351` | 실행 중 턴 재시작 시 inflight 행을 보존하고 store에서 adoption 상태를 재시드 |
| `WatcherDispatch` | `src/services/discord/tmux_watcher.rs:2351-2392` | watcher dispatch 정산 환경 전이 |
| `EofHandoff` / `Reject` / `OPost` / `OtherTurnEnds` | `writer/deferred.rs:27-29`, `writer/host.rs:596-615`, `writer/deliver.rs:595-641`, `queue_dispatch.rs:218-243` | `main` 실존 EOF 인계·거절·O 게시·선행 custody 종료 전이(`WarmAdoptF` 미사용) |
| `HeadlessInput` / `HeadlessTerminal` | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:596-698`, `terminal_controller_cutover.rs`, `terminal_delivery.rs` | `LegacyTmuxWrapper`·`ProcessBackend`·`Antigravity` 및 `notice`는 기존 W10c/W10d 전달 유지(`hp = 1`) |

## W10c·W10d 진입점 전수표

| 사이트 | 진입점 (`file:line`) | 대상 판정 | 비TUI / agy / `notice` | 확인된 Claude·Codex TUI 긴 답 |
|---|---|---|---|---|
| W10c/W10d 공통 진입 | `terminal_outcome_delivery.rs:588-591,699`, `o_body.rs:32-39`, `host_locator.rs:144-169` | `!notice && inflight.is_confirmed_claude_or_codex_tui(channel_id)` | 통과 (`body_claim` 원형 유지) | `legacy_body_retired = true` 설정 후 W10c/W10d 및 단문 치환 건너뜀(POST 0, lease 0, `terminal_delivery_committed = false`, `preserve_inflight_for_cleanup_retry = false`) |
| 정산·정리 (`delivery_epilogue`) | `delivery_epilogue.rs:116-360` | `legacy_body_retired` | 기존 동작 무변경 | durable placeholder + frozen rollover 프리픽스 삭제, `settle_terminal_dispatch`, `tv_done`, 세션 `IDLE` 준비(`status_panel_terminal_committed = true`, `bridge_should_emit_completion = false`); `completion_postlude.rs` 무변경(예약 턴 가짜 `delivered` 미기록) |
| W10c controller | `terminal_outcome_delivery.rs:592-657`, `terminal_controller_cutover.rs:375,496` | 상위 진입 뒤 도달 | `apply_bridge_long_chunks_controller` 실행 | 미도달 |
| W10d legacy | `terminal_outcome_delivery.rs:658-698`, `terminal_controller_cutover.rs:557`, `terminal_delivery.rs:102,168` | 상위 진입 뒤 도달 | `apply_bridge_long_chunks_legacy` → `send_ordered_long_terminal_response` 실행 | 미도달 |
| W10e (범위 밖) | `stream_loop/types.rs:73` | 기존 pinned 경계 유지 | 유지 | 범위 밖(무변경) |

## TLC 검증 결과 (`scripts/ci/statecharts_tlc.py`, 2턴 큐 진행 포함 전수 대조)

| cfg | `SPECIFICATION` | 불변식 위반 | 성질 위반 | 판정 및 해석 |
|---|---|---|---|---|
| `tui-o-writer/WriterAdoptionD08LongBefore.cfg` | `D08LongBeforeSpec` | `AnswerAtMostOnce`, `NoLegacyBodyOnTui` | `AdoptionSettles` | **RED**: 미채택 TUI 긴 답이 1·2차 턴마다 W10c/W10d 구 브리지 POST(`lp = 1, 2`)를 실행. `AdoptionSettles`는 `main` 기준선과 동일 |
| `tui-o-writer/WriterAdoptionD08LongAfter.cfg` | `D08LongAfterSpec` | `NoEarlyDispatch`, `RowClearedHasEvidence` | `AdoptionSettles` | **`NoLegacyBodyOnTui`·`AnswerAtMostOnce` RED→GREEN** 및 `D08NoQueueGuardStall`·`D08QueueUnblocked`·**`D08NextInputServed`**(재시작 포함 1차 턴 정리 뒤 2차 대기 입력 진입·완료·행 정리·dispatch 정산)·`D08DispatchSettled`·`UnadoptedNotOwned`·`HeldBodyNotSkipped`·`OtherCustodyBlocks`·`HeadlessKept`·`HeldTurnAnswered`·`RowEventuallySettled` **전부 GREEN**. `NoEarlyDispatch`·`RowClearedHasEvidence` 위반은 옵션 1-a의 정직한 귀결(미채택 `store = "none"` 코호트에서 구경로 POST(`lp = 0`)와 `WarmAdoptF`(`op = 0`) 없이 의도 폐기하면서 큐·dispatch를 정산하므로 stage-1 증거 조건을 만족하지 않음) |
| `tui-o-writer/WriterAdoptionMain.cfg` | `Spec` (`Fix="main"`) | 기존 4건 | `AdoptionSettles` | 기준선 무변화 |
| `tui-o-writer/WriterAdoptionStage1.cfg` | `Spec` (`Fix="stage1"`) | `-` | `-` | 기준선 무변화 |
