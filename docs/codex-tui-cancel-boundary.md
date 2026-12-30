# Codex TUI Cancel Boundary and Relay Suppression

Issue: #2172
Related issues include #2173, #2175, #2249 and #2250.

This ADR defines the contract for what happens when a user cancels an
in-flight Codex TUI turn — where the cancel signal stops propagating,
which side-effects fire exactly once, and what the user sees in Discord.

It complements `docs/codex-exec-policy.md`: that ADR classifies which
runtime paths may use `codex exec --json`. This one defines, for the
Direct TUI path specifically, where cancel terminates.

The stop starts in `src/services/chat/stop/judged_stop.rs`.
`RelaySuppressionSender` in `src/services/codex_tui/rollout_tail.rs`
checks cancellation before forwarding each frame.

## What `/stop` actually means for Codex TUI

**Stop can end every background command in the same Codex TUI.** This
includes a development server or other job you deliberately left running
in an earlier turn. Keep work that must survive in a separate terminal.

When you press **Stop** or use AgentDesk’s `/stop` during a turn, AgentDesk
asks the host to interrupt that turn. On Herdr Core with Codex TUI 0.180.0,
it also submits Codex’s own `/stop` once after confirming that Escape
interrupted the same turn. Codex closes the background terminals it manages,
including those left by earlier turns. AgentDesk does not send a process
signal to those commands.

The extra command is skipped if the turn ended normally, a new input or
turn appeared, permission is pending, or the target or interruption cannot
be confirmed. Rex keeps the existing interrupt because it cannot condition
the submission on an idle prompt. Unverified versions keep the existing
interrupt too. Steering with a new message, switching modes and server
cancellation never request this extra command.

A notice such as “이 대화에서 돌던 명령 2개도 함께 멈췄어요.” counts commands
observed before Escape only when all have exited and no commands remain.
The reply and cancellation card share this result. If a command is still
running or the count is unknown, both keep their usual wording.
Use `/ps` at the empty Codex prompt to check what is still
running. If there is no active turn, you can enter `/stop` there yourself
to close all remaining background terminals.

In two direct Codex TUI 0.180.0 tests, Escape alone left a 90-second command
running for over 88 more seconds. In both trials with Escape followed by
`/stop`, the current command and the earlier job ended within 0.60 seconds.
A control job in a separate TUI kept running. These measurements cover
direct terminal input. The host’s acknowledgement alone cannot confirm exit.

For a named hosted turn on hc or rex, the stop is judged against its channel,
binding and turn identity. Only the host-owned interrupt path may send
Escape. A refused target stays intact. For an unnamed turn, `PreserveSession`
publishes the token cancellation without signaling the child or starting a
grace timer. Explicit destructive cleanup remains separate.
`kill_pid_tree_guarded` in `src/services/provider/cancel_token_cleanup/executor.rs`
handles the captured PID. The old process-table SIGINT fallback was removed
without a replacement signal.

### Other providers

- **Claude TUI** sends the host interrupt only. Whether a background job survives is unknown (`src/services/session_host/hosted_run.rs`, `HostedRun::interrupt`).
- **Claude official protocol** sends `session/cancel` for the active prompt. Background job cleanup is unknown (`src/services/agy_acp/relay/cancel.rs` and `src/services/agy_acp/wire.rs`).
- **Codex official protocol** sends `session/cancel` for the active prompt. Background job cleanup is unknown (`src/services/agy_acp/relay/cancel.rs` and `src/services/agy_acp/wire.rs`).

## Cancel/completion priority

`tail_rollout_file_from_offset` reads one hosted turn. It returns an error before it
reads the file when the turn holds no stop state (no `CancelToken`, or a token that
`prepare_hosted_interrupt` was not called on). Otherwise the read ends only on:

1. **User cancel.** `cancel_requested(cancel_token)` returns `true`.
   - This is the relay boundary. See "Relay suppression" below.
2. **The turn's own terminal record.** `task_complete`, `turn_aborted` or a terminal
   error that belongs to the turn the rollout opened. The tail emits
   `StreamMessage::CodexTuiTerminalDone` and returns `ReadOutputResult::Completed`.
3. **Provider death before the input was written.** The tail returns
   `ReadOutputResult::SessionDied` with the end of the last complete record. After the
   input went to an execution, the row pass settles a dead provider's turn instead.

A Stop hook, a quiet period, a composer screen or a deadline does not end the read
(#9307).

## Relay suppression — the cancel boundary

`tail_rollout_file_from_offset` is the single producer for
Codex TUI rollout-derived `StreamMessage`s.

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
  read after cancel is guaranteed not to reach the receiver).

## Test coverage

Regression tests for the surviving behavior:

- `relay_suppression_drops_post_cancel_output` (rollout_tail.rs) —
  appends a post-cancel assistant text to a live rollout and asserts no
  `Text` or `Done` frame is delivered downstream.
- `a_recorded_agy_stop_reports_no_missing_process_target`
  (src/services/chat/stop/stop_host_tests.rs) checks that unnamed stops cancel the token,
  leave the child alive and do not log an error, with or without a bound PID.

- `a_hosted_codex_turn_ends_only_on_its_own_rollout_terminal` and
  `a_tail_without_its_stop_state_is_refused_before_reading`
  (`src/services/codex_tui/rollout_tail/parser/hosted_terminal_tests.rs`, #9307) — the ends of a read and the
  refusal of a turn without its stop state.

Any change to the cancel boundary must update this ADR and the
corresponding tests in the same change.
