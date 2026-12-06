# Codex busy-turn injection canary

On production Unix nodes, the input owner automatically adopts local Codex TUI
channels. Discord intake checks for that owner before offering input through the
legacy live-injection path. The owner routes busy Codex input to `CodexBusy` on
tmux and `CodexHerdrBusy` on Herdr. It checks the input origin and pane and
requires a readable native rollout. The observed model turn is diagnostic. The
owner can deliver after that turn changes. Discord and iMessage inputs can join
a running turn.

## Legacy channel gate

`ADK_BUSY_INJECT_DISCORD_CHANNELS` controls the legacy live offer and the legacy
Codex injection check. Owned Codex routes run independently of this list.

- An unset, empty or invalid list disables the gate. `*` admits every channel
  that otherwise meets the existing gate checks.
- The legacy Discord live offer checks the channel and its parent. The legacy
  Codex injection check requires the requested channel itself, including a
  thread's own ID.
- The legacy live gate excludes Windows and Herdr. Its value is cached once per
  process. Apply changes to `~/.adk/release/config/launchd.env` through the managed
  release procedure and verify the effective list in the replacement process.

## Optional measurement: before a live canary

These are deployment checks for the coordinator; implementation tests do not
establish their live values.

1. Record the deployed SHA, process PID, start time and execution node.
2. Confirm the input owner holds the test channel. Limit the submitted samples
   to that channel. Its legacy gate entry has no effect on owner adoption.
3. Record the target host, session ID, native rollout path and starting offset.
   Record the host with each result so tmux and Herdr evidence can be identified.
4. Preserve the initial Discord snapshot and inspect health, lease and queue.
5. Require independently validated J8 measurement tooling before claiming a
   live J8 result. Unit and PG fixtures alone cannot establish that result.

## Optional measurement: sample and verdict

Start A through real Discord input, confirm its native model turn is busy,
then submit B once through Discord. Preserve native and Discord evidence for
every submitted B across at least ten samples.

`Injected` can also mean B opened a new turn after A ended. It does not prove
that B joined A. A J8 pass requires every sample to show `joined=true`, the
observed turn equal to the target, one accepted original input, one complete
final answer per target, the B marker once, and no duplicate answer, input
echo, synthetic placeholder or missing delivery. The final state must be
idle with an empty queue and no unconfirmed or unfinished sample.

Missing logs, native ranges or Discord pages make the result incomplete.
An observed `joined=false` is a failed join sample. Do not exclude vetoed,
new-turn or unconfirmed samples from the submitted sample set.

## Stop and rollback

Stop submitting inputs and preserve their nonce/turn mapping, native ranges,
logs and Discord snapshots. Do not resend an uncertain B.

For an owned channel, keep the canary stopped while investigating. Removing the
channel from the legacy list leaves its owner route active. For a legacy-only
rollback, apply an explicit list that preserves the other approved channel IDs
and omits the canary. Verify the replacement process's effective gate and the
legacy path's refusal before pane I/O. Preserve the evidence for any earlier
paste whose effect remains uncertain.
