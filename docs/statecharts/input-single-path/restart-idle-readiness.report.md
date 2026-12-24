# Daemon restart over an idle herdr Claude pane (#8161, 3rd leg)
<!-- doc-path-refs: removed src/services/discord/recovery_engine/herdr_row_end.rs -->

Base: `land/batch-1115c` 9b42e53297. Model: `ClaudeReadiness.tla` through `InputPath.tla` (`ReadinessSpec`), N = 2.
Design: [restart-idle-readiness.design.md](restart-idle-readiness.design.md). View: [restart-idle-readiness.view.mjs](restart-idle-readiness.view.mjs).

## #8081 적용 기준 (2026-12-24)

재시작 뒤의 준비 판정은 화면을 읽지 않는다. 화면 확인 `restored_screen_idle`과 행 끝 정산 `herdr_row_end.rs`는 이보다 먼저 코드에서 없어졌고, 이번에 모델에 남아 있던 갈래(`ScreenIdle`, `RowEnd`, `PersonLateSubmit`)와 그 설정 세 개(`…RestartLateBlind`, `…RestartRunningAfter`, `…RestartRunningIgnoreScreen`)를 지웠다. 아래 표는 구현 당시의 결과이며, 지운 행은 [이전 보고서](https://github.com/itismyfield/AgentDesk/blob/830c044c58fca0d95947d68dc61ed277869d5f74/docs/statecharts/input-single-path/restart-idle-readiness.report.md)에 있다.

지금 남은 경계: 재시작한 뒤 사람이 pane에서 직접 보낸 Enter는 대화 기록에 적히기 전까지 AgentDesk가 모른다. 그 사이에 넣은 글은 그 턴으로 들어가고 Claude가 대기열에 넣는다. 사라지지 않는 것을 Claude Code 2.1.357에서 쟀다.

## What the model adds

| Element | Meaning | Code it stands for |
|---|---|---|
| `Restart` in `ready-restart-*` modes | the ledger empties; the first look sets the restart floor (`restored = "floor"`) | `readiness/mod.rs:136-142`, `:517-520` |
| `oldIncarnation` | the pane's incarnation was launched before this daemon run; a handoff mode's restart makes a new one (`Booting`, `needsStart`) | T4: `execution_context.created_at < STARTED` |
| `PreRestartSend`, `lag = "transcript"`, `inflight` | keys reached the provider before the restart; the transcript does not show the turn yet; the durable in-flight record survives | herdr hold `claude/herdr_turn.rs:575`/`:264`, V2 `head_injection`, `provider_dispatch/owner_input.rs:207` |
| `WatchHeld` (restart-draft modes) | the held-front watch wakes a front held by a person's draft once the draft clears, on restored evidence + screen; `HumanClears` and `Observe` alone never wake it | `herdr_turn/first_input.rs:153-171` |
| `Unproven` | what `Watched::unproven` reads: not Booting, shared Idle, current source, no continuation/compact fence, no current evidence; never the screen, the restored proof or the provider phase | `readiness/mod.rs` `Watched::unproven` |
| Retained input notice | an expired unproven original owes one persistent resend notice; replay keeps its outbox identity | `src/services/turn_orchestrator/queued_head/v2/retained.rs:185`, `src/services/discord/router/message_handler/provider_dispatch/owner_input.rs:308`, `src/services/discord/queue_io/input_owner/notice.rs:68`, `src/services/discord/queue_io/retained_notice.rs:39` |
| `LateRecord` | the provider writes the late turn's first record | transcript |
| `LostStart` | the new incarnation idles but its SessionStart never reached this run | lost hook |
| `RestoredEvidence` | the fixed path: restart floor + hard terminal + current Idle observation + no continuation/compact + no durable in-flight + old incarnation | `observe_restored` (`readiness/mod.rs:98`) |
| `Arrived` | inputs arrive only after the restart; a restored in-flight turn owns the channel | incident timing; D3 |
| `RestartIdleEventuallyReceives` | an idle pane that outlived the restart, with an empty composer and nothing unsettled, eventually takes an input | new liveness rule |

## Results

Implementation leg (this model revision): every restart config run directly with the statechart skill
(`sc-out/impl3`), then the CI selection (see the implementation report for its line).

| Config | Mode | Design leg | Implementation leg | Expected |
|---|---|---|---|---|
| `InputPathReadyRestartIdleBefore.cfg` | current code | RED liveness, 1,804 | RED `ReadyRestartIdleEventuallyReceives`, 1,804 | breaks: the incident ([chart](restart-idle-before.chart.mmd)) |
| `InputPathReadyRestartIdleAfter.cfg` | fixed | GREEN 1,960 | GREEN 1,960 | all hold |
| `InputPathReadyRestartLateAfter.cfg` | fixed, earlier send unrecorded | GREEN 3,626 (`lag = "both"`) | GREEN 3,626 (`lag = "transcript"`) | all hold |
| `InputPathReadyRestartDraftAfter.cfg` | fixed, person draft | GREEN 2,634 | GREEN 506 (held front wakes only through `WatchHeld`) | all hold |
| `InputPathReadyRestartDraftNoWatch.cfg` (new) | mutant: no restored-aware watch | — | RED `ReadyPendingEventuallySettles`, `ReadyRestartIdleEventuallyReceives`, 422 | both liveness break |
| `InputPathReadyRestartHandoffAfter.cfg` | fixed, new incarnation | GREEN 2,334 | GREEN 2,334 | all hold |
| `InputPathReadyRestartHandoffIgnoreIncarnation.cfg` | mutant: no incarnation check | RED `ReadyNoEarlyInput`, 614 | RED `ReadyNoEarlyInput`, 614 | breaks |

State counts are distinct states from TLC. The implementation leg also had a `RowEnd` action: the recovery row
end read an idle screen and freed the in-flight record. #7651 deleted the row and that action, so only the turn's
own end frees the durable record. `DraftAfter` shrank because a restart-draft front no longer wakes on
`Observe`/`HumanClears` or idle wakes; it is reached only through `WatchHeld`, and `DraftNoWatch` proves that path is
needed.

Every config checks `ReadyTypeOK`, `ReadyNoDuplicate`, `ReadyNoSilentLoss`, `ReadyNoIdleRunningInjection`,
`ReadyNoHumanDraftExecution`, `ReadyNoEarlyInput`, `ReadyCompactAfterStopIdle`, `ReadyNoContinuationEarlyInput`,
`ReadyBusyKeyPlanPreserved`, `ReadyRetainedOnce`, `ReadyExpiryOnlyUnproven` and the properties
`ReadyPendingEventuallySettles`, `ReadyRestartIdleEventuallyReceives`.

## The before counterexample is the incident

`Before restart: turn running` → `Finish` (transcript ends in a hard terminal) → `Restart` (floor) → `Observe`
→ `Expire` input 1 → `Expire` input 2 → every input retained, the pane still idle with an empty composer. That is
게임-cc on 2026-11-15: transcript last written 15:03 KST, restarts 15:25 and 15:56, refusals 15:34 and 16:22, both
retained `known_not_sent: vetoed … Refused(Unproven)`.

## Boundaries the model does not prove

- The model's `Submit` rechecks readiness atomically; the code's readiness check precedes the first key by one poll, the
  same check-to-key window as the existing Idle path.
- The trailing session-metadata fix (design §5.4) does not change what a hard terminal means, so the model has no
  action for it.

## Accepted continuation boundary after a daemon restart

관측 조건: 이어지는 턴 도중 데몬 재시작, 입력은 보류 알림 후 다시 보내야 한다.

`InputPathReadyIdleRestartContinuing.cfg` retains its original rules and transitions. The daemon can
lose the continuing Stop's in-memory latch, then read a summary as Idle while the provider still runs.
`Watched::unproven` cannot observe the provider phase. Its budget can therefore retain the pending
original before the late assistant record and final Stop arrive. A retained original is never retyped
automatically; its durable `retained_retry_required` notice asks the user to resend it.

The coordinator accepted this rare resend boundary on 2026-11-17: preserving the existing observation
policy avoids adding new runtime state or guards. The two original delivery properties remain checked
and explicitly expected RED. Safety and eventual settlement remain GREEN; no other cfg expectation
or transition is changed.

| Config/rule | Before merge (`da6376ced2`) | Merged observation (`9efad98c06`) | Accepted expectation |
|---|---|---|---|
| `InputPathReadyIdleRestartContinuing.cfg` / `ReadyPendingEventuallyExecutes` | GREEN | RED | RED: resend notice, original retained |
| same / `ReadyRestartedIdleEventuallyReceives` | GREEN | RED | RED: resend notice, original retained |
| same / `ReadyPendingEventuallySettles` | GREEN | GREEN | GREEN |
| same / all safety invariants | GREEN | GREEN | GREEN |

The counterexample is `SuppressStop` → `Restart` (latch lost) → `SoftSummary` → `Observe` (shared Idle)
→ `Expire(1)` → `LateAssistant` → `Expire(2)` → `Finish`: both originals remain retained, each owing its
notice. The liveness change records that existing outcome; it does not authorize a silent discard.

Notice entry points are the owner's `effect.rs:103` unsent settlement and `retained.rs:185` notice intent,
then the drive's `owner_input.rs:308` settlement callback, `input_owner/notice.rs:68` outbox handoff,
and `retained_notice.rs:39` persistent enqueue. The static outbox source is `RetainedInputNotice`
(`src/domain/outbound/outbox/source.rs:22,77`). The PG regression
`a_restarted_idle_source_retains_with_one_resend_notice_pg` exercises the restarted source,
unproven timeout, retained intent and actual persistent outbox enqueue with duplicate replay.
Since #8128 U the Herdr first input holds a wait whose transcript moved and delivers it after that turn
(`HerdrComposerWaitCause.tla` `own_moved`).
