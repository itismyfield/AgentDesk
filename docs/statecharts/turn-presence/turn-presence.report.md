# Turn presence

[TurnPresence](TurnPresence.tla) models the execution binding, source identity
and publication checks in `activity/unbound/live_publication.rs` and
`live_ownership.rs`. Source progress may advance between observations of the
same binding. A new execution, an ownership change or a restart invalidates
the old proof. The model checks admission and publication separately.
Its historical controls vary the identity comparison and final observation.

The restart scenarios recheck the execution record, scoped inventory and
ownership before inferring absence. A disconnected session can accept input
after both observations agree on absence. A read failure, changed evidence or
ownership conflict keeps the result unknown. Waiting for input is required
before a notice is eligible.

The retirement scenarios track the hosted execution and its runtime marker.
Only a retired execution with a matching nonce and a vacant host can lose its
marker. The foreign and live controls check that a replacement execution
keeps its marker. A settled retired marker must allow the next input to start.

[Chart](turn-presence.chart.mmd) · [Unbound wake](turn-presence-unbound-wake.report.md)

## OSC 7501 and supervised presence (#8081)

On each existing three-second supervisor tick, the reader takes a current
snapshot from the admitted execution. A cached admission still requires a
fresh host read. The blocking worker checks the recorded process before using
the report. A failed read, an unsupported host, or a silent root leaves the
transcript and hook verdict intact, including Unknown when evidence runs out.
The separate effect reader continues to use those sources for dequeue and
receipt decisions.

| Root report | Display | Reason |
|---|---|---|
| working | Busy | osc_working |
| blocked with permission, question or auth | Busy | osc_permission, osc_question or osc_auth |
| blocked with no recognized kind | Busy | osc_blocked |
| idle, done or error | Idle | osc_idle, osc_done or osc_error |

The hc turn counter advances when the root leaves working, including a
transition to blocked. Its status_ms tracks changes of the state word.
A rex report timestamp can change when the same prompt is repeated. Neither
clock identifies a prompt. The reader compares kind and a process-local keyed
hash of the blocked title and message. Identical consecutive prompts without
an intervening change are indistinguishable. No prompt text goes into presence
or logs. Only the root is eligible. The first-input stream reads the current
snapshot again on reconnect and ignores older numbered turns.

The OSC scenario runs before the existing binding model. It samples a report
and fallback, then allows a nonce, turn or revision change before publication.
The unchanged path must publish the corresponding reason and activity. An
overtaken sample must never publish.

| Configuration | Expected violation |
|---|---|
| [Before](TurnPresenceOscBefore.cfg) uses only the fallback | OscDisplayMatches |
| [Current](TurnPresence.cfg) checks the sample before publication | None |
| [Late publication](TurnPresenceOscLate.cfg) accepts an old sample | NoLateOscPublication |

The bundle's first TLC run could not find an initial predicate through
the parameterized specification alias in the three OSC configurations.
Each specification now exposes the same `OscInit`, `PresenceNext` and
fairness conjunction directly. The targeted rerun matched all three
expectations, including both mutant violations (`STEP_RC=0`).

| Model transition | Code coordinate |
|---|---|
| OscRead | `src/services/session_host/model.rs:128`; hc `herdr_core/host.rs:178`, rex `rex/cli.rs:53`; supervised `src/services/discord/turn_presence/activity.rs:578` |
| OscAdvance | `src/services/session_host/herdr_core/events.rs:81`; `src/services/discord/turn_presence/activity.rs:569,603-618` |
| OscPublish | `src/services/discord/turn_presence/activity.rs:233-261` |

The human session output request still calls registry capture through
dispatched_sessions/output.rs. Turn presence, stop, deduplication and
watching have zero terminal screen readers for deciding activity. Claude
stop verifies foreground ownership, and Codex checks the recorded turn,
stop hook and pending answer. OSC display does not grant interruption rights.
