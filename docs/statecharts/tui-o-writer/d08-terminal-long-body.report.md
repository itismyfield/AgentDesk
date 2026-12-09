# D08 (`#7651`) W10c·W10d 상태 차트 보고서

범위: `docs/design/i7651/b-plan.md:20` D08 중 W10c(`BridgeLongController`)·W10d(`BridgeLongChunks`)에서 확인된 Claude·Codex TUI 긴 답(>2,000자)의 구 브리지 POST를 제거한다. 기존 pinned 분기(W10e), 짧은 답(W10/W10b), 취소·foreign terminal(W11/W13), agy·비TUI 본문, 실패/빈 응답 안내(`notice`), O receipt 및 큐 완료 경계는 유지한다.

## 계약 전제 (옵션 1-a)
- `b-plan.md:9` 코호트 전제(`store = "init" \/ (store = "none" /\ bound = "fresh")`): 삭제를 적용할 코호트는 기존 O store로 재부팅되거나 새 세션이 현행 `FreshAdopt`로 시작한다.
- 2026-11-17·2026-12-08 사용자 결정 및 `b-plan.md:99`: R1(`WarmAdoptF`)·새 인수 기계는 도입하지 않으며, 채택·전달이 거부된 미전환 TUI 출력은 구경로로 보내지도, `preserve_inflight_for_cleanup_retry = true`로 보관해 `QUEUE-GUARD`에 쌓지도 않는다.
- 확인된 Claude·Codex TUI 긴 답이 W10c·W10d에 도달하면 durable placeholder만 정리하고 POST·lease·가짜 영수증(`terminal_delivery_committed = true`) 없이 `preserve_inflight_for_cleanup_retry = false`로 종료해 `completion_postlude.rs` 행 정리와 `finalize_epilogue.rs` 대기 큐 drain이 막히지 않게 한다.

## 모델 전이별 코드 좌표 (실존 `main` 전이만 모델링)

| 모델 전이 (`WriterAdoption.tla`) | 코드 좌표 (`file:line`) | 동작 |
|---|---|---|
| `D08CohortInit` | `src/services/tui_o/channel_policy.rs:358-396,415-443`, `docs/design/i7651/b-plan.md:9` | home 노드의 선택된 TUI 채널이 기존 O store(`Committed`) 또는 `fresh` 시작(`Deferred`/`Pending`)으로 기동 |
| `Input` | `src/services/discord/router/intake_dispatch.rs:281-294` | TUI 채널 입력 접수 및 턴 시작(`turn = "running"`) |
| `D08TerminalLong` (`Answer = "owned"`) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:453,542-546`, `src/services/discord/turn_bridge/completion_postlude.rs:890-1047`, `src/services/discord/turn_bridge/finalize_epilogue.rs:69-160` | O 소유(`Committed`) 시 placeholder 정리·O 위임·행 정리·큐 진행(`lp = 0`) |
| `D08TerminalLong(FALSE)` (`Answer = "legacy"`, Before) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:591-698`, `src/services/discord/turn_bridge/terminal_controller_cutover.rs:375-481,557-659`, `src/services/discord/turn_bridge/terminal_delivery.rs:102-178` | 미채택(`Deferred`/`Pending`/`Released`) TUI 긴 답이 W10c/W10d로 구 브리지 POST(`lp' = lp + 1`) 및 `Pending -> Released` 해제 |
| `D08TerminalLong(TRUE)` (`Answer = "legacy"`, After) | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:87-95,597-610`, `src/services/discord/turn_bridge/terminal_controller_cutover/o_body.rs:32-39`, `src/services/discord/inflight/host_locator.rs:144-180`, `src/services/discord/turn_bridge/completion_postlude.rs:890-1047`, `src/services/discord/turn_bridge/finalize_epilogue.rs:69-160` | 확인된 Claude·Codex TUI 긴 답은 placeholder만 삭제하고 W10c/W10d POST·lease·가짜 영수증 없이 `preserve = false`로 종료(`lp = 0`, `Pending` 무해제, `dispatchSettled` 무변화, 행 정리·큐 비정체) |
| `FreshAdopt` | `src/services/tui_o/writer/host/first_init.rs:96-104`, `src/services/tui_o/writer/late_adopt.rs:182-186`, `src/services/tui_o/writer/activation.rs:54-64` | `bound = "fresh"` 채널의 실존 O 채택(`adopt = "Committed"`, `oStart = "F"`) |
| `EofHandoff` | `src/services/tui_o/writer/deferred.rs:27-29,408-490` | `main` 실존 EOF 인계 전이(`bound = "withOutput"` 한정; `WarmAdoptF` 미사용) |
| `Reject` | `src/services/tui_o/writer/host.rs:596-615`, `src/services/tui_o/writer/host/first_init.rs:81,109,124,128,153`, `src/services/tui_o/writer/late_adopt.rs:182,199,244,328` | O 채택 거절(`adopt = "Released"`, `rejected = TRUE`) |
| `OPost` | `src/services/tui_o/writer/deliver.rs:595-641`, `src/services/discord/outbound/o_writer_io.rs:23-39` | O writer가 전사 원문에서 답을 게시(`op = 1`) |
| `OtherTurnEnds` | `src/services/discord/relay_recovery_leaked_row_sweep.rs:61-67`, `src/services/discord/queue_dispatch.rs:218-243` | 선행 custody 종료 후 채택/큐 진행 |
| `HeadlessInput` / `HeadlessTerminal` | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:605-709`, `src/services/discord/turn_bridge/terminal_controller_cutover.rs:375-481,557-659`, `src/services/discord/turn_bridge/terminal_delivery.rs:102-178` | `LegacyTmuxWrapper`·`ProcessBackend`·`Antigravity` 및 `notice`는 기존 W10c/W10d 전달 유지(`hp = 1`) |

## W10c·W10d 진입점 전수표

| 사이트 | 진입점 (`file:line`) | 대상 판정 | 비TUI / agy / `notice` | 확인된 Claude·Codex TUI 긴 답 |
|---|---|---|---|---|
| W10c/W10d 공통 진입 | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:87-95,597-610`, `src/services/discord/turn_bridge/terminal_controller_cutover/o_body.rs:32-39`, `src/services/discord/inflight/host_locator.rs:144-180` | `!notice && inflight.is_confirmed_claude_or_codex_tui(channel_id)` | 통과 (`body_claim` 원형 유지) | durable placeholder만 best-effort 삭제 후 즉시 종료(POST 0, lease 0, `terminal_delivery_committed = false`, `preserve_inflight_for_cleanup_retry = false`) |
| W10c controller | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:605-670`, `src/services/discord/turn_bridge/terminal_controller_cutover.rs:375,496` | 상위 공통 진입 뒤 도달 | `apply_bridge_long_chunks_controller` 실행 | 미도달 |
| W10d legacy | `src/services/discord/turn_bridge/terminal_outcome_delivery.rs:671-709`, `src/services/discord/turn_bridge/terminal_controller_cutover.rs:557`, `src/services/discord/turn_bridge/terminal_delivery.rs:102,168` | 상위 공통 진입 뒤 도달 | `apply_bridge_long_chunks_legacy` → `send_ordered_long_terminal_response` 실행 | 미도달 |
| W10e (범위 밖) | `src/services/discord/turn_bridge/stream_loop/types.rs:73` | 기존 pinned 경계 유지 | 유지 | 범위 밖(무변경) |

## TLC 검증 결과 (`scripts/ci/statecharts_tlc.py`)

| cfg | `Fix` / `SPECIFICATION` | 기대 위반 | 실측 위반 | 판정 |
|---|---|---|---|---|
| `tui-o-writer/WriterAdoptionD08LongBefore.cfg` | `"main"` / `D08LongBeforeSpec` | `NoLegacyBodyOnTui`, `D08CohortAnswered` | `NoLegacyBodyOnTui`, `D08CohortAnswered` | RED 재현 확인 (`expected.tsv` 일치) |
| `tui-o-writer/WriterAdoptionD08LongAfter.cfg` | `"main"` / `D08LongAfterSpec` | `-` | `-` | GREEN (`NoLegacyBodyOnTui`, `AnswerAtMostOnce`, `D08NoQueueGuardStall`, `D08NoFakeReceipt`, `OtherCustodyBlocks`, `HeadlessKept`, `D08QueueUnblocked`, `D08CohortAnswered`, `AdoptionSettles`, `RowEventuallySettled` 전부 통과, 189 distinct states) |
| `tui-o-writer/WriterAdoptionMain.cfg` | `"main"` / `Spec` | 기존 5건 | 기존 5건 | 기준선 무변화 |
| `tui-o-writer/WriterAdoptionStage1.cfg` | `"stage1"` / `Spec` | `-` | `-` | 기준선 무변화 |
