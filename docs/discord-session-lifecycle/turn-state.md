# Turn state signals (Refs #8081, #8603)

AgentDesk publishes `working`, `done`, `idle` or `blocked` in `channel_presence` on
`GET /api/cluster/nodes`. A channel can be `blocked` without a Discord button.

- **Screen mode** (`/tuimode on`) uses OSC 7501 from the session host. AgentDesk uses the structured host status and the recorded execution to identify a folder prompt. On Herdr Core it also reads the visible screen for [model menus](screen-menus.md). Earlier server runs on hc and rex saw Claude and Codex report `osc_working` and `osc_done`.
- **Official mode** (`/tuimode off`) uses the recorded Agent Client Protocol (ACP) turn. Earlier agy server runs saw `working` and `done`. A successful reply can end the turn even when it asks the user a question.

## Permission and question signals by provider

For the current choices by prompt type, see [Where to answer](prompt-cards.md#where-to-answer).

**Live** covers the isolated server check on 2026-12-28. **Channel** covers separate observations in actual Discord channels on the same date.
**Earlier** identifies previous measurements. **Code** describes behavior inferred from the implementation.
**Unsupported** means the session has no Discord choice buttons for that case.
A run without a prompt leaves button display unverified.

| Provider and mode | Permission request → Discord | Question → Discord |
| --- | --- | --- |
| Claude · screen | **Channel** · The permission card appeared at `blocked`. Choosing `이번 한 번 허용` disabled both buttons, ran the command and produced one reply. Choosing `거절` left the command unexecuted and ended the turn as interrupted. The next message worked normally. | **Live** · `AskUserQuestion` produced `blocked`, `kind=question` (`osc_question`). The channel and thread cards both showed two active buttons, `1. Mint` and `2. Plum`. **Earlier** · The rex server also saw `blocked`. |
| Codex · screen | **Live** · No prompt. **Earlier** · A read-only session on rex asked to run outside its sandbox and reported `blocked`, `kind=permission`. On hc, only an isolated host showed this signal. **Code** · The host can report a folder choice through `startup/trust`. A live `PermissionRequest` hook lets an authorized person allow the full, reviewable command once or refuse it. Expiry denies the request once and closes the card. A permission status alone directs you to the terminal. | **Live** · After `request_user_input_async` the host reported `done`, the channel showed `blocked` and Discord displayed the options as text. **Channel** · A bound thread also showed only text before #11414. **Code** · A single unanswered asynchronous question offers buttons while the turn runs and after it ends. **Live, 2026-12-29** · While the turn kept running, each asynchronous question showed one card with two active, correctly named buttons, on hc in the parent channel and in threads and on rex in one thread. A text reply disabled the buttons and produced one answer. A card stayed active after its turn ended. After an AgentDesk restart, the old card's buttons were off and one new card was active. No button was pressed. |
| agy · screen | **Earlier** · A folder trust prompt produced `blocked`, `kind=permission`. **Code** · A `Trust this folder?` status opens a notice card. Choose in the terminal because agy omits the folder and choices from the status. | **Channel** · The state changed from `working` to `blocked`. Discord directed the user to answer in the terminal and showed no buttons. Sending another message left the channel at `blocked`. |
| Claude · official | **Code** · Project stages using a cswap account request `auto` on launch and resume. Other sessions start with `bypassPermissions`. The relay offers buttons for permission requests except explicit plan exits. | **Channel** · The question arrived as text and the turn reached `done` without buttons. Replying in the next message continued the conversation. **Code** · A supported `elicitation/create` form opens a card for each field. This includes the retry offer after a refusal and forms from MCP servers. |
| Codex · official | **Code** · Codex starts with `agent-full-access`. The relay offers buttons for permission requests except explicit plan exits. | **Channel** · The question arrived as text and the turn reached `done` without buttons. Replying in the next message continued the conversation. **Code** · A structured Codex `elicitation/create` form can offer choices. This includes MCP server forms and questions with a time limit. **Channel, 2026-12-29** · In a thread, three of three asynchronous forms showed one card with active buttons. One click after the question turn ended disabled the buttons, kept the selected label on the card and produced one reply. Answering another form with a text message closed its card and produced one reply. The synchronous `request_user_input` tool was unavailable in the session tested. |
| agy · official | **Earlier** · No prompt with permission checks skipped. **Code** · The relay offers buttons for permission requests except explicit plan exits. | **Earlier** · agy asked in ordinary text and ended the turn at `done`. **Code** · A structured `elicitation/create` form can offer buttons, a multiple-selection menu or a written answer for each field. |
| Thread | A thread can inherit the parent mode and binding. **Live** · The two command trials in separate test threads ended at `done` without a permission card. | **Live** · Claude and Codex showed the same choices in the thread and parent channel. **Channel, 2026-12-30** · A user chose one answer in a Claude thread and one in a Codex thread. Each choice produced one reply ([#12631](https://github.com/itismyfield/AgentDesk/issues/12631)). |

## What the live check covered

The isolated [test instance](../dev-instance.md) ran Claude and Codex in screen mode on Linux with Herdr Core and CI build `69c92f34a2`. It does not register
`/tuimode` and has no agy binding. The channel observations above were collected separately. The test compared the host status, server presence and Discord
components from the provider bot. The driver did not click any buttons.

Both screen sessions normally skip approvals. The isolated Claude launch also disables folder settings.
With a folder `ask` rule, Claude returned the requested output. With a command rule requesting a
prompt, Codex replied `UNAVAILABLE`. Neither result verifies a permission button. Claude also entered
plan mode without a prompt. Codex reported that the synchronous question tool was unavailable.
A default Codex run that skips approval and sends no permission request produces no permission card.

The captured hooks in `tests/fixtures/hook_payload/claude-2.1.283.json` and
`codex-0.169.0.json` show ordinary turn events such as `UserPromptSubmit` and
`Stop`. The `permission_request` entry in `codex-0.157.1.json` appears in
`trusted_hashes`. None of these records shows a permission request or a question.

The following tests use simulated signals.

- Claude and threads in `src/services/discord/button_cards/tests.rs` — `a_pending_folder_trust_checks_the_same_host_and_directory_pg`, `edit_contents_are_not_public_pg`, `a_permission_window_is_one_card_that_allows_once_or_refuses_pg`, `a_question_card_gains_its_real_options_when_the_details_arrive_pg`, and `a_thread_answer_is_not_sent_once_another_node_owns_its_execution_pg`.
- [Codex screen permission tests](../../src/services/discord/button_cards/tests.rs) — `codex_permission_buttons_answer_the_waiting_hook_once_pg` checks authorized choices, a separate pending Claude request, denial on expiry or `Stop`, card closure and duplicate clicks. `codex_permission_without_options_waits_for_terminal_input_pg` checks that a status alone shows terminal instructions without buttons or keystrokes.
- Codex cards in `src/services/discord/button_cards/tests.rs` — `codex_thread_question_after_done_accepts_one_click_and_retires_on_text_pg` covers both core hosts, a running turn waiting in `sleep`, turn end before a click, text replies, duplicate clicks, receipt of the label, restart and synchronous selection. `codex_form_returns_one_answer_even_after_end_turn` in `src/services/chat/answer/agy/relay_tests/streams.rs` checks the reply at the ACP peer.
- Codex in `src/services/codex/hosted_turn/busy_tests.rs` — `a_codex_question_accepts_input_only_when_approvals_are_skipped` varies the OSC kind, launch options and permission hook. `codex_async_question_waits_after_the_turn_ends_and_yields_to_the_next_input_pg` in `src/services/chat/watch/activity_tests.rs` covers the pending question on hc and rex.
- agy in `src/services/chat/answer/agy/relay_tests/streams.rs` — `official_permissions_wait_for_one_decision_on_the_current_call` and `permission_during_an_autonomous_turn_is_answered_once` use simulated ACP peers. `a_screen_turn_delivers_only_its_own_answer_and_never_types_into_a_question` in `src/services/agy_acp/lifecycle_tests.rs` covers a blocked terminal.

[Discord session lifecycle](../discord-session-lifecycle.md)
