# Autonomous ACP output and the next input (#8834)

[State chart](agy-acp-autonomous-custody.chart.mmd) · [Model](AgyAcpAutonomousCustody.tla) · [View](agy-acp-autonomous-custody.view.mjs)

Claude and Codex keep working after they answer a prompt: a background task or a
finished subagent makes them speak again, and they can ask for permission with no
prompt open. The model checks that this output is posted once, that its request is
answered once, and that a person's next input is never held by either.

A watcher takes the relay's seat only when it is vacant. The input always takes the
seat. The watcher then finishes its segment by reading the log. Segment positions
come from the log alone, so a restart finds the same start and the same end.

The first prompt is already open in the initial state. The bounds are two autonomous
outputs, one permission request, two inputs and one dcserver restart. The provider may
exit at any time. There is no wall clock, so the three-second settle and the one
`session/cancel` after it are in [AgyAcpRecordedPrep](AgyAcpRecordedPrep.tla).

| Rule | Meaning |
|---|---|
| `EveryFrameOwned` | A sealed journal ends after every frame of its segment. |
| `OldForegroundBlocks` | No prompt is sent before the previous foreground journal has settled. |
| `OneAnswer` | A request is never answered twice. |
| `InputPrompts` (PROPERTY) | A waiting input is sent, or starts a new execution when the process has ended. |
| `RequestAnswered` (PROPERTY) | A request is answered, or its process ends. |
| `JournalEnds` (PROPERTY) | Every autonomous segment gets a journal and that journal is sealed. |

## Results

| Configuration | Distinct states | Result |
|---|---:|---|
| AgyAcpAutonomousCustody | 79,742 | The three safety rules hold with two inputs. |
| Input, Request, Journal | 19,782 each | `InputPrompts`, `RequestAnswered` and `JournalEnds` hold, one property per configuration, with one input. |
| NoWatch | 7,559 | Without a watcher the safety rules and `InputPrompts` still hold. The input answers the request itself. |
| StrictPrecheck | 1,955 | Refusing an input while a request or an autonomous journal is open breaks `InputPrompts`: nobody else answers the request. |
| StrictPrecheckWatch | 19,113 | The same check also breaks `InputPrompts` with a watcher. |
| EarlySeal | 1,122 | Sealing at the input check breaks `EveryFrameOwned`: output that arrives before the prompt is accepted has no owner. |
| NoForegroundCheck | 262 | Skipping the foreground check breaks `OldForegroundBlocks`. |

WSL2, TLC 1.7.4, repository checker restricted to this module and its nine
configurations: 9/9 matched, 0 incomplete, 35.2 s, exit 0. A broken configuration stops
at its first counterexample, so its count is not the full state space.

Weak fairness covers every AgentDesk step, the answer to an open prompt and the arrival
of an input. It covers the provider's exit only after the last input, with nothing open.
Autonomous output, requests, the idle signal, other exits and restarts are never promised.
The model does not cover Discord transport, a write that never completes, a failed
attachment, or the 60-second scan that starts a missing watcher.

## Transitions and code

Checked on this branch, over `origin/main` `89e80d1009`. Paths are under `src/services/`.

| Model action | Code |
|---|---|
| `Done`, `Out`, `Req`, `Idle` | `agy_acp/relay/mod.rs::capture` appends each frame. `agy_acp/dialect.rs` names the idle signal: Claude's background-task end or a `usage_update` with `cost`, Codex's `threadStatus` `idle`. |
| `Exit` | `agy_acp/relay/mod.rs::record_exit` appends `Exit`, then `Seal` once the process group is gone. |
| `Retire` | `agy_acp/relay/idle.rs::State::retire_idle`, with no request, tool or background task open. |
| `FgSettle` | `tui_o/writer/agy_delivery/recovery.rs::finish_recorded` completes the foreground journal. |
| `WatchStart`, `WatchFollow` | `agy_delivery/autonomous.rs::watch` starts one watcher per execution. `relay/recorded_turn.rs::Controller::watch` only recovers a vacant seat; without it the watcher keeps reading. |
| `WatchOpen`, `WatchSeal` | `relay/recorded_output.rs::Segments::advance` finds each segment's start and end. `autonomous.rs` reserves its journal, posts and seals it through `LiveReplay`. |
| `WatchAnswer` | `relay/recorded_turn.rs::Controller::answer`, with the same action key as the input's answer. The relay refuses a key it has accepted before. |
| `InputCheck` | `agy_delivery/recovery.rs::execution_complete` reads foreground journals only. `relay/recorded_turn.rs::Scan::condition` returns quiet, hand-over or blocked. |
| `InputAttach`, `InputAnswer`, `InputPrompt` | `relay/recorded_turn.rs::drive` attaches, `settle` rereads the log up to its barrier and answers what is left, then the prompt is accepted. |
| `InputElsewhere` | `agy_delivery/producer.rs::prepare_recorded` retires an ended execution and prepares a new one. |
| `Crash` | The seat is released with the connection. `agy_delivery/boot_recovery.rs::recover_pending` returns the settled executions and `discord/outbound/o_writer_io/agy/recovery.rs` starts their watchers, at boot and in the 60-second recovery. |

The same names appear in the Rust tests: `prepare_recorded_hands_over_a_pending_permission_without_a_watcher_pg`
(NoWatch), `prepare_recorded_passes_an_open_autonomous_journal_pg` (StrictPrecheckWatch, EarlySeal),
`prepare_recorded_still_refuses_an_open_foreground_journal_pg` (NoForegroundCheck),
`permission_during_an_autonomous_turn_is_answered_once` and `output_after_the_terminal_is_published_once_across_restart`.
