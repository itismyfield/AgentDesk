# Herdr thread placement after T3

Code baseline: stacked i8118 23f0f1a812f1eb59214e06fa4b3b94e94fff2067, projected through
T3 managed-host retirement. The executable specification is [ThreadHostS1b](ThreadHostS1b.tla).

| Cell | Observation | Contract |
|---|---|---|
| NewThread | Verified hosted parent and first queued input | One child placement, durable output reservation, one first submit |
| RetryNew | Same prerequisite; owned replay enters without normal ingress | Same reservation before key; no second pane/key |
| DispatchNew | Reset intent still pending | Reset resolves before the first key; same placement gate |
| UnconfiguredParent | Parent known but no interactive host configured | No child or key; never reclassified as a missing parent |
| ParentReadFailed | Parent relationship or host observation unresolved | Hold without create, key or destructive command |
| StaleBound | Retained row with an ended execution on restart | Retire before starting consumers; another channel eventually runs |
| RestartVacant | Restart of a confirmed vacant thread | Acquire the local V2 owner and admit the initial turn once |

FirstInputResolves requires an actual first submit and is used for all positive W2 cases.
EligibleInputResolves also accepts a held result; mixed-entry configs use it.
ThreadHostOnly restricts held cases to UnconfiguredParent and ParentReadFailed.
The control spec checks that verified Bound authorizes a hosted command, vacant configured
children still need consent, and neither missing-parent judgment may start a host.

TLC 1.7.4, one worker, W2 config restricted to each named entry:

| Entry | Generated | Distinct | Exit |
|---|---:|---:|---:|
| NewThread | 2,944 | 1,818 | 0 |
| RetryNew | 2,944 | 1,818 | 0 |
| DispatchNew | 3,006 | 1,854 | 0 |

MutS2NoBootResolve removes unplaced boot resolution. A restart interrupts an admitted
Pending/Placed input; without its parent's endpoint it is refused instead of adopted.
MutS2NoPermit removes the scoped first-input permit. A late fresh child whose ordinary
writer is not ready is refused before its first key. Both break NoInputRefused and the
strict FirstInputResolves, rather than merely reaching a held state.

The [chart](thread-host-s2.chart.mmd) shows the NewThread projection from before the session cores
(Herdr only): 306 states, 457 steps, 8 displayed states and 10 arrows. It merges 280 steps that leave
the display unchanged. It was not drawn again: the `statechart` skill is not installed on the WSL lane.
The model abstracts one thread and its first input; it does not exercise network transport,
OS process races, database transaction isolation or runtime E2E.

## Session cores (#7583)

Code SHA: `f3537abffe5ccd79c95348e0907ab2523fbe2afd`. Every config now starts on Herdr or on a session core (`core.host`: hc or rex),
and a Herdr parent may move to a core once with `/terminal`. The original `S2Cores` run at that revision
visited 4,842 distinct states (7,840 generated).

| Step | On a session core |
|---|---|
| ResolveByKey (N1) | The next turn asks the core for the launch's idempotency key. A session it finds took no input: it is closed, not adopted, and the row retires. |
| SubmitCore, LoseFirst (N2) | The first input waits up to 15 s for the session's first status. It counts as delivered only once a turn began; otherwise the session is closed. A Claude input stays queued for the next session, which is new, or resumes the conversation the closed one had resumed. A Codex input is kept and the channel is told. |
| ReplaceUnprompted | After a daemon restart a recorded session without a prompt goes on (Claude) or is closed for a new one (Codex). |
| ParentMoves | A thread that runs stays on its host and follows its parent once its session is over. |

| cfg | What it changes | Breaks |
|---|---|---|
| MutN1NoKeyLookup | A lost create reply is given up without asking for the key | `NoDuplicatePane`, `ChildPlacement` |
| MutN2CountsDelivered | An input that began no turn is recorded as delivered | `UnstartedNotDelivered` |
| MutN2KeepsSession | The session that may have swallowed the input is left running | `NoDuplicatePane`, `ChildPlacement` |
| MutSwitchMovesLive | A running thread is judged by its parent's new host | `NoInputRefused`, `FirstInputResolves` |

The code relies on these answers of a session host (`InteractiveSessionHost`):

| Call | Answer |
|---|---|
| `create` | `NotSent`: no session was made. `Indeterminate`: one may exist, so its key is asked for. |
| `find_by_idempotency_key` | The one session an unanswered create of the same spec left. With an empty `argv` it only looks. |
| `submit_input`, `send_keys`, `interrupt`, `terminate` | An `Err` proves that nothing was sent; `HostMutation::Indeterminate` does not. |
| `next_event` | `Ok(None)` only after an exit the host confirmed; a broken transport is an `Err`, never an exit. |
| `apply_setting` | `Unsupported`: the running session keeps its launch settings. |
| `capture_screen` | For diagnostics and the user's own view, never a source of session state. |

Each core loses at most one create reply and one first input: a core that loses every reply never
gets a session.

### Idle release (Refs #7583)

Starting from `8b5cc0d035de92113833215794639d7e4f274899`, the same `ReleaseIdle` step retires a
managed thread on either host. `ThreadHostS1bS2Cores.cfg` checks `EventuallyReleased` and
`SlotRotates` for both. The model assumes that the recorded host answers and that ownership,
the execution identity, and the idle evidence remain verifiable. A queued input prevents release.
The implementation checks the idle threshold in `src/services/session_host/idle_cleanup.rs`
and rechecks the mailbox under the termination fence in `src/services/discord/herdr_terminate.rs`.
Rex closes the identified block and keeps any sibling blocks.

### Thread recovery on hc and rex (Refs #7583)

Both hosts can lose one create reply in this model. After that loss, `core.unheard`
forces the next creation to reach `Placed`. The old tab recovery path could lose
another reply and exhaust the two-session bound before submitting the input.

In `ThreadHostS1bMutS2TabNoMarker.cfg`, skipping the key lookup still leaves the first
session open and breaks `NoDuplicatePane`. The second session can take the queued
input, so `EligibleInputResolves` must now hold.
