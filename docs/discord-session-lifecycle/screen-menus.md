# Screen menus

See [Where to answer](prompt-cards.md#where-to-answer) for the choices available in Discord and the terminal.

## Reading a menu and sending a choice

On Herdr Core, AgentDesk offers buttons only for a matching
[menu layout](../../src/services/chat/watch/activity/choice_window.rs) at the bottom of the screen.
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

## Claude and Codex model choices

On Herdr Core, Codex 0.180.0 accepted the current model number and then the current
Low reasoning number without Enter. Claude 2.1.358 showed Default as selected after
a session-only choice with `s`. No further question appeared. These observations did
not cover fast mode on or current safeguard and quota menus.

## Claude limits and safeguard pauses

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

Claude has shown a [safeguard pause](https://github.com/itismyfield/AgentDesk/issues/8888)
and a [choice between a fallback model and waiting for a quota reset](https://github.com/itismyfield/AgentDesk/blob/1c65687fb88fe23a7b07b4327dbd4d86f5c5eed7/src/services/claude_tui/startup_dialog.rs#L297-L308).
On Herdr Core, a Claude `dialog open` report and a matching screen enable the 2.1.358 refusal card
or the two numbered fallback choices. The fallback layout comes from a captured screen. Its
status report and digit handling have not been verified on a live session. A provider error can also end a turn immediately. A quota notice, the Discord `/model` command and the
[session controls after two Claude refusals](../../src/services/discord/safety_refusal_card.rs)
do not answer a pending terminal prompt.

## Codex limits and safeguards

Codex limit and safeguard menus follow the [screen snapshots published with 0.180.0](https://github.com/openai/codex/tree/rust-v0.180.0/codex-rs/tui/src/chatwidget/snapshots).
They have not been triggered on a live account. The card covers the offer to switch to a
lower-cost model, the request for a higher workspace limit, and the choices after a safety
refusal. A rewrite chosen after a refusal starts a new Codex chat. Menus that add credits
or upgrade a plan stay in the terminal. So does the offer to retry a slow request, which
closes on its own while Codex keeps working.

## agy model choices, limits and safety blocks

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

[Discord session lifecycle](../discord-session-lifecycle.md)
