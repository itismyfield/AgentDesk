# Runtime Invariants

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
| `mailbox_active_turn_matches_dispatch` | While a foreground Discord turn is active, the channel mailbox owns exactly one active turn token. The turn's end removes that token before the next queued input starts. | `src/services/turn_orchestrator.rs` (`try_start_turn_kinded_result`), `src/services/discord/mailbox_finish.rs` | None. The rules and their tests are I8, I21 and I22 in [`relay-state-contract.md`](relay-state-contract.md). |
| `turn_id_unique_within_session` | A persisted turn id is `discord:{channel_id}:{user_msg_id}`. Discord message ids are unique within the channel/session scope. | `src/db/turns.rs` (`discord_turn_id`) | None; the id is the key of the turn's row. |
| `task_card_post_delivery_ambiguous` | A task card that crossed the POST boundary is found again or left alone. It is never posted a second time on a guess. | `src/services/discord/task_notification_delivery/card_post.rs` (`deliver_card_post_claim`) | Invariant counter in the same function. |
| `queue_row_settled_by_completed_turn_ledger` | A queued source that already has a confirmed terminal delivery is removed from the queue instead of being dispatched again. | `src/services/turn_orchestrator/active_source_dedup.rs` (`settle_completed_sources`) | Invariant counter in the same function, at `Warn`. |

The rules of the old relay were removed with it in #7651: `watcher_one_per_channel`,
`inflight_tmux_one_to_one`, `response_sent_offset_monotonic`,
`response_sent_offset_in_bounds`, `tmux_confirmed_end_monotonic`,
`recovery_phase_valid` and `recovery_mailbox_reregister_idempotent`. Old
`observability_events` rows can still carry their names.

## Observability Contract

- Emit invariant violations through `record_invariant_check` in `src/services/observability/emit.rs`.
- Store the invariant key in `observability_events.status` with payload fields
  `invariant`, `code_location`, `message`, and `details`.

Release builds must not gain new panic paths from invariant checks. Use
`debug_assert!` only beside checks that are expected to be impossible in normal
execution; use `record_invariant_check` alone for lifecycle races or stale
runtime files that can temporarily exist during restart/recovery.
