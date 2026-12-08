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

Terminal actions map to `terminal_outcome_delivery.rs:452-474`. The live bridge tick has its own D07 model below. Other actions map to restart recovery (`recovery_engine/completion_delivery.rs:117-151`), the watcher dispatch finalizer (`tmux_watcher.rs:2351-2392`), the takeovers (`late_adopt.rs:182-186`, `late_adopt/codex.rs:203-310`), the stale end-of-file handoff (`writer/deferred.rs:26-29`), refusal (`writer/host.rs:659-678`, `host/first_init.rs:79-80`, `writer/activation.rs:223-225`) and headless delivery (`turn_bridge/headless_delivery.rs:588-608`).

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

## D07 라이브 브리지 본문

`WriterAdoptionD07.cfg`는 본문이 있는 tick 한 번을 앵커 유무와 함께 탐색한다. O 인수와 게시를 독립된 전이로 두고, 비TUI에서는 짧은 미리보기, rollover 성공, 새 앵커 POST 실패, 출력 가드의 대체 편집을 탐색한다. 모델은 live tick의 게시와 확인에 한정된다. 입력·재시작·종료 영수증은 기존 WriterAdoption 명세의 범위다.

| 전이 | 실행 조건과 코드 좌표 |
|---|---|
| `D07Tick` · 인수 대기 TUI | `src/services/discord/inflight/model.rs:185`의 실행 신원을 `inflight/host_locator.rs:143`에서 판정한다. `turn_bridge/stream_tick.rs:390`의 peek은 인수를 해제하지 않는다. `:395`의 live body 판정이 아래 모든 진입점을 닫고 브리지 전달 오프셋을 진행시키지 않는다. |
| `D07Tick` · O 소유 TUI | 같은 live body 판정으로 브리지 본문 게시가 0이다. `turn_bridge/stream_tick.rs:398`의 기존 O 소유 분기가 브리지 버퍼를 소비한다. `:419`의 O 상태 패널은 별도 편집이다. |
| `D07Adopt`, `D07OPost` | `src/services/tui_o/writer/activation.rs:225`의 인수와 `writer/deliver.rs:447`, `:585`의 본문 게시가 live tick과 독립적으로 진행된다. |
| `D07Tick` · 비TUI | `turn_bridge/stream_tick.rs:395`에서 기존 peek이 Legacy이고 process thread가 아닐 때 진입한다. `:425`의 앵커 조건과 `:473`의 watcher·standby 억제 조건을 거친다. |

`src/services/discord/` 아래 D07 전송 진입점 전수표

| 진입점 | 호출 → Discord 경계 | 인수 대기 TUI | O 소유 TUI | 비TUI |
|---|---|---|---|---|
| 첫 응답 앵커 POST | `turn_bridge/stream_tick.rs:442` → `turn_bridge/current_message_anchor.rs:128` | 0 | 0 | 앵커가 없고 본문이 있을 때 |
| 미리보기 edit | `turn_bridge/stream_tick.rs:492` → `turn_bridge/stream_tick/output.rs:411` | 0 | 0 | 기존 edit 권한·간격·claim |
| rollover freeze edit | `turn_bridge/stream_tick.rs:482` → `turn_bridge/stream_tick/output.rs:159` → `turn_bridge/stream_tick/rollover_guard.rs:33` | 0 | 0 | 기존 분할·출력 가드·claim |
| rollover 대체 edit | 동일 rollover 호출 → `turn_bridge/stream_tick/rollover_guard.rs:76` | 0 | 0 | 출력 가드가 원문을 차단했을 때 |
| rollover 후속 앵커 POST | `turn_bridge/stream_tick/output.rs:191` | 0 | 0 | freeze 성공 및 권한 일치 |
| rollover 실패 복원 edit | `turn_bridge/stream_tick/output.rs:302` | 0 | 0 | 후속 POST 실패 및 권한·메시지 세대 일치 |

상태 패널과 footer는 `turn_bridge/stream_tick.rs:370`, `:384`, `:419`에서 기존 렌더러를 호출한다. 브리지 본문을 보내지 않는 TUI tick은 첫 본문과의 전송 경쟁을 이유로 상태 갱신을 미루지 않는다.

TLC는 22개 상태에서 `D07NoTuiBridgeWrites`, `D07OCanPost`, `D07NonTuiStillStreams`를 확인했다. 아래 차트는 같은 상태로 돌아오는 전이와 비TUI의 네 가지 미리보기 결과를 합쳐 표시한다.

```mermaid
stateDiagram-v2
    state "인수 대기 · 본문 도착" as Pending
    state "인수 대기 · 브리지 게시 0" as PendingTick
    state "O 소유 · 본문 도착" as Owned
    state "O 소유 · 브리지 게시 0" as OwnedTick
    state "O 게시 완료 · tick 대기" as Posted
    state "O 게시 완료 · 브리지 게시 0" as PostedTick
    state "비TUI · 본문 도착" as NonTui
    state "비TUI · 브리지 미리보기" as Preview
    [*] --> Pending
    [*] --> Owned
    [*] --> NonTui
    Pending --> Owned: O 인수 완료
    Pending --> PendingTick: 브리지 tick
    PendingTick --> OwnedTick: O 인수 완료
    Owned --> OwnedTick: 브리지 tick
    Owned --> Posted: O 본문 게시
    OwnedTick --> PostedTick: O 본문 게시
    Posted --> PostedTick: 브리지 tick
    NonTui --> Preview: 브리지 tick
```
