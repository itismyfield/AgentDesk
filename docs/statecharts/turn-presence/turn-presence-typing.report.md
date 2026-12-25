# Discord typing ownership for confirmed TUI turns
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs -->

The before model uses `origin/main` at `cabce9b6ec1737917b9135995d826bc0d07354f2`. The [typing chart](turn-presence-typing.chart.mmd) follows the same turn through native fallback, adoption by the provider's presence supervisor, and closure. One refresh step represents a successful send opportunity rather than HTTP latency. The model keeps the mailbox token held for bridge-owned turns. Direct input represents a turn without a native typing task.

## TLC 1.7.4 results

| Configuration | Result | Observation |
|---|---|---|
| [Before](TurnPresenceTypingBefore.cfg) | FAIL as expected | Start a confirmed TUI with its mailbox token. Publish Idle without completion. The native refresh remains eligible and breaks `NoTypingAfterIdle`. |
| [Fixed](TurnPresenceTypingFixed.cfg) | PASS | Confirmed channel turns have one sender and receive a refresh at each Busy opportunity, including while the token is held. Idle allows zero sends. A delayed action can send only in the generation that sampled it. Independent turns retain native refresh and silent turns send nothing. |

The fixed configuration explores admission with and without prior confirmation. Adoption changes eligibility immediately. At its next opportunity the native task exits before sending. A request already submitted to Discord can still complete. The generation check prevents an obsolete completion from rearming typing.

## Model transitions and code

Paths beginning with `discord/` are relative to `src/services/`.

| Transition | Code location |
|---|---|
| `Init` picks native, supervisor, or silent | `discord/turn_presence/typing_indicator/ownership.rs:13` for launch and `:34` for restore. `discord/turn_presence/typing_indicator.rs:51` decides whether to create a native task. |
| `Adopt` confirms the provider's channel | `discord/runtime_bootstrap.rs:320` on boot and `discord/runtime_bootstrap/o_writer_host.rs:453` during runtime. `discord/turn_presence/supervisor.rs:106` and `:115` require transcript confirmation, provider registration, and a running supervisor. `discord/turn_presence/typing_indicator.rs:136` checks again before sending. |
| `PublishBusy` and `PublishIdle` update the generation | `discord/turn_presence/activity.rs:459` reads the observation. `discord/turn_presence/activity/closed_boundary.rs:37` takes closure evidence from the transcript facts. `discord/turn_presence/supervisor.rs:449` publishes a current reading. `discord/turn_presence/supervisor.rs:634` advances the generation, aborts an active send, and clears the deadline. Busy starts a new send. |
| `Refresh`, `SampleDue`, and `SendSample` decide whether to send | `discord/turn_presence/typing_indicator.rs:136` is the native decision. `discord/turn_presence/supervisor.rs:482` samples a due Busy generation, `:497` checks it before sending, and `:711` rejects an obsolete result. The two supervisor steps represent a delayed decision or action. |
| `CompleteNative` consumes completion | `discord/turn_presence/typing_indicator.rs:117` stops for the turn's finalization or producer completion, a closed subscription, or the lifetime limit. The TUI supervisor stops refreshing when it observes Idle. |

## Entry and consumer paths

| Path | Entry and convergence |
|---|---|
| Discord message, including queued replay | `finish_admitted_local` in `discord/router/message_handler.rs` and `execute_intake_turn_core` in `discord/router/message_handler/intake_turn/worker_entry.rs` converge at `handle_text_message` in `discord/router/message_handler/intake_turn.rs`, which launches through `TurnStart::launch` in the same file. The helper takes the launch host and current row before transferring the host to the producer. |
| HTTP agent input and human delivery | `src/server/routes/agents_turn_target.rs:252` reaches `discord/health/headless_turn.rs:16`. `discord/health/turn_deliver.rs:510` reaches the prepared or owner-reserved entry at `:447` or `:453`. These converge at `discord/router/message_handler/headless_turn.rs`, which launches through the same `TurnStart::launch`. |
| Routine, schedule, or standalone headless | `src/services/routines/agent_executor/launch.rs` routes owner-channel launches through `start_reserved_headless_agent_turn_with_owner_channel` in `discord/health/headless_turn.rs`. #8813 retired the routine DM start. The same typing entry considers separate session keys, labels, and per-run or snapshot isolation. A process or independent run uses native typing when visible. |
| Direct TUI input | `discord/turn_presence/activity.rs:459` reads the existing TUI observation. A reattached source can publish Busy through `discord/tui_prompt_relay/rehydration.rs` into `discord/turn_presence/supervisor.rs:144`. Both use the same presence state and sending guard. |
| Boot recovery | In `discord/runtime_bootstrap.rs`, `run_bot` registers presence and starts its supervisor when TUI turn mode is configured. `restore_queued_and_inflight_work` in `discord/runtime_bootstrap/queued_recovery.rs` calls `restore_inflight_turns`. In `discord/recovery_engine/restore_inflight.rs`, `restore_inflight_states` calls `start_restored_turn` before `spawn_turn_bridge`; typing uses the restored runtime kind and routine isolation. The separate Herdr recovery branches use `herdr_before_start_restart::decode`, `held_at_restore`, and `herdr_admitted_restart::admitted`. |
| Cancel and Terminate | `src/server/routes/queue_api.rs:209` reaches `src/services/queue.rs:354`. The Herdr terminate and live-stop branches call `http_force::herdr_force` and `herdr_stop::live_turn`; fallback calls `force_kill_turn_without_cancel_event` or `stop_turn_preserving_queue_without_cancel_event`. Separate session termination endpoints start at `src/server/routes/dispatched_sessions.rs:117` and `:145`. Matching completion ends native typing and transcript closure drives the supervisor boundary. |
| Discord stop and agent stop | `cmd_stop` and `run_stop` in `discord/commands/control.rs` route slash and text stop to the existing stop commands. `src/server/routes/agents_stop.rs:4` shares the stop path. `discord/commands/stop.rs:101`, `:116`, and `:137` consume their existing stop evidence. A request that leaves the turn open keeps its Busy display. |
| Clear | `ClearCommand::run` in `discord/commands/control/clear_audit.rs` routes slash and text clear through `clear_channel_session_state_with_audit` in `discord/commands/control.rs`. The Herdr reset uses `discord/commands/control/herdr_recovery.rs:21`. Clearing queued inputs alone uses `src/server/routes/queued_inputs_api.rs:108`. Presence follows the observed channel boundary. |
| Watcher and idle cleanup | [T3 이전 loop poll prologue](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/loop_poll_prologue.rs#L423) and [T3 이전 streaming status tick](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/streaming_status_tick.rs#L276) gate legacy pane reads on transcript mode. [T3 이전 liveness](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux_watcher/liveness.rs#L442) also fences reacquisition. [T3 이전 tmux turn liveness](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/tmux_turn_liveness.rs#L63) rejects Claude idle teardown before pane capture. Existing tests cover watcher reacquisition on Herdr and Claude evidence and teardown. |


## Recorded ACP typing

Discord intake starts native typing for a visible recorded ACP prompt. It then hands custody to the recorded writer instead of starting the ordinary turn bridge. The TUI supervisor's Unknown reading is not a Busy witness. `CompleteRecorded(episode)` models the writer reopening the verified terminal plan in `agy_delivery::finish_recorded` (including replay), or confirming a pre-admission failure in `finish_unreserved`.

The writer notifies the native loop before publishing the footer, independently of session settlement and queue wake. Only the same destination, original input ID and episode nonce can stop its refresh. An open result, ambiguous recovery, a steering member alone, or a different episode is not terminal evidence. When a later turn starts, a repeated old seal cannot silence it.

The existing 8-second refresh period is unchanged. The loop listens for the terminal signal even while an HTTP send is pending; once the signal is received it drops that send rather than starting another refresh. An already transmitted request cannot be recalled. The observed transition is logged as `recorded ACP typing stopped` with `activity=Idle` and the channel and turn IDs. After deployment, compare that log to the footer time and verify the typing indicator disappears on the client within the 10-second window.

<!-- doc-path-refs: removed src/services/routines/agent_executor/launch.rs -->
