# agy input under the V2 input owner (#9307)

Model: `AgyOwnerInput.tla`, written against `2096517a24` (V1 mailbox queue plus live steering) and this branch (one V2 owner).

An agy turn is an ACP child kept in the delivery journal. The owner's front is settled as delivered only after the journal, or a confirmed steering row, holds the message. A steering row starts as a reservation (`confirmed = false`) before anything is sent and is confirmed only when the relay proves the message joined. Both are keyed by message id, so a repeated hand-off after a crash joins what is already recorded.

| Config | Mode | Broken rules |
|---|---|---|
| `AgyOwnerInputAfter.cfg` | empty V1, three arrivals, two crashes | none |
| `AgyOwnerInputLegacyAfter.cfg` | two inputs left in V1 across the restart | none |
| `AgyOwnerInputWaiting.cfg` | two inputs that wait for the turn, one that joins it | none |
| `AgyOwnerInputSteerBefore.cfg` | today: an arrival joins the running turn past the queue | `AcceptedInOrder` |
| `AgyOwnerInputMutAdoptEarly.cfg` | V2 adopted while V1 still holds input | `AcceptedInOrder`, `LegacyDrainsBeforeOwner` |
| `AgyOwnerInputMutSettleFirst.cfg` | front removed before the prompt is recorded | `NothingLost` |
| `AgyOwnerInputMutIgnoreJournal.cfg` | front sent again without reading the journal | `AcceptedOnce` |
| `AgyOwnerInputMutChargeWait.cfg` | waiting for the previous turn spends the setup budget | `OnlyFailuresSpendBudget` |

`AcceptedInOrder` lets an input that joins the running turn pass inputs that wait for its end, and nothing else.

## Transitions

| Action | Code |
|---|---|
| `Arrive` | `queue_io/input_owner/ingress.rs` `adopt_on` picks V1 or V2, `admit_raw` and `start.rs` `admit_synthetic` store it |
| `DrainV1` | the V1 kickoff, unchanged; `queued_head/v2/actor.rs` `v2_ensure_drained` refuses to adopt until it is empty |
| `Send` (idle) | `intake_turn/agy_recorded.rs` `Handoff::run`, prompt accepted by the relay |
| `Send` (turn running) | `owner_input/acp_input.rs` `settle_running`, `SteeringOffer::Joined` |
| `PreferJoiner` | `input_owner/drive.rs` `grant`, `queued_head/v2.rs` `Owner::prefer`, `origin.rs` `joins_acp_turn` |
| `Send`, delivery unknown | `SteeringOffer::Unconfirmed`: `retain_claimed_unconfirmed` keeps the original out of the queue, owes one notice and a retained receipt for the caller's origin; it is never sent again. A reservation left by a crash settles the same way, and the host turn's receipt never covers it |
| `Settle` | `queued_head/v2/control.rs` `hand_off_claimed`: the ticket and message id stay as delivered, so the same input asked again is a duplicate; the caller's origin moves to the steering row and then to the turn receipt |
| `PrepareFails` | `intake_turn/replay_start.rs` `settle_owner_setup`, `queued_head/v2/retry_wait.rs` `enter_retry_wait_claimed`; a wake before the retry is due may try again without a charge; the sixth charged failure goes to `retain_host_retry_front` |
| waiting for the previous turn | `OwnedEnd::NextTurn`, held without a retry record |
| `EndTurn` | mailbox finish, then the owner wake |
| `Crash` | V2 file on disk is adopted at boot by `runtime_bootstrap/queued_recovery.rs`, V1 text by the V1 boot restore |

## Entry points

| Path | Code | Under V2 |
|---|---|---|
| Discord live message | `router/intake_gate.rs` `handle_event` | `ingress::intake` |
| Discord queued or merged message | `queue_io/input_owner/ingress.rs` `enqueue` | same ticket as the live message |
| Catch-up after a gap | `queue_io` recovered arrivals | same ticket as the live message |
| Worker outbox row | `ingress.rs` `IntakeSource::RoutedWorker` | same ticket; standby refusal is before this and unchanged |
| HTTP `turn/start` | `headless_turn/admission.rs` `owner_start` | caller ticket, answers `accepted` |
| Agent handoff | `health/turn_deliver` `deliver_with_ports` | same as HTTP |
| iMessage | `health/turn_deliver/prepared.rs` `deliver_prepared` | identity from the message guid; the reply claim is restored by `acp_input.rs` `imessage_claim`; without a matching binding and writer, or when it owes its own reply, it waits for the running turn to end |
| Decision | `queue_io/decision_drain.rs` | person input, joins a running turn |
| Routine | `headless_turn/admission.rs` `owner_start` | waits for the running turn |
| Restart greeting, effort continuation | `commands/effort_restart/intent.rs` | not offered for agy, unchanged |
| Cancel, `/stop` | `queued_head/v2/control.rs` `cancel`, `cancel_claimed_locally` | removes the exact input |
| `/clear` | `queued_head/v2/clear.rs` `clear_channel` | V2 and any leftover V1 text in one actor turn |
| Boot | `runtime_bootstrap/queued_recovery.rs` `owner_channels` | every V2 file, whatever the provider |

## Moving a channel

A channel moves when its V2 file already exists, or when V1 has no waiting item, no dispatch marker, no queue on disk and no running turn. Until then every arrival goes behind the V1 text. A V2 file is never read as V1, so a moved channel cannot go back.

## Ownership branches of #8328

`legacy_divergence.rs` and `cross_runtime_owners.rs` are gone. `routine_owner.rs` stays: a thread whose routine turn runs under another registered runtime has its receipt only under that runtime's key, and without this read the thread is judged Idle while the routine still runs. Tests: `a2_second_registered_runtime_self_receipt_blocks_idle_pg`, `restarted_routine_thread_with_unread_routine_owner_stays_unknown_pg`, `registered_receipt_raw_proof_keeps_exact_keys_empty_queries_and_invalid_rows_pg`.

<!-- doc-path-refs: removed cross_runtime_owners.rs legacy_divergence.rs -->
