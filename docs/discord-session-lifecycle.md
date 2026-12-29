# Discord Session Lifecycle

AgentDesk separates Discord session lifecycle actions into four categories:

- `soft clear`: clear visible conversation state and provider session reuse. User action such as `/clear`.
- `hard reset`: reset provider/model state.
- `force-kill`: immediately terminate unhealthy runtime state. Use this for deadlock, auth failure, prompt-too-long, and comparable hard-stop reasons.
- `auto cleanup`: system-driven cleanup for stale or expired sessions. This is distinct from `force-kill` even if it shares the same low-level stop path.

Current contract:

- `/stop`, `!stop`, `/skill stop`, and turn-cancel APIs cancel the active turn.
- Idle cleanup closes a session after `session_idle.close_minutes` (90 by default) without checking the terminal composer, so text typed there but not sent can be lost. The conversation is kept.
- Repeated lifecycle alerts are deduped in `message_outbox` by `(target, reason_code, session_key)` within a short TTL.

## Starting a conversation

Claude, Codex and agy use [the agent’s default computer](operations/agent-execution-node.md)
for new official-mode conversations unless a channel choice or output home takes precedence.
A thread can inherit its parent's mode and placement
policy. The server checks ownership and tracks delivery separately for each thread.

```mermaid
stateDiagram-v2
    [*] --> Received
    Received --> Continuing: Existing execution owner
    Received --> NeedsOfficialMode: Screen mode with a Windows default
    Received --> Assigned: New official conversation with a /node choice or agent default
    Assigned --> Waiting: Target unavailable or incompatible
    Waiting --> Assigned: Recheck placement and availability before the first start
    Assigned --> Running: Worker verifies ownership and generation
```

Changing the agent default leaves running conversations on their current computer.
A waiting first message follows the updated default. Clearing the default returns it
to the original execution site without requiring a new message.
After a screen-mode refusal, select official mode in `/tuimode` and resend the message.

## Disconnecting an external session

`agentdesk unbind`, the [unbind API](../src/server/routes/session_termination.rs) and a Discord thread deletion
request the same release. Changing conversations in the original window also requests release. Closing
that window alone lets AgentDesk resume the conversation in the thread.

The request survives a restart. AgentDesk waits for the current answer and any pending posts to settle,
then clears the execution record and session IDs, releases input ownership and queues the notice in one
transaction. The old thread stops accepting input. You can [bind the same conversation](design/i11414-bind-session.design.md)
to a new thread.

At startup, AgentDesk checks older threads that predate the release marker. It records the release once
when the local execution is retired, the session is disconnected and the matching owner has released it.
Unreadable records, conflicting owners and executions belonging to another computer stay on hold.

## Discord typing (Refs #10926)

For each execution and source, `tui_o/turn_mode.rs` tracks the latest instruction position plus one (M) and the last one closed (K). Both start at zero. Discord typing is active while M > K. Input admission and queue ownership still use their own turn evidence.

| Signal | Effect | Entry point under `src/services` |
|---|---|---|
| Claude parent prompt, task notification or manual compaction, Codex turn start or continuation | Advance M. Local settings, Poll results and child queue entries leave it unchanged. | `tui_o/writer/input_facts.rs` · `fold` |
| End record, matching final Stop or root entering rest | Set K to M. Ignore repeated rest and reports older than the instruction. | `chat/watch/activity.rs` · `HostReading::observe` |
| Restart or partial read | Preserve the last display for the same source during a reload. Apply current rest once after catching up. | `chat/watch/activity.rs` · `judge_with_policy` |
| No bound source yet | Advance M only on a directly observed rest to working transition. | `chat/watch/activity.rs` · `HostReading::observe` |
| Confirmed ACP write or matching agy screen input | Advance M. Close on terminal result, completed screen reply or controller loss. | `agy_acp/relay/recorded_turn.rs` · `TurnDisplay`, `TypingOwner` |
| Relay recovery | Only the owning bot can refresh an open public turn. Missing bot information and silent turns stay off. | `chat/watch/supervisor.rs` · `LiveEffects::relay_typing` |

`chat/watch/supervisor.rs` cancels pending sends and retries on close or replacement. The six-second refresh interval never decides when a turn ends.

## Turn state signals (Refs #8081, #8603)

AgentDesk publishes `working`, `done`, `idle` or `blocked` in `channel_presence` on
`GET /api/cluster/nodes`. A channel can be `blocked` without a Discord button.

- **Screen mode** (`/tuimode on`) uses OSC 7501 from the session host. AgentDesk does not read the words on the screen. Earlier server runs on hc and rex saw Claude and Codex report `osc_working` and `osc_done`.
- **Official mode** (`/tuimode off`) uses the recorded Agent Client Protocol (ACP) turn. Earlier agy server runs saw `working` and `done`. A successful reply can end the turn even when it asks the user a question.

**Live** covers the isolated server check on 2026-12-28. **Channel** covers separate observations in actual Discord channels on the same date.
**Earlier** identifies previous measurements. **Code** describes behavior inferred from the implementation.
**Unsupported** means the session has no Discord choice buttons for that case.
A run without a prompt leaves button display unverified.

| Provider and mode | Permission request → Discord | Question → Discord |
| --- | --- | --- |
| Claude · screen | **Channel** · The permission card appeared at `blocked`. Choosing `이번 한 번 허용` disabled both buttons, ran the command and produced one reply. Choosing `거절` left the command unexecuted and ended the turn as interrupted. The next message worked normally. | **Live** · `AskUserQuestion` produced `blocked`, `kind=question` (`osc_question`). The channel and thread cards both showed two active buttons, `1. Mint` and `2. Plum`. **Earlier** · The rex server also saw `blocked`. |
| Codex · screen | **Live** · No prompt. **Earlier** · A read-only session on rex asked to run outside its sandbox and reported `blocked`, `kind=permission`. On hc, only an isolated host showed this signal. Buttons unsupported. | **Live** · After `request_user_input_async` the host reported `done`, the channel showed `blocked` and Discord displayed the options as text. **Channel** · A bound thread also showed only text before #11414. **Code** · A single unanswered asynchronous question offers buttons while the turn runs and after it ends. **Live, 2026-12-29** · While the turn kept running, each asynchronous question showed one card with two active, correctly named buttons, on hc in the parent channel and in threads and on rex in one thread. A text reply disabled the buttons and produced one answer. A card stayed active after its turn ended. After an AgentDesk restart, the old card's buttons were off and one new card was active. No button was pressed. |
| agy · screen | **Earlier** · A folder trust prompt produced `blocked`, `kind=permission`. AgentDesk holds input and directs the user to the terminal. Buttons unsupported. | **Channel** · The state changed from `working` to `blocked`. Discord directed the user to answer in the terminal and showed no buttons. Sending another message left the channel at `blocked`. |
| Claude · official | **Code** · Claude starts with `bypassPermissions`. The relay answers ACP permission requests. Buttons unsupported. | **Channel** · The question arrived as text and the turn reached `done` without buttons. Replying in the next message continued the conversation. **Code** · The [adapter](design/i8834-official-protocol-relay.design.md#85-화면-모드가-실행-때-주는-값과의-대응) disables `AskUserQuestion`. |
| Codex · official | **Code** · Codex starts with `agent-full-access`. The relay answers ACP permission requests. Buttons unsupported. | **Channel** · The question arrived as text and the turn reached `done` without buttons. Replying in the next message continued the conversation. **Code** · A structured Codex `elicitation/create` form can offer choices. **Channel, 2026-12-29** · In a thread, three of three asynchronous forms showed one card with active buttons. One click after the question turn ended disabled the buttons, kept the selected label on the card and produced one reply. Answering another form with a text message closed its card and produced one reply. The synchronous `request_user_input` tool was unavailable in the session tested. |
| agy · official | **Earlier** · No prompt with permission checks skipped. **Code** · The relay answers ACP permission requests. Buttons unsupported. | **Earlier** · agy asked in ordinary text and ended the turn at `done`. Buttons unsupported. |
| Thread | A thread can inherit the parent mode and binding. **Live** · The two command trials in separate test threads ended at `done` without a permission card. | **Live** · Each provider tested (Claude and Codex) showed the same choices in the thread and parent channel. A human answer in a thread remains unverified. |

### Prompt cards

A Claude or Codex screen session with a database pool can show a card for an open OSC 7501
`blocked` window. The [card handler](../src/services/discord/session_choice.rs) rejects bot clicks
and clicks outside a guild. It checks the execution owner again before sending a choice.

- **Claude** matches the window to a unique `PreToolUse` and `PermissionRequest` pair for that execution. Without a match the card directs the user to the terminal. A complete Bash command can be allowed once or refused. Other matched permission requests offer refusal only. For one single-select question with 1–9 options, the title and ordered labels must match and the question must fit on the card.
- **Codex screen** uses the session record for the question and its options. A synchronous `request_user_input` requires a live `blocked` window with `kind=question`. The selected number and Enter go to that window. An unanswered agent message with `delivery=async` can open a card during `working`, `done` or `idle`. The same card stays active across those transitions. A click submits the label as user text. The card acknowledges the selected label when the session host confirms text submission. An uncertain submission keeps the warning. Permission and folder trust prompts cannot receive a question answer.
- **Codex official** uses the [recorded relay](../src/services/agy_acp/relay/recorded_turn.rs) for a single, non-secret form with enumerated answers. The reply contains the field ID and the selected value. The adapter continues the conversation. Plain text and free responses have no choice buttons.
- **Official permissions** still use `session/request_permission`. A pending request on the active turn can briefly show `blocked`. The relay selects an approval only for a matching session with an available option and no cancellation in progress. Otherwise it cancels the request.

### Question card transitions

```mermaid
stateDiagram-v2
    [*] --> Absent
    Absent --> Open: Eligible question including an unanswered async question while working
    Open --> Open: Same question across turn end, restart or updated details
    Open --> Clicked: First valid human click
    Clicked --> Sending: Claim and recheck
    Sending --> Open: Input explicitly refused
    Open --> Closed: Answered elsewhere or source changed
    Clicked --> Closed: Source changed before dispatch
    Sending --> Closed: Submitted or outcome uncertain
    Closed --> Closed: Same async question still pending after submission
    Closed --> Absent: Source retires or changes
```

| Event | Absent | Open | Clicked | Sending | Closed |
| --- | --- | --- | --- | --- | --- |
| Eligible question | Publish disabled, then enable after storage | Refresh the same question | Keep first pick | Keep claim | Retire before another question |
| Unanswered async question while working or after turn end | Open if eligible | Keep the same card | Keep first pick | Never replay | Stay closed |
| Valid human click | Ignore | Save first pick | Ignore | Ignore | Ignore |
| Bot, stale or duplicate click | Ignore | Ignore | Ignore | Ignore | Ignore |
| Dispatch with matching source | Stay absent | Wait | Claim once | Never replay | Stay closed |
| Text answer, changed question, lost ownership or new session | Stay absent | Close | Close | Close without retry | Stay closed |
| Explicit refusal before input | Stay absent | Wait | Wait | Reopen with new revision | Stay closed |
| Submitted or uncertain outcome | Stay absent | Wait | Wait | Close | Stay closed |
| Recover stored card | Stay absent | Revalidate or retire | Retire | Close without replay | Keep closed for the same pending async question |
| Disable buttons and retire | Stay absent | Wait | Wait | Wait | Disable on close and retain only while the same async question is pending |

### What the live check covered

The isolated [test instance](dev-instance.md) ran Claude and Codex in screen mode on Linux with Herdr Core and CI build `69c92f34a2`. It does not register
`/tuimode` and has no agy binding. The channel observations above were collected separately. The test compared the host status, server presence and Discord
components from the provider bot. The driver did not click any buttons.

Both screen sessions normally skip approvals. The isolated Claude launch also disables folder settings.
With a folder `ask` rule, Claude returned the requested output. With a command rule requesting a
prompt, Codex replied `UNAVAILABLE`. Neither result verifies a permission button. Claude also entered
plan mode without a prompt. Codex reported that the synchronous question tool was unavailable.

The captured hooks in `tests/fixtures/hook_payload/claude-2.1.283.json` and
`codex-0.169.0.json` show ordinary turn events such as `UserPromptSubmit` and
`Stop`. The `permission_request` entry in `codex-0.157.1.json` appears in
`trusted_hashes`. None of these records shows a permission request or a question.

The following tests use simulated signals.

- Claude and threads in `src/services/discord/button_cards/tests.rs` — `a_permission_window_is_one_card_that_allows_once_or_refuses_pg`, `a_question_card_gains_its_real_options_when_the_details_arrive_pg`, and `a_thread_answer_is_not_sent_once_another_node_owns_its_execution_pg`.
- Codex cards in `src/services/discord/button_cards/tests.rs` — `codex_thread_question_after_done_accepts_one_click_and_retires_on_text_pg` covers both core hosts, a running turn waiting in `sleep`, turn end before a click, text replies, duplicate clicks, receipt of the label, restart and synchronous selection. `codex_form_returns_one_answer_even_after_end_turn` in `src/services/chat/answer/agy/relay_tests/streams.rs` checks the reply at the ACP peer.
- Codex in `src/services/codex/hosted_turn/busy_tests.rs` — `a_codex_question_accepts_input_only_when_approvals_are_skipped` varies the OSC kind, launch options and permission hook. `codex_async_question_waits_after_the_turn_ends_and_yields_to_the_next_input_pg` in `src/services/chat/watch/activity_tests.rs` covers the pending question on hc and rex.
- agy in `src/services/chat/answer/agy/relay_tests/streams.rs` — `permission_during_an_autonomous_turn_is_answered_once` uses a simulated ACP peer. `a_screen_turn_delivers_only_its_own_answer_and_never_types_into_a_question` in `src/services/agy_acp/lifecycle_tests.rs` covers a blocked terminal.
