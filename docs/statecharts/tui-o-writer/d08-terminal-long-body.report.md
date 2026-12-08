# #7651 D08 Claude·Codex TUI 터미널 긴 답(W10c·W10d) 구 브리지 게시 제거

기준 베이스라인 `37c7c3a367`. `docs/design/i7651/b-plan.md:20`의 D08 가운데 긴 터미널 응답 경로 W10c(`BridgeLongController`)·W10d(`BridgeLongChunks`)에서 확인된 Claude·Codex TUI 본문의 구 브리지 게시를 차단한다. 기존 pinned 분기(W10e), 짧은 답(W10/W10b), 취소·foreign terminal(W11/W13), agy·비TUI 본문, 실패/빈 응답 안내, O receipt 및 큐 완료 경계는 유지한다.

## 모델 전이별 코드 좌표

| 모델 전이 (`WriterAdoption.tla`) | 코드 좌표 (`file:line`) | 동작 |
|---|---|---|
| `Input` | `src/services/discord/router/intake_dispatch.rs:281-294` | TUI 채널 입력 접수 및 턴 시작 |
| `TerminalBody` (`Answer = "owned"`) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:453,542-546` | O 소유 확인(`o_body_cut == Ok(true) && !o_notice`) 시 placeholder 정리 및 O 전달 위임 |
| `TerminalBody` (`d08LongAfter`, `Answer # "owned"`) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:591-612`, `src/services/discord/turn_bridge/terminal_controller_cutover/o_body.rs:34-70`, `src/services/discord/turn_bridge/terminal_controller_cutover.rs:393-395,607`, `src/services/discord/inflight/host_locator.rs:144-184`, `src/services/tui_o/cutover/channel_gate.rs:213-218` | 확인된 Claude·Codex TUI 긴 답을 W10c/W10d lease·claim·Discord POST 전에 보류(`preserve_inflight_for_cleanup_retry = true`, POST 0, 가짜 전진 기록 0, pending O adoption 무해제) |
| `FreshAdopt` / `WarmAdoptF` | `src/services/tui_o/writer/late_adopt.rs:182-186`, `src/services/tui_o/writer/host/first_init.rs:66-85` | 보류된 TUI 채널의 O writer 채택 확정(`adopt = "Committed"`) |
| `OPost` | `src/services/tui_o/writer/deliver.rs:595-641`, `src/services/discord/outbound/o_writer_io.rs:23-39` | O writer가 전사 원문에서 답을 게시(`op = 1`) |
| `ReEval` / 후속 완료·큐 진행 | `src/services/discord/turn_bridge/terminal_outcome_delivery/delivery_epilogue.rs:152-360`, `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:1013-1027`, `src/services/discord/queue_dispatch.rs:218-243`, `src/services/discord/relay_recovery_leaked_row_sweep.rs:61-67` | O 소유·전달 증거 확인 뒤 행 정리 및 다음 큐 입력 진행 |
| `HeadlessTerminal` (비TUI/agy 유지) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:613-690`, `src/services/discord/turn_bridge/terminal_controller_cutover.rs:375-481,557-659`, `src/services/discord/turn_bridge/terminal_delivery.rs:102-178` | `LegacyTmuxWrapper`·`ProcessBackend`·`Antigravity` 및 실패 안내는 현행 W10c/W10d 전달 유지 |

## W10c·W10d 진입점 전수표

| 사이트 | 진입점 (`file:line`) | 대상 판정 | 비TUI / 실패 안내 | 확인된 Claude·Codex TUI 긴 답 |
|---|---|---|---|---|
| W10c 상위 분기 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:606-652` | `hold_confirmed_tui_long_body` → `inflight.is_confirmed_claude_or_codex_tui(channel_id)` | 통과 (`apply_bridge_long_chunks_controller`) | 보류 (`preserve_inflight_for_cleanup_retry = true`, lease 미획득, POST 0) |
| W10c controller 진입 | `src/services/discord/turn_bridge/terminal_controller_cutover.rs:375,393-395,496` | `o_body::confirmed_tui_long_body_blocked(provider, body_claim)` | 통과 (`deliver_turn_output_with_origin`) | `DeliveryOutcome::Skipped` 반환 → `preserve = true`, POST 0, 전진 기록 0 |
| W10d 상위 분기 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:606,653-690` | `hold_confirmed_tui_long_body` | 통과 (`apply_bridge_long_chunks_legacy`) | 보류 (`preserve_inflight_for_cleanup_retry = true`, lease 미획득, POST 0) |
| W10d legacy 진입 | `src/services/discord/turn_bridge/terminal_controller_cutover.rs:557,607`, `o_body.rs:61-70`, `terminal_delivery.rs:102,157,163` | `o_body::claimed_send` → `confirmed_tui_long_body_blocked(provider, claim)` | 통과 (`send_ordered_long_terminal_response` → `send_ordered_long_terminal_chunks`) | `claim_then_send_at`·`send` 호출 전 `Err` 반환 → `NotDelivered` + `preserve = true`, POST 0 |
| W10e (범위 밖) | `src/services/discord/turn_bridge/stream_loop/types.rs:73` | 기존 pinned 경계 유지 | 유지 | 범위 밖(무변경) |

## TLC 검증 결과 (`scripts/ci/statecharts_tlc.py`)

| cfg | `Fix` | 기대 위반 | 실측 위반 | 판정 |
|---|---|---|---|---|
| `tui-o-writer/WriterAdoptionD08LongBefore.cfg` | `"d08LongBefore"` | `NoLegacyBodyOnTui` | `NoLegacyBodyOnTui` | RED 재현 확인 (`expected.tsv` 일치) |
| `tui-o-writer/WriterAdoptionD08LongAfter.cfg` | `"d08LongAfter"` | `-` | `-` | GREEN (`NoLegacyBodyOnTui`, `AnswerAtMostOnce`, `RowClearedHasEvidence`, `NoEarlyDispatch`, `HeadlessKept`, `HeldTurnAnswered`, `AdoptionSettles`, `RowEventuallySettled` 전부 통과) |
| `tui-o-writer/WriterAdoptionMain.cfg` | `"main"` | 기존 5건 | 기존 5건 | 기존 기준선 무변화 |
| `tui-o-writer/WriterAdoptionStage1.cfg` | `"stage1"` | `-` | `-` | 기존 기준선 무변화 |
