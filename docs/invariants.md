# Runtime Invariants
<!-- doc-path-refs: removed src/services/discord/recovery_engine/restore_inflight.rs src/services/discord/recovery_engine/runtime.rs -->

This document records runtime invariants that must hold across the AgentDesk
Discord runtime. Violations should surface through `debug_assert!` in dev/test
when the condition is expected to be certain, or through `tracing::error!` plus
the observability invariant counter when a transient runtime race is possible.

Invariant violations are emitted as `observability_events.event_type =
invariant_violation`, counted through the existing observability guard counter
path. There is no aggregate query API; read the stored events directly.

## Core Invariants

| Invariant | Rule | Authoritative code | Runtime guard |
| --- | --- | --- | --- |
| `watcher_one_per_channel` | A Discord channel may have at most one live tmux watcher handle. Replacement must cancel the stale handle before installing the new one. | [T3 이전 claims](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/watchers/lifecycle/claims.rs) (`try_claim_watcher_for_host`, `claim_watcher_for_host`) | `debug_assert!` and invariant counter in the same two functions. |
| `inflight_tmux_one_to_one` | One tmux session name must not be owned by multiple inflight state files, and one channel's inflight file must not drift to a different tmux session mid-turn. | `src/services/discord/inflight/store.rs` (`validate_inflight_state_for_save_with_delivery_rewind_reason`) | Soft invariant counter in the same function and duplicate-owner detection in `src/services/discord/inflight/removal.rs` (`load_inflight_probe_with_scope`). |
| `response_sent_offset_monotonic` | Within-turn delivery progress advances monotonically. The inflight save guard also recognizes explicit delivery rewinds and empty-body resets. | `src/services/discord/turn_bridge/turn_analytics.rs` (`assert_response_sent_offset_progress`), `src/services/discord/inflight/store.rs` (`validate_inflight_state_for_save_with_delivery_rewind_reason`) | `debug_assert!` and invariant counter in both functions. The save guard logs `Skipped stale inflight offset write` and `Reset legacy inflight body and offset` at DEBUG. |
| `response_sent_offset_in_bounds` | `response_sent_offset` must stay on a UTF-8 boundary within `full_response`. | `src/services/discord/turn_bridge/turn_analytics.rs` (`assert_response_sent_offset_progress`), [T3 이전 tmux](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux.rs) (`persist_watcher_stream_progress`), `src/services/discord/inflight/store.rs` (`validate_inflight_state_for_save_with_delivery_rewind_reason`) | `debug_assert!` and invariant counter in all three functions. |
| `tmux_confirmed_end_monotonic` | The tmux relay `confirmed_end_offset` watermark only advances and must reach the committed tmux output end after a direct delivery or bridge handoff. This is the tmux-output counterpart to `response_sent_offset`; the two are different units and must not be compared directly. | `src/services/discord/turn_bridge/terminal_delivery.rs` (`advance_tmux_relay_confirmed_end`), [T3 이전 tmux](https://github.com/itismyfield/AgentDesk/blob/da304c0e3597335299f169d9f51f669cf2d5fea9/src/services/discord/tmux.rs) (`advance_watcher_confirmed_end_inner`) | Invariant counter in both functions; `debug_assert!` in `advance_watcher_confirmed_end_inner`. |
| `mailbox_active_turn_matches_dispatch` | While a foreground Discord turn is active, the channel mailbox owns exactly one active turn token. Turn finalization must remove that token before queue follow-up dispatch starts. | `src/services/turn_orchestrator.rs` (`try_start_turn_kinded_result`, `finish_turn`), `src/services/discord/turn_bridge/post_loop_finalize.rs` (`run_post_loop_finalize`) | Soft invariant counter in `run_post_loop_finalize`. |
| `turn_id_unique_within_session` | A persisted turn id is `discord:{channel_id}:{user_msg_id}`. Discord message ids are unique within the channel/session scope, and zero ids are reserved for synthetic rebind state that must not create real turn rows. | `src/services/discord/turn_bridge/turn_analytics.rs` (`discord_turn_id`), `src/services/discord/router/turn_start.rs` (`discord_turn_id`), `src/services/discord/inflight.rs` (`turn_id_for_state`) | `debug_assert!` and invariant counter in `turn_analytics.rs` (`discord_turn_id`). |

## Lifecycle Invariants

| Invariant | Rule | Authoritative code | Runtime guard |
| --- | --- | --- | --- |
| `recovery_phase_valid` | Recovery phase values are restricted to `pending`, `watcher_reattach`, `inflight_restore`, and `done`; transition helpers must canonicalize persisted values through that enum. | `src/services/discord/recovery_engine.rs` (`RecoveryPhase`, `RecoveryPhase::from_str`) | Existing unit tests cover phase parsing and transition helpers. Recovery fires remain observable through `emit_recovery_fired` (`src/services/observability/emit.rs`), called from `src/services/discord/recovery_engine/restore_inflight.rs`. |
| `recovery_mailbox_reregister_idempotent` | Restart recovery may re-register an active mailbox turn from inflight state, but repeated attempts must not create parallel active turns. | `src/services/discord/recovery_engine/runtime.rs` (`reregister_active_turn_from_inflight`, `reregister_active_turn_from_inflight_inner`) | Covered by the mailbox single-token invariant and `reregister_active_turn_from_inflight` tests. |

## Observability Contract

- Emit invariant violations through `record_invariant_check` in `src/services/observability/emit.rs`.
- Store the invariant key in `observability_events.status` with payload fields
  `invariant`, `code_location`, `message`, and `details`.

Release builds must not gain new panic paths from invariant checks. Use
`debug_assert!` only beside checks that are expected to be impossible in normal
execution; use `record_invariant_check` alone for lifecycle races or stale
runtime files that can temporarily exist during restart/recovery.
