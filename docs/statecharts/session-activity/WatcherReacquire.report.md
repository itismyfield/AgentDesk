# Claude watcher inflight reacquisition

Refs #8081. Legacy Claude watcher recovery uses a current active transcript turn
that overlaps the opened read range. The recovered row starts at the later of
the read start and the turn floor. Confirmed O channels keep their transcript
turn owner.

| Transition | Production entry point |
| --- | --- |
| Read | [Post-terminal poll](../../../src/services/discord/tmux_watcher/loop_poll_prologue.rs) captures the source revision and execution witness before opening the transcript. The [stream collector](../../../src/services/discord/tmux_watcher/turn_stream_collector.rs) carries that evidence forward for matching reads while the turn remains open and the pause epoch stays current. |
| Observe | [Claude activity](../../../src/services/claude_tui/activity/mod.rs) identifies the active turn, verified source and overlapping read. A source replacement, new turn, terminal record or expired lease can invalidate the observation. |
| Recovery lease | [Watcher recovery](../../../src/services/discord/tmux_watcher/liveness/claude_reacquire.rs) acquires the channel transition lease, admits the relay reset incarnation and enters the live-bridge recovery fence. |
| Publish | [Inflight save](../../../src/services/discord/inflight/save_store.rs) checks absence and revalidates the observation under the sidecar lock before publishing the row. A native transcript append can occur independently of AgentDesk locks. |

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
