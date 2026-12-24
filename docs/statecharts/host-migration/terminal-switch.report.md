# `/terminal` — moving a channel to another session core (#7583)

Code SHA: `f3537abffe5ccd79c95348e0907ab2523fbe2afd`. Model: [TerminalSwitch.tla](TerminalSwitch.tla). One channel, one move from its
session host (`Old`) to another session core (`New`), two user inputs, one daemon restart at any
point, and two calls to a host that go wrong (a lost create reply, a refused create or a first
input that began no turn). In half of the behaviours `New` refuses every create.

## Rules

| Rule | Meaning |
|---|---|
| `NoDualLiveHost` | Never two sessions of the channel at once |
| `CreateIndeterminateRecovered` | A retired row left no session behind, also after a create nobody heard of |
| `SessionIdPreserved` | The greeting and the launches after it keep the conversation |
| `PreferenceMatchesCommittedBind` | The choice is saved only after a session was bound on `New` |
| `FifoAcrossSwitch` | Inputs reach a session in the order they came, each once |
| `InputsDelivered` | A waiting input is delivered in the end |
| `MoveSettles` | While an input waits, a move is saved or dropped in the end |
| `EventualRecovery` | While an input waits, the channel gets a bound session again |

## Results (TLC 1.7.4, one worker)

`TerminalSwitchMain.cfg`: 1,662 distinct states (3,375 generated), no rule breaks.

| cfg | What it changes | Breaks |
|---|---|---|
| Before | Boot restores a move for placed rows only, and any host may judge an unplaced launch | `NoDualLiveHost`, `CreateIndeterminateRecovered` |
| MutRestorePlacedOnly | The first half of Before; the other host refuses to judge | `InputsDelivered`, `EventualRecovery` |
| MutNoRestore | Boot restores no unsaved move | `InputsDelivered`, `EventualRecovery` |
| MutNoKeyLookup | A launch nobody heard of is given up without asking for its key | `NoDualLiveHost`, `CreateIndeterminateRecovered` |
| MutCreateBeforeEnd | The old session is given up before it is proven to be over | `NoDualLiveHost`, `CreateIndeterminateRecovered` |
| MutNoHandOn | A launch that took no prompt does not hand its resume start on (Codex) | `SessionIdPreserved` |
| MutSaveAtCommand | The command saves the choice at once | `PreferenceMatchesCommittedBind`, `InputsDelivered`, `EventualRecovery` |
| MutBypassGate | An input that arrives during the move goes straight to the old session | `FifoAcrossSwitch` |
| MutKeepMove | A refused launch keeps the move | `InputsDelivered`, `MoveSettles`, `EventualRecovery` |

Before and MutNoHandOn were defects of this change, found while the model was written and fixed with
their own tests: `a_restart_while_the_new_core_creates_goes_on_there_and_leaves_one_session` and
`a_codex_conversation_outlives_restart_launches_that_took_no_prompt_until_a_clear`.

## Replay against code

| Model step | Code |
|---|---|
| Command, KeepOld, EndOld, RetireOld | `src/services/discord/commands/restart/herdr.rs` (the flow `/restart` runs under the channel's gate) after `Switch::admit` in `src/services/session_host/terminal_switch.rs` |
| BeginMove | `Switch::begin` → `begin_switch` in `src/services/session_host/thread_host.rs` |
| Target | `chosen_host` in `src/services/session_host/thread_host.rs` |
| Reserve, Create* | `Place::create` in `src/services/session_host/hosted_turn_launch.rs`; `retire_unsent` for a refused one |
| Recover | `Place::earlier` → `end_unrecorded`; `Place::running` refuses a launch another host made |
| FirstInput, FirstInputLost | `first_prompt` in `hosted_turn_launch.rs` over `FirstInput` in `src/services/session_host/event_stream.rs` |
| Settle, Drop | `Place::settle` |
| Resumes | `resume_of` in `src/services/codex/herdr_turn/restart_intent.rs` |
| Restart | `restore_choices` in `terminal_switch.rs`, called from `src/bootstrap.rs` |

## Accepted limits

- A daemon restart between the end of the old session and the greeting's launch drops the move without
  a message: the channel goes on at its old host. Claude resumes the conversation; Codex opens a new
  one that names the old one, as after any restart that lost its greeting (`cut`).
- A create that a dead daemon sent is assumed to be processed before the next turn asks for its key.
- The model tries an input again when its session took it and began no turn. That is Claude's path. A
  Codex input is kept instead and the channel is told, so `InputsDelivered` reads "delivered or
  reported" there.
- The greeting is an ordinary queued input. When `New` opens no session, its next try opens one on
  the old host; the command itself never does.

No chart is generated: the `statechart` skill is not installed on the WSL lane.
