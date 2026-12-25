# Relay Live-State Taxonomy and Ownership Gates

<!-- doc-path-refs: removed src/services/discord/outbound/delivery_record.rs -->

This document classifies the current Discord relay live-state surfaces by
persistence and ownership. It is a current-state map, not approval of a future
multinode handoff design. In particular, it does not give a host-local file
cluster authority merely because that file survives a process restart.

The relay invariants remain normative in
[`relay-state-contract.md`](relay-state-contract.md). The multinode rules remain
normative in
[`agent-maintenance/multinode-transition.md`](agent-maintenance/multinode-transition.md).

## Four categories

| Category | Authority and recovery contract | Current relay state in this category | Code anchors |
| --- | --- | --- | --- |
| **Authoritative durable (PostgreSQL)** | Cluster-visible state whose database claim, lease, uniqueness, or CAS decides whether work may proceed. It survives host loss and may be consumed on another node according to its own fencing contract. | `message_outbox` rows and task-notification card state are authoritative for their delivery obligations. A session's `hosted_execution` record names the execution of its channel, and the turn receipts say what was answered. None of them makes a node-local queue, ledger or transcript position cluster-authoritative. | `src/services/message_outbox.rs:enqueue_outbox_pg_returning_id`; `src/services/discord/task_notification_delivery/store/card_claim.rs:claim_card_pg`; `src/db/dispatched_sessions/hosted_execution.rs:load_hosted_execution_pg` |
| **Host-local durable (lease-bound)** | Files survive a process restart on one host, but are valid only with the owning host's provider session, transcript generation, gateway/runtime ownership, and local file-lock or delivery-lease fences. They must never be read as cross-node authority. | `discord_pending_queue/<provider>/<token>/<channel>.json` is recovery-critical queue state and is hydrated into the local mailbox after restart. A channel's input owner and native settlement keep the input that was already handed to a provider. The writer's ledger under `o_store` keeps each piece it posts. `discord_delivery_records/<provider>/<channel>.json` is only read: nothing writes a delivery frontier any more. | `src/services/turn_orchestrator/pending_queue_persistence.rs:pending_queue_file_path`; `src/services/turn_orchestrator/pending_queue_persistence.rs:load_pending_queues`; `src/services/turn_orchestrator/native_settlement/boot.rs:activate_with`; `src/services/tui_o/store/ledger.rs:LedgerEntry`; `src/services/discord/outbound/delivery_record.rs:DeliveryRecord` |
| **In-memory projection** | Reconstructible, process-local coordination state. It may accelerate or serialize a live owner, but process loss discards it and another node must not infer ownership from its absence. Durable evidence must be consulted where an invariant requires it. | `ChannelMailboxRegistry` exposes the actor handle of each channel; `DeliveryLeaseCell` holds the one delivery lease of a channel. | `src/services/turn_orchestrator.rs:ChannelMailboxRegistry`; `src/services/discord/health/relay_state/lease.rs:DeliveryLeaseCell` |
| **Transient** | Data exists only while a read, parse, transport, or awaited operation is in flight. It is neither a recovery record nor an ownership claim. Loss is recovered only by replay from an already-authoritative source or is an accepted limitation. | A transcript row between its read and its ledger entry, and an HTTP request in flight. The ledger entry written before the request is what survives. | `src/services/tui_o/shadow/mod.rs`; `src/services/tui_o/writer/deliver/prepared.rs:record_outcome` |

### Required reading of the table

- `pending_queue`, the input owner's file and the writer's ledger are **host-local
  durable**, not PostgreSQL authority. Restart hydration does not imply cross-node
  adoption.
- The mailbox registry is an **in-memory projection** even when its queue contents
  have a host-local durable mirror.
- A piece of an answer is **transient** until the writer's ledger names it.
- PostgreSQL authority is scoped to the row's domain. For example, a claimed
  task-notification card does not confer ownership of the provider tmux session.

## Compatibility with current relay invariants

| Contract | Taxonomy consequence |
| --- | --- |
| I23 — one delivery lease per channel | `DeliveryLeaseCell` is an in-memory single-winner coordination projection. Winning it authorizes only the next local request for that channel; it does not create cross-node ownership. |
| I24 — the writer records a post before it sends it | The ledger is host-local durable. After a restart it, and not the lease, says whether a piece still has to be posted. |
| I25 — a channel's answers have one publisher | The publisher is the writer of the node that owns the channel's output. |
| I26 — the receipt of a turn is stored before its slot is released | The receipt is PostgreSQL state, so another node may read it. |

These contracts are composable: the lease prevents two local requests at once, the
ledger prevents a second post after a restart, and the receipt prevents a second run
of the same input. None is a substitute for a node-ownership lease.

The rows for the old relay (I9, I10, the durable-frontier CAS and the panel cache
epoch) ended with it in #7651.

## #4414 owner-decision gates

> **G2 is closed (#7651).** `discord_inflight`, its model `InflightTurnState` and every
> reader were deleted; no cache or fallback was kept. The other gates stand as they
> were written before that, so names of the old relay in them are historical.

Issue #4414 proposes demoting owned turn state to a transcript-derived view. Its
stated lifecycle is design, then user/owner approval, then staged implementation.
The following choices therefore remain explicit **decision gates**; this document
does not decide them.

| Gate requiring user/owner decision | Decision required before #4414 implementation crosses the gate | Why #4521 must not pre-decide it |
| --- | --- | --- |
| **G1. Persistent authority set and delivery-ledger schema** | Approve whether the target's only persistent authorities are the session registry and delivery ledger, and define the ledger identity, offset/generation coordinates, Discord message ownership, leases, and pipe-mode representation. | Calling today's `inflight` or delivery sidecar authoritative would prejudge the target schema; removing it without a ledger design would remove current recovery fences. |
| **G2. `inflight` residual role** | Choose whether `discord_inflight` is deleted, retained temporarily as a non-authoritative compatibility/recovery cache, or retained under the fallback architecture (“owned turn with reduced state surface”). Set the migration and rollback boundary. | `InflightTurnState` currently carries live Discord handles, transcript coordinates, finalizer identity, and recovery markers. Its post-#4414 residue determines whether any ownership stamp is useful. |
| **G3. Transcript-unanchored event attribution** | Approve how harness task notifications, synthetic turns, monitor turns, and other events without a stable transcript anchor join the derived turn view and delivery ledger. | #4414 lists this as an open question; choosing an identity here changes deduplication and completion semantics. |
| **G4. Queue ownership** | Approve whether the visible per-channel mailbox/pending queue remains AgentDesk authority or input arbitration is delegated to the TUI, including the accepted loss of queue visibility and restart behavior. | `pending_queue` is recovery-critical host-local state today. Moving or deleting it is a product/UX trade-off, not a documentation inference. |
| **G5. Pipe compatibility boundary** | Approve the common downstream contract under which pipe is a one-turn stream, including process-exit termination and which delivery-ledger fields are mandatory when no tmux transcript exists. | The hard pipe-mode constraint is part of #4414; a transcript-only implementation would violate it. |
| **G6. Pilot and fallback thresholds** | Before the pilot, approve measurable diff-size, regression-rate, relay miss/duplicate, and rollback thresholds for choosing derived-view migration versus the fallback “owned turn with reduced state surface.” | #4414 explicitly requires quantified criteria; selecting thresholds is an owner acceptance decision. |
| **G7. Cross-node loss and handoff objective** | After G1–G6 establish the residual state, decide whether active-host death may continue to lose in-flight relay work or whether cross-node adoption becomes a required SLO. | A cross-node `instance_id + epoch` stamp and PostgreSQL ownership reconciliation are useful only if residual authoritative work must transfer. Implementing them now risks a throwaway lease protocol. |

### Dependency rule for node ownership

- Until #4414 reaches the relevant owner-approved design gate, node ownership
  stamping and reconciliation are **P3/deferred** under the multinode track
  (#876–#884). No current sidecar may be promoted to cluster authority by
  documentation alone.
- After #4414 defines the residual durable state, re-audit only that residue. If
  cross-node adoption is approved, design `instance_id + epoch` fencing and
  PostgreSQL ownership comparison around the residual authority, not around the
  pre-migration `InflightTurnState` blob.
- Until both decisions land, fail closed: the owning node may recover its own
  files; another node must not adopt them.
