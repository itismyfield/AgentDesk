# HerdrSession

Model written against AgentDesk `origin/main` `e8d94425a04867279ced4ec967e9d93df0d7ec0a` (2026-10-30). Counterexamples were replayed against the code; see `../README.md` for dispositions.

TLC reached 97 states and 161 steps. The chart draws 12 states and 23 arrows.
The chart does not draw 54 steps that stay in one chart state.

## RowMatchesPane breaks
The shortest path has 2 steps:
0. No execution running
1. a turn starts a launch: Launch: create request sent
2. the create reply is lost: Pending row with no pane

## NoOrphanPane breaks
The shortest path has 2 steps:
0. No execution running
1. a turn starts a launch: Launch: create request sent
2. the create reply is lost: Pending row with no pane, an unrecorded pane runs Claude

## NoDeadlock breaks
The shortest path has 3 steps:
0. No execution running
1. a turn starts a launch: Launch: create request sent
2. the server crashes and restarts: Pending row with no pane
3. the server boots, reconcile only reads: Pending row with no pane

## PromptOnlyToAgent breaks
The shortest path has 8 steps:
0. No execution running
1. a turn starts a launch: Launch: create request sent
2. Herdr answers with the new pane: Launch: pane made, not recorded yet
3. the pane is recorded: Launch: pane recorded, Claude being checked
4. Claude is confirmed in the pane: Launched, not bound yet
5. the first prompt binds the execution: Bound, Claude running
6. the input gate checks Claude in the pane: Prompt checked, about to be sent
7. Claude exits: Prompt checked, about to be sent
8. the prompt is sent: Bound, Claude exited, shell left in the pane

## Rules that hold
NoDuplicatePane

The Codex canary Retired-row bootstrap that gates `StartLaunch` for a Codex Herdr row is modelled separately in `CodexHerdrBootstrap.tla`; see `codex-herdr-bootstrap.report.md`.

## #9054 direct captured-turn settlement

The `RetireSpec` projection in `HerdrSession.tla:748–803` models the ordinary
mailbox settlement after the exact hosted execution is retired. It is separate
from the historical launch/handoff projections: those do not model turn-token
release. Reviewed with source base `5a6709da35c421b7d552ec44fdedc0885823944c`.

| Transition | Product boundary |
|---|---|
| `RetireInit` | `herdr_terminate.rs:230,669,889` captures the foreground token and its mailbox, then retires the confirmed execution; `:431–445` releases the hold before starting settlement. No captured turn means no settlement. |
| `RetireCanClaim`, `RetireClaim` | `herdr_terminate.rs:454–479` checks native ownership, then invokes `turn_finalizer.rs:68–74` → `turn_finalizer/finalize.rs:3–9` → `turn_finalizer/episode.rs:21–48`, which checks the nonzero message, current generation, bound episode digest and nonempty exact token nonce before calling the mailbox with captured message, full nonce, start bound, and exact token. The projection begins with a valid captured episode; malformed keys are refused before release. The existing module boundary is retained without an intermediary actor, submission channel, or memo. `mailbox_finish.rs:261–286` and `turn_orchestrator/episode_identity.rs:48–60,169–236,246–267` check identity and refuse ordinary release of a reserved native episode even if ownership appeared after the first check. |
| `RetireRefuse` | `herdr_terminate.rs:487–522` returns retirement only for its removed token or an affirmative same-mailbox readback without that token. Native ownership, unavailable mailbox and an unproven replacement remain indeterminate. |
| `RetireDisconnect`, `RetireNotify` | `herdr_terminate.rs:473–479` spawns the entire release-and-bookkeeping operation; caller disconnect after removal cannot cancel it. `turn_finalizer/finalize.rs:10–27` and `turn_finalizer/episode.rs:3–18` make only a removed token schedule reaction cleanup, emit mailbox release, decrement global active and emit queue eligibility. `spawn_turn_completion_idle_queue_listener` in `queue_io/backstop.rs` reconciles startup and lag, and ignores mailbox-only events for queue admission. |
| `RetireSuccessor`, `RetireDuplicate` | `turn_orchestrator/episode_identity.rs:246–267` keeps later token objects, even when their message and nonce coincide. The second invocation rechecks the same claim rather than relying on a ten-minute cache. |

All entrypoints to the ordinary captured settlement use the same contract; paths
below are relative to `src/services/discord/` unless stated otherwise.

| Entry | Route to settlement |
|---|---|
| `/restart`, model and effort restart | `commands/restart/herdr.rs:492,510,1129`, `commands/effort_restart/herdr.rs:219`; `herdr_terminate/restart_recovery.rs:169–172` and `herdr_terminate/http_force.rs:34–97` converge on `settle_and_release`. |
| Registered operator and idle termination | `src/server/routes/herdr_terminate.rs:82–84`, `herdr_terminate.rs:1382–1408,1483` through `terminate_explicit_herdr`. |
| HTTP queue force and dispatched-session force kill | `src/services/queue/http_force.rs:89`, `src/services/dispatched_sessions/herdr_kill.rs:70` through the same HTTP termination path. |
| User clear, owner cleanup, native clear | `commands/control/clear_teardown.rs:417`, `commands/control/clear_teardown/execution_cleanup.rs:121`, `commands/control/native/settlement.rs:567`; clear can release its own token first (`commands/control.rs:369`). HTTP request cancellation is modeled separately from a process crash. |
| Root replacement and never-started termination | `herdr_terminate/root_replaced.rs:516` supplies no captured turn; never-started and idle resume refuse a live turn (`herdr_terminate.rs:681`, `herdr_terminate/never_started.rs:189`). |

The same projection covers Claude, Codex and an agy captured turn without a
native settlement claim, including threads and all hosted session cores. The
agy recorded-relay release and native owner settlement retain their distinct
entrypoints. Environment inheritance, temporary directories, CLI links and
transport identity are outside this boundary; the model begins after the exact
execution close/retirement proof. A missing endpoint or unconfirmed execution
end cannot enter `RetireInit`. `RetireSpec` abstracts successful eventual mailbox
and side-effect execution, not arbitrary process death or indefinitely failed
Discord HTTP. On dcserver death, the in-memory active counter and token are lost
with the process; startup reconciliation is not a replay of a second release.

Scoped TLC results (only the three new cfgs; imported SessionNaming included):

| Configuration | Expected broken rule | Actual |
|---|---|---|
| `HerdrSessionRetireDirect.cfg` | none | none |
| `HerdrSessionRetireNoToken.cfg` | `RetireExactToken`, `RetireOnce`, `RetireDuplicateKeepsSuccessor` | all three |
| `HerdrSessionRetireCallerBound.cfg` | `RetireReleaseNotified` | same |

TLC 1.7.4: 3/3 configurations matched, elapsed 7.1 s, `STEP_RC=0`.
A separate run of the direct positive cfg reached 23 distinct states (51 generated,
complete search depth 7), no error, `STEP_RC=0`. For the scoped run, copy
`HerdrSession.tla`, `SessionNaming.tla`, the three `HerdrSessionRetire*.cfg` files
and their three expected TSV rows into a temporary statecharts root with the same
relative paths; then run:

```sh
python3 scripts/ci/statecharts_tlc.py --root "$MODEL_ROOT" --java /opt/homebrew/opt/openjdk/bin/java --jar "$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar" --jobs 1
```

The no-token and caller-bound cases are finite-model negative controls only; no
product mutation or Rust test was run. The chart below describes the direct path.
