# Writer adoption and the TUI Legacy body (#7651 stage 1)
<!-- doc-path-refs: removed src/services/discord/health/recovery/leak_recovery_ledger.rs src/services/discord/health/recovery/stall_watchdog_task.rs -->
<!-- doc-path-refs: removed src/services/discord/health/recovery/watchdog_pass.rs src/services/discord/recovery_engine/completion_delivery.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end.rs src/services/discord/recovery_engine/herdr_row_end/outcome.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restart_notice.rs src/services/discord/recovery_engine/restore_inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight/kickoff_identity.rs src/services/discord/recovery_engine/routing_orphan.rs -->
<!-- doc-path-refs: removed src/services/discord/recovery_paths/restart.rs src/services/discord/recovery_paths/shared.rs -->
<!-- doc-path-refs: removed src/services/discord/footer_view_reconciler/mod.rs src/services/discord/footer_view_reconciler/registry.rs src/services/discord/inflight.rs -->
<!-- doc-path-refs: removed src/services/discord/inflight/host_locator.rs src/services/discord/router/message_handler/foreign_row.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/completion_postlude.rs src/services/discord/turn_bridge/current_message_anchor.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/headless_delivery.rs src/services/discord/turn_bridge/mod.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/single_message_footer.rs src/services/discord/turn_bridge/stream_loop/provider_recovery.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_loop/tool_arms/task_notification.rs src/services/discord/turn_bridge/stream_tick.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_tick/o_panel.rs src/services/discord/turn_bridge/stream_tick/output.rs -->
<!-- doc-path-refs: removed src/services/discord/turn_bridge/stream_tick/rollover_guard.rs src/services/discord/turn_bridge/terminal_outcome_delivery.rs -->

Code baseline: `13f9acdd9a0f5e3aa500d20cd1b9a31a91e7ced4`; line numbers below are at this change's head, which moves `channel_policy.rs`, `channel_policy/adoption.rs` and `cutover/channel_gate.rs`. The stage-1 behavior is plan r2 with its r2.1 corrections (lane `report-p1-2.md`); `Fix = "gateOnly"` is that plan without the warm takeover from the Legacy delivery frontier.

One TUI-bound channel carries one turn; one non-TUI channel in the same config carries a headless turn. The model checks who posts the TUI turn's body, when its row and the watcher dispatch may be settled, and whether a held turn is eventually answered.

## Claude root initialization (Refs #9307)

A selected root without a store reserves a writer at boot. The writer checks the gateway epoch, intake fence, custody and binding history before writing the first `init`. A restart recovers a durable `init`. Only a configured host with a ready writer may launch. Protected threads still verify their own sources. See [Claude root checks](claude-first-adoption.report.md).

TLC checked four configurations of `WriterAdoption.tla` in 11 runs. `WriterClaudeFirstAfter`, `WriterAdoptionAllOAfter` and `WriterCodexLateFencedDesign` passed. The negative control `WriterClaudeFirstBefore` broke exactly `ClaudeRootReady` and `ClaudeFirstDelivered`. The scoped checker returned `STEP_RC=0`.

## Values and where they come from

| Variable | Values | Code |
|---|---|---|
| `sel` | default, explicitOff, listExcl, lateOff, defaultOff | `WriterChannelsConfig::all_tui` in `shadow/tap.rs`, the [former `late_adopt` switch](https://github.com/itismyfield/AgentDesk/blob/02a5e98bafb5f9a02677d0912cc57dd7c7635216/src/services/tui_o/shadow/tap.rs#L64-L66) for `lateOff`, `channel_policy.rs:73-134` (implicit default off when no cluster ids or a binding is rejected) |
| `site` | home, foreign | `Site` in `channel_policy/adoption.rs`; off the home `seeded` makes no candidate (`channel_policy.rs:316-324`) |
| `root` | runtime root present or not | `stored` in `channel_policy/adoption.rs` reads every channel as `Held` without a root |
| `exec` | none, permit, unverifiedHeld | `channel_policy.rs:446-513`, `ownership/execution.rs:72-78`, gate `cutover/channel_gate.rs` |
| `bound` | none, fresh, withOutput | `attempt` in `writer/late_adopt/codex.rs` (no new bind, Retry), `judge` in `late_adopt/codex/prefix.rs` with the same `attempt` (bound rollout already has output, Skip) |
| `store` | none, init, damaged | `stored` in `channel_policy/adoption.rs` |
| `adopt` | None, Pending, Deferred, Committed, Held, Released, Refused | `channel_policy/adoption.rs:16-28`; `Refused` is the stage-1 refusal (plan r2 G5) |
| custody | another turn's row, pending start or open intake; the held turn's own row | `runtime_bootstrap/o_writer_host.rs:306-339`, `writer/host/first_init.rs` (`prelaunch_once`); the kinds block alike, so the model keeps whose custody it is |
| `attempts` | 0..3, tmux absent | `discord/inflight.rs:349-352`, `recovery_paths/shared.rs:156-171` |

Terminal actions map to `terminal_outcome_delivery.rs:452-474`. The live bridge tick has its own D07 model below. Other actions map to restart recovery (`recovery_engine/completion_delivery.rs:117-151`), the watcher dispatch finalizer (`run_terminal_commit_epilogue` in [T3 이전 terminal commit epilogue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/terminal_commit_epilogue.rs)), Claude prelaunch (`writer/host/first_init.rs`), protected threads and Codex takeover (`writer/late_adopt.rs`, `writer/late_adopt/codex.rs`), refusal (`writer/host.rs:659-678`, `host/first_init.rs:79-80`, `writer/activation.rs:223-225`) and headless delivery (`turn_bridge/headless_delivery.rs:588-608`).

After a restart, `restore_inflight_states` in `recovery_engine/restore_inflight.rs` calls `spawn_turn_bridge` so the bridge can reassess a running turn. A held row waits for recovery once per boot.

## Rules

- `NoLegacyBodyOnTui`: Legacy posts no body on the TUI channel.
- `AnswerAtMostOnce`: O and Legacy together post the turn at most once.
- `UnadoptedNotOwned`: without an O store the gate never answers that O owns the body.
- `RowClearedHasEvidence`, `NoEarlyDispatch`: the row and the watcher dispatch settle only after a post, or while the O store owns the turn's range unposted.
- `HeldBodyNotSkipped`: a commit while the turn is held starts at the Legacy delivery frontier, not at the end of file.
- `OtherCustodyBlocks`: no commit while another turn's custody is open.
- `HeadlessKept`: the non-TUI turn is never held and posts its body.
- `HeldTurnAnswered` (PROPERTY): a held turn on an adoptable channel (home, default selection) is posted by O unless a refusal happened.
- `AdoptionSettles` (PROPERTY): a Deferred adoption with a turn on an adoptable channel commits unless a refusal happened.
- `RowEventuallySettled` (PROPERTY): a turn O posted gets its row settled.

`rejected` records any refusal: the `Reject` action, and a seed that is `Refused` (no runtime root, or an unverified execution view without a store). `Reject`, `Input`, `Restart`, the stale handoff and the watcher finalizer carry no fairness; writer, recovery and turn-end actions are weakly fair.

## Results (TLC 1.7.4, `scripts/ci/statecharts_tlc.py`)

| Config | Fix, Mut | Breaks |
|---|---|---|
| Main | main | `NoLegacyBodyOnTui`, `UnadoptedNotOwned`, `RowClearedHasEvidence`, `NoEarlyDispatch`; liveness `AdoptionSettles` |
| GateOnly | gateOnly | `HeldBodyNotSkipped`, `RowClearedHasEvidence`; liveness `HeldTurnAnswered`, `AdoptionSettles` |
| Stage1 | stage1 | none |
| OwnedMut | stage1, a held body read as owned | `UnadoptedNotOwned`, `RowClearedHasEvidence` |
| UnadoptedOwned | stage1, refusal kept as Held and the execution view answering owned | `UnadoptedNotOwned`, `RowClearedHasEvidence` |
| ExemptAll | stage1, every custody exempt | `OtherCustodyBlocks` |
| WatcherNoGuard | stage1, dispatch without evidence | `NoEarlyDispatch` |
| BudgetMut | stage1, waiting and refusal counted in the recovery budget | `RowClearedHasEvidence` |
| HeadlessMut | stage1, the non-TUI turn held too | `HeadlessKept` |

Main's violations are code paths on the baseline. Legacy posts the Deferred turn (the 11-08 trace: Deferred seed, a bound rollout with output skipped, warm input, Legacy W14/W10). Without a runtime root, or with an execution view and no store, the gate answers owned (`adoption.rs:419-421`, `channel_gate.rs`), so the bridge commits and the watcher settles with nothing posted. GateOnly holds the body but the warm channel never commits, or commits at end of file and skips the held turn.

## W33 stale-leak watchdog without a Legacy body (#7651 D20)

`RecoveryBody` takes only an `owned` answer; a `legacy` one posts nothing. The nine stage-1 configs keep their `expected.tsv` rows.

| Transition or entry | Code |
|---|---|
| `RecoveryBody` owned / typed TUI / settle | [recovery (W33 L453)](https://github.com/itismyfield/AgentDesk/blob/6a0231e6a88c9a526a5ff2a37e8bd87271bb1f23/src/services/discord/health/recovery.rs#L453) peek and [recovery (W33 L601)](https://github.com/itismyfield/AgentDesk/blob/6a0231e6a88c9a526a5ff2a37e8bd87271bb1f23/src/services/discord/health/recovery.rs#L601) claim; [recovery (W33 L460)](https://github.com/itismyfield/AgentDesk/blob/6a0231e6a88c9a526a5ff2a37e8bd87271bb1f23/src/services/discord/health/recovery.rs#L460) → `recovery/leak_recovery_ledger.rs` `leak_recovery_tui_resend_cut` returns before any Discord call; a fully confirmed ledger settles at [recovery (W33 L836)](https://github.com/itismyfield/AgentDesk/blob/6a0231e6a88c9a526a5ff2a37e8bd87271bb1f23/src/services/discord/health/recovery.rs#L836) |
| `HeadlessTerminal` | non-TUI or untyped rows keep the W33 EDIT `:634` and POST `:666` |
| Watchdog, wake | `runtime_bootstrap/framework_setup.rs:166` → `recovery/stall_watchdog_task.rs:12` → `recovery/watchdog_pass.rs` (`run_stall_watchdog_pass`); woken by `stream_loop/provider_recovery.rs:85`, `message_handler/foreign_row.rs:93` |
| Boot, manual | restart-mode and rebind-origin rows return at `health/recovery.rs:396`; W33 has no manual caller |

## D02 ordinary Codex idle scan

`WriterAdoptionD02Before.cfg` reaches Legacy publication and two publishers for the same input, breaking `NoLegacyBodyOnTui` and `AnswerAtMostOnce`. `WriterAdoptionD02After.cfg` disables that one action and passes both invariants. In both configurations TLC checks `D02OBodyOnce` and `D02FollowupProgress` with two successive prompts and an independently available O writer.

Paths below are relative to `src/services/`. TPR① removes the last ownerless and
unpublished idle readers. The loop still observes prompts and hands retained
terminal rows to their existing recovery path.

| Transition / entry | Code and authority |
|---|---|
| `D02Init`, idle loop entry | `codex_idle_rollout.rs` starts the source loop. Its recovery registration is distinct from the I9 delivery lease and the I21 mailbox active-turn lease. |
| `D02Observe`, `D02Followup` | `replay_and_recover_codex_sources` rechecks source authority, publishes the native prompt, and advances only the read checkpoint. Read checkpoints and unknown spans do not move the committed delivery frontier (I12). |
| `D02LegacyBody`, baseline only | At `68695a5794` the scan could select an owner and start an idle tail. That transition and the separate ownerless reader have no production producer now. |
| `D02OPost` | `tui_o/writer/deliver.rs` acquires a lease before posting through `discord/outbound/o_writer_io.rs`. |
| Retained terminal | Both idle loops call `recover_idle_partial_response`. There is no fallback to build a new streaming tail or restamp an earlier prompt. |
| Source discovery and handoff | `discord/tui_prompt_relay/source_tick.rs` rediscovers bindings and observes row-end. The Codex loop still replays restored handoff inputs. |

The writer census and probe inventory retain the terminal recovery contract,
not the W23 idle bridge transport. The no-row scan test still observes two
inputs and one O-only answer. The ownerless/rebinding regression now checks
that the scan leaves the exact claimed input, lease, and durable row untouched.

## Left out, and how it relates

- Codex turn-mode confirmation (`cutover.rs:81-91`) waits for input after a commit; it does not change adoption.
- The output lock and delivery lease (`terminal_outcome_delivery.rs:735-757`) prevent duplicates; a held body takes no lease.
- Turn presence keeps a held turn Busy; that is `turn-presence`'s `EventuallyStableBusy`.
- Census instrumentation (denominators, end evidence) is an observation contract checked by Rust tests.
- tmux presence: with tmux alive the recovery budget never clears a row, so only the absent case is modelled.

## W30 restart recovery notice (#7651 D19)

Baseline `68695a5794`. W30 separates a verified execution end, the notice reservation and its remote result, and O's commit of the answer. The same durable episode slot arbitrates direct sends and existing O notice intents. The direct path makes one fresh notice attempt and leaves its reservation in place after an uncertain response. An older row without a usable episode key can settle without a notice. An O body commit still requires its own delivery evidence.

| TLC 1.7.4 config | `NoLegacyBodyOnTui` | `RowClearedHasEvidence` | `W30NoticeAtMostOnce` | `W30NextInputRuns` |
|---|---|---|---|---|
| `WriterAdoptionW30Before` | RED, Legacy sends before adoption | GREEN | GREEN in the successful settle | RED, no transport confirmation can hold the row |
| `WriterAdoptionW30After` | GREEN | GREEN, verified end admits clear | GREEN across a second boot | GREEN with an unknown notice result |

`WriterAdoptionStage1` also passes. The model assumes definitive end evidence and fair local settlement, release of other custody, and queue reevaluation. The remote notice action has no fairness assumption. O publication is independent, even for an already adopted channel that also has a notice.

| Transition or entry point | Production coordinates and effects |
|---|---|
| `RecoveryBody` | `src/services/discord/recovery_engine/completion_delivery.rs:467,483–491` selects the body-free path for a known Claude/Codex TUI row and returns `NoticeOnly`. The inherited identity refusal and process-thread gates precede it. |
| `W30Notice`, `W30Reboot` | `src/services/discord/recovery_engine/restart_notice.rs:20–51` reserves the episode and schedules the existing one-shot notice transport. `src/services/tui_o/store/restart_notice.rs:87–116` shares the immutable reservation with `record`, including across boots. |
| `OPost` | `src/services/tui_o/writer/deliver.rs:488` publishes and commits O pieces under the writer ledger protocol. The W30 direct send invokes no body commit or anchor binding. |
| `W30Clear`, Herdr row end | `src/services/discord/recovery_engine/herdr_row_end/outcome.rs:80–86` selects W30 for a confirmed, unadopted TUI row with a mixed or unknown outcome and retains the neutral transport notice for other such rows. `src/services/discord/recovery_engine/herdr_row_end.rs:341` enters W30. The committed execution observation admits the guarded row clear at `:283–306` and the queue wake at `:311`. |
| `W30Clear`, changed routing | `src/services/discord/recovery_engine/routing_orphan.rs:164–175` passes the outcome to the shared restart disposition. |
| `W30Clear`, ownerless dead pane | `src/services/discord/recovery_engine/restore_inflight/kickoff_identity.rs:94–111` admits confirmed death and passes the outcome to the same disposition at `:129`. |
| `W30Clear`, missing pane on restore | `src/services/discord/recovery_engine/restore_inflight.rs:1598,1615` keeps the termination audit and passes the outcome to the same disposition. |
| `W30NextInput` | `src/services/discord/recovery_paths/shared.rs:165` admits the normal finish and clear. `src/services/discord/recovery_paths/restart.rs:112–129` wakes the queue after successful clear. `src/services/discord/queue_io/input_owner/closed.rs:42` schedules the reevaluation. |

The three shared recovery transport calls in `completion_delivery.rs` still cover non-target W30, W31 and W32. The new direct W30 notice uses a separate non-body census row. The nested recovery module stays in the existing `discord::recovery_engine` partition.

## Watcher streaming and terminal delivery

`W02Spec` checks that the watcher records streaming progress and suppresses Legacy TUI body previews even when current source proof is lost. Restart keeps queued input until the interruption receipt or the owner's answer permits row clearance and dispatch.

`D03Spec` checks terminal delivery independently. A pending TUI turn holds its body for adoption, and an O-owned turn delegates delivery and wakes the queue after the O receipt. Non-TUI turns retain the Legacy edit and fallback path. `WriterD03After.cfg` checks both paths, and `WriterD03Before.cfg` captures the forbidden TUI edit and fallback.

## Provider selection at boot (#8654)

`SwitchSpec` explores boots starting with AGY or Claude, up to three provider changes across restarts, and a peer channel that keeps its pane writer. A pane `init` and an AGY spool each carry an immutable byte token once written. An AGY selection with preserved pane state keeps its configured membership and has neither an effective pane writer nor a shadow target for that boot. A Claude boot can readopt its existing `init` or publish a first `init` alongside an AGY-only spool. The Rust adoption path holds unreadable, orphaned or era-only pane state.

The Rust AGY spool store was deleted in #8339. `SwitchRecordSpool` and `SwitchAgySpoolAllowsClaude` remain in the model without a Rust counterpart, and Rust now holds every channel that has a store directory but no `init`.

| Model transition | Rust entry points |
|---|---|
| `SwitchInit` | `BootChannels::validate` splits configured memberships in `src/services/tui_o/channel_policy.rs`. |
| `SwitchBoot` | `seeded_from_store` in `src/services/tui_o/channel_policy/children.rs` reads adoption and restores persisted children. `AgySelection::isolate_pane_stores` removes conflicts from both effective selections. `AlarmRouter::provider_conflict` adds the health reason and logs the store path. |
| `SwitchRecordSpool` | None since #8339. Nothing writes an AGY spool. |
| `SwitchCommit(ch)` | `activation::activate_with` uses the same `OStore::has_channel_dir` check as boot. `OStore::begin_era_as` publishes the first `init` and seals the era. |
| `SwitchReboot` | `src/bootstrap.rs` installs a fresh boot projection. `BootChannels::eq` compares configured membership during live reload. |

Herdr readiness reads the shared output gate in `src/services/herdr_launch.rs`. tmux reads the gate through `peek_o_owns_tui_output_for_channel_tmux`. Writer recovery in `src/services/tui_o/writer/host/recover.rs` excludes isolated channels from interrupted era repair. A persisted pane thread inherits the kind of its verified parent and stays held when that parent is isolated. AGY delivery recovery in `src/services/tui_o/writer/agy_delivery/boot_recovery.rs` selects a destination through `BootChannels::agy_target`, which refuses isolated destinations and requires an eligible direct channel or verified parent.

`WriterAdoptionProviderSwitch.cfg` checks boot progress, peer independence, pane readoption and first activation, shadow isolation, and preservation of the two stores.

## L1①c: 늦은 채택의 전사 경계

`LateFrontierSpec`은 정산된 EOF, 현재 바인딩 판, 게시 fence를 독립적으로 모델링한다.
전사가 닫히고 동일 바인딩을 pin하며 현재 전송 fence가 비면 채택한다.
채택은 pin한 EOF에서 시작하고 그 앞의 옛 본문을 게시하지 않는다. 새 바인딩이 pin과 commit 사이에 오면 다시 pin한다.
기존 Codex 보호된 새 prefix와 child delivery의 정확한 소스·fence 모델은 별도 계약으로 유지한다.

| TLC 설정 | 판정 |
|---|---|
| `WriterAdoptionLateFrontierBefore.cfg` | RED: `LateFrontierAdopts`. 폐기한 대기를 적용하면 세 현재 증거를 갖추어도 멈춘다. |
| `WriterAdoptionLateFrontierAfter.cfg` | GREEN: 현재 pin·fence, EOF 전 재게시 없음, 채택과 이후 게시 진행. |
| `WriterAdoptionLateFrontierStalePinMut.cfg` | RED: `LateFrontierExactPin`. 바인딩 교체 전 pin을 사용하면 실패한다. |

기존 Legacy cursor, frontier, tail, stall 및 옛 child 턴 전달 증명은 채택의 입력이 아니다.

| 전이 | 코드 입구와 증거 |
|---|---|
| 현재 전사 pin | `src/services/tui_o/writer/adoption.rs`의 `pin` (Claude), `codex_end` (Codex). 현재 닫힌 EOF와 파일 신원·길이·해시를 고정한다. |
| 같은 바인딩 및 fence 확인 | `src/services/tui_o/writer/host/first_init.rs`의 `prelaunch_once`, `src/services/tui_o/writer/late_adopt/codex/eof.rs`의 `take`. PG intake, 현역 custody, 전송 내역과 바인딩 재검사를 거쳐 init을 쓴다. |
| 현역 자식 PendingStart, Codex 첫 입장 | `src/services/discord/runtime_bootstrap/o_writer_host.rs`의 `local_custody`가 제공한 row의 경로·시작 위치를 `src/services/tui_o/writer/host/activation_io.rs`의 `owns_pending`으로 보호 전사와 대조한다. `src/services/tui_o/cutover/channel_gate.rs`의 동일 nonce 첫 입장 대기는 보존한다. |

## W04 완료 푸터 (#7651 D06)

완료 메시지의 저장된 provider, 출처의 binding, 본문 유무가 후속 편집을 결정한다.
교체 요청도 이전 메시지의 등록 정보를 본다. 모델은 기존 메시지 한 건의 W04 계획과
전송만 다룬다. 최초 완료 편집, 상태 표시 제거, 미완료 카드의 렌더링과 HTTP 실패는 모델 범위 밖이다.

```mermaid
stateDiagram-v2
    [*] --> Registered: 완료 푸터 등록
    Registered --> Requested: 갱신, 명시적 supersede 또는 후속 완료
    Requested --> Edited: 기존 편집 허용
    Requested --> Skipped: 확인된 Claude·Codex TUI 본문
```

아래 경로는 `src/services/discord/` 기준이다.

| 전이 | Watcher 진입점 | Bridge 진입점 | 공유 계획과 효과 |
|---|---|---|---|
| `FooterRegister` | [T3 이전 completion producer](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/completion_producer.rs#L100) → `single_message_footer (T3 이전),211` | `turn_bridge/completion_postlude.rs:145` → `turn_bridge/single_message_footer.rs:473,275` | `footer_view_reconciler/mod.rs:326,275`에서 출처를 전달하고 `footer_view_reconciler/registry.rs:156,211`에서 등록 |
| `FooterRequest` 갱신 | [T3 이전 loop poll prologue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/loop_poll_prologue.rs#L295) → `single_message_footer (T3 이전),248` | `turn_bridge/stream_tick.rs:385`, `turn_bridge/stream_loop/tool_arms/task_notification.rs:56` → `turn_bridge/single_message_footer.rs:310` | `footer_view_reconciler/mod.rs:459` → `footer_view_reconciler/registry.rs:322` |
| `FooterRequest` 명시적 supersede | [T3 이전 turn stream collector](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/turn_stream_collector.rs#L242) → [T3 이전 single message footer](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/single_message_footer.rs#L233) | `turn_bridge/mod.rs:509` → `turn_bridge/single_message_footer.rs:295` | `footer_view_reconciler/mod.rs:425` → `footer_view_reconciler/registry.rs:249,289` |
| `FooterRequest` 등록 교체 | 위 완료 등록 진입점 | 위 완료 등록 진입점 | `footer_view_reconciler/registry.rs:244`에서 이전 대상을 supersede 계획에 전달 |
| `FooterEdit` | `footer_view_reconciler/mod.rs:153` | `footer_view_reconciler/mod.rs:146` | `footer_view_reconciler/mod.rs:357,434,478`에서 PATCH, 갱신 결과는 같은 파일 `494`에서 기록 |
| `FooterSkip` | 위 세 요청에 공통 | 위 세 요청에 공통 | `footer_view_reconciler/registry.rs:28,352,598`에서 편집 계획 생략. `footer_view_reconciler/mod.rs:351,424,466`은 계획이 있을 때만 전송 |

TLC 1.7.4에서 `WriterAdoptionFooterBefore.cfg`는 등록 → 요청 → 본문 PATCH로
`NoLegacyBodyOnTui` 위반을 재현했다. `WriterAdoptionFooterAfter.cfg`는 같은 불변식,
`FooterOtherEditsKept`와 `FooterRequestDisposition`을 통과했다.

## D07 라이브 브리지 본문

`WriterAdoptionD07.cfg`는 실행 신원, 인수 상태, 응답 앵커 유무를 독립적으로 고른다. tick은 legacy 본문 송신과 기존 앵커의 상태 edit를 별도로 판정한다. 실행 중인 행이 인수 거절을 일으키면 Pending이 Released가 되고, 본문 게시 권한은 O로 넘어가지 않는다. O가 인수한 뒤 열린 턴은 O가 독립적으로 게시한다. 비TUI는 미리보기와 rollover 결과를 계속 탐색한다.

| 전이 | 실행 조건과 코드 좌표 |
|---|---|
| `D07Start`, `D07Activation` | `src/services/discord/runtime_bootstrap/o_writer_host.rs:359`의 실행 중인 row custody를 `src/services/tui_o/writer/activation.rs:225`에서 판정한다. `:253`에서 거절된 Pending을 Released로 바꾼다. |
| `D07Tick` · legacy TUI | `src/services/discord/inflight/host_locator.rs:143`에서 저장된 실행 신원 또는 검증된 복원 신원을 읽는다. `turn_bridge/stream_tick.rs:387`의 peek이 legacy를 반환해도 `:395`에서 본문 전송을 닫는다. 상태 edit는 `:400`의 별도 조건을 거친다. |
| `D07Tick` · O 소유 TUI | `turn_bridge/stream_tick.rs:396`에서 기존 O 소유 분기가 브리지 버퍼를 소비한다. `:411`의 footer 모드는 기존 상태 edit를 허용한다. |
| `D07OPost` | `src/services/tui_o/writer/deliver.rs:447`, `:585`에서 O가 본문을 게시한다. |
| `D07Tick` · 비TUI | `turn_bridge/stream_tick.rs:393`의 legacy 판정과 `:482`의 릴레이 억제 조건을 거쳐 기존 미리보기와 rollover로 진입한다. |

`src/services/discord/` 아래 D07 전송 진입점 전수표

| 진입점 | 호출 → Discord 경계 | legacy TUI | O 소유 TUI | 비TUI |
|---|---|---|---|---|
| 첫 응답 앵커 POST | `turn_bridge/stream_tick.rs:451` → `turn_bridge/current_message_anchor.rs:128` | 0 | 0 | 앵커가 없고 본문이 있을 때 |
| 미리보기 edit | `turn_bridge/stream_tick.rs:501` → `turn_bridge/stream_tick/output.rs:411` | 0 | 0 | 기존 권한·간격·claim |
| rollover freeze edit | `turn_bridge/stream_tick.rs:491` → `turn_bridge/stream_tick/output.rs:159` → `turn_bridge/stream_tick/rollover_guard.rs:33` | 0 | 0 | 기존 분할·출력 가드·claim |
| rollover 대체 edit | 같은 rollover 호출 → `turn_bridge/stream_tick/rollover_guard.rs`의 `guarded_bridge_rollover_edit` 차단 분기 | 0 | 0 | 출력 가드가 원문을 차단했을 때 |
| rollover 후속 앵커 POST | `turn_bridge/stream_tick/output.rs:191` | 0 | 0 | freeze 성공 및 권한 일치 |
| rollover 실패 복원 edit | `turn_bridge/stream_tick/output.rs:302` | 0 | 0 | 후속 POST 실패 및 권한·메시지 세대 일치 |
| 기존 앵커 상태 edit | `turn_bridge/stream_tick.rs:428` → `turn_bridge/stream_tick/o_panel.rs:64` | 앵커가 있고 기존 권한과 간격을 만족할 때 | 기존 footer 모드 | 해당 없음 |

별도 패널과 footer의 첫 응답 유예는 `turn_bridge/stream_tick.rs:347`의 기존 조건을 따른다. 상태-only edit에 쓰는 텍스트는 현재 chrome 정책의 처리 중 앵커다.

| TLC 설정 | 결과 |
|---|---|
| `WriterAdoptionD07.cfg` | 176개 상태에서 TUI 브리지 본문 0, 바인딩된 앵커의 상태 edit, 실행 중 인수 제약, O 게시 가능, 비TUI 미리보기 확인 |
| `WriterAdoptionD07Before.cfg` | 삭제 전 `f6ed5c5ae4`의 반례. legacy TUI 턴 시작 → tick이 본문 경로에 들어가 `D07NoTuiBridgeWrites` 위반 |
| `WriterAdoptionD07Reviewed.cfg` | 리뷰 대상 `1eba338262`의 반례. 바인딩된 legacy TUI 턴 시작 → 상태 edit 없이 tick을 끝내 `D07StatusAtBoundAnchor` 위반 |

## #8118 스레드 자식의 채택 대기

저장 세션의 transcript가 없고 `/clear` 뒤 다른 세션이 관측되는 경우를 모델링합니다. 소스 검증과 전달 펜스 준비는 독립적으로 진행합니다. 둘 다 끝나면 writer가 검증된 세션을 채택하고 그 본문을 게시해야 합니다.

| cfg | `ChildDeliveryHeldEventuallyReleased` | `ChildDeliveryEventuallyAnswered` | `ChildDeliveryVerifiedSource` |
|---|---|---|---|
| `WriterAdoptionChildDeliveryBefore.cfg` | RED | RED | 통과 |
| `WriterAdoptionChildDeliveryAfter.cfg` | GREEN | GREEN | 통과 |

아래 그림은 회전 결과와 실행 신원의 세부 변형을 접고 Discord에서 관찰되는 전이를 표시한다.

```mermaid
stateDiagram-v2
    state "TUI 인수 대기" as Pending
    state "legacy TUI 실행 중" as Legacy
    state "legacy TUI · 앵커 상태 갱신" as Chrome
    state "O 인수 완료" as Owned
    state "O 소유 턴 실행 중" as Running
    state "O 본문 게시 완료" as Posted
    state "비TUI 턴 실행 중" as Other
    state "비TUI 미리보기 게시" as Preview
    [*] --> Pending
    Pending --> Owned: 턴 시작 전에 O 인수
    Pending --> Legacy: legacy 턴 시작
    Legacy --> Legacy: 실행 중 인수 거절
    Legacy --> Chrome: tick이 기존 앵커 상태 갱신
    Owned --> Running: 턴 시작
    Running --> Posted: O 본문 게시
    [*] --> Other
    Other --> Preview: 브리지 미리보기
```

## 모든 TUI 채널의 O 소유 (#8705 o-all)

`AllOSpec`은 Claude·Codex의 빈 바인딩과 소스가 있는 바인딩을 각각 검사한다.
빈 바인딩은 첫 init 경계, 소스가 있으면 닫힌 전사의 정확한 EOF pin 경계로 진행한다.
지워진 Legacy 대기, 별도 새 세션 도착, 옛 턴 전달에는 공정성 가정이 없다.

| TLC 설정 | 판정 |
|---|---|
| `WriterAdoptionAllOBefore.cfg` | RED: 제거된 대기를 적용하면 `EventuallyOwned` 위반. |
| `WriterAdoptionAllOAfter.cfg` | GREEN: `AllOExactStart`, `EventuallyOwned`. |

L1①c 확인: TLC 1.7.4의 WriterAdoption, WriterThreadChildHeld, WriterThreadActive
관련 설정 61개에서 기대 일치 61개, 실행 오류 0개였다. 기준 코드의 대표 Before
설정 7개도 기대 위반과 일치했다. Rust 빌드·시험과 운영 실행 결과는 아니다.

<!-- doc-path-refs: removed src/services/tui_o/store/restart_notice.rs -->
