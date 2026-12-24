# Claude watcher inflight reacquisition

Refs #8081. Legacy Claude watcher recovery uses a current active transcript turn
that overlaps the opened read range. The recovered row starts at the later of
the read start and the turn floor. Confirmed O channels keep their transcript
turn owner.

| Transition | Production entry point |
| --- | --- |
| Read | [Post-terminal poll](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/loop_poll_prologue.rs) captures the source revision and execution witness before opening the transcript. The [stream collector](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/turn_stream_collector.rs) carries that evidence forward for matching reads while the turn remains open and the pause epoch stays current. |
| Observe | [Claude activity](../../../src/services/claude_tui/activity/mod.rs) identifies the active turn, verified source and overlapping read. A source replacement, new turn, terminal record or expired lease can invalidate the observation. |
| Recovery lease | [Watcher recovery](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/liveness/claude_reacquire.rs) acquires the channel transition lease, admits the relay reset incarnation and enters the live-bridge recovery fence. |
| Publish | [Inflight save](https://github.com/itismyfield/AgentDesk/blob/297f6ef222a04bcdf31a5fd3630a646bb499cdde/src/services/discord/inflight/save_store.rs) checks absence and revalidates the observation under the sidecar lock before publishing the row. A native transcript append can occur independently of AgentDesk locks. |

[WatcherReacquire.cfg](WatcherReacquire.cfg) checks that a watcher write has
current evidence, intake retains its row, and stable evidence permits recovery
without a pane. Setting `Gate == PaneGate` in a temporary copy of the model
replays the earlier policy. A busy pane can then admit a write without current
transcript proof, and an unavailable pane can strand valid progress.

`watcher_reacquires_claude_from_current_transcript_without_pane` exercises the
post-terminal poll with tmux and Herdr host judgments. The Herdr case uses a
thread-channel context. The existing status-tick test exercises the Legacy and
confirmed O streaming branches, and the resume test checks that the completed
follow-up reaches Discord and advances the delivered frontier.

## Post-deploy observation

During the first 30 minutes, use one Legacy tmux channel and one Herdr thread
with Legacy Claude relay ownership. Record the deployed SHA, channel and
session, effective `AGENTDESK_STATUS_INTERVAL_SECS` (default 5 s), transcript
event times, and Discord delivery. Use a fresh watcher for each scenario. Observe
both the post-terminal poll and the status tick with a verified, rowless turn
and overlapping transcript progress. For the status tick, include a turn with
progress less than 2 s old at the tick and a tool-free turn whose progress is
already at least 2 s old at the tick. Keep fresh progress coming across two
status intervals in the active case to exercise the cadence. In the sparse case,
check the expired tick and then the next eligible tick with fresh progress.

Count both `watcher re-acquired inflight from a current Claude transcript`
warnings by channel, session, and path suffix (`during streaming` or `after
terminal delivery`). Use host process-exec telemetry for `tmux capture-pane`,
scoped to the AgentDesk process tree and the canary session. Use windows without
operator pane reads, stop requests, or readiness probes so the count measures
the two recovery paths. Pass when each eligible canary emits one recovery
warning, captures zero panes for recovery, and delivers one final response to
the expected channel or thread. An expired tick with no live tool, a terminal
turn, or a turn with an existing inflight row must emit zero recovery warnings.

Recheck after 24 hours. Record the warning count per 100 Legacy Claude turns
for each host and each warning suffix. A watcher emits at most one warning
across both paths, so use this rate as a trend and the canaries as the recovery
count check. Pass with zero pane captures attributable to either recovery path,
zero missing or duplicate canary final responses, and no sustained sequence of
missing-inflight suppressions across two eligible status ticks with fresh
overlapping progress on the same canary turn.
