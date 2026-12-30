# Codex busy-turn injection canary

For a busy local Codex TUI, `route` in
[target.rs](../src/services/chat/queue/input_owner/target.rs) selects
`CodexHostedBusy`. Both hc and rex use the same input owner.
The [Codex effect](../src/services/chat/queue/input_owner/effect/codex.rs)
checks the input frame and calls
[hosted injection](../src/services/codex/hosted_turn/busy.rs) with the pane
target and ledger. Preserve the original input if the effect is uncertain.

## Channel and thread coverage

`queued_head_covers` in [busy_send.rs](../src/services/chat/input/busy_send.rs)
checks `ADK_BUSY_INJECT_DISCORD_CHANNELS` on non-Windows systems. A channel
matches if its ID or the supplied parent ID is listed. Use commas or spaces
between IDs. `*` matches every channel. An unset, empty or invalid list
disables the match. The process caches the list on first use.

## Before a live canary

1. Use a dedicated test channel with a working directory. For a thread, record
   whether its own ID or its parent matches the channel list.
2. Record the input owner, selected host (hc or rex), channel and turn identity.
   Check that the queue is empty and the native rollout can be observed.
3. Keep separate results for each host and each channel or thread tested.

## Optional measurement: sample and verdict

Start A through real Discord input, confirm its native model turn is busy,
then submit B once through Discord. Preserve native and Discord evidence for
every submitted B across at least ten samples.

`Injected` can also mean B opened a new turn after A ended. It does not prove
that B joined A. A passing run requires every sample to show `joined=true`, the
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

Keep the canary stopped while investigating. Changing the channel list alone
does not establish that an owner stopped processing input. For a list change,
preserve other channels, check parent coverage and verify the effective match
in the replacement process before resuming.
