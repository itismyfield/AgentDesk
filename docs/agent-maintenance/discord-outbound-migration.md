# Discord outbound coverage map

Use the v3 delivery layer for new notification sends and edits. Check the
producer's ownership rules before changing how an existing message is sent.
Interaction replies, file uploads and ordered answer pieces have separate
delivery contracts.

## 1. v3 API surface

| Concern | Source | Contract |
| --- | --- | --- |
| Message | `src/services/discord/outbound/message.rs` | `DiscordOutboundMessage` carries the delivery ID, target, operation, policy and optional create nonce. |
| Identity and operation | `src/domain/outbound/key.rs` | `OutboundDeliveryId` pairs correlation and semantic event IDs. `OutboundDedupKey` distinguishes targets and operations. `OutboundOperationKey` selects the operation, including `Send` and `Edit`. |
| Length | `src/domain/outbound/policy.rs` | `review_notification` selects compaction. `preserve_inline_content` rejects over-limit text. |
| Results | `src/domain/outbound/result.rs` | `DeliveryResult` carries receipts on success, fallback and duplicate replay. |
| Send and edit | `src/services/discord/outbound/delivery.rs` | `try_deliver_outbound` handles reservation, length policy, transport and error classification. An edit needs a structured unknown-message response (HTTP 404, Discord 10008) to confirm absence. |
| Transport | `src/services/discord/outbound/transport.rs` | `DiscordOutboundClient` defines the transport. `OutboundDeduper::reserve` coordinates concurrent attempts in the same process. |
| Source authorization | `src/services/message_outbox/source_registry.rs` | `validate_send_source_for` checks the source and `SendCallerClass` before delivery. |

Retired outbox sources remain readable. The worker in
`src/server/outbox_actionable_delivery.rs` reports `retired_source` before posting.

## 2. Production callsite coverage

| Producer | State | Entry point and delivery rule |
| --- | --- | --- |
| Manual text (`manual_notification`) | `mixed` | `send_manual_message` in `src/services/discord/outbound/send_gate.rs` checks the caller. `deliver_manual_notification` in `src/services/discord/outbound/manual_delivery.rs` uses v3 for inline text. `deliver_oversize` handles attachments and chunks. |
| Queued cards and notices (`placeholder_sends`) | `migrated_v3` | `send_outbound_message_with_nonce_classified` and `edit_outbound_message_classified` in `src/services/discord/gateway/outbound_messages.rs` handle creates and edits. Keep the stable nonce for retries. |
| Task notification cards | `migrated_v3` | `src/services/discord/task_card.rs` owns the durable card. Only a confirmed missing edit permits replacement. |
| Reaction fallback | `migrated_v3` | `ensure_queue_reaction_or_fallback_http` in `src/services/discord/outbound/reaction_control.rs` handles a failed queue reaction. |
| CLI channel text | `migrated_v3` | `send_message_to_channel` in `src/services/discord/discord_io.rs` calls `deliver_outbound`. |
| CLI file upload | `direct` | `send_file_to_channel` in `src/services/discord/discord_io.rs` carries the file payload. |
| Interaction replies | `direct` | `src/services/discord/commands/` and `src/services/chat/actions/` handle interaction tokens and ephemeral visibility. |
| Claude and Codex answers | `direct` | `src/services/tui_o/writer/` owns ordering, leases and reconciliation. See `src/services/chat/finish/writer_completion.rs` for completion. |
| Recorded agy answers | `direct` | `src/services/chat/answer/agy/live.rs` seals delivery plans. `src/services/discord/answer_port/agy.rs` provides the Discord adapter. |
| Dashboard Discord proxy (`dashboard_discord_proxy`) | read-only | No send to migrate. |

## 3. Delivery checks

Follow `deliver_outbound` and `try_deliver_outbound` in
[delivery.rs](../../src/services/discord/outbound/delivery.rs).
The process deduper can suppress concurrent attempts using the same key.
The durable owner must still reconcile an uncertain transport result after
a restart. For an edit, distinguish a confirmed missing message from a
timeout before deciding to create a replacement.

Existing regression cases in that module cover the main boundaries.

- `v3_dedup_reservation_suppresses_concurrent_retry_send` checks concurrent retries.
- `task_notification_edit_replacement_requires_structured_discord_unknown_message`
  checks the evidence needed for replacement.
- `inline_preserves_hard_limit_and_refuses_instead_of_splitting` checks the
  inline body limit.

To trace a producer, search for `deliver_outbound`, `try_deliver_outbound`
and the gateway methods above. For a deferred send, check the caller class
in `src/services/message_outbox/source_registry.rs` and the durable row
before following the transport.
