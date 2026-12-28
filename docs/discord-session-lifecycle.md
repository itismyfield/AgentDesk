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

## Turn state signals (Refs #8081, #8603)

AgentDesk publishes `working`, `done`, `idle` or `blocked` in `channel_presence` on
`GET /api/cluster/nodes`. A channel can be `blocked` without a Discord button.

- **Screen mode** (`/tuimode on`) uses OSC 7501 from the session host. AgentDesk does not read the words on the screen. Earlier server runs on hc and rex saw Claude and Codex report `osc_working` and `osc_done`.
- **Official mode** (`/tuimode off`) uses the recorded Agent Client Protocol (ACP) turn. Earlier agy server runs saw `working` and `done`. A successful reply can end the turn even when it asks the user a question.

**Live** marks observations from the isolated server on 2026-12-28 (Linux, Herdr Core, CI build `69c92f34a2`).
**Earlier** identifies previous measurements. **Code** describes behavior inferred from the implementation.
**Unsupported** means the session has no Discord choice buttons for that case.
A run without a prompt leaves button display unverified.

| Provider and mode | Permission request → Discord | Question → Discord |
| --- | --- | --- |
| Claude · screen | **Live** · No prompt. **Earlier** · A folder `ask` rule on hc produced `blocked`, `kind=permission` (`osc_permission`) and a card. No rex capture. **Code** · A matching Bash command can offer `이번 한 번 허용` and `거절`. | **Live** · `AskUserQuestion` produced `blocked`, `kind=question` (`osc_question`). The channel and thread cards both showed two active buttons, `1. Mint` and `2. Plum`. **Earlier** · The rex server also saw `blocked`. |
| Codex · screen | **Live** · No prompt. **Earlier** · A read-only session on rex asked to run outside its sandbox and reported `blocked`, `kind=permission`. On hc, only an isolated host showed this signal. Buttons unsupported. | **Live** · After `request_user_input_async`, hc reported `done` and the server reported `blocked`. Discord showed both options as text. Buttons unsupported. **Earlier** · The hc and rex servers also kept the question blocked. Only an isolated host showed synchronous `request_user_input` as `blocked`, `kind=question`. |
| agy · screen | **Earlier** · A folder trust prompt produced `blocked`, `kind=permission`. AgentDesk holds input and directs the user to the terminal. Buttons unsupported. | **Code** · On `blocked`, `kind=question`, AgentDesk holds input and asks the user to answer in the terminal. No live question capture. Buttons unsupported. |
| Claude · official | **Code** · Claude starts with `bypassPermissions`. The relay answers ACP permission requests. Buttons unsupported. | **Code** · The [adapter](design/i8834-official-protocol-relay.design.md#85-화면-모드가-실행-때-주는-값과의-대응) disables `AskUserQuestion`. Questions and replies use text. Buttons unsupported. |
| Codex · official | **Code** · Codex starts with `agent-full-access`. The relay answers ACP permission requests. Buttons unsupported. | **Code** · The relay has no ACP question handler. A message can carry a question as text. Buttons unsupported. |
| agy · official | **Earlier** · No prompt with permission checks skipped. **Code** · The relay answers ACP permission requests. Buttons unsupported. | **Earlier** · agy asked in ordinary text and ended the turn at `done`. Buttons unsupported. |
| Thread | A thread can inherit the parent mode and binding. **Live** · The two command trials in separate test threads ended at `done` without a permission card. | **Live** · Each provider tested (Claude and Codex) showed the same choices in the thread and parent channel. A human answer in a thread remains unverified. |

### Prompt cards

A Claude or Codex screen session with a database pool can show a card for an open OSC 7501
`blocked` window. The [card handler](../src/services/discord/session_choice.rs) rejects bot clicks
and clicks outside a guild. It checks the execution owner again before sending a choice.

- **Claude** matches the window to a unique `PreToolUse` and `PermissionRequest` pair for that execution. Without a match the card directs the user to the terminal. A complete Bash command can be allowed once or refused. Other matched permission requests offer refusal only. For one single-select question with 1–9 options, the title and ordered labels must match and the question must fit on the card.
- **Codex** can show a terminal instruction card for a blocked window on an active project item. After the turn ends, a pending asynchronous question keeps a live session at `blocked` (`osc_question`) until new input. It does not open a choice card. A recent `PermissionRequest` holds input for two seconds. During a synchronous question, the input path checks that the run skips approvals.
- **Official mode** routes `session/request_permission` to [the ACP relay](../src/services/agy_acp/relay/recorded_turn.rs). A pending request on the active turn can briefly show `blocked`. The relay selects an approval only for a matching session with an available option and no cancellation in progress. Otherwise it cancels the request. Other request methods receive `METHOD_NOT_FOUND`.

### What the live check covered

The [test instance](dev-instance.md) ran Claude and Codex in screen mode. It does not register
`/tuimode` and has no agy binding. The official rows and [agy screen observations](design/i8834-official-protocol-relay.design.md)
therefore use existing evidence. The test compared the host status, server presence and Discord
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

- Claude and threads in `src/services/discord/chat_cards/tests.rs` — `a_permission_window_is_one_card_that_allows_once_or_refuses_pg`, `a_question_card_gains_its_real_options_when_the_details_arrive_pg`, and `a_thread_answer_is_not_sent_once_another_node_owns_its_execution_pg`.
- Codex in `src/services/codex/hosted_turn/busy_tests.rs` — `a_codex_question_accepts_input_only_when_approvals_are_skipped` varies the OSC kind, launch options and permission hook. `codex_async_question_waits_after_the_turn_ends_and_yields_to_the_next_input_pg` in `src/services/discord/turn_presence/activity_tests.rs` covers the pending question on hc and rex.
- agy in `src/services/discord/agy_delivery/relay_tests/streams.rs` — `permission_during_an_autonomous_turn_is_answered_once` uses a simulated ACP peer. `a_screen_turn_delivers_only_its_own_answer_and_never_types_into_a_question` in `src/services/agy_acp/lifecycle_tests.rs` covers a blocked terminal.
