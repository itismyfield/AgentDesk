# Legacy Claude watcher inflight reacquisition

Refs #8081. The model projects a single read and recovery attempt at either watcher entry point. A fresh transcript can be ahead of the read. Its active turn must intersect the read range, and the recovery row starts at the later of the read start and the turn floor. A running timer expires progress evidence, and the sidecar CAS preserves any intake row that wins publication. The model treats final proof validation as an observation immediately before publication. A native process can append independently of AgentDesk's locks.

## Entry points

| Entry point | Read and ownership conditions | Recovery path |
| --- | --- | --- |
| [Post-terminal poll](../../../src/services/discord/tmux_watcher/loop_poll_prologue.rs#L429) | Terminal relay observed, no inflight, same pause epoch, unpaused, current nonempty read range. | [Shared Claude proof and CAS](../../../src/services/discord/tmux_watcher/liveness.rs#L450) |
| [Streaming status tick](../../../src/services/discord/tmux_watcher/streaming_status_tick.rs#L273) | No inflight. [Collector](../../../src/services/discord/tmux_watcher/turn_stream_collector.rs#L750) carries the range only with matching source, consistent byte provenance, current pause epoch and no collected terminal. | [Streaming adapter](../../../src/services/discord/tmux_watcher/streaming_status_tick/legacy_state.rs#L40) → [shared Claude proof and CAS](../../../src/services/discord/tmux_watcher/liveness.rs#L450) |

The [read witness](../../../src/services/discord/tmux_watcher/loop_poll_prologue.rs#L201) is captured before reading, for Claude channels outside O transcript-turn mode. The [shared save](../../../src/services/discord/tmux_watcher/liveness.rs#L523) also checks transcript-turn ownership and acquires the existing live-bridge recovery registration.

## Model transitions

| Transition | Production coordinates |
| --- | --- |
| `Observe` | [activity/mod.rs:247](../../../src/services/claude_tui/activity/mod.rs#L247) reads the verified transcript, [activity/mod.rs:103](../../../src/services/claude_tui/activity/mod.rs#L103) classifies foreground evidence and [activity/mod.rs:219](../../../src/services/claude_tui/activity/mod.rs#L219) checks execution visit, channel, path, inode and byte range. |
| `ReplaceSource` | [activity/source.rs:36](../../../src/services/claude_tui/activity/source.rs#L36) verifies the current pin and [activity/mod.rs:182](../../../src/services/claude_tui/activity/mod.rs#L182) checks the current source, stamp and collector revision against the snapshot. |
| `NextTurn` | [activity/transcript.rs:133](../../../src/services/claude_tui/activity/transcript.rs#L133) sets the new turn floor. [activity/mod.rs:219](../../../src/services/claude_tui/activity/mod.rs#L219) rejects a watcher read ending at or before that floor. |
| `Expire` | [activity/mod.rs:182](../../../src/services/claude_tui/activity/mod.rs#L182) checks whether the foreground observation has expired. |
| `EndTurn` | [activity/transcript.rs:127](../../../src/services/claude_tui/activity/transcript.rs#L127) folds terminal records. [activity/mod.rs:103](../../../src/services/claude_tui/activity/mod.rs#L103) reports idle for the ended turn. |
| `IntakeLease` | [session_transition.rs:30](../../../src/services/discord/session_transition.rs#L30) defines the shared channel lease. [liveness.rs:402](../../../src/services/discord/tmux_watcher/liveness.rs#L402) declines recovery while it is held. |
| `IntakeCAS` | [save_store.rs:778](../../../src/services/discord/inflight/save_store.rs#L778) publishes intake rows under the same sidecar lock as recovery. |
| `TransitionLease` | [liveness.rs:445](../../../src/services/discord/tmux_watcher/liveness.rs#L450) checks the snapshot and acquires the transition lease, then admits the original relay reset incarnation. |
| `ReacquireCAS` | [save_store.rs:863](../../../src/services/discord/inflight/save_store.rs#L863) checks row occupancy under the sidecar lock. [save_store.rs:875](../../../src/services/discord/inflight/save_store.rs#L875) rechecks the transcript observation before publication. |

## Before and after

Both TLC runs used [WatcherReacquire.cfg](WatcherReacquire.cfg) and the repository TLC checker with the same invariants and temporal property. To replay the baseline, set `Gate == PaneGate` in a temporary copy of [WatcherReacquire.tla](WatcherReacquire.tla). The fixed model selects `Gate == TranscriptGate`.

| Revision | `NoUnprovenReacquire` | `IntakeRetainsOwnership` | `StableActiveReacquires` | TLC runs |
| --- | --- | --- | --- | --- |
| Before, pane gate | FAIL | PASS | FAIL | 3 |
| After, transcript gate | PASS | PASS | PASS | 2 |

Before the fix a busy pane could admit recovery without current active evidence. Conversely, a stable active turn with an unavailable pane could stay without a watcher row. Intake ownership held under both gates.

The Rust regression is category ①. Its baseline at `041060636a861c04c570780428611944bfbb85c1` failed in `watcher_reacquires_claude_from_current_transcript_without_pane` with “current transcript progress must reacquire with no pane” (`i8081-watcher-structured-reacquire-red`, exit 101). The fixture repeats the same read after recovery and checks the row generation. It also checks a submitted prompt, a terminal, an active turn beyond the read, a replaced inode and an intake lease or row.

The fixed regression passed at `57ecbe37652d1433c8c8c3ded1c77ef30dc1f883` (`i8081-watcher-structured-reacquire-t`, 1 passed, exit 0).

The review updated the existing streaming status-tick and resume fixtures to pin a real Claude transcript. The status-tick fixture exercises a confirmed O channel and a Legacy Claude channel with an idle pane. In the resume fixture, the following completed turn is delivered directly, advances the frontier and leaves the row absent. The previous pane-based baseline expected that body to be lost with a synthetic row left behind.

Recovery at these two sites is Claude-only. The previous generic pane predicate could react to non-Claude output containing the same interrupt text. Current progress uses the collector's two-second generation and 30-second foreground tool leases. The watcher logs successful transcript recovery and suppressions while an inflight row is missing.
