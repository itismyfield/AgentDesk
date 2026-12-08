# Writer adoption and the TUI Legacy body (#7651 stage 1)

Code baseline: `13f9acdd9a0f5e3aa500d20cd1b9a31a91e7ced4`; line numbers below are at this change's head, which moves `channel_policy.rs`, `channel_policy/adoption.rs` and `cutover/channel_gate.rs`. The stage-1 behavior is plan r2 with its r2.1 corrections (lane `report-p1-2.md`); `Fix = "gateOnly"` is that plan without the warm takeover from the Legacy delivery frontier.

One TUI-bound channel carries one turn; one non-TUI channel in the same config carries a headless turn. The model checks who posts the TUI turn's body, when its row and the watcher dispatch may be settled, and whether a held turn is eventually answered.

## Values and where they come from

| Variable | Values | Code |
|---|---|---|
| `sel` | default, explicitOff, listExcl, lateOff, defaultOff | `shadow/tap.rs:61-67`, `channel_policy.rs:73-134` (implicit default off when no cluster ids or a binding is rejected) |
| `site` | home, foreign | `channel_policy/adoption.rs:384-390`; off the home `seeded` makes no candidate (`channel_policy.rs:316-324`) |
| `root` | runtime root present or not | `channel_policy/adoption.rs:419-421` reads every channel as `Held` without a root |
| `exec` | none, permit, unverifiedHeld | `channel_policy.rs:446-513`, `ownership/execution.rs:72-78`, gate `cutover/channel_gate.rs:461-471` |
| `bound` | none, fresh, withOutput | `writer/late_adopt/codex.rs:205-207` (no new bind, Retry), `late_adopt/codex/prefix.rs:205-213` with `codex.rs:229-230` (bound rollout already has output, Skip) |
| `store` | none, init, damaged | `channel_policy/adoption.rs:414-439` |
| `adopt` | None, Pending, Deferred, Committed, Held, Released, Refused | `channel_policy/adoption.rs:16-28`; `Refused` is the stage-1 refusal (plan r2 G5) |
| custody | another turn's row, pending start or open intake; the held turn's own row | `runtime_bootstrap/o_writer_host.rs:306-339`, `writer/deferred.rs:89-92`; the kinds block alike, so the model keeps whose custody it is |
| `attempts` | 0..3, tmux absent | `discord/inflight.rs:349-352`, `recovery_paths/shared.rs:156-171` |

Actions map to the bridge tick and terminal (`turn_bridge/stream_tick.rs:389-397`, `terminal_outcome_delivery.rs:440-453`), restart recovery (`recovery_engine/completion_delivery.rs:117-151`), the watcher dispatch finalizer (`tmux_watcher.rs:2351-2392`), the takeovers (`late_adopt.rs:182-186`, `late_adopt/codex.rs:203-310`), the stale end-of-file handoff (`writer/deferred.rs:26-29`), refusal (`writer/host.rs:659-678`, `host/first_init.rs:79-80`, `writer/activation.rs:223-225`) and headless delivery (`turn_bridge/headless_delivery.rs:588-608`).

A restart keeps the turn: a running turn's bridge is restored and judges again (`restore_inflight.rs:2378`); a held row waits for the once-per-boot recovery.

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

## Left out, and how it relates

- Codex turn-mode confirmation (`cutover.rs:81-91`) waits for input after a commit; it does not change adoption.
- Herdr row-end and restart notices are not bodies; a held row is kept as on the restart path.
- Watcher streaming (W02) uses the same gate; only the terminal and dispatch are modelled.
- The output lock and delivery lease (`terminal_outcome_delivery.rs:735-757`) prevent duplicates; a held body takes no lease.
- Turn presence keeps a held turn Busy; that is `turn-presence`'s `EventuallyStableBusy`.
- Census instrumentation (denominators, end evidence) is an observation contract checked by Rust tests.
- tmux presence: with tmux alive the recovery budget never clears a row, so only the absent case is modelled.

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
