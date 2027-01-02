# Prompt cards

A Claude, Codex or agy session with a database pool can show a card for an open OSC 7501
`blocked` window. The [card handler](../../src/services/discord/session_choice.rs) accepts a Discord
button click or menu selection from the owner or an explicitly allowed user. It checks the application, author,
guild, channel, message and card revision. It rejects bots, system users and webhooks. Before
dispatch it checks the user, bot, guild, channel binding and execution owner again.
Threads use the same handler. It can check the parent for access and binding, but the
card and answer stay in the thread. Questions an AI asks with its question tool also appear in the
phone app, where the device owner's answer goes through the same checks. A question takes one answer
from either place, and its result stays listed for 24 hours. Permission and folder trust prompts
never appear in the app.

## Where to answer

AgentDesk identifies prompts from [host status](../../src/services/session_host/model.rs),
[Claude hooks](../../src/services/claude_tui/hook_server/hook_event.rs), [Codex records](../../src/services/tui_o/writer/input_facts.rs)
and [ACP requests](../../src/services/agy_acp/relay/recorded_turn.rs). **Terminal** means you
need to open the session on the computer running it if that prompt appears. A provider
can display a menu without reporting its options or even a `blocked` state.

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
in [Official permissions](answer-delivery.md#official-permissions).

For model switches, safeguard pauses and usage limits, see [Screen menus](screen-menus.md).

## Answering Claude questions

The [question reader](../../src/services/agent_protocol/choice.rs) accepts a non-secret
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

See [how cards deliver an answer](answer-delivery.md) and [when buttons close or reopen](card-transitions.md).

[Discord session lifecycle](../discord-session-lifecycle.md)
