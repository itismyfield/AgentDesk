# Discord Session Lifecycle

AgentDesk separates Discord session lifecycle actions into four categories:

- `soft clear`: clear visible conversation state and provider session reuse. User action such as `/clear`.
- `hard reset`: reset provider/model state.
- `force-kill`: immediately terminate unhealthy runtime state. Use this for deadlock, auth failure, prompt-too-long, and comparable hard-stop reasons.
- `auto cleanup`: system-driven cleanup for stale or expired sessions. This is distinct from `force-kill` even if it shares the same low-level stop path.

Current contract:

- `/stop`, `!stop`, `/skill stop`, and turn-cancel APIs cancel the active turn.
- Idle cleanup closes a session after `session_idle.close_minutes` (30 by default, including structured connections) without checking the terminal composer, so text typed there but not sent can be lost. The conversation is kept.
- Repeated lifecycle alerts are deduped in `message_outbox` by `(target, reason_code, session_key)` within a short TTL.

## Starting a conversation

Claude Code and Codex start in official mode (ACP) unless a channel or provider selects a terminal. A new thread inherits the parent’s saved choice, even when the parent still has a live session in another mode. A choice saved in the thread takes priority. A bound terminal stays on screen. Changing the default leaves live sessions in place. The next launch uses the new default and resumes the saved conversation when available.

Use `/tuimode on` to select screen mode and `/tuimode off` to return to official mode. To change the default for one provider, set `providers.<provider>.runtime` to `tui` or remove that key to use ACP, then restart. A channel with `agents[].channels.<kind>.runtime` set to `tui` still requests screen mode. Saved chat choices take priority over both settings. The top-level `runtime` section controls timeouts separately. Windows runs local sessions in official mode.

If the CLI or adapter is missing or too old, AgentDesk keeps the input during retries. If retries run out, the channel receives a notice that the original was kept. Fix the installation before resending that input.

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

- **Screen mode** (`/tuimode on`) uses OSC 7501 from the session host. AgentDesk uses the structured host status and the recorded execution to identify a folder prompt. On Herdr Core it also reads the visible screen for [model menus](#where-to-answer). Earlier server runs on hc and rex saw Claude and Codex report `osc_working` and `osc_done`.
- **Official mode** (`/tuimode off`) uses the recorded Agent Client Protocol (ACP) turn. Earlier agy server runs saw `working` and `done`. A successful reply can end the turn even when it asks the user a question.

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

### Prompt cards

A Claude, Codex or agy session with a database pool can show a card for an open OSC 7501
`blocked` window. The [card handler](../src/services/discord/session_choice.rs) accepts a Discord
button click or menu selection from the owner or an explicitly allowed user. It checks the application, author,
guild, channel, message and card revision. It rejects bots, system users and webhooks. Before
dispatch it checks the user, bot, guild, channel binding and execution owner again.
Threads use the same handler. It can check the parent for access and binding, but the
card and answer stay in the thread. Questions an AI asks with its question tool also appear in the
phone app, where the device owner's answer goes through the same checks. A question takes one answer
from either place, and its result stays listed for 24 hours. Permission and folder trust prompts
never appear in the app.

#### Where to answer

AgentDesk identifies prompts from [host status](../src/services/session_host/model.rs),
[Claude hooks](../src/services/claude_tui/hook_server/hook_event.rs), [Codex records](../src/services/tui_o/writer/input_facts.rs)
and [ACP requests](../src/services/agy_acp/relay/recorded_turn.rs). **Terminal** means you
need to open the session on the computer running it if that prompt appears. A provider
can display a menu without reporting its options or even a `blocked` state.

On Herdr Core, AgentDesk offers buttons only for a matching
[menu layout](../src/services/chat/watch/activity/choice_window.rs) at the bottom of the screen.
The session must be bound and internally managed, with no permission hook open.
AgentDesk reads a Claude `dialog open` prompt once per report, even if the layout
does not match. A model menu can open while the session stays idle, so AgentDesk
checks for menus on each idle or done observation. A screen card never holds
ordinary chat messages or extends a wait. The provider's status can still delay delivery.
Only an authorized person can choose. AgentDesk never selects a default or grants blanket permission.

The agy menu has a search field and no numbers, so the card adds numbers in screen order.
A click moves the cursor from its current row to the chosen row and presses Enter.
AgentDesk reads the menu and
cursor again just before sending those keys. The choice keeps the effort or Orchestrator roles
that agy shows for that row. In agy, Enter also saves the model to its settings file.

When you click a button, AgentDesk checks the question and options again before sending keys.
If the question changed, the card says so and no keys are sent. An incomplete read at
this step preserves the pending click.
The host checks the screen and sends keys in separate operations, so avoid using the
keyboard at the same time. After delivery, AgentDesk checks for a change every 200 ms
for up to five seconds. It uses the host status for Claude dialogs and checks the
menu again while the session stays idle. A closed menu alone cannot confirm which model is active.
When Codex replaces the model list with the five numbered reasoning options, the old
buttons expire and a separate card opens, even if the host timestamp stayed the same.
For Claude and Codex the card sends the number alone. Provider defaults may change. Use the terminal for
session-only controls, fast mode, scrolling and any further menus.

On Herdr Core, Codex 0.180.0 accepted the current model number and then the current
Low reasoning number without Enter. Claude 2.1.358 showed Default as selected after
a session-only choice with `s`. No further question appeared. These observations did
not cover fast mode on or current safeguard and quota menus.

Claude 2.1.358 reports `blocked` with `dialog open` and no kind for its usage limit menu and
for `Session paused` after a safety refusal. If the layout differs, AgentDesk directs you
to the terminal and logs the mismatch without the screen text.
`/model` stays `idle`. The limit menu was opened with `/rate-limit-options`
on a signed-in session that had not reached a limit. The refusal menu was produced with a local
stand-in for the API. In both, one digit closed the menu. A stand-in that returned a limit error
produced the five-hour, weekly, Opus and Sonnet menus. Their second row was `Don’t continue automatically` or
`Wait here, then continue automatically at` followed by the reset time, such as `6am` or `Jan 5, 9am`.
Their third row, `Upgrade your plan`, appears as text.
With a reset days away, the weekly and Sonnet menus opened on their own. With one three hours away,
the five-hour and Opus limits showed a notice with the reset time and the menu opened with `/rate-limit-options`.
A limit or refusal from the real service has not been observed. Choosing `Edit prompt and retry`
puts the prompt back in the terminal input box without sending it.
In the limit menu, only waiting for the reset, continuing or not continuing automatically, and
switching models get buttons. Other rows appear as text because they can involve payment or an
account request.

Codex limit and safeguard menus follow the [screen snapshots published with 0.180.0](https://github.com/openai/codex/tree/rust-v0.180.0/codex-rs/tui/src/chatwidget/snapshots).
They have not been triggered on a live account. The card covers the offer to switch to a
lower-cost model, the request for a higher workspace limit, and the choices after a safety
refusal. A rewrite chosen after a refusal starts a new Codex chat. Menus that add credits
or upgrade a plan stay in the terminal. So does the offer to retry a slow request, which
closes on its own while Codex keeps working.

On macOS, agy 1.6.6 showed seven models under `Switch Model` with the cursor on the current
one. On Herdr Core the status stayed `idle` with the same timestamp while the menu was open, and no
structured request arrived. Up and Down moved one row and wrapped at both ends. In a separate
tmux window, Enter on the current model closed the menu with `Model set to Gemini Neon (Medium)`.
Choosing a different model was not tried in the live CLI.
agy 1.6.7 shows the same menu with its key hints in lowercase, and the card accepts either spelling.
In a tmux window, Up and Down still moved one row and Escape closed the menu.

The release notes built into agy 1.6.7 name recovery menus titled `Quota limit reached`, `Out of AI credits`
and `Upgrade to keep going`, with rows such as `Switch model`, `Not now`, `Use AI credits` and
`Add AI credits`. They say that credit and upgrade rows can finish loading after the menu opens and that
`Switch model` is hidden when no other model family is available. The screen layout, status report
and keys have not been captured, so AgentDesk does not recognize these menus.

No agy menu that waits for a choice after a safety block has been found. The same release notes say
the turn ends with `The response was blocked by content safety filters.`, and in official mode
AgentDesk reports that as a failed turn. A safety block has not been observed in screen mode.
When Auto mode's command safety review asks for approval, that is a tool permission.

Tool permissions cover commands (including dangerous deletions), file access, web and
network access, and other tools. A batch or subagent can make its own request.

| Prompt | Claude | Codex | agy | What, why and how to answer on the card | Buttons for every waiting prompt? |
| --- | --- | --- | --- | --- | --- |
| Folder trust at startup | Trust or refuse for an identified folder | Trust or refuse for `startup/trust` | A notice card appears. Choose in the terminal because agy omits the folder and choices from its status. | Computer, folder and scope, risk from settings and hooks. Use Trust or Refuse only where available. If the folder is uncertain, check it in the terminal. | No. agy, and any folder that cannot be identified |
| Tool permission in screen mode | Allow once or refuse with a live permission hook, otherwise terminal | An authorized person can allow once or refuse a live hook request. Only refusal is available if the full command cannot be reviewed. Expiry denies once and closes the card. A status alone requires the terminal. | Terminal | Tool and target, reason if reported, then the available decisions. The agy relay posts a terminal notice for a screen-only wait. A status alone explains the missing controls and directs you to the terminal. | No. agy, and Claude or Codex without a live hook |
| Tool permission in official mode | Allow once or refuse | Allow once or refuse | Allow once or refuse | Tool description or tool name and target, reason when supplied, then the available buttons. | Yes |
| Plan review or mode change | Permission buttons for a live hook or ACP request, otherwise terminal | Permission buttons for an ACP request, otherwise terminal | Permission buttons for an ACP request, otherwise terminal | Tool name and any supplied explanation, then permission controls for a pending request. Without them, use the terminal. | No. Screen mode without a live request |
| Single choice in screen mode | Button for a live `AskUserQuestion` hook. Without the hook, a button for a matching terminal prompt | Button for a recorded synchronous or asynchronous question | Terminal | Question, numbered options and instructions to pick one to continue. If the options are missing, answer in the terminal. | No. agy, and Claude without a hook or matching prompt |
| Multiple choices for one question in screen mode | Selection menu with a live hook, otherwise terminal | Terminal | Terminal | Question, numbered options and instructions to select all applicable answers. Without a live hook, answer in the terminal. | No. Codex and agy, and Claude without a live hook |
| Several questions in one request in screen mode | One card that asks each question in turn with a live hook, otherwise terminal | Terminal | Terminal | Question number, question, numbered options and a button or menu. AgentDesk sends all answers together after the last question. | No. Codex and agy, and Claude without a live hook |
| Enumerated questions in official mode | Cards for supported non-secret fields | Cards for supported non-secret fields | Cards for supported non-secret fields | Question and supported alternatives, then one button or a multiple-selection menu to continue. | Yes |
| Free response or unsupported field types | **Write an answer** button (`직접 쓰기`) for each question of a live `AskUserQuestion` hook, otherwise terminal. Supported official forms accept written answers | Terminal in screen mode. Supported official forms accept written answers | Terminal in screen mode. The relay cancels unsupported ACP forms and posts a notice | Question, numbered options and a button that opens a text form. Without it, a notice explains that the options could not be confirmed and directs you to the terminal when a status is available. | No. Codex and agy in screen mode, Claude without a live hook, and unsupported forms |
| Initial setup, resume from summary, update or unidentified confirmation | Terminal | Terminal | Terminal | A reported setup or confirmation shows the available context and directs you to the terminal. Unreported screens have no card. | No. All three |
| Safeguard pause without a structured request | Numbered `Session paused` choices on Herdr Core | Numbered choices after a safety refusal on Herdr Core | No waiting menu found. The turn ends with an error | Pick one visible option for a recognized Claude or Codex menu. Otherwise only reported context is available and you check the safeguard in the terminal. | No. Other hosts and unrecognized menus |
| Model switch without a structured request | First numbered `/model` menu on Herdr Core, including Default | Numbered model menu and recognized five-option reasoning menu on Herdr Core | `Switch Model` menu with two to nine models and an empty search field on Herdr Core | Pick one visible option. Other hosts, unrecognized menus and further reasoning options require the terminal. | No. Other hosts, unrecognized menus and further reasoning options |
| Usage limit with a choice of how to continue | Numbered choices on Herdr Core to wait, continue automatically or switch models, including the fallback picker | Numbered switch offer or limit increase request on Herdr Core | Terminal for the `Quota limit reached` and `Out of AI credits` menus | Pick one visible option for a recognized Claude or Codex menu. Otherwise check the limit and choose in the terminal unless a structured question supplies buttons. | No. agy menus and other hosts. Rows that involve payment or an account are an allowed exception |
| Sign-in, password, account consent, payment or upgrade | Use the provider directly | Use the provider directly | Use the provider directly | Sign-in notices direct you to the provider for account verification. Cards never collect credentials or payment details. | Allowed exception |
| Extra permission for one turn in official mode | Not observed | Allow or refuse | Not observed | The full scope, then the decisions. Only refusal is available if the card cannot show the whole scope. | Yes |
| Tool server approval to run a tool in official mode | Not observed | Allow or refuse | Not observed | Tool server and tool, then the available decisions. | Yes where observed |
| Tool server link in official mode | Buttons | Buttons | Not observed | Server name and full address. You open the link yourself. Only refusal is available if the address had to be masked. | Yes where observed |
| Question with a time limit in official mode | Not observed | Buttons | Not observed | Question and choices. An answer after the deadline is not delivered. | Yes |
| Retry with another model after a refusal in official mode | Buttons | Not observed | Not observed | The model stays the same unless you choose. | Yes |
| `openai/form` request in official mode | Not observed | Not delivered, because the adapter does not support it | Not observed | No card. | No. Codex |
| Usage limit or safeguard stop in official mode | No waiting prompt. The turn ends with a notice | No waiting prompt. The turn ends with a notice | No waiting prompt after a safeguard stop. Limit menus have not been observed | Read the notice and send a new message. | Nothing waits |

The last column records button coverage across official and screen modes. By user decision
(`ask-buttons-scope-0102`, 2027-01-02), the goal that only sign-in, passwords and payment lack
buttons applies to the default structured (official) connection: supported waiting prompts there
use buttons, while unsupported form types are cancelled with a notice rather than left waiting
without buttons. In screen (terminal UI) mode, prompts marked No are answered in the terminal.

Permission cards can offer refusal alone if AgentDesk cannot identify a unique one-time
approval or show the full command. Some plan exits proceed automatically, as described
under **Official permissions** below.

Claude has shown a [safeguard pause](https://github.com/itismyfield/AgentDesk/issues/8888)
and a [choice between a fallback model and waiting for a quota reset](https://github.com/itismyfield/AgentDesk/blob/1c65687fb88fe23a7b07b4327dbd4d86f5c5eed7/src/services/claude_tui/startup_dialog.rs#L297-L308).
On Herdr Core, a Claude `dialog open` report and a matching screen enable the 2.1.358 refusal card
or the two numbered fallback choices. The fallback layout comes from a captured screen. Its
status report and digit handling have not been verified on a live session. A provider error can also end a turn immediately. A quota notice, the Discord `/model` command and the
[session controls after two Claude refusals](../src/services/discord/safety_refusal_card.rs)
do not answer a pending terminal prompt.

The [question reader](../src/services/agent_protocol/choice.rs) accepts a non-secret
question with 1–9 single-choice options or 1–25 multiple-choice options. Check the
numbered text on the card for long labels. Discord controls may abbreviate them.
A live Claude hook can carry 1–4 questions. AgentDesk checks the whole request before
it shows the first one. The request stays in the terminal if a title is blank or repeated,
labels repeat, combined labels would be ambiguous, a question or control would be cut, or
the largest answer would exceed the 4,096-byte hook response. AgentDesk also leaves it in
the terminal until it can match the request to one tool call. A card may not appear if the
terminal reports no status for these requests.
Every question from a live Claude hook also takes a written answer, which reaches Claude
unchanged. Written and selected answers travel in different forms, so text that matches a
label is still a written answer. If the answers together would exceed the same 4,096 bytes,
counting the largest selection for each question still to come, AgentDesk sends nothing,
keeps the card open and asks for a shorter answer. A hook started before this feature
does not announce that it can read written answers, so its card has no write button.
If the question and options cannot be shown in full, check the terminal. A status
with no matching request may yield only a notice or no card at all.
For a plain chat question, send a message in the same conversation.

#### How cards deliver an answer

When the server saves a button selection, it logs one `choice_answered` event at INFO.
The event includes the channel and message IDs, provider, prompt kind, choice and
elapsed milliseconds since Discord created the card. An option uses its number.
The event omits user names, labels, commands and paths. A card with buttons that
closes without a selection has `choice=closed_without_click`. This can happen when
someone answers in the terminal. The server cannot infer which answer they gave.

Claude channel launches set `CLAUDE_CODE_DISABLE_DANGEROUS_RM_TIMEOUT=1` for new sessions,
resumed sessions and the official adapter. Other Claude launches clear the inherited variable.
In the terminal this keeps the [removal prompt](https://code.claude.com/docs/en/permission-modes#time-limits-and-denials-in-auto-and-bypasspermissions-modes)
open in bypass permissions mode. The host refuses ordinary input for live permission requests
and identified permission prompts. A bound Claude session can deliver a reserved follow-up
when the only signal is a timestamped permission status with no ID, title or message.
The host must report the same timestamp and window before it receives a choice key.

- **Claude and Codex folder trust** uses a single blocked permission record, a matching execution and an absolute working directory. The host identifies Codex by `startup/trust`. Claude can also report the OSC message `trust this folder`. The card shows the execution computer, directory and the risk of running hooks. For Claude in a Git worktree, it also shows the whole repository that trust covers. The server reads Git's directory pointers to identify the primary checkout. If it cannot verify or safely display that path, the card warns that trust may include the repository and home directory. The server rechecks ownership, location, directory, status and timestamp before sending keys. The host cannot compare and send atomically. Local keyboard input can still change the selection between checks. Other pending sessions stay ineligible for ordinary input.
- **Permission details** include the description when supplied, the tool, the command or file name, and the working directory when supplied for a command. The card shows a reason only when the provider supplies one. AgentDesk uses hook and session data and never scrapes the terminal for an explanation. The card names the source of an external tool’s description. Other private arguments, edit text, file contents, search terms and prompts stay on the execution computer.
- **Redactions** show how many likely secrets and home directory names the card masked. A value ends at a space or delimiter. A quote directly around a value can enclose spaces on the same line. Cookie headers extend to the closing quote or the end of the line. The card marks invisible characters with Unicode code points and substitutes a visible marker for code fences. Masking preserves the one-time choice.
- **Long commands** show a preview and the full, identically redacted `command.txt` on the same message. The 4,000 UTF-16 unit budget includes the title, context and outcome. AgentDesk requires a file component with an attachment ID. It checks the uploaded byte count and pins the attachment ID. AgentDesk compares the returned card text and file metadata when enabling approval and again when you choose Allow once. A failed upload, incomplete command or failed verification leaves only Refuse. That restriction follows the original message across restarts. These checks cannot verify that anyone read the file. A replacement card attempts its own upload. The acknowledgement confirms receipt of the selection. The connection may close before the provider receives it.
- **Terminal prompts** do not supply button labels through status text. When a permission card has no live request, Discord cannot deliver a refusal either. Answer in the terminal or use `!stop` to stop the turn. Model, safeguard and usage-limit menus without ordered choices cannot be answered from Discord.
- **Claude screen** sends the answer to the individual live `PermissionRequest` hook. A subagent can ask while the root is working. When the card closes after a confirmed interrupt for that execution, it reports the stop. A running hook can reconnect to the same endpoint for up to 90 seconds after a disconnect. The overall wait is limited to 86,390 seconds. Each attempt has a separate receipt. The hook checks a keyed response bound to that attempt and the original request before returning a decision. A terminal answer remains possible. Hooks launched before this change cannot reconnect. A live question takes its options from the hook and sends no terminal keys. Each answer before the last one is stored on the same card, and the last one sends every answer once. AgentDesk discards the request when it observes that the tool call finished or failed, the turn stopped or a new prompt replaced it. A terminal answer can race a click until that signal arrives. Other subagents’ questions stay open. Without a live hook, a single-select question with 1–9 options must match the recorded title and ordered labels and fit on the card. The card masks values and home names in question text, choices and confirmations. Answers use the original labels or option numbers. A live request returns the selected labels or the written text under each original question in the hook’s `updatedInput.answers`. Without a live hook, a multiple-choice prompt directs the user to the terminal. After a restart, `!stop` checks the root turn first. If only subagent requests remain, it closes their cards and reports that it sent no interrupt key. Check the terminal if the prompt is still open.
- **Codex screen permissions** use the [live request](../src/services/discord/session_choice.rs) from the [Codex hook](../src/services/codex_tui/readiness.rs). An earlier Claude request stays pending. Only an authorized person can choose **Allow once** or **Refuse**, and approval requires the full command to be available for review. The [hook handler](../src/services/claude_tui/hook_server/hook_event.rs) waits until the deadline unless the request is answered or ends sooner. If the deadline expires or the turn reports `Stop` while the request is still pending, AgentDesk refuses once and closes the card. No terminal action remains. A `blocked` status with `kind=permission` alone has no reply path and prompts you to use the terminal.
- **Codex screen questions** use the session record for the question and its options. A synchronous `request_user_input` requires a live `blocked` window with `kind=question`. The selected number and Enter go to that window. An unanswered agent message with `delivery=async` can open a card during `working`, `done` or `idle`. The same card stays active across those transitions. A click submits the label as user text. The card acknowledges the selected label when the session host confirms text submission. An uncertain submission keeps the warning. Permission and folder trust prompts cannot receive a question answer.
- **Claude and Codex official** use the [recorded relay](../src/services/agy_acp/relay/recorded_turn.rs) for supported forms. When a form contains several questions, answer each card in order. The relay returns the answers together under their original field IDs and values. Choice, yes or no, number and text fields can open cards. A number field that receives other text asks again. Fields in Codex’s own questions must be marked non-secret. A form containing a secret, login or payment field gets no card. The relay cancels it and tells the user to finish it on the computer running the session. A question with a time limit shows its deadline, and a later click is not delivered. The relay cancels an unanswered refusal retry, so the model never changes without a choice. For additional Codex permissions, the card lists the requested scope and can allow it for the current turn only. If the full scope cannot be shown, only refusal is available. When an MCP server asks to open a link, the permission card shows the server name and the full address. The user opens the link, then allows or refuses the request. AgentDesk never opens it. If the address is masked or too long to show in full, only refusal is available. The Claude adapter does not pass the server name, so its card says the name is unavailable. The Codex adapter cancels `openai/form` requests itself and sends AgentDesk nothing to show. Ordinary chat text has no choice buttons.
- **agy official** advertises ACP form support. A button returns the selected value, a multiple-selection menu returns an array of selected values and a written answer uses the field’s `_other` entry. Several fields open one card at a time. The card includes the form message and closes when the turn ends. The relay cancels unsupported forms and reports the cancellation in the conversation.
- **agy shell cleanup** runs on explicit session close. Turn completion, cancellation and idle retirement leave detached shells alone. On Linux the orphaned shell must carry the channel directory in its environment. On macOS the relay records shell sessions it observes starting under the provider’s process group. Cleanup checks the session leader’s executable and start time against that record. Unobserved shells remain running.
- **Official permissions** use `session/request_permission`. Only a `switch_mode` call offering `exit-plan-bypass` or `implement_plan` can continue automatically. The relay matches each decision to the session and request. A missing or ambiguous one-time option leaves refusal available. Active, recovered, scheduled and autonomous turns use the original channel or thread and the same human access checks. A completed Claude turn can hand a pending permission to its background monitor without discarding the selection. The relay cancels an empty request or an unanswered request inherited during setup. It cancels and records a refusal notice if the worker cannot enable a card within eight seconds. A worker serving an open card renews the delivery check for 90 seconds at a time. A human can take longer to answer. Setup and recovery retain their own deadlines.
- **Claude adapter refusals** can happen before ACP sends a question. The pinned adapter rejects some dangerous removal commands internally. When the failed result carries this safety message, the reply reports the refusal and the command. There is no pending call for a button to answer.

### Restarting the server

A surviving Claude hook or an unanswered official relay request can reclaim its original
message. After a server restart the card waits up to 30 seconds for the request to reappear,
including when the terminal status arrives first. A new revision invalidates older buttons. An already saved
click is checked against the current user permissions and request before dispatch.
A live Claude question resumes at the first unanswered question when the same hook returns
within 30 seconds, after a restart or a dropped connection. If it returns later on
the same server, a new card starts from the first question. If it returns later after a
restart, answer in the terminal. A Claude
hook reconnecting during an interrupted send requires a fresh click. If the message was
deleted, one worker may replace it after Discord confirms the deletion.

After a Claude hook accepts an answer, the same permission window can remain visible.
AgentDesk keeps the answered card while the session host reports that window, including
after a restart. A different request gets its own card.

A normal systemd service stop also ends AI processes in the service control group. If the
relay has ended, continue the conversation with a new request. If the server cannot verify
the execution, check the conversation before continuing.

### Permission and question card transitions

```mermaid
stateDiagram-v2
    [*] --> Absent
    Absent --> Open: Permission request or eligible question, including during work
    Open --> Open: Same question across turn end, restart or updated details
    Open --> Clicked: First authorized Discord user chooses a button or menu selection
    Clicked --> Sending: Recheck authorization and claim once
    Sending --> Open: Input explicitly refused or same live hook reconnected
    Open --> Closed: Answered elsewhere, source changed or permission card unavailable
    Clicked --> Closed: Source or access changed before dispatch
    Sending --> Closed: Submitted, uncertain or no surviving hook
    Closed --> Closed: Same answered permission window, async question or uncertain delivery
    Closed --> Absent: Source retires or changes
```

| Event | Absent | Open | Clicked | Sending | Closed |
| --- | --- | --- | --- | --- | --- |
| Permission request or eligible question | Publish disabled, then enable after storage | Refresh the same question | Keep first pick | Keep claim | Retire before another question |
| Unanswered async question while working or after turn end | Open if eligible | Keep the same card | Keep first pick | Never replay | Stay closed |
| Valid human click | Ignore | Save first pick | Ignore | Ignore | Ignore |
| Unauthorized, stale or duplicate click | Ignore | Ignore | Ignore | Ignore | Ignore |
| Dispatch with matching source | Stay absent | Wait | Claim once | Never replay | Stay closed |
| Model list replaced by reasoning options | Open new question | Retire old buttons | Discard old pick | Close without replay | Retire before new card |
| Text answer, changed question, lost ownership or new session | Stay absent | Close | Close | Close without retry | Stay closed |
| Explicit refusal before input | Stay absent | Wait | Wait | Reopen with new revision | Stay closed |
| Submitted or uncertain outcome | Stay absent | Wait | Wait | Close | Stay closed |
| Recover stored card | Stay absent | Revalidate or retire | Recheck live request and human access | Reopen the same live hook for a new click or mark delivery unknown | Keep closed while the same question is pending |
| Disable buttons and retire | Stay absent | Wait | Wait | Wait | Keep the closed card for the same answered permission window, async question or uncertain delivery |

### What the live check covered

The isolated [test instance](dev-instance.md) ran Claude and Codex in screen mode on Linux with Herdr Core and CI build `69c92f34a2`. It does not register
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
- [Codex screen permission tests](../src/services/discord/button_cards/tests.rs) — `codex_permission_buttons_answer_the_waiting_hook_once_pg` checks authorized choices, a separate pending Claude request, denial on expiry or `Stop`, card closure and duplicate clicks. `codex_permission_without_options_waits_for_terminal_input_pg` checks that a status alone shows terminal instructions without buttons or keystrokes.
- Codex cards in `src/services/discord/button_cards/tests.rs` — `codex_thread_question_after_done_accepts_one_click_and_retires_on_text_pg` covers both core hosts, a running turn waiting in `sleep`, turn end before a click, text replies, duplicate clicks, receipt of the label, restart and synchronous selection. `codex_form_returns_one_answer_even_after_end_turn` in `src/services/chat/answer/agy/relay_tests/streams.rs` checks the reply at the ACP peer.
- Codex in `src/services/codex/hosted_turn/busy_tests.rs` — `a_codex_question_accepts_input_only_when_approvals_are_skipped` varies the OSC kind, launch options and permission hook. `codex_async_question_waits_after_the_turn_ends_and_yields_to_the_next_input_pg` in `src/services/chat/watch/activity_tests.rs` covers the pending question on hc and rex.
- agy in `src/services/chat/answer/agy/relay_tests/streams.rs` — `official_permissions_wait_for_one_decision_on_the_current_call` and `permission_during_an_autonomous_turn_is_answered_once` use simulated ACP peers. `a_screen_turn_delivers_only_its_own_answer_and_never_types_into_a_question` in `src/services/agy_acp/lifecycle_tests.rs` covers a blocked terminal.
