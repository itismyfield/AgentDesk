# Writer adoption and the TUI Legacy body (#7651 stage 1)

Code baseline: `13f9acdd9a0f5e3aa500d20cd1b9a31a91e7ced4`; line numbers below are at this change's head, which moves `channel_policy.rs`, `channel_policy/adoption.rs` and `cutover/channel_gate.rs`. The stage-1 behavior is plan r2 with its r2.1 corrections (lane `report-p1-2.md`); `Fix = "gateOnly"` is that plan without the warm takeover from the Legacy delivery frontier.

One TUI-bound channel carries one turn; one non-TUI channel in the same config carries a headless turn. The model checks who posts the TUI turn's body, when its row and the watcher dispatch may be settled, and whether a held turn is eventually answered.

## Values and where they come from

| Variable | Values | Code |
|---|---|---|
| `sel` | default, explicitOff, listExcl, lateOff, defaultOff | [`shadow::tap` L61–67 (historical)](https://github.com/itismyfield/AgentDesk/blob/42cb82753ca7cc413678e835f4be6378fee866cc/src/services/tui_o/shadow/tap.rs#L61-L67), `channel_policy.rs:73-134` (implicit default off when no cluster ids or a binding is rejected) |
| `site` | home, foreign | [`channel_policy::adoption` L384–390 (historical)](https://github.com/itismyfield/AgentDesk/blob/42cb82753ca7cc413678e835f4be6378fee866cc/src/services/tui_o/channel_policy/adoption.rs#L384-L390); off the home `seeded` makes no candidate (`channel_policy.rs:316-324`) |
| `root` | runtime root present or not | [`channel_policy::adoption` L419–421 (historical)](https://github.com/itismyfield/AgentDesk/blob/42cb82753ca7cc413678e835f4be6378fee866cc/src/services/tui_o/channel_policy/adoption.rs#L419-L421) reads every channel as `Held` without a root |
| `exec` | none, permit, unverifiedHeld | `channel_policy.rs:446-513`, `ownership/execution.rs:72-78`, gate `cutover/channel_gate.rs:461-471` |
| `bound` | none, fresh, withOutput | [`late_adopt::codex` L205–207 (historical)](https://github.com/itismyfield/AgentDesk/blob/42cb82753ca7cc413678e835f4be6378fee866cc/src/services/tui_o/writer/late_adopt/codex.rs#L205-L207) (no new bind, Retry), [`codex::prefix` L205–213 (historical)](https://github.com/itismyfield/AgentDesk/blob/42cb82753ca7cc413678e835f4be6378fee866cc/src/services/tui_o/writer/late_adopt/codex/prefix.rs#L205-L213) with `codex.rs:229-230` (bound rollout already has output, Skip) |
| `store` | none, init, damaged | [`channel_policy::adoption` L414–439 (historical)](https://github.com/itismyfield/AgentDesk/blob/42cb82753ca7cc413678e835f4be6378fee866cc/src/services/tui_o/channel_policy/adoption.rs#L414-L439) |
| `adopt` | None, Pending, Deferred, Committed, Held, Released, Refused | `channel_policy/adoption.rs:16-28`; `Refused` is the stage-1 refusal (plan r2 G5) |
| custody | another turn's row, pending start or open intake; the held turn's own row | `runtime_bootstrap/o_writer_host.rs:306-339`, [`writer::deferred` L89–92 (historical)](https://github.com/itismyfield/AgentDesk/blob/42cb82753ca7cc413678e835f4be6378fee866cc/src/services/tui_o/writer/deferred.rs#L89-L92); the kinds block alike, so the model keeps whose custody it is |
| `attempts` | 0..3, tmux absent | `discord/inflight.rs:349-352`, `recovery_paths/shared.rs:156-171` |

Terminal actions map to `terminal_outcome_delivery.rs:452-474`. The live bridge tick has its own D07 model below. Other actions map to restart recovery (`recovery_engine/completion_delivery.rs:117-151`), the watcher dispatch finalizer (`tmux_watcher.rs:2351-2392`), the takeovers ([`writer::late_adopt` L182–186 (historical)](https://github.com/itismyfield/AgentDesk/blob/1eba338262bbd990fedf70d5ba0295e10480adb1/src/services/tui_o/writer/late_adopt.rs#L182-L186), [`late_adopt::codex` L203–310 (historical)](https://github.com/itismyfield/AgentDesk/blob/1eba338262bbd990fedf70d5ba0295e10480adb1/src/services/tui_o/writer/late_adopt/codex.rs#L203-L310)), the stale end-of-file handoff ([`writer::deferred` L26–29 (historical)](https://github.com/itismyfield/AgentDesk/blob/1eba338262bbd990fedf70d5ba0295e10480adb1/src/services/tui_o/writer/deferred.rs#L26-L29)), refusal (`writer/host.rs:659-678`, `host/first_init.rs:79-80`, `writer/activation.rs:223-225`) and headless delivery (`turn_bridge/headless_delivery.rs:588-608`).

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

Main's violations are code paths on the baseline. Legacy posts the Deferred turn (the 11-08 trace: Deferred seed, a bound rollout with output skipped, warm input, Legacy W14/W10). Without a runtime root, or with an execution view and no store, the gate answers owned (`adoption.rs:419-421`, `channel_gate.rs:461-471`), so the bridge commits and the watcher settles with nothing posted. GateOnly holds the body but the warm channel never commits, or commits at end of file and skips the held turn.

## W33 stale-leak watchdog without a Legacy body (#7651 D20)

`RecoveryBody` takes only an `owned` answer; a `legacy` one posts nothing. The nine stage-1 configs keep their `expected.tsv` rows.

| Transition or entry | Code |
|---|---|
| `RecoveryBody` owned / typed TUI / settle | `health/recovery.rs:452` peek and `:613` claim; `:460` → `recovery/leak_recovery_ledger.rs` `leak_recovery_tui_resend_cut` returns before any Discord call; a fully confirmed ledger settles at `health/recovery.rs:836` |
| `HeadlessTerminal` | non-TUI or untyped rows keep the W33 EDIT `:634` and POST `:666` |
| Watchdog, wake | `runtime_bootstrap/framework_setup.rs:166` → `recovery/stall_watchdog_task.rs:12` → `recovery/watchdog_pass.rs` (`run_stall_watchdog_pass`); woken by `stream_loop/provider_recovery.rs:85`, `message_handler/foreign_row.rs:93` |
| Boot, manual | restart-mode and rebind-origin rows return at `health/recovery.rs:396`; W33 has no manual caller |

## D02 ordinary Codex idle scan

`WriterAdoptionD02Before.cfg` reaches Legacy publication and two publishers for the same input, breaking `NoLegacyBodyOnTui` and `AnswerAtMostOnce`. `WriterAdoptionD02After.cfg` disables that one action and passes both invariants. In both configurations TLC checks `D02OBodyOnce` and `D02FollowupProgress` with two successive prompts and an independently available O writer.

Paths below are relative to `src/services/` unless prefixed with `scripts/`. The periodic loop still recovers ownerless external input when an inflight row qualifies. Main removed the pinned terminal recovery call from this loop in `028fac78af`.

| Transition / entry | Code and authority |
|---|---|
| `D02Init`, idle loop entry | `discord/tui_prompt_relay.rs:253` starts the Codex loop. `discord/tui_prompt_relay/codex_idle_rollout.rs:76` resolves sources, `:110` takes the recovery registration, and `:115` checks inflight. The recovery registration is distinct from the I9 delivery lease and the I21 mailbox active-turn lease. |
| `D02Observe` | `discord/tui_prompt_relay/codex_idle_rollout.rs:321` captures source authority and `:441` rechecks it before `:466` observes the native prompt. `tui_prompt_dedupe/hosted_source/observation.rs:63` applies record admission and publishes the existing observation. |
| `D02LegacyBody`, baseline only | At `68695a5794`, `discord/tui_prompt_relay/codex_idle_rollout.rs:500` selected a tail owner, `:584` started the ordinary tail, and `:763` entered the shared bridge. |
| `D02Followup` | `discord/tui_prompt_relay/codex_idle_rollout.rs:482` advances past the prompt. `:363` and `:405` advance the read checkpoint over intervening records. `discord/tui_prompt_relay/rehydration/codex_marker.rs:347` labels an exact already-confirmed span from receipt evidence. Read checkpoints and unknown spans do not move the committed delivery frontier (I12). |
| `D02OPost` | `tui_o/writer/actor.rs:459` drives owed work. `tui_o/writer/deliver.rs:523` acquires a lease before posting through `discord/outbound/o_writer_io.rs:158`. The production lease adapter uses the shared cell at `discord/outbound/o_writer_io.rs:393`. |
| Ownerless inflight recovery | `discord/tui_prompt_relay/codex_idle_rollout.rs:119` identifies the row, `:211` saves its restamp under the identity guard, and `:261` starts the shared reader. Its bridge at `:644` adopts mailbox custody through `discord/tui_prompt_relay/synthetic_start/bridge_handoff.rs:196`. Terminal delivery uses `discord/turn_bridge/terminal_outcome_delivery.rs:774` and `:848` for the lease and commit. The reader advances its final offset at `:663` after the commit check in `discord/tui_prompt_relay/claude_idle_bridge.rs:462`. |
| Source and watcher discovery, handoff | `discord/tui_prompt_relay/source_tick.rs:149` runs row-end and `:165` / `:170` rediscover bindings and retry watcher reattachment. `discord/tui_prompt_relay/codex_idle_rollout.rs:308` replays restored handoff inputs. The observer has its own entry at `discord/tui_prompt_relay.rs:278`. |

The census and probe inventory list the ownerless inflight tail as the loop's sole body producer. The census also checks for a reintroduced pinned terminal recovery call. The shared W23/W10 bridge and W30/W31 recovery transport counts stay the same. `scripts/crate_split/partition.json` and `scripts/crate_split/tests/test_vistool.py` agree on KRX 85, KE 82, DL 108 and ROOT 59. No module group moved.

The rollout-first subcase of `codex_direct_answer_reaches_discord_once_beside_a_relay_jsonl_watcher` expected the retired scan to select an owner and wait for a claim. `codex_idle_scan_does_not_start_a_legacy_body_tail` now covers the ordinary scan with no inflight row, records the HTTP boundary and drives the O writer separately on the same capture. The original test still exercises the existing ownerless recovery orders, mailbox release and watcher rebind.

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

| Model transition | Rust entry points |
|---|---|
| `SwitchInit` | `BootChannels::validate` splits configured memberships in `src/services/tui_o/channel_policy.rs`. |
| `SwitchBoot` | `seeded_from_store` in `src/services/tui_o/channel_policy/children.rs` reads adoption and restores persisted children. `AgySelection::isolate_pane_stores` removes conflicts from both effective selections. `AlarmRouter::provider_conflict` adds the health reason and logs the store path. |
| `SwitchRecordSpool` | `AgySpool::reserve` and `AgySpool::commit` in `src/services/tui_o/store/agy_spool.rs` publish the AGY prefix and checkpoint. |
| `SwitchCommit(ch)` | `activation::activate_with` uses the same `OStore::has_pane_artifacts` check as boot. `OStore::begin_era_as` publishes the first `init` and seals the era. |
| `SwitchReboot` | `src/bootstrap.rs` installs a fresh boot projection. `BootChannels::eq` compares configured membership during live reload. |

Herdr readiness reads the shared output gate in `src/services/herdr_launch.rs`. tmux reads the gate through `peek_o_owns_tui_output_for_channel_tmux`. Writer recovery in `src/services/tui_o/writer/host/recover.rs` excludes isolated channels from interrupted era repair. A persisted pane thread inherits the kind of its verified parent and stays held when that parent is isolated. AGY recovery in `src/services/discord/runtime_bootstrap/queued_recovery/agy_shadow.rs` skips isolated destinations during discovery, and `BootChannels::agy_target` requires an eligible direct channel or verified parent before replay.

`WriterAdoptionProviderSwitch.cfg` checks boot progress, peer independence, pane readoption and first activation, shadow isolation, and preservation of the two stores.

## 상태 차트

지연 채택 대기 상태에서 바인딩과 transcript EOF가 안정됐고 활성 응답의 소유권이 없다고 가정한다. 모델은 Discord에 실제 게시된 턴과 Legacy가 기억하는 frontier를 독립적으로 기록한다. frontier가 EOF와 같으면 기존 경로로 채택한다. 불일치하면 현재 EOF를 시작점으로 채택한다. 이전 미전달분은 건너뛸 수 있다.

| TLC 1.7.4 설정 | `LateFrontierAdopts` | `LateFrontierNoRepost` |
|---|---|---|
| `WriterAdoptionLateFrontierBefore.cfg` | RED. frontier 0, EOF 2에서 대기 상태가 지속된다. | 통과 |
| `WriterAdoptionLateFrontierAfter.cfg` | GREEN. frontier 0과 EOF 모두에서 결국 채택한다. | 통과 |

두 cfg만 선택한 `scripts/ci/statecharts_tlc.py` 결과는 `STEP_RC=0`이다.

[`outbound::o_writer_legacy` L71 (historical)](https://github.com/itismyfield/AgentDesk/blob/ff148384908ac39256ad26864c89b3cf5172756f/src/services/discord/outbound/o_writer_legacy.rs#L71)은 메모리 오프셋과 영속 전달 기록을 합친 값을 `Some`으로 반환한다. `delivery_record/frontier.rs:50–84,210–225`에서 기록이 없거나 세대·EOF 검증을 통과하지 못하면 메모리 값만 남는다. 재시작 뒤 확인된 새 전달이 없으면 이 값은 0이다.

| 규칙 또는 진입점 | 코드 확인 |
|---|---|
| 지연 채택의 EOF 초기화 | [`writer::deferred` L340–366 (historical)](https://github.com/itismyfield/AgentDesk/blob/43eb66c0ba459bdc10d2816a95a83e9b2a0a540a/src/services/tui_o/writer/deferred.rs#L340-L366)에서 안정된 소스를 대상으로 pin한다. [`writer::adoption` L622–635 (historical)](https://github.com/itismyfield/AgentDesk/blob/43eb66c0ba459bdc10d2816a95a83e9b2a0a540a/src/services/tui_o/writer/adoption.rs#L622-L635)에서 frontier를 한 번 읽어 불일치를 판정하고, `At::Cleared`와 같은 분기로 EOF까지의 prefix를 고정한다. |
| 게시 직전 재검사 | [`writer::adoption` L795–824 (historical)](https://github.com/itismyfield/AgentDesk/blob/43eb66c0ba459bdc10d2816a95a83e9b2a0a540a/src/services/tui_o/writer/adoption.rs#L795-L824)에서 바인딩, 파일 버전, 커서, Legacy tail을 다시 검사한다. EOF 초기화에서는 frontier를 다시 읽지 않는다. EOF가 일치한 pin은 기존 frontier 재검사를 거친다. |
| 채택 후 게시 및 로그 | [`writer::adoption` L336–343 (historical)](https://github.com/itismyfield/AgentDesk/blob/d845b4d7c58b82d3838360ee2ea20d6cde273156/src/services/tui_o/writer/adoption.rs#L336-L343)에서 고정한 EOF가 O의 전달 시작점이 된다. 일반 지연 채택과 Herdr prelaunch는 커밋 뒤 `Snapshot::log_skipped`로 건너뛴 범위를 한 번 기록한다. 이후 턴은 같은 provider 세션의 EOF 뒤에서 읽으므로 provider 종료가 필요 없다. |
| Herdr prelaunch | [`host::first_init` L369–431 (historical)](https://github.com/itismyfield/AgentDesk/blob/d845b4d7c58b82d3838360ee2ea20d6cde273156/src/services/tui_o/writer/host/first_init.rs#L369-L431)은 같은 EOF 초기화 pin을 사용한다. 기존 intake fence와 로컬 custody 검사, 바인딩 재검사를 통과한 뒤 init을 커밋한다. |
| 스레드 실행 경계 | [`late_adopt::child_run` L193–202 (historical)](https://github.com/itismyfield/AgentDesk/blob/d845b4d7c58b82d3838360ee2ea20d6cde273156/src/services/tui_o/writer/late_adopt/child_run.rs#L193-L202)는 실제 전달 완료가 확인된 settled pin을 사용한다. [`writer::deferred` L711–729 (historical)](https://github.com/itismyfield/AgentDesk/blob/d845b4d7c58b82d3838360ee2ea20d6cde273156/src/services/tui_o/writer/deferred.rs#L711-L729)는 초기화 pin을 전달 완료의 증거로 샘플링하지 않는다. |

수정 전 `late_adopt_zero_frontier_starts_at_eof_without_reposting`은 `Deferred`에 머물러 실패했다. 1건 실행, 0건 통과, 종료 101.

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
| `FooterRegister` | `tmux_watcher/completion_producer.rs:100` → `tmux_watcher/single_message_footer.rs:329,211` | `turn_bridge/completion_postlude.rs:145` → `turn_bridge/single_message_footer.rs:473,275` | `footer_view_reconciler/mod.rs:326,275`에서 출처를 전달하고 `footer_view_reconciler/registry.rs:156,211`에서 등록 |
| `FooterRequest` 갱신 | `tmux_watcher/loop_poll_prologue.rs:295` → `tmux_watcher/single_message_footer.rs:163,248` | `turn_bridge/stream_tick.rs:385`, `turn_bridge/stream_loop/tool_arms/task_notification.rs:56` → `turn_bridge/single_message_footer.rs:310` | `footer_view_reconciler/mod.rs:459` → `footer_view_reconciler/registry.rs:322` |
| `FooterRequest` 명시적 supersede | `tmux_watcher/turn_stream_collector.rs:242` → `tmux_watcher/single_message_footer.rs:233` | `turn_bridge/mod.rs:509` → `turn_bridge/single_message_footer.rs:295` | `footer_view_reconciler/mod.rs:425` → `footer_view_reconciler/registry.rs:249,289` |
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
| rollover 대체 edit | 같은 rollover 호출 → `turn_bridge/stream_tick/rollover_guard.rs:76` | 0 | 0 | 출력 가드가 원문을 차단했을 때 |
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

코드 기준 `7967de1fd2`. `AllOSpec`은 늦은 예약 하나를 provider(claude·codex), 바인딩 기록(없음·소스 있음), Legacy 유휴 여부로 나눈다.
Legacy 전달(`AllOLegacyDelivers`)과 새 세션(`AllONewSession`)에는 공정성을 두지 않는다. 운영의 쉬는 채널은 둘 다 일어나지 않을 수 있다.

| cfg | 대상 | `EventuallyOwned` | `AllOLossOnlyAfterStall` |
|---|---|---|---|
| `WriterAdoptionAllOBefore.cfg` | 늦은 예약은 stall EOF 인계를 건너뜀([`writer::deferred` L408 (historical)](https://github.com/itismyfield/AgentDesk/blob/7967de1fd28400c57eb5c3c86c1b1647ea1ca79b/src/services/tui_o/writer/deferred.rs#L408)), 바인딩이 없으면 새 세션만 기다림 | RED: Claude·소스 있음·Legacy 바쁨에서 stall 뒤에도 Deferred | 유지 |
| `WriterAdoptionAllOAfter.cfg` | 늦은 예약도 stall 뒤 EOF 인계(Claude는 LateClearing 핀, Codex는 변하지 않은 rollout의 끝), 바인딩이 없으면 바로 init | GREEN | 유지: 미전달분은 stall 뒤 EOF 인계에서만 버린다 |

코드 대응: [`writer::deferred` (historical)](https://github.com/itismyfield/AgentDesk/blob/1ec940931ea37731d8dec605348c0fa899176f3f/src/services/tui_o/writer/deferred.rs) EOF 인계와 `pin_late`, [`writer::late_adopt` (historical)](https://github.com/itismyfield/AgentDesk/blob/1ec940931ea37731d8dec605348c0fa899176f3f/src/services/tui_o/writer/late_adopt.rs) `unbound`, `host/first_init.rs` `prelaunch_once`, [`codex::eof` (historical)](https://github.com/itismyfield/AgentDesk/blob/1ec940931ea37731d8dec605348c0fa899176f3f/src/services/tui_o/writer/late_adopt/codex/eof.rs).

## #8705 INF M3: 현행 실행 경계

이 문서 앞부분과 기존 TLC 설정의 Deferred·frontier 인수 경로는 전환 당시의 기록이다. 이 변경 뒤에는 선택된 Claude/Codex TUI에 배포 후 구 응답 게시 경로가 없다.

| 상황 | 현행 진입점과 결과 |
|---|---|
| 새 TUI 채널, 이전 전달 의무 없음 | [first_init.rs](../../../src/services/tui_o/writer/host/first_init.rs)의 `start`. PG 입력 펜스를 유지한 채 같은 gateway epoch에서 `init`을 기록한 뒤에만 writer가 입력과 출력을 받는다. |
| 초기화 전 증거 부족, 이전 전사가 비어 있지 않음 | 같은 초기화 경로가 보류한다. [channel_gate.rs](../../../src/services/tui_o/cutover/channel_gate.rs)의 `decide_with_snapshot`가 Legacy 게시를 허용하지 않는다. |
| 재시작, 이미 커밋된 store | [recover.rs](../../../src/services/tui_o/writer/host/recover.rs)의 `recover_boot`. 기존 cursor와 writer 원본을 읽고 다시 초기화하지 않는다. |
| 커밋된 TUI의 정체·종결 | [watchdog_pass.rs](../../../src/services/discord/health/recovery/watchdog_pass.rs)가 O의 ledger와 계정·실행 증거를 사용한다. 기대한 Herdr 실행을 읽지 못한 사실은 실행이 끝났다는 증거가 아니다. |
| 기존 routine process 결과, AGY, 기타 비 TUI | 검증된 routine child의 process transport 및 비 TUI 복구를 유지한다. TUI writer의 채택 상태나 전사 체크포인트를 이 경로의 전달 증거로 사용하지 않는다. |

배포 전에는 현재 실제 Deferred인 채널만 기존 운영 절차로 초기화하고, 각 채널의 O store가 실제로 `Committed`됐는지 확인한다. 단순 `clear` 성공은 충분하지 않다. 정상 채널과 기존 커밋 store는 초기화하지 않는다. 명시적으로 남은 폐기 설정 `tui_o.writer.late_adopt`가 있다면 배포 전 제거한다. reader의 설정 검증은 느슨하게 만들지 않는다.
