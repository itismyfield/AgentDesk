# Codex TUI Cancel Boundary and Relay Suppression
<!-- doc-path-refs: removed src/services/discord/turn_bridge/mod.rs -->

Issue: #2172
Related: #2163 (generic tmux stop), #2173 (direct TUI launch parity),
#2175 / PR #2248 (Codex exec policy after direct TUI hosting),
#2249 / #2250 (cancel-aware exec follow-ups).

This ADR defines the contract for what happens when a user cancels an
in-flight Codex TUI turn — where the cancel signal stops propagating,
which side-effects fire exactly once, and what the user sees in Discord.

It complements `docs/codex-exec-policy.md`: that ADR classifies which
runtime paths may use `codex exec --json`. This one defines, for the
Direct TUI path specifically, where cancel terminates.

> **Status (#7651).** The pane launch, the provider PID resolver and the turn bridge
> that this record names were removed. The rule that still holds is the producer-side
> cut: `RelaySuppressionSender` in `src/services/codex_tui/rollout_tail.rs` drops every
> frame once the cancel flag is set. A stop now starts in
> `src/services/discord/turn_stop/judged_stop.rs`, and the settlement of the input ends
> the turn once. The other sections are kept as the reason for that rule.

---

## What `/stop` actually means for Codex TUI

A `/stop` reaction or `/stop` command for a Codex Direct TUI turn must:

1. Interrupt the running Codex CLI (interactive C-c keystroke).
2. Drop the cooperative cancel flag on the shared `CancelToken`.
3. Stop relaying any further rollout output for that turn to Discord.
4. Mark the inflight turn as cancelled exactly once.

It must NOT, by default:

- Kill the tmux pane (Codex TUI is the pane foreground; killing it tears
  the session down and the next turn must respawn — see #2163).
- Kill the Codex child PGID via SIGKILL (the C-c keystroke is the
  interactive interrupt; SIGKILL is the hard-stop backstop only).

The hard-stop backstop kicks in only when the cooperative interrupt fails
to return the TUI to idle within `PROVIDER_HARD_STOP_GRACE` and the
cleanup policy is `CleanupSession`. The
`hard_stop_pid_for_unresponsive_provider` guard explicitly skips the kill
when the candidate PID is the tmux pane foreground (i.e. the Codex CLI
itself) so the pane is not collateral.

## Cancel/completion priority

A Codex TUI turn is "done" exactly when one of the following fires —
whichever comes first wins:

1. **User cancel.** `cancel_requested(cancel_token)` returns `true`.
   - This is the relay boundary. See "Relay suppression" below.
2. **Stop hook** (Codex hook relay, #2170/PR #2184, landed in #2585).
   `hook_completion_seen && saw_assistant_text` fires in
   `explicit_finalize_path`; the tailer emits `StreamMessage::Done`
   with `RolloutFinalizePath::Hook`. This is the canonical completion
   signal for Codex-driven turns; the rollout envelope (3) is the
   backstop for older CLI versions that do not emit the hook.
3. **Rollout terminal event.** The rollout JSONL emits an assistant
   message and the explicit envelope (`composer_ready` / `task_complete`)
   is received; the tailer emits `StreamMessage::Done` with
   `RolloutFinalizePath::Envelope`.
4. **Codex readiness / session death.** `tmux_session_has_live_pane`
   returns `false` before the assistant text is observed. The tailer
   returns `ReadOutputResult::SessionDied` and the streaming entrypoint
   emits a "session ended before producing a response" `Done`.
5. **Assistant-response deadline (#2182 follow-up).** The tailer waited
   at EOF for `DEFAULT_ASSISTANT_RESPONSE_DEADLINE_SECS` (30 min) without
   any assistant text. The tailer emits a "timed out" `Done`.

## Relay suppression — the cancel boundary

`tail_rollout_file_until_assistant_response` is the single producer for
Codex TUI rollout-derived `StreamMessage`s. Its `Sender<StreamMessage>`
feeds the turn bridge, which relays to Discord.

The cancel boundary is enforced **at the producer**, in
`src/services/codex_tui/rollout_tail.rs`:

- Every `send` flows through `RelaySuppressionSender`. Once
  `cancel_token.cancelled` is true, every subsequent `send` is dropped
  silently.
- There is no "drain in-flight assistant text first" carve-out. A user
  cancel is a hard boundary: post-cancel rollout records (including any
  partial assistant text that arrived after the user pressed stop) are
  dropped, even if the tail has not yet observed cancel in its outer
  loop check.
- The cancel check runs both (a) at the top of the read loop (so the
  loop returns `ReadOutputResult::Cancelled` promptly) and (b) inside
  the wrapper on each `send` (so any line drained from a multi-line
  read after cancel is guaranteed not to reach the bridge).

Why the producer and not the consumer: the bridge already breaks out of
its loop on `cancel_requested`, but the rollout-tail thread continues to
run and would otherwise enqueue messages into `rx` that the bridge
either ignores (acceptable) or races to consume before exit (not
acceptable, because the consume path mutates inflight state). Dropping
at the producer is the only way to guarantee that a cancelled turn
emits zero post-cancel `StreamMessage`.

### Race: cancel vs. final completion frame

The contract is "whichever comes first wins". A cancel arriving AFTER the
bridge has already processed `Done` does NOT reclassify the turn as
cancelled — the bridge gates its cancel finalisation arm on `!done`. A
cancel that lands while the bridge is sitting in
`terminal_control_drain_until` exits the drain immediately but the turn
remains a completed turn for finalisation, dispatch reporting, and
inflight clearance.

If the rollout emits a `Done` frame and the user cancels in the same
millisecond, three paths are possible:

- The `Done` was already enqueued into `rx` AND the bridge has already
  consumed it (`done = true`) before the cancel flag flipped. The
  `!done && cancel_requested` guard suppresses the cancel-arm; the turn
  finalises as completed. Cancel-after-completion is a no-op.
- The `Done` was already enqueued into `rx` but not yet drained. The
  bridge's cancel-break runs first, the turn is finalised as cancelled,
  and the in-flight `Done` is discarded. Acceptable: the user pressed
  stop, no later output is emitted.
- The `Done` is generated AFTER the cancel flag flipped. The
  `RelaySuppressionSender` drops it. The tail returns
  `ReadOutputResult::Cancelled`. The post-tail emitter in
  `execute_streaming_local_tui_tmux` also short-circuits on `Cancelled`
  and on a late `cancel_observed()`, so no `RuntimeReady` /
  `Done` ever reaches the bridge. The bridge's cancel block finalises
  the turn exactly once. The user sees the cancel.

In all three cases the post-cancel relay boundary holds and the turn is
finalised exactly once.

### Relay suppression applies to ALL Direct TUI producers

`tail_rollout_file_until_assistant_response` is the bulk producer, but it
is not the only one. The launch entrypoint
`execute_streaming_local_tui_tmux` also emits two terminal frames
directly:

- `StreamMessage::Done` when the tail returns `SessionDied`.
- `StreamMessage::RuntimeReady { handoff: RuntimeHandoff::CodexTui }`
  for the normal handoff (so the watcher takes over relay).

Both of those raw `sender.send` calls must drop on the floor when the
cancel token is set, because the `RelaySuppressionSender` wraps only the
tail's sender, not the launch frame's. The launch code checks
`cancel_requested` on the post-tail clone of the cancel token before
emitting either frame. Without this guard, a `Cancelled` tail result
could fall through and emit a `RuntimeReady` that the bridge consumes
during its post-cancel `try_recv` drain — letting it mutate
handoff/inflight state on behalf of a cancelled turn.

The cancel-before-rollout path (the rollout-wait helpers return an
`Err("cancelled waiting for Codex rollout transcript")`) is also
short-circuited: instead of tearing down the tmux session via
`kill_session` and returning that `Err` up to the
streaming-launch caller (which would translate it into
`StreamMessage::Error`), the launch returns `Ok(())` with no
`StreamMessage` emitted. The producer is silent post-cancel, the
bridge's cancel arm drives finalisation, and
`turn_bridge::stop_active_turn` applies the configured
`TmuxCleanupPolicy`. This preserves the documented `/stop` default of
"do not kill the pane" and lets follow-up turns reuse the session if
the cancel policy is `PreserveSession*`.

### Bridge rx-drain is cancel-aware

The bridge loop's inner `loop { match rx.try_recv() }` would otherwise
drain every queued `StreamMessage` to completion once it entered, even
if the cancel flag flipped mid-drain. That race is dangerous: a queued
`Done` consumed mid-drain sets `done = true` before the outer
cancel-arm runs, and the `!done` gate then suppresses the cancel-arm,
silently completing what the user just stopped.

The drain therefore re-checks `cancel_requested` at the top of every
iteration. When `!done && cancel_requested` is true, the drain breaks
out and the outer cancel-arm runs first, finalising the turn as
cancelled. Frames already pulled from `rx` before cancel was observed
have been processed (acceptable: they happened before the user pressed
stop); subsequent frames stay in `rx` and are dropped on bridge
shutdown.

### Exactly-once finalisation

The bridge's inflight state has a single cancel block (the first
`cancel_requested` arm in `turn_bridge/mod.rs` around line 1649). The
`CompletionGuard` and `InflightCleanupGuard` `Drop` impls ensure that a
panic or early return still flushes completion and clears the inflight
file. The relay-suppression contract guarantees that the
producer-side stream goes silent, so the bridge's cancel-arm
`break;` is reached at most once per turn — finalisation runs exactly
once.

## Foreground pane PID vs. wrapper child PID

The provider-CLI PID resolver in
`turn_stop::process_table::select_provider_pid_in_pane` has two stable
contracts that interrupt routing depends on:

- **Direct TUI:** the provider CLI runs as the tmux pane foreground. The
  resolver returns `pane_pid` itself. SIGINT goes directly to the Codex
  CLI. (Original test `select_provider_pid_returns_pane_pid_when_pane_is_claude_tui`.)
- **Wrapper mode:** the pane foreground is the agentdesk wrapper; the
  Codex CLI is a child. The resolver returns the child PID. (Original test
  `select_provider_pid_still_finds_wrapped_provider_descendant`.)

Both behaviours are defined in `turn_stop/process_table.rs`. The TUI-mode
guard in `turn_stop/mod.rs` (`hard_stop_pid_for_unresponsive_provider`)
skips the hard stop if the candidate kill PID is `pane_pid`
so SIGKILL never tears down the pane underneath a cooperatively
stoppable Codex TUI.

## Codex interactive interrupt sequence

When `/stop` is received while Codex TUI is running:

1. `interrupt_on` sends `Escape` through `TmuxHost::interrupt_keys`,
   as specified by `provider_turn_interrupt_plan` for Codex.
2. The SIGINT fallback also fires on the resolved provider PID as
   defense-in-depth (`fallback_sigint_pid_for_provider` returns
   `provider_pid` for `ProviderKind::Codex`).
3. `cancel_active_token` flips the cancel flag after the interrupt
   is delivered (ordering invariant, #1218).
4. `RelaySuppressionSender` drops all subsequent rollout frames.
5. If Codex does not return to the readiness prompt within
   `PROVIDER_HARD_STOP_GRACE` (1.5s) and the cleanup policy is
   `PreserveSession*`, `hard_stop_pid_for_unresponsive_provider`
   skips the SIGKILL because the candidate PID equals `pane_pid`
   (TUI-mode guard; killing it would tear down the session).

## What this ADR explicitly does NOT do

- Migrate `execute_command_simple_with_timeout` to cancel-aware exec
  (covered by #2249 / #2250).
- Re-define the cancel infrastructure (cancel tombstones, restart-mode
  handshake, watcher replacement). Those are owned by
  `relay-state-contract.md` and the `#1222` family.

## Test coverage

The original regression tests and the code paths they covered were

- `relay_suppression_drops_post_cancel_output` (rollout_tail.rs) —
  appends a post-cancel assistant text to a live rollout and asserts no
  `Text` or `Done` frame is delivered downstream.
- `select_provider_pid_returns_pane_pid_when_pane_is_claude_tui`
  (turn_stop/process_table.rs, #1260 / #2163) — direct-TUI pane PID resolution
  (Claude).
- `select_provider_pid_returns_pane_pid_when_pane_is_codex_tui`
  (turn_stop/process_table.rs, #2172) — direct-TUI pane PID resolution (Codex).
- `select_provider_pid_still_finds_wrapped_provider_descendant`
  (turn_stop/process_table.rs) — wrapper child PID resolution.
- `stop_active_turn_runs_interrupt_before_cancel`
  (turn_stop/mod.rs, #1218) — interrupt-before-cancel ordering invariant.
- `codex_stop_hook_emits_done_before_drain`
  (rollout_tail.rs, #2585) — stop hook fires as the primary completion
  signal and triggers immediate Done without waiting for heuristic drain.

Any change to the cancel boundary must update this ADR and the
corresponding tests in the same change.
