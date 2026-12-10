<!-- doc-path-refs: removed src/services/discord/commands/model_picker.rs -->
# Discord Outbound Migration — Coverage Map (#1006 v3 / #1280 / #1436 / #1457)

> Last refreshed: 2026-09-02 (manual: #5679 transport extraction and coverage-map refresh).
>
> `#5679` extracted the non-fresh transport implementation from
> `src/services/discord/outbound/turn_output_controller.rs` into
> `src/services/discord/outbound/turn_output_controller/transport.rs`. The parent
> remains the public planner/facade and the dormant `SendFresh` path remains in
> `turn_output_controller/fresh_send.rs`; no production owner or direct Discord
> callsite was added, so the delivery callsite counts and migration categories
> below are unchanged.
>
> — **on unix**, the recovery / fresh-send / orphan family joined the shadow
> journal, at the anchor S5a corrected. Its three confirmed-delivery entry points
> (the leased no-anchor fresh send, the anchored-replace edit-failure fallback,
> and the same fallback through the turn-output controller) open one obligation
> immediately before `RecoveryDeliveryContext::record_durable_frontier`, and that
> funnel returns its own verdict so the obligation settles `C` only when the
> durable write returned `Ok`; every refusal it already had — no tmux session
> name, no current generation marker, write error, anchor bind not persisted —
> settles `U` naming itself. Two ceilings are declared rather than papered over:
> the obligation opens AFTER transport, because two of the three entry points only
> learn that they advance the frontier from the edit transport's own answer, so a
> recovery delivery lost mid-POST leaves no trace; and it emits no `T`, because no
> receipt is observable on this path and synthesising one from the anchor message
> id would make `requested == returned` structurally true. The journal stays
> shadow-only with nothing reading it back, and the recovery path's bypass of the
> `shadow_mirror_delivered_frontier` funnel is deliberately still there — S5b
> measures that bypass, T1 S7 closes it. Off unix this family is uninstrumented:
> the journal is `#[cfg(unix)]` while `recovery_engine` / `recovery_paths` /
> `outbound` are not, so the family reaches it through one `cfg` door whose
> non-unix half is an uninhabited enum. The uninstrumented baseline moves 2 -> 1;
> the one family still uninstrumented is `pipe stream epoch`, whose own anchor is
> the open question S5a raised. No delivery behaviour changes, so the coverage
> rows below are unchanged.

> Last refreshed: 2026-08-08 (#5071 T1 S5a — the shadow journal's **family map**
> was corrected; no family gained instrumentation and the uninstrumented baseline
> stays 2. The recovery / fresh-send / orphan family was anchored on
> `tmux_reaper.rs::reap_fresh_routine_orphan`, a file that writes no delivery at
> all — no durable frontier write, no completed-turn ledger append, no transport,
> no journal — and matched the family only by the words "fresh" and "orphan" in a
> symbol name. The anchor now names
> `recovery_engine/terminal_text_idempotency.rs::record_successful_fresh_send`,
> the entry point of the one funnel that holds all three of this family's durable
> writes. A new rule test requires EVERY family anchor to show delivery work in
> its own file, so the next mis-anchor fails rather than being measured; the audit
> behind it found one more anchor with no delivery work, `pipe stream epoch`
> (`tmux_watcher/turn_stream_collector.rs`), which is carried as a single named
> exemption pinned to stay empty rather than being silently accepted or fixed out
> of scope. `fresh_send.rs`'s durable write stays out of the map because
> `OutputPlan::SendFresh` has no production constructor, pinned so the S1r-2~5
> owner cutovers must answer it. No Rust changes, no delivery behaviour changes,
> so the coverage rows below are unchanged.)

> Last refreshed: 2026-08-06 (#5071 T1 S3b — the five **no-transport** watcher
> frontier advances now record themselves. Silent-turn suppression, cancel-tombstone
> suppression, fresh ready-for-input idle, post-terminal-without-inflight suppression
> and the dead-tmux tail drain each advance the frontier with no POST, no attempt and
> no receipt, so each emits `O`+`S` only and is never counted as Delivered. The
> post-terminal arm re-enters with the same range on every poll pass, so its
> observation shares the one-shot range test that already keeps its warning from
> repeating. The non-lease committed-path advance in `tmux_watcher.rs` is deliberately
> NOT one of these — its session-bound-delegation case really POSTed and the sink
> family already journals it; a comment there records why. No delivery behaviour
> changes, so the coverage rows below are unchanged.)

> Last refreshed: 2026-08-06 (#5071 T1 S3a — the **watcher terminal family** joined the
> shadow journal. The watcher's own leased direct send opens an obligation before
> transport and settles it from the guarded delivery result, so only a `Persisted`
> durable record yields `T`+`C` while a proof-less advance settles as `Unknown`. The
> placeholderless fresh-send arm gained
> `send_long_message_raw_with_reference_rollback_returning_receipts`, and the cutover
> deferred-replace receipt variant gained its first production consumer, so those arms
> carry Discord's returned channel. The controller/gateway long-chunk path still reports
> message ids only, so it yields no receipt and the journal leaves that obligation open
> rather than synthesising one. `JournalObserver` moved from a sink field to one
> process-wide instance so both families serialise onto a single actor. No v3 producer or
> direct-send callsite is added and no delivery behaviour changes, so the coverage rows
> below are unchanged.)

> Last refreshed: 2026-08-06 (#5071 T1 S2 — the raw `formatting` transports gained
> receipt-preserving parallel entry points
> (`send_long_message_raw_with_rollback_returning_receipts`,
> `replace_long_message_raw_{deferred,with_outcome}_returning_receipt`). Two of the
> four sink-direct receipt kinds — **long-chunk and edit** — now carry the channel
> Discord answered with rather than the channel that was requested, so the
> journal's `channel_mismatch` classification stays reachable on those paths. The
> other two — **referenced and split** — are unchanged: that work is D1, deferred
> to S6 with contract C7, so `formatting/delivery.rs` is byte-identical to its
> pre-slice state and the multi-chunk arm of `task_notification_context.rs` still
> returns no receipt. The legacy names and return types are unchanged thin
> wrappers, and no v3 producer or direct-send callsite is added, so the coverage
> rows below are unchanged).

> Last refreshed: 2026-08-04 (#5071 T1 S1 r2 — `DiscordTransportReceipt` preserves requested/returned channel IDs and message ID for the shadow journal; outbound delivery callsite coverage remains unchanged).

> Last refreshed: 2026-07-24 (#4508 review follow-up — watcher anchored short-replace now uses an edit-only deferred transport boundary in both controller and retained legacy paths. On edit failure, the range owner keeps the same delivery lease and suppresses fallback POST only after a locked, stable pre-edit-path/generation + EOF-bounded durable-frontier recheck; any rotate, marker, metadata, or frontier uncertainty remains fail-open. Already-committed reconciliation reuses delivered-anchor-aware guarded placeholder cleanup and drops local/orphan tracking only after cleanup commits. This changes A4 replacement authority and lifecycle parity, but adds no v3 producer or direct-send callsite; the coverage rows below are unchanged).
>
> Last refreshed: 2026-07-24 (#4536 — confirmed idle/catch-up ranged POSTs now persist a generation-scoped ordered JSONL frontier before advancing the in-memory watermark. This adds an internal delivery-record commit writer but no Discord transport verb or v3 producer callsite; the coverage map below is unchanged).
>
> Last refreshed: 2026-07-23 (#4797 round 4 — test gateway implementations thread the queued-dispatch capability required by the `TurnGateway` trait; outbound controller delivery verbs, production callsite coverage, and delivery semantics are unchanged).
>
> Last refreshed: 2026-07-21 (against #4706 lint-debt annotations only; outbound callsite coverage and delivery semantics are unchanged).

> Last refreshed: 2026-07-03 (against #3874 dead-code removal — manual outbound callsite coverage map refreshed after removing permanently-None `Option<&Db>` threading; no delivery semantics change).

> Last refreshed: 2026-07-11 (#4424 — `message_outbox/source_registry.rs` is now the single typed, caller-class-scoped authorization table for send and message_outbox enqueue; eight verified producers are added for LoopbackInternal only. Delivery verbs and v3 callsite migration status are unchanged.)

> Last refreshed: 2026-07-11 (#4448 — the retired
> `agent_quality_rollup` outbox producer was removed from the source registry;
> `quality_regression_alerter` is the sole quality-alert producer. The
> `auto-queue-monitor` label now matches its live script producer. No delivery
> verb or v3 callsite changed.)

> Last refreshed: 2026-11-01 (meetings, agent quality rollups and voice were
> removed, so `quality_regression_alerter`, the meeting notifications and the
> voice producers no longer exist. Older notes below keep their history.)

> Last refreshed: 2026-07-11 (#4448 review follow-up — quality regression
> cooldowns and terminal auto-queue entry failures now commit their
> `message_outbox` obligation in the same PostgreSQL transaction as the owning
> state change. The shell monitor persists an action ID before submission and
> uses the protected `/api/message-outbox/monitor-alerts` durable enqueue route,
> so a crash before its local commit retries the same obligation.)

> Last refreshed: 2026-07-11 (manual: scheduled-message source registration and touch gate).

> Last refreshed: 2026-07-11 (#4247 S0 review follow-up — removing the sole
> destructive reaction-removal intake route also retires the unreachable
> `AlreadyStopping` reaction-control reply reason. The live
> `QueuedCardPostFailed` referenced lifecycle notice, its outbound-v3 delivery
> path, dedup identity, and every remaining callsite are unchanged.)
>
> Last refreshed: 2026-07-16 (#4248/#4329 review follow-up —
> `router/intake_gate/queue_effects.rs` adds `QueueReactionFailed` as a second
> `send_reaction_control_reply` reason when the reaction-only queue marker cannot
> be delivered. It reuses the existing referenced outbound-v3 lifecycle notice
> path and stable per-message correlation id; no new direct Serenity send exists.)

> Last refreshed: 2026-07-11 (#4438 — the test-only default-OFF long-chunk
> delivery-record check now holds the shared test-environment lock and resolves
> `AGENTDESK_ROOT_DIR` inside a scoped temp root. Production delivery-record
> authority, rollout defaults, writers, and outbound callsite coverage are unchanged.)

> Last refreshed: 2026-07-11 (manual: #4055 adds durable task-notification card create/edit delivery. `DiscordOutboundMessage` now carries an optional create nonce + enforcement bit, nonce-bearing payloads are single-message only, Serenity nonce POST lives in `outbound/transport.rs`, and only structured edit `404/10008` becomes `DeliveryResult::ConfirmedMissing`; every transient/ambiguous edit remains non-reposting.)

> #3664 outbound bot-selection note: the outbox drain (`src/server/mod.rs`)
> now resolves the delivery bot via `message_outbox::delivery_bot_for_target_session`.
> For a private (DM) session — tmux name `AgentDesk-<provider>-dm-<digits>` with a
> `channel:<id>` target — outbound delivery routes through the **provider bot**
> (e.g. claude), because the announce/notify bots are not participants in a user
> DM and Discord rejects their send (`Missing Access` → 403). Guild channels keep
> their configured announce/notify bot. The `send_gate` `dm_default_agent`
> authorization still gates the provider-bot DM path (no #2047 weakening).

> Implementation refresh for #1457 / #2368 / #2533 / #2535: v3 delivery now
> covers dispatch outbox, review followups, issue announcements, monitoring
> status, meeting notifications, short manual/DM notifications, gateway
> placeholder sends, routine Discord logs, and dispatch completion summaries
> directly. `OutboundDeduper` has an in-flight reservation primitive for atomic
> lookup/send/record/release behavior, and migrated producers can share one
> process-wide in-memory deduper after building their outbound delivery key.
> Turn-owned delivery paths can pass a `CancelToken` so post-cancel sends,
> fallback retries, split chunks, and headless outbox enqueue are suppressed.
>
> Last refreshed: 2026-06-20 (against #3593 codex HIGH — restores the generation-checked, read-authority-flag-INDEPENDENT durable-frontier-end reader `delivered_frontier_end_current_generation` in `outbound/delivery_record.rs` and fuses it via `max` with the in-memory committed offset in `committed_floor_for_resend_dedup`. The synthetic-resume / placeholder re-send dedup gate in `tmux_watcher.rs` reads this fused floor so it stays a TRUE superset of the #3520 new-message guard even under `AGENTDESK_DELIVERY_RECORD_AUTHORITY=OFF`, the default, where `effective_committed_offset` returns only the in-memory offset — which a restart/synthetic-resume resets to 0 while the durable current-generation frontier still holds the delivered high-watermark. `max` only raises the floor and the reader is current-generation-only per the #1270 guard, stale-gen → 0, so a genuinely-new post-reset answer is never over-suppressed. Earlier under #3520 the watcher-direct fallback gated `has_direct_terminal_response` on the same reader to suppress re-mirroring already-delivered text as a duplicate message at the same prompt anchor. Outbound delivery semantics otherwise unchanged).
>
> Last refreshed: 2026-06-20 (against #3610 codex review — M4 invariant gate on the bridge long-chunk arm. The durable-frontier helper `record_long_chunk_terminal_delivery` in `outbound/delivery_record.rs` is now documented to fire ONLY when the caller's `lease.commit_and_advance(.., Delivered)` returned `true`; the `turn_bridge/mod.rs` long-chunk `Ok` arm captures that bool and gates the helper call on it. A non-Leased / identity-mismatch / reclaimed cell makes `commit_and_advance` return `false` WITHOUT advancing the in-memory `confirmed_end_offset`, so recording `delivered_frontier.range = end` in that case would leave the durable frontier END ahead of the authority — the exact M4 violation. No signature / callsite-map change; the helper's coverage row and outbound delivery semantics are otherwise unchanged).
>
> Last refreshed: 2026-06-20 (#3610 PR-1d — watcher legacy long-chunk arm now also records a durable terminal delivery. The same `record_long_chunk_terminal_delivery` helper in `outbound/delivery_record.rs` is now reached from the watcher long-chunk fallback (`tmux_watcher::terminal_send`, the `watcher_should_send_ordered_new_chunks_for_terminal_fallback` path, later controller-routed by #3998 S1-d), which is the arm that watcher-owned sessions — `relay_owner_kind=watcher`, the production majority — actually take for long messages. Same M4 gate: the call lives in that arm's `if committed && Delivered` success branch, so it fires only when the in-memory advance succeeded. Anchor is the last-chunk `message_ids.last()` msg_id (placeholders dropped → range-only), same-channel (frontier key = delivery = `channel_id`), range = (`watcher_lease_start`, `watcher_lease_end`); dedup byte-0. Recording logic mirrors the bridge sibling; `tmux_watcher.rs` only wires the anchor through. No outbound API / callsite-map change).
>
> Last refreshed: 2026-06-20 (#3610 PR-2 + codex r2 — adds a READ-ONLY recovery anchor reader, now housed in `outbound/delivery_frontier_probe.rs`: `current_generation_delivered_anchor(provider, channel, tmux_session_name) -> Option<CurrentGenerationAnchor>` (and its path-based core `…_at`), returning the durable `delivered_frontier`'s `(panel_msg_id, panel_channel_id, range)` ONLY when (a) the #1270 generation gate passes and (b) the anchor pair is fully populated/non-zero. It is the structural stale-anchor guard for the default-OFF `recovery_paths/restart.rs::try_recover_anchor_repost` fallback (#3607 "committed-then-gone" repost); it NEVER writes and resolves NO new offset, so it adds no new dedup writer. codex r2 follow-ups touch ONLY non-outbound files: (Issue-2 storm guard) the committed-branch dispose in `recovery_engine.rs` passes `tmux_alive = false` so a repeatedly-transient send-new is budget-bounded rather than pane-preserved forever; (Issue-1) `restart.rs` documents that this reader is keyed by `state.channel_id` (delivery channel) so the bridge-reused-watcher CROSS-channel case (owner ≠ delivery; frontier file keyed by `watcher_owner_channel_id`) is a known coverage gap — a missed repost, never a mis-repost — pending owner-channel persistence on the inflight row. No change to the read/write callsite map or outbound delivery semantics).
>
> Last refreshed: 2026-06-26 (#3709/#3710 — TUI-direct bridge long terminal relay now calls the explicit long-message-with-rollback gateway method instead of falling through the single-message trait default. The trait default itself now splits and rolls back partial chunks for custom test gateways. `turn_bridge/mod.rs` completion logging remains blocked until terminal delivery is committed, so a placeholder-only `RejectOverLimit` failure can no longer be logged as a completed relay. No v3 outbound API shape or durable delivery-record writer changed).
>
> Last refreshed: 2026-06-28 (#3746 — release health now reports the delivery-record rollout mode as `delivery_record_rollout`: shadow flag state, authority flag state, effective dedup authority, same-turn backward-write enforcement mode, and configuration warning count. This is read-only visibility; `AGENTDESK_DELIVERY_RECORD_AUTHORITY=OFF` still means `effective_committed_offset` uses the in-memory committed offset and the same-turn backward-write guard remains observe-only. Synthetic-resume paths that intentionally read the current-generation durable frontier flag-independently are unchanged).
>
> Last refreshed: 2026-06-28 (#3751 — `InflightTurnState` still carries `watcher_owner_channel_id` for same-binary fast reads, but the mixed-binary-safe source of restart recovery is the separate `discord_delivery_owner_context` sidecar stored under the delivery channel. `recovery_paths/restart.rs::try_recover_anchor_repost` first resolves that sidecar delivery-channel → watcher-owner mapping, falls back to the inflight field / `state.channel_id` for legacy rows, and rejects shared-owner stale anchors whose recorded `panel_channel_id` does not match the recovered delivery channel or whose range starts at/after the row's `last_offset`. `logical_channel_id` remains a thread-parent axis and is explicitly not used for delivery-record lookup. The repost target still comes from recorded `panel_channel_id`; stale-generation and `MessageGone` guards are unchanged).
>
> Last refreshed: 2026-06-29 (#3807 — manual notification over-limit chunk delivery now wraps `split_message` output with compact continuation context markers, matching the other long-message split paths. This is still the existing compatibility chunk shim in `outbound/manual_delivery.rs`; no v3 outbound API shape, dedup writer, attachment policy, or direct-send inventory category changed).
> Last refreshed: 2026-06-29 (#3872 — long-message split paths removed visible `[n/m]` continuation markers while preserving ordered chunk delivery and existing rollback/delivery-confirmation semantics. No v3 outbound API shape, attachment policy, or direct-send inventory category changed).
>
>
> Last refreshed: 2026-07-01 (#3794 — turn-output controller rollout closeout. All six owner cutovers (A2b sink, A3 standby, A4 watcher, A5 turn_bridge, A6a recovery, A6b tui_prompt_relay) were wired behind `AGENTDESK_*_CONTROLLER` flags and release forced all six `=1` so the controller path was effective on every release node. The additive per-node rollout health surface from #3794 was later retired with the flags in #3998 S1-f2).
>
> Last refreshed: 2026-07-03 (#3998 S1-d — A4 watcher anchored full-body long chunks and A5 turn_bridge anchored long chunks now route through the turn-output controller behind their existing owner flags. `OutputPlan::SendNewChunks` gained `delete_anchor`; controller transport sends rollback-aware chunks first, then best-effort deletes the active anchor, and returns chunk metadata for owner cleanup/durable-anchor records. The retained turn-output exclusions are now exactly five: empty body, `NoRange` deliver-without-advance (#4048), headless enqueue (no direct Discord POST), watcher no-placeholder new-message fresh-send (`placeholder_msg_id == None`; anchor-less fresh-send is not yet a controller verb, same class as A6a's `None`-placeholder fresh-send and re-evaluated with the #3998 legacy-retirement phase), and TUI completion gate (#4047). This preceded the #3998 S1-f1 default flip).
>
> Last refreshed: 2026-07-03 (#3998 S1-e — the remaining A2b/A3/A6a retained exclusions are enumerated in §8.1.1 with code conditions, rationale, blockers, and pin tests. Together with #4053's A4/A5 inventory and #4054's A6a D1 idempotency fix, the Phase-B excluded-arm GO condition is satisfied as "all arms represented or explicitly retained with linked blockers". No code/default/flip changed).
>
> Last refreshed: 2026-07-03 (#3998 S1-f1 — the six turn-output controller owner getters now compile default ON. Unset, `=1`, and `=true` enable the controller; `=0` and `=false` are the explicit per-owner rollback opt-outs. Release had already run env-ON since #3794, so that soak transfers to compiled-default ON. The release `~/.adk/release/config/launchd.env` entries forcing all six `=1` are now redundant; removing them is an operations cleanup, not part of this PR. Legacy-arm deletion remains a follow-up slice).
>
> Last refreshed: 2026-07-03 (#3998 S1-f2 — the six turn-output controller rollout flags are retired. The controller path is unconditional for structurally eligible arms; the deleted rollback lever is replaced by git revert. The A6b `tui_prompt_relay_controller_cutover.rs` (removed) module and read-only `turn_output_controller_rollout` health surface were removed. Retained legacy exclusions in §8.1.1 are unchanged).
>
> Last refreshed: 2026-07-04 (#4081 — `outbound/delivery_record.rs` gains a bounded recent-content fingerprint ring (BLAKE3, 16 entries / 15 min TTL, keyed channel + RAW pre-format body + watcher generation) recorded by the existing `record_delivered_frontier_with_body` writer, plus the read predicate `recent_delivered_content_matches`. The canonical fingerprint representation is the RAW pre-format extractor body at ALL record sites; the last formatted-representation holdout — the cancel/stop terminal replace in `turn_bridge/mod.rs`, which recorded the `format_for_discord_*` + `[Stopped]` display text — now records the raw `remaining_response` via the `terminal_delivery::record_stopped_turn_terminal_replace_delivery` helper. The duplicate-relay refusal itself lives in `tmux_watcher/turn_identity.rs` (3-signal conjunction: degenerate legacy lease key AND byte-identical recent RAW body AND no fresh in-range assistant output) and returns before the commit path. No new durable writer, retry, cleanup, delivery API shape, or direct-send callsite; the production callsite coverage map is unchanged).
>
> Last refreshed: 2026-07-05 (#4049 S4-b — direct reaction/queue-marker call remnants are removed in favor of the turn_view_reconciler single path: the dead `TurnGateway::add_reaction`/`remove_reaction` trait surface and `discord_io` raw add_reaction wrapper are deleted, `outbound/turn_output_controller.rs` sheds its direct reaction call-sites (no controller verb change, delivery arms untouched), and queue ➕/🔄 add/remove plus the three queue-exit-feedback sites route through the reconciler with an untracked best-effort remove fallback for pre-migration reactions. No delivery API shape change; the production callsite coverage map for turn-output delivery is unchanged).
>
> Last refreshed: 2026-08-12 (#5177 r2 — `decide_policy_with_limits` in `outbound/decision.rs` now uses `discord_message_units()` for all length gates (`decide_length`) instead of `chars().count()`, unifying the outbound policy planner on shared UTF-16 code-unit conservative policy. `outbound/delivery.rs` routes the policy decision through this unified gate unchanged; no delivery API shape, dedup semantics, or direct-send callsite coverage changed. Outbound policy coverage map and production callsite inventory below remain unchanged).
>
> Companion docs: [`docs/discord-outbound-remaining-producers.md`](../discord-outbound-remaining-producers.md) (#1175 closure), [`docs/source-of-truth.md`](../source-of-truth.md).

This is the single source of truth for "where is each Discord outbound callsite
on the v3 migration path?". The former compatibility facade
`src/services/discord/outbound/legacy.rs` (removed) was removed in #2535 after the last
production producers moved to direct v3 envelopes. The outbound API now lives
in `src/services/discord/outbound/{message, policy, decision, result, delivery,
transport}.rs`, plus the #3089 A1 turn-output controller skeleton in
`outbound/turn_output_controller.rs` (pure add, no live owner yet).

As of #2535, "migrated_v3" means the callsite builds a v3
`DiscordOutboundMessage` and calls `outbound::delivery::deliver_outbound`
directly. Everything else is either a direct serenity call (`channel_id.say` /
`channel_id.send_message` / `channel_id.edit_message` / `ctx.say`) or a custom
HTTP path.

---

## 1. v3 API surface (`src/services/discord/outbound/`)

| Symbol | Path | Status | When to use |
|---|---|---|---|
| `DiscordOutboundMessage` (v3) | `outbound/message.rs` | active — multiple production callers | All future sends/edits. Carries `OutboundDeliveryId` (mandatory `correlation_id` + `semantic_event_id`), `OutboundTarget`, `OutboundOperation`, `DiscordOutboundPolicy`, and an optional single-message Discord create nonce with explicit enforcement. |
| `OutboundTarget::{Channel, Thread, DmUser}` | `outbound/message.rs:82` | active for channel, thread, and DM delivery | Replaces legacy `(channel_id, Option<thread_id>)` pair with sum type. `DmUser` lets v3 resolve/create the DM channel through `DiscordOutboundClient::resolve_dm_channel`. |
| `OutboundOperation::{Send, Edit{message_id}}` | `outbound/message.rs:125` | active through v3 and legacy adapter | Encodes send-vs-edit at the type level (legacy used `Option<edit_message_id>`). |
| `OutboundDedupKey` | `outbound/message.rs:68` | active | Structured key that prevents `("a::b","c")` vs `("a","b::c")` collisions in the legacy delimiter-joined form. |
| `decide_policy_with_limits(...) -> DiscordOutboundPolicyDecision` | `outbound/decision.rs:137` | active pure planner | Pure function that turns a v3 message + policy into a delivery plan (split / fallback / dedup). Does not perform I/O. |
| `DiscordOutboundPolicy` (v3 in `policy.rs`) | `outbound/policy.rs:57` | active | New policy with named presets, including `dispatch_outbox()`, `review_notification()`, and `preserve_inline_content()`. |
| `DeliveryResult` | `outbound/result.rs` | active | Single outbound result source; carries ordered `DeliveredMessage` metadata for success, fallback, and duplicate replay. `ConfirmedMissing` is emitted only for an edit with structured Discord HTTP 404 + code 10008, allowing a durable owner to replace a proven-missing message without treating transient errors as absence. |
| **v3 delivery** `deliver_outbound<C>(...)` | `outbound/delivery.rs:46` | active | Executes the v3 message/policy/decision/result contract. Accepts an optional `CancelToken`; split delivery records ordered chunk metadata and duplicate replay preserves it. Success paths record the reservation; terminal skip/permanent-failure paths explicitly release it before returning. |
| `DiscordOutboundClient`, `HttpOutboundClient`, `OutboundDeduper` | `outbound/transport.rs` | active | Transport trait, HTTP client, nonce-aware Serenity create helper, fingerprint helper, and in-memory dedup store with atomic `reserve` / in-flight wait semantics over the lookup -> send -> record/release window. v3 stores serialized `Vec<DeliveredMessage>`. |
| `shared_outbound_deduper()` | `outbound/mod.rs` | active | Process-wide in-memory deduper shared by migrated producers once they have built a structured outbound delivery key. This is only the final in-process duplicate-send guard; durable SQL outbox uniqueness still belongs to the `message_outbox` enqueue/claim path. |
| `validate_send_source_for(...)` / `SendCallerClass` | `services/message_outbox/source_registry.rs` | active — shared by enqueue and send gates | Exact, case-sensitive source authorization with one typed static policy table plus the unchanged known-agent fallback. New internal producers must be registered here and remain caller-class scoped; `message_outbox` validates as `LoopbackInternal` before DB work. |
| **turn-output controller** `deliver_turn_output<G, L>(...)` | `outbound/turn_output_controller.rs` | **all six owners structurally routed; rollout flags retired in #3998 S1-f2; rollback is git revert** | The single delivery entry point routes the turn-output surfaces through the controller (sink / standby / watcher / turn_bridge / recovery / tui_prompt_relay) whenever each owner’s structural conditions are satisfied. A4/A5 route anchored short-replace and anchored long-chunk-with-delete terminal delivery through the controller; anchored long chunks use `SendNewChunks { delete_anchor: true }` (chunks first, best-effort anchor delete after full success, delete failure records cleanup but stays Delivered). The watcher no-placeholder new-message direct fallback remains legacy because anchor-less fresh-send is not yet a controller verb. The retained exclusions are empty body, `NoRange` deliver-without-advance, headless enqueue, watcher no-placeholder new-message fresh-send, and the TUI completion gate (see §8.1.1). A2b (`session_relay_sink` short-replace) owns lease `commit`+advance inline before any post-send await (I1), never advances on ambiguous/partial transport (I2), maps `ReplaceLongMessageOutcome::PartialContinuationFailure` to non-advance, and drives the live placeholder card to its terminal state via `PlaceholderController.transition` with the explicit `EditFailPlaceholderPolicy` (#2757) fence. The held lease is RAII-released on future cancel/panic via the internal `ControllerLeaseGuard` (review-fix H1 r2), matching legacy `SinkDeliveryLeaseGuard::Drop`; the guard now keys acquire/renew/commit/release on `DeliveryLeaseKey` instead of `TurnKey`, preserving non-zero turn identity while disambiguating id-0 rows with inflight `started_at` + `turn_start_offset` when both are present and otherwise using the explicit degenerate legacy fallback. If no `lease_key` is supplied, the controller uses the existing markerless path and never commits/releases a lease. The `DeliveryLease` trait abstracts the frozen #3041 `DeliveryLeaseCell` so the controller's commit invariants are mutation-tested. |

`scheduled_message` is a `LoopbackInternal`-only static source used by scheduled
push delivery and agent `push_raw` fallback enqueue. Normal agent delivery is a
headless-turn relay and does not enqueue this source. Any change to that producer
label or caller class must update `services/message_outbox/source_registry.rs`, its exact-label
and caller-class tests, and this coverage page in the same change.

`DeliveryOutcome::Delivered` replace metadata is additive: `FreshFallbackAfterEditFailure` carries the fallback replacement anchor when Discord returns one, so A6a recovery can re-record D1 idempotency while non-recovery owners continue to ignore the extra field.

For A4 watcher anchored short-replace, #4508 splits edit from fallback-send authority. Both the controller adapter and retained legacy branch capture the watcher transcript path/generation before the edit await, keep the same `DeliveryLease` across edit, durable recheck, and possible fallback, and issue a fresh POST only when the locked path/generation/EOF/frontier snapshot does not prove the range committed. A proven concurrent commit returns `AlreadyCommittedAfterEditFailure`; its stale-placeholder cleanup uses the shared delivered-anchor-aware guard and clears placeholder/orphan tracking only after deletion commits. Thus controller and legacy paths have the same fail-open transport and lifecycle boundary without introducing a new callsite category.

`outbound/mod.rs` re-exports the v3 message/policy/result and shared
transport primitives. New production callsites should import
`outbound::delivery::deliver_outbound` explicitly.

The turn-output controller (`outbound/turn_output_controller.rs`, #3089) now has
**all six owner cutovers structurally routed** (A2b sink, A3 standby, A4 watcher,
A5 turn_bridge, A6a recovery, A6b tui_prompt_relay). #3998 S1-f2 retired the six
rollout env flags and deleted their read sites; rollback is now git revert. A4/A5
move the anchored short-replace arms and anchored long-chunk-with-delete arms off
legacy. The A4 watcher no-placeholder
new-message path still stays legacy: with a real ordered range and a non-empty
non-TUI body, `placeholder_msg_id == None` fails the watcher `has_placeholder`
gate and takes the raw fresh-send branch because anchor-less fresh-send is not
yet a controller verb. The retained exclusions are empty body, `NoRange`,
headless enqueue, watcher no-placeholder new-message fresh-send, and the TUI
completion gate; §8.1.1 records the remaining A2b/A3/A6a owner-specific arms
beside the #4053 A4/A5 inventory, so the legacy branches are intentional rather
than untracked. The former read-only `turn_output_controller_rollout` health block
was deleted with the rollout flags.

---

## 2. `production_callsite_coverage` map

The five keys come from the static-analysis §1.2 schema. State values:
`direct` = bypasses the outbound layer entirely. `migrated_v3` = uses v3
`outbound/message.rs` types and `outbound::delivery::deliver_outbound`
directly.

| Key | State | v3 ready? | Owner | Source of truth |
|---|---|---|---|---|
| `dispatch_outbox` | `migrated_v3` | yes | dispatch / outbox squad | §3.A |
| `review_notifications` | `migrated_v3` | yes | dispatch / review squad | §3.A |
| `dm_reply` | `mixed` (short text = `migrated_v3`; oversize attachment/chunk shim = compatibility) | partial | health / DM squad | §3.A + §3.B.attachment |
| `placeholder_sends` | `mixed` (gateway/turn_bridge = `migrated_v3`; tmux watcher = `direct`) | partial | tmux / turn-bridge squad | §3.A + §3.B.placeholder |
| `dashboard_discord_proxy` | n/a (read-only) | not applicable | dashboard squad | §3.C |

`mixed` for `placeholder_sends` is the load-bearing finding: any future
guard must scope to "new callsites" rather than "no `.send_message`/`.edit_message`
allowed", because the streaming rollover path in
`src/services/discord/tmux_watcher/provider_output_guard.rs` (`guard_rollover`,
which edits through `http::edit_channel_message`) legitimately bypasses outbound for
order-preserving multi-message stream continuation (see §4 exclusions).

`mixed` for `dm_reply` is intentionally narrow: sub-2k text now uses
`OutboundTarget::DmUser(UserId)` and the v3 transport resolves the DM channel.
Oversize `/api/discord/send` and `/api/discord/send-dm` payloads still call the existing
attachment/chunk helpers until v3 grows attachment-capable transport.
#3874 only removed the dead `Option<&Db>` parameter threading from this manual
send API path; it did not change these coverage states.

---

## 3. Callsite inventory

### 3.A Migrated through outbound `deliver_outbound`

These callsites already use the unified delivery engine. Rows marked
`migrated_v3` build a v3 envelope and call `outbound::delivery` directly.

| File:line | Producer | Notes |
|---|---|---|
| `src/services/dispatches/discord_delivery/transport.rs` (`post_dispatch_message_to_channel_with_delivery`) | `dispatch_outbox` | **migrated_v3**. Builds a v3 `DiscordOutboundMessage` with `OutboundTarget::Channel`, `DiscordOutboundPolicy::dispatch_outbox()`, and summary-based minimal fallback. Correlation = `dispatch:<id>`, semantic = `dispatch:<id>:notify`. |
| `src/services/dispatches/discord_delivery/orchestration.rs` (`send_review_result_message_via_http`) | `review_notifications` | **migrated_v3**. Pass/Unknown verdict followups use `DiscordOutboundPolicy::review_notification()`. Correlation = `review:<card_id>`, semantic = `review:<dispatch>:<verdict>:<api_base>`. Per-producer static `review_followup_deduper()`. |
| `src/services/dispatches/outbox_route.rs` (`post_dispatch_completion_summary`) | final dispatch thread callback | **migrated_v3**. Ensures the dispatch thread is postable, then posts the completion summary through v3 with a per-producer `dispatch_completion_summary_deduper()`. |
| `src/services/issue_announcements.rs` (`send_issue_announcement_message`) | issue announcements | **migrated_v3**. Review-style policy, `OutboundOperation::Edit` for edits, and the shared process-wide outbound deduper. |
| `src/services/discord/discord_io.rs` (`deliver_channel_message`) | CLI text/DM helper | **migrated_v3**. Used by `--discord-sendmessage` / `--discord-senddm` *after* the DM channel has been resolved. Static `discord_io_deduper`; no caller-supplied delivery id means `without_idempotency()`. |
| `src/services/discord/outbound/manual_delivery.rs` (`deliver_manual_notification`) | manual `/api/discord/send` | **migrated_v3 for sub-2k text**. Over-limit content remains a compatibility shim to `post_text_attachment` (announce) or `deliver_chunked_manual_notification` (notify). Moved from `health/` to `outbound/` in #3038 S1 with `health::` compatibility re-exports preserved. |
| `src/services/discord/outbound/manual_delivery.rs` (`deliver_manual_dm_notification`) | `dm_reply` / `/api/discord/send-dm` | **migrated_v3 for sub-2k text** using `OutboundTarget::DmUser(UserId)`. The v3 transport resolves the DM channel and duplicate delivery returns before a second resolve. Over-limit content keeps the compatibility attachment/chunk path. Moved from `health/` to `outbound/` in #3038 S1. |
| `src/services/discord/gateway/outbound_messages.rs` (`send_intake_placeholder`) | `placeholder_sends` (intake) | **migrated_v3**. Posts the `"..."` placeholder before a turn via direct v3. Uses `preserve_inline_content().without_idempotency()` to preserve streaming behavior. |
| `src/services/discord/gateway/outbound_messages.rs` (`edit_outbound_message`) | `placeholder_sends` (edit) | **migrated_v3**. Encodes edit through `OutboundOperation::Edit`. |
| `src/services/discord/task_notification_delivery/gateway.rs` via `gateway/outbound_messages.rs` | durable task-notification cards | **migrated_v3**. Create uses the row's stable nonce with enforcement; edit returns a classified confirmed-missing result only for structured Discord `404/10008`. The PG card authority, not the process deduper, decides create/edit/replacement ownership. |
| `src/services/discord/formatting/long_send_rollback.rs` via `http.rs` | durable task-response replies | **nonce-hardened required-reference compatibility path**. Sink and watcher share the exact `response_turn_key`; each physical reply chunk derives a distinct stable nonce and sets `enforce_nonce=true`. A retry after Discord POST success but response `sent`-CAS failure reconciles the returned message id instead of duplicating the reply. |
| `src/services/discord/gateway.rs` (`TurnGateway::{send_message, edit_message}`) | turn-bridge messages/edits | **migrated_v3 transitively via gateway**. Used for handoff, rollover freeze, snapshot, stable update, and terminal edit. |
| `src/services/discord/outbound/reaction_control.rs` (`send_reaction_control_reply_http`) | reaction-control lifecycle replies | **migrated_v3 and nonce-hardened**. Queued-card POST and queue-reaction failure fallbacks use referenced v3 lifecycle notices. Correlation = `intake-reaction-control:<channel_id>:<message_id>`, semantic = `intake-reaction-control:<channel_id>:<message_id>:<reason_key>`; the same identity derives an enforced stable Discord create nonce for bounded replay suppression across process-local deduper restarts. |
| `src/services/discord/monitoring_status.rs` (`deliver_monitoring_status`) | monitoring status | **migrated_v3**. Status banner send + edit with `preserve_inline_content`; edits use `without_idempotency()`. |
| `src/services/routines/discord_log.rs` (`send_or_edit_run_log`; formerly `deliver_or_update_discord_summary`) | routine Discord summary | **migrated_v3**. Uses direct v3 send/edit and disables semantic dedupe for repeated summary writes. |
| `src/integration_tests/discord_flow/scenarios.rs` (removed in #3035 Phase 1) | integration test harness | Mock-Discord roundtrip for §1.2 validation; legacy-sqlite-only harness deleted. |
| `src/integration_tests/agents_setup_e2e.rs` (removed in #3035 Phase 1) | integration test | Wizard-ready E2E; legacy-sqlite-only harness deleted. |

Total **direct migrated_v3 production families: 13** (`dispatch_outbox`,
`review_notifications`, final dispatch completion summaries, issue
announcements, monitoring status, meeting notifications, routine Discord
summaries, CLI text/DM helper, short manual notifications, short manual DM
notifications, intake reaction-control replies, and gateway/turn-bridge
placeholder sends/edits, plus durable task-notification cards).

No production caller uses the removed legacy facade. Verify with
`git grep -n 'deliver_outbound' -- src tests`.

### 3.B Direct sends (bypass outbound)

These callsites use serenity's `channel_id.{say, send_message, edit_message}`
directly. Each gets a category, current owner, and a "blocker / design
question / low priority" tag for migration triage.

#### B.1 Slash command ACK / interaction replies (`ctx.say` / `ctx.send`)

These are **explicitly excluded** by the #1175 contract. They are
ACK/token-bound, often ephemeral, and the outbound contract does not model
interaction tokens or ephemeral visibility.

| File:line | Notes | Triage |
|---|---|---|
| `src/services/discord/commands/restart.rs:185, 194, 223` | `/restart` ACK | excluded — interaction reply |
| `src/services/discord/commands/receipt.rs` (`cmd_usage`) | `/usage` ACK | excluded |
| `src/services/discord/commands/fast_mode.rs` (`cmd_fast`) | `/fast` ACK | excluded |
| `src/services/discord/commands/help.rs:77, 83` | `/help` ACK | excluded |
| `src/services/discord/commands/mod.rs:93` | shared command reply helper | excluded |
| `src/services/discord/commands/skill.rs:141, 158, 161, 187, 206, 209, 247, 314, 321, 330` | `/skill` family ACK | excluded |
| `src/services/discord/commands/control.rs` (`cmd_stop`, `cmd_cancel_queued`, `cmd_clear`) | `/stop`, `/cancel-queued`, `/clear` ACK | excluded |
| `src/services/discord/commands/config.rs` (`cmd_allowall`) | `/allowall` ACK | excluded |
| `src/services/discord/commands/model_picker.rs:60, 132` | `/model` picker | excluded |
| `src/services/discord/router/intake_gate.rs:960, 1071` | "duplicate-queue" + "drain-pending" notices | candidate — these are bot notifications, not interaction tokens. Triage: **low priority**, very short fixed strings, no length risk. |

Total commands-bucket: **61 callsites**, all explicitly excluded.

#### B.2 File / attachment uploads

The current outbound contract does not model attachment payloads (only text
fallback policy). Excluded by #1175.

| File:line | Notes | Triage |
|---|---|---|
| `src/services/discord/discord_io.rs` (`send_file_to_channel`) | CLI `--discord-sendfile` | excluded — attachment is the payload |
| `src/services/discord/outbound/manual_delivery.rs` (`post_text_attachment`) | announce-bot oversize fallback | excluded — attachment fallback that remains a compatibility shim while the v3 outbound text contract truncates first |
| `src/services/discord/commands/skill.rs:273, 339` | skill announce | excluded |

Total attachments-bucket: **7 callsites**.

#### B.3 Long-message streaming (ordered continuation)

The v3 text contract can split one completed payload and returns ordered
`DeliveredMessage` chunk metadata, including duplicate replay. It still does
not model live streaming continuation, placeholder freeze, or offset
bookkeeping. Those callsites remain excluded by #1175 until a dedicated
stream/placeholder lifecycle contract lands.

| File:line | Notes | Triage |
|---|---|---|
| `src/services/discord/formatting/long_send_rollback.rs` (`send_long_message_raw_with_rollback` family), `src/services/discord/formatting/replace_long_message.rs` (`replace_long_message_raw`) | streaming chunker | **blocker**: needs a future streaming lifecycle variant, not just static split metadata. |
| `src/services/discord/router/message_handler.rs` (pre-split line list dropped; the direct notices now live under `router/message_handler/`, e.g. `attachments.rs`, `goal_lifecycle.rs`, `pre_admission_control.rs`) | watchdog / restore / upload notices | mixed — some are short, some forward to `send_long_message_raw`. Triage: **medium priority**; short notices can migrate now, streaming-forwarding paths wait for the lifecycle contract. |

Total chunker-bucket: **20 callsites**.

#### B.4 tmux watcher placeholder (rollover + lifecycle)

This is the **load-bearing exception**. The watcher streams provider output
into a single Discord placeholder message, freezes it on rollover, and posts
a fresh placeholder for the continuation. Order-preservation across multiple
messages is the invariant; outbound-layer dedup would corrupt it.

Snapshot note: the rows below predate the `tmux.rs` → `tmux_watcher/`
decomposition and were not re-audited. The watcher no longer calls
`.say`/`send_message` directly; rollover edits go through
`src/services/discord/tmux_watcher/provider_output_guard.rs` (`guard_rollover`)
and overload retries through `src/services/discord/tmux_overload_retry.rs`.

| File:line | Notes | Triage |
|---|---|---|
| `src/services/discord/tmux.rs` (pre-split `edit_placeholder_with_operation`, no longer present) | placeholder bookkeeping | **blocker** — order-preserving stream continuation |
| `src/services/discord/tmux.rs` (pre-split) | rollover freeze + new placeholder + fallback `say` | blocker (rollover order) |
| `src/services/discord/tmux.rs` (pre-split) | ready-for-input failure notice | candidate — short fixed string. **low priority**, design question: do we want this dedup-keyed by tmux session? |
| `src/services/discord/tmux.rs` (pre-split) | context-limit notice | candidate — short fixed string. **low priority**, same design question. |
| `src/services/discord/tmux.rs` (pre-split) | auth-error notice | candidate — same shape. **low priority**. |
| `src/services/discord/tmux.rs` (pre-split) | provider-overload retry notice | candidate — same shape. **low priority**. |
| `src/services/discord/tmux.rs` (pre-split) | stale-session recovery edit | candidate — single edit. **medium priority**. |

Total tmux-bucket: **15 callsites**, of which ~9 are short lifecycle notices
that could migrate, and the rollover/freeze path (~6) is a hard blocker.

#### B.5 Restore / watchdog / upload announcements (router)

These are notifications that *could* migrate but currently sit on
`channel_id.say(...)` for historical reasons.

| File:line | Notes | Triage |
|---|---|---|
| `src/services/discord/router/message_handler.rs` (`announce_alert`, no longer present) | alert-channel announce | candidate — **medium priority**; passes via dedicated alert channel, no thread routing |
| `src/services/discord/router/message_handler.rs` (`send_session_restore_notice`, no longer present) | restore-bot announce + provider fallback | candidate — **medium priority**; would benefit from dedup so duplicate restores in retry loops don't double-post |
| `src/services/discord/router/message_handler.rs` (watchdog timeout notice, no longer present) | turn-watchdog timeout | candidate — **medium priority**; fixed-shape notice |

These overlap with §B.3 in some places — counted once here.

### 3.C `dashboard_discord_proxy` (read-only)

| File:line | Notes |
|---|---|
| `src/server/routes/discord.rs` (`channel_messages`) | GET-only proxy to `discord.com/api/v10/channels/{id}/messages` |
| `src/server/routes/discord.rs` (`channel_info`) | GET-only proxy to `/channels/{id}` |
| `src/server/routes/discord.rs` (`list_bindings`) | DB-only, no Discord call |
| `src/server/routes/messages.rs:61` (`create_message`) | INSERT into `messages` (postgres), not a Discord send |

Dashboard never sends to Discord through these routes; the dashboard's send
button hits the manual outbound API, which is covered under §3.A
(`outbound/manual_delivery.rs`). **No migration needed.**

---

## 4. Recommended migration order

1. **Landed in #1436 — v3 deliver impl + `dispatch_outbox`.**
   `outbound::delivery::deliver_outbound` consumes
   `outbound::message::DiscordOutboundMessage`; `dispatch_outbox` calls v3
   directly.
2. **Landed in #1457 — review followups, dispatch completion summaries,
   gateway/turn-bridge, and short manual/DM text.**
   These callsites now build v3 envelopes directly. `OutboundTarget::DmUser`
   owns the DM-channel resolve step for `/api/discord/send-dm` and duplicate replay uses
   stored delivery metadata before resolving again.
3. **Landed in #2535 — final legacy bridge removal.**
   Issue announcements, monitoring status, meeting notifications, routine
   Discord logs, and the CLI text helper now build v3 envelopes directly.
   `outbound/legacy.rs` (removed) was deleted; `transport.rs` owns the shared
   `DiscordOutboundClient`, `HttpOutboundClient`, fingerprint helper, and
   in-memory deduper.
4. **Next — attachment-capable v3 transport.**
   Remove the manual `/api/discord/send` and `/api/discord/send-dm` over-2k compatibility shims
   once v3 can send multipart attachment payloads or explicitly delegate to a
   chunk/attachment transport variant.
5. **Direct-send candidates (low priority).** §B.1 remaining duplicate/drain
   intake-gate notices, §B.4 tmux lifecycle notices, §B.5 router announces.
   Each is a fixed short string; v3 buys consistent dedup keying.
6. **Out of scope (separate follow-up issues recommended).**
   - §B.3 streaming chunker — needs a v3 stream/placeholder lifecycle variant.
   - §B.4 tmux rollover freeze/post — needs the same contract variant plus a
     "placeholder lifecycle" sub-API.
   - §B.1 ACK / interaction replies — needs interaction-token modeling that
     #1175 explicitly deferred.

---

## 5. Regression coverage

- `src/services/message_outbox/source_registry.rs` and
  `src/services/message_outbox.rs`: the caller truth table, complete producer
  contract, enqueue/send parity, and forbidden-source zero-row tests prevent
  authorization drift between staging and worker delivery (#4424).

- `src/services/discord/outbound/delivery.rs`:
  `v3_split_duplicate_preserves_ordered_chunk_metadata` verifies static v3
  split delivery preserves chunk order and duplicate replay metadata.
- `src/services/discord/outbound/delivery.rs`:
  `v3_dedup_reservation_suppresses_concurrent_retry_send` and
  `v3_dedup_reservation_retries_after_inflight_owner_failure` verify the
  in-flight reservation primitive suppresses concurrent duplicate sends while
  allowing a waiting retry to claim the key if the first owner fails before
  recording a delivery.
- `src/services/discord/outbound/delivery.rs`:
  `v3_dm_user_target_resolves_before_posting` verifies `OutboundTarget::DmUser`
  resolves before first post and duplicate replay does not resolve the DM
  channel again.
- `src/services/discord/outbound/delivery.rs`:
  `v3_referenced_send_preserves_reference_and_dedupes` verifies referenced v3
  sends preserve the reply target and duplicate replay avoids a second post.
- `src/services/discord/gateway.rs` and
  `src/services/discord/outbound/delivery.rs`:
  `task_notification_card_outbound_message_enforces_nonce_reconciliation` and
  `task_notification_edit_replacement_requires_structured_discord_unknown_message`
  pin nonce enforcement and the exact edit `404/10008` replacement boundary.
- `src/services/discord/task_notification_delivery/tests.rs` and
  `src/services/discord/http.rs`:
  `response_chunk_nonce_is_stable_bounded_and_distinct`,
  `required_reference_nonce_builder_enforces_discord_reconciliation`, and
  `response_reply_nonce_reconciles_after_sent_cas_failure_and_lease_takeover_pg`
  pin per-chunk reply nonces, required references, and the POST-success / failed
  `sent`-CAS / expired-lease takeover boundary without a second physical reply.
- `src/services/discord/outbound/reaction_control.rs`,
  `src/services/discord/outbound/serenity_reference.rs`, and
  `src/services/discord/outbound/delivery.rs`:
  `reaction_control_reply_ids_are_stable_for_queued_card_failure`,
  `lifecycle_notice_nonce_is_stable_and_semantic_event_scoped`, and
  `v3_referenced_send_preserves_reference_and_dedupes` verify stable lifecycle
  identity, reason-scoped enforced nonce reuse, and reference preservation across
  a fresh process-local deduper retry.
- `src/services/discord/turn_bridge/mod.rs`:
  `final_completion_delivery_stays_blocked_until_terminal_message_commits`
  verifies final completion delivery remains blocked until the terminal Discord
  message commit has happened.
- `src/services/discord/outbound/manual_delivery.rs`:
  `manual_dm_notification_uses_v3_dm_target_and_dedupes_before_resolve`
  verifies `/api/discord/send-dm` short text uses v3 DM target semantics and preserves
  the manual duplicate response contract.
- `src/services/discord/outbound/manual_delivery.rs`:
  `api_send_rejects_user_supplied_message_outbox_delivery_id_namespace` verifies manual
  `/api/discord/send` callers cannot forge the reserved `message_outbox:` correlation
  namespace used by internal outbox delivery ids.
- `src/services/discord/outbound/manual_delivery.rs`:
  #3807 keeps the manual over-limit notification path on the compatibility
  chunk shim while adding compact continuation context to each split message.
- `src/services/discord/outbound/completed_turn_ledger.rs` and
  `src/services/discord/outbound/delivery_record.rs` (#4564): the durable
  completed-turn ledger is appended ONLY from the `shadow_mirror_delivered_frontier`
  terminal-delivery funnel (and the recovery `record_durable_frontier` bypass), gated
  on `is_delivered`, so the catch-up TooOld gate can suppress a false restart-gap
  notice for an already-answered inbound message.
  `ledger_append_keys_by_delivery_channel_not_watcher_owner_4564` pins the
  channel-split invariant: the ledger keys by the DELIVERY channel and records the
  delivered turn's EXPLICIT inbound `user_msg_id` (passed by the bridge/commit call
  site from the turn snapshot), never a commit-time reload of the offset-authority
  `watcher_owner_channel_id` — whose preserved inflight row is an unanswered turn
  that a reload would false-Settle (silent-loss vector). The same-channel
  sink/watcher callers pass `None`, keeping `session_relay_sink.rs` untouched.

## 6. Guardrail proposal (DoD #4)

To stop new callsites slipping back to direct sends, the recommended belt +
braces:

1. **Module doc gate (updated in #2535).** `src/services/discord/outbound/mod.rs`
   now states that the legacy bridge is gone and production callsites should
   use v3 envelopes via `outbound::delivery::deliver_outbound`.
2. **`audit_maintainability.py` hard gate (medium cost).** Extend the audit
   script (#1282 follow-up) so a new `\.send_message\(|\.say\(|\.edit_message\(`
   inside `src/services/discord/` fails CI unless the callsite lives in a
   **hard-exclusion** path. The allowlist MUST consume only the
   `permanent_exclusion` set below — categories tagged `migration_candidate`
   are explicitly NOT exempt because they're still subject to follow-up
   migration, and mixing the two would silently allow exactly the
   callsites the migration is supposed to clean up (codex P2 on #1286).

   - `permanent_exclusion` (allowlist source-of-truth — never migrated):
     - §B.1 — poise slash-command ACK / interaction replies (framework
       contract; #1175 exclusion)
     - §B.2 — file / attachment uploads (multipart path is out of scope
       for the v3 text-message surface)
     - §B.3 — long-message streaming chunker / placeholder lifecycle
     - §B.4-rollover — tmux rollover freeze/post sequence dependent on
       chunker ordering

   - `migration_candidate` (tracked here; allowlist must NOT reference —
     when a candidate lands a v3 migration the audit observes the
     callsite disappear with no allowlist change):
     - §B.1-intake-gate — short fixed-string reaction replies in
       `intake_gate.rs` that don't need interaction-token semantics
     - §B.4-lifecycle — short tmux lifecycle status notices outside the
       rollover sequence
     - §B.5 — router restore/watchdog announces

   When something graduates out of `migration_candidate` to migrated, the
   matching row in §3 flips to `migrated` and no allowlist change is
   needed. Movement out of `permanent_exclusion` (rare — implies the v3
   surface gained an interaction or multipart variant) updates this doc
   and the allowlist together.
3. **Refresh cadence.** Re-run §3 inventory every release-cut and on any PR
   that touches `src/services/discord/outbound/**` or adds files under
   `src/services/discord/`.

---

## 7. Validation commands

Reproduce the inventory locally:

```bash
# Total direct-send/edit footprint inside discord services + routes
rg -n '\.send_message\(|\.say\(|\.edit_message\(' src/services/discord src/server/routes

# Outbound-layer callsites
rg -n 'deliver_outbound|DiscordOutboundMessage' src --type rust

# v3 direct imports (direct migrated_v3 callsites should be present after #1457)
rg -n 'use crate::services::discord::outbound::(message|policy|decision|result|delivery)::' src
```

Expected counts as of the #1457 refresh:

- direct sends in `src/services/discord/**`: **133** matches across **26**
  files (this includes the explicitly-excluded ACK/attachment/streaming buckets).
- direct sends in `src/server/routes/**`: **0**.
- direct migrated_v3 production families: **6** (`dispatch_outbox`,
  `review_notifications`, final dispatch completion summaries, short manual
  notifications, short manual DM notifications, gateway/turn-bridge
  placeholder sends/edits).
- legacy-facade production callsites and explicit compatibility shims still
  remain; migrate them in the order above.

---

## 8. Turn-output controller rollout flag retirement — decision record (#3998 S1-f2)

> Last refreshed: 2026-07-03 (#3998 S1-f2 — rollout flag retirement TAKEN.
> Code + tests + docs only; retained legacy-arm deletion is still blocked by
> the §8.1.1 structural exclusions.)

**Scope.** #3998 S1-f2 retires the six owner rollout flags after the compiled
default was ON since #3998 S1-f1 / #4057 and production soak stayed clean. The
controller path is now unconditional for structurally eligible arms. #3998 S1-d
migrated A4/A5 anchored long chunks, and #3998 S1-e / #4053 / #4054 / #4056
closed the retained-exclusion GO criteria by either migrating arms or explicitly
retaining them with blockers. S1-f2 does **not** delete retained legacy arms.

**What "retirement" means precisely.** The six getter functions, their OnceLock
caches, the shared env parser, the A6b cutover module, and the read-only rollout
health surface were deleted. Routing decisions now depend only on structural
conditions such as non-empty body, ordered range, placeholder anchor, direct
transport availability, and the TUI completion gate. The rollback lever is git
revert.

### 8.1 Current state (post-#3998 S1-f2)

- Six owner flag getters are deleted; the retired env names are no longer read:
  `AGENTDESK_SINK_SHORT_REPLACE_CONTROLLER`,
  `AGENTDESK_STANDBY_RELAY_CONTROLLER`,
  `AGENTDESK_WATCHER_TERMINAL_CONTROLLER`,
  `AGENTDESK_TURN_BRIDGE_TERMINAL_CONTROLLER`,
  `AGENTDESK_RECOVERY_RELAY_CONTROLLER`, and
  `AGENTDESK_TUI_PROMPT_RELAY_CONTROLLER`.
- The read-only health key `turn_output_controller_rollout` and
  `outbound/turn_output_controller_rollout_health.rs` (removed) are deleted.
- A6b has no independent transport; `tui_prompt_relay_controller_cutover.rs` (removed) is
  deleted and the bridge site-5 route is the A5 structural decision alone.
- Anchored A4/A5 long-chunk terminal delivery is controller-routed when its
  structural conditions are satisfied (#3998 S1-d).
- Retained exclusions remain legacy by design:
  - empty body: controller `Skipped` would not match A2b/A3 empty-body parity.
  - `NoRange` deliver-without-advance: no advance authority until #4048.
  - headless enqueue: no direct Discord POST for the controller transport.
  - watcher no-placeholder new-message fresh-send: `placeholder_msg_id == None`
    fails the A4 `has_placeholder` gate even with a real ordered range and
    non-empty non-TUI body; anchor-less fresh-send is not yet a controller verb.
    This matches A6a's `None`-placeholder fresh-send class and must be
    re-evaluated with the #3998 legacy-retirement follow-up.
  - TUI completion gate: lifecycle pause/commit semantics retire with #4047.

#### 8.1.1 Retained-exclusion inventory (#3998 S1-e)

#4053 already documents the A4/A5 retained arms. The remaining controller-owner
arms are explicitly retained here so the Phase-B inventory is closed without
changing runtime behavior.

| owner / arm | code condition | decision / rationale | blocker / re-eval | pin test |
|---|---|---|---|---|
| A2b sink `NoRange` / `cutover_range == None` short-replace | `src/services/discord/session_relay_sink.rs` (`deliver_response`, `cutover_short_replace`) requires `cutover_range.is_some()` before controller routing; otherwise the legacy replace arm runs. | **RETAIN.** This is the no-advance class: without a real ordered `[start,end)` range, the controller has no offset authority to commit. | #4048 advance-authority work / #3998 legacy-retirement follow-up. | none — no entry-level behavior pin yet |
| A2b sink empty body | `src/services/discord/session_relay_sink.rs` (`deliver_response`, `cutover_short_replace`) requires `!relay_text.is_empty()` before controller routing. | **RETAIN.** Legacy zero-chunk replace is committed/advanced; the controller returns `Skipped`, so migrating would flip Skipped-vs-advance semantics. | #4047 / #4048 semantics re-eval. | `controller_skips_empty_body_so_cutover_gate_keeps_it_legacy` |
| A3 standby empty body | In `src/services/discord/standby_relay.rs` (removed), `standby_short_replace_should_cutover` gated short-replace on `!formatted.is_empty()` and `deliver_response` handled legacy replace. | **RETAIN.** Same empty-body parity class as A2b/A4/A5: controller `Skipped` would not match legacy committed replace. | #4047 / #4048 semantics re-eval. | `standby_short_replace_should_cutover_pins_both_conditions` |
| A3 standby transport-only `NoLease` | In `src/services/discord/standby_relay.rs` (removed), `deliver_short_replace_via_controller` used `toc::NoLease`, `lease_key: None`, `advance: None`, and `heartbeat: None`. | **RETAIN.** Standby has no lease, no offset authority, and no heartbeat to unify; this is intentionally transport-only instead of inventing a lease. | #3998 legacy-retirement follow-up. | `edited_original_returns_true_and_does_not_delete_original`; `fallback_after_edit_failure_returns_true_and_preserves_original` |
| A3 standby `placeholder_msg_id == None` new-message send | In `src/services/discord/standby_relay.rs` (removed), `deliver_response` called legacy `formatting::send_long_message_raw`. | **RETAIN.** Anchor-less fresh-send is not a controller verb yet, same class as watcher no-placeholder (#4053) and A6a `None`-placeholder fresh-send. | #3998 legacy-retirement follow-up after an anchor-less fresh-send verb exists. | `none_placeholder_new_message_stays_legacy` |
| A6a recovery empty body | `src/services/discord/recovery_paths/controller_cutover.rs:112-117` requires `has_placeholder && !body.is_empty()`. | **RETAIN.** Same empty-body parity class: legacy anchored replace delivers, while the controller would `Skipped` → non-delivered. | #4047 / #4048 semantics re-eval. | `should_cutover_pins_each_condition` |
| A6a recovery `placeholder == None` fresh-send | `src/services/discord/recovery_paths/controller_cutover.rs:112-117` requires `has_placeholder`; caller legacy branch is `src/services/discord/recovery_engine.rs:463-470` via `relay_no_anchor_terminal_text`. | **RETAIN.** Anchor-less fresh-send is not a controller verb yet. #4054 already made this path idempotent through `RecoveryDeliveryContext`, so the residual risk is transport-uniformity, not correctness. The #3297 gone-channel probe remains represented in the anchored controller adapter and must stay. | #3998 legacy-retirement follow-up after an anchor-less fresh-send verb exists. | `should_cutover_pins_each_condition`; `controller_fallback_records_replacement_anchor`; `non_delivered_gone_probe_escalates_permanent` |

### 8.2 Flag retirement evaluation

| retired owner flag | retirement rationale | rollback | decision |
|---|---|---|---|
| A2b `sink_short_replace` / A3 `standby_relay` | Excluded empty-body / `None`-range / `None`-placeholder arms are explicitly retained with blockers; the controller path has soaked with flags ON and then compiled default ON. | Git revert. | **TAKEN in S1-f2 (2026-07-03)** |
| A4 `watcher_terminal` / A5 `turn_bridge_terminal` | Anchored long chunks migrated in #3998 S1-d; retained exclusions (`NoRange`, headless/no direct POST, empty body, watcher no-placeholder new-message fresh-send, TUI-gate) are documented per #4053/#4056. | Git revert. | **TAKEN in S1-f2 (2026-07-03)** |
| A6a `recovery_relay` | #4054 preserves D1 idempotency and the #3297 probe mapping; `None`-placeholder fresh-send remains an explicit retained legacy arm. | Git revert. | **TAKEN in S1-f2 (2026-07-03)** |
| A6b `tui_prompt_relay` | Reuses the A5 site-5 route; no independent transport cutover remains. With A5 origin-agnostic and unconditional, the A6b OR-in collapses to the A5 structural decision alone. | Git revert. | **TAKEN in S1-f2 (2026-07-03)** |

### 8.3 Why TAKE Retirement

- **GO conditions satisfied.** #4053/#4054/#4056 and §8.1.1 account for the
  remaining arms: migrated where represented, retained where the controller does
  not yet have the needed verb or authority.
- **Release soak transfers.** Release ran all six owners env-ON since #3794, then
  compiled default ON since #3998 S1-f1 / #4057. S1-f2 removes the operator flag
  read layer without changing the controller path.
- **Rollback is source control.** The rollout flags are no longer a runtime
  rollback API; reverting this slice restores the old levers if needed.
- **Legacy deletion is separate.** S1-f2 retires rollout flags only. Removing retained
  legacy branches belongs to the follow-up legacy-retirement slice after the
  remaining blockers are resolved.

### 8.4 Follow-Up

1. **Ops cleanup:** remove any stale release config entries for the retired env
   names in a separate operations change. This is not part of S1-f2.
2. **Legacy retirement:** delete retained legacy arms only in a follow-up slice,
   after the blockers called out in §8.1.1 are resolved.

> Last refreshed: 2026-07-05 (#4130 — delivery_record.rs gains a cfg(test)-only shadow_test_seam override; no production callsite/coverage change.)

> Last refreshed: 2026-07-06 (#4115 r5 — classify_transport_failure's permanent-failure WARN routes the error text through strip_watcher_send_failure_class_marker so structured class markers stay out of operator logs; log hygiene only, no delivery verb / API / callsite coverage change.)

> Last refreshed: 2026-07-08 (#4218 — tracing log field key rename only across outbound (`channel =` -> `channel_id =` / shorthand); no delivery verb / API / callsite coverage change.)

> Last refreshed: 2026-07-13 (#4225 S2 — routed `send` target grammar is shared by CLI help, resolver failures, and API errors; unsupported colon-prefixed targets are rejected before alias lookup. No outbound delivery verb, transport, or callsite coverage change.)

> Last refreshed: 2026-07-18 (#4486 — outbound send-bot identity is now typed via the extracted `discord::bot_role::UtilityBotRole` enum ({Announce, Notify} with `alias()`/`from_alias()`); `outbound/manual_delivery.rs`, `send_api.rs`, `send_gate.rs`, and `send_to_agent.rs` swap raw announce/notify bot alias strings for `UtilityBotRole::_.alias()`. This is a pure identifier-typing refactor — no delivery verb, transport, dedup identity, target grammar, or callsite coverage change; the production callsite coverage map is unchanged.)
> Last refreshed: 2026-07-18 (#4046 S1r-1 — `outbound/turn_output_controller.rs` gains a pure-add anchor-less `OutputPlan::SendFresh { range, reference, record }` verb (body threaded via `TurnOutputCtx::body`), housed in the new child module `turn_output_controller/fresh_send.rs`. It is NOT wired to any live owner path yet (dormant; zero production caller), so the production callsite coverage map is unchanged. NoRange is deliver-without-advance: it never invokes the owner `advance` callback, and its body-byte-length pseudo-range is process-local lease serialization only, not offset authority. NoRange records neither durable frontier nor terminal anchor; its current-generation retry fingerprint lives under the dedicated `runtime/discord_fresh_send_records` namespace, physically separate from the watcher-shared `discord_delivery_records` suppression authority. Both range and NoRange refuse a mismatch between the actual POST channel and the record channel before fingerprint lookup, lease acquire, or transport. A confirmed fresh POST returns the explicit `FreshDelivered { committed_to, persistence_recorded }` outcome, so a missing generation marker or frontier/fingerprint write failure is never hidden as ordinary `Delivered`; `committed_to: None` identifies NoRange while `Some(end)` identifies a successfully advanced real range.)

> Last refreshed: 2026-07-18 (#4046 S1r-1 P2 — the sink-side classifier for the (dormant) fresh-send outcome now lives in `session_relay_sink/delivery_outcome_classify.rs`: a `FreshDelivered` short-replace controller outcome (unreachable this stage) maps to `RelaySinkError::Permanent`, mirroring `tmux_watcher/terminal_send.rs`'s conservative non-retry `Skipped`; every other non-delivery stays retriable `Transient`. **This `Permanent` mapping is INTENT-ONLY and does NOT by itself prevent a duplicate POST.** The current sink consumer is error-variant-blind: `stream_relay.rs::deliver_frame` folds `Transient` and `Permanent` into one sink-error marker, and §3.2 reconciliation (`session_bound_ack.rs`) re-POSTs via SendFull whenever `committed < end` regardless of the error variant. The real duplicate vector is that §3.2 `committed < end` SendFull, not a blind sink retry (the original P2 "Transient triggers a blind retry" framing was inaccurate). Actual duplicate-POST prevention is deferred to the S1r-2~5 cutover, which must guarantee `committed == end` or make the consumer honor the error variant — tracked in issue #4623. No delivery verb / API / callsite coverage change; the arm is dormant with zero production caller.)

> Last refreshed: 2026-07-20 (#4657 — outbound send path gains an opt-in `record_transcript` param (snake/camel accepted) threaded HTTP JSON → `handle_send_with_caller` → `ManualOutboundOptions` → `send_gate.rs::send_resolved_manual_message_with_client` → `manual_delivery.rs`. When set (routine channel posts only; default off), after a confirmed `ManualDeliveryOutcome::Sent` the target-channel post is recorded to `session_transcripts` via `persist_turn_db` as a synthetic non-empty turn pair (user=`(routine <label> posted)`, assistant=post body, provider=`routine`, deterministic turn_id `manual-discord:<channel_id>:<message_id>` → ON CONFLICT upsert dedup) so standing-session `channel_recent_context` inherits it. Transcript-record failure only warns and never reverts delivery success. This is an additive opt-in side-effect after delivery: no delivery verb, transport, dedup identity, or target grammar change; utility/status-panel sends stay default-off and unrecorded, so the production callsite coverage map is unchanged.)

> Last refreshed: 2026-07-24 (#4841 — same-path Claude `/compact` recovery adds a conditional durable-frontier reanchor in `outbound/delivery_record.rs`. The idle relay snapshots the exact current-generation frontier END that proved `END > EOF`; under the existing record flock, the reanchor lowers the END only when generation and END still match that snapshot. A concurrent confirmed delivery that replaces/advances the frontier therefore wins and makes the stale reanchor a no-op. This is coordinate-space repair only: it adds no delivery verb, transport, retry, or direct-send callsite, and preserves the frontier's attempt and terminal-anchor metadata.)

> Last refreshed: 2026-07-24 (#4533 — the optional manual-delivery transcript record explicitly opts out of the interactive `/clear` turn-start fence because it is a synthetic post-delivery pair, not an in-flight user turn. No delivery verb, transport, dedup identity, target grammar, or callsite coverage changed.)

> Last refreshed: 2026-07-29 (#4911/#4961 Phase A R9 — `outbound/delivery_record.rs` gains `WatcherDeliveryRecordAuthority` (frontier token + lease-time reset incarnation + source generation + pinned nonzero ledger user_msg_id) threaded into `record_watcher_terminal_delivery` → `shadow_mirror_delivered_frontier_inner`. Watcher and session-sink terminal deliveries now capture that immutable source identity BEFORE transport and re-verify it inside the frontier mutation guard, so a POST that landed after its source generation/incarnation was replaced advances nothing and records no fingerprint/ledger side effect (reported as `LandedStale`); a landed POST whose durable record write fails is reported as `LandedUnrecorded` instead of a silent `Delivered`. No new delivery verb, transport, target grammar, or dedup identity: the production callsite coverage map is unchanged — the same callsites now route their advance/record/fingerprint epilogue through the single guarded funnel instead of independent ambient writes.)

> Last refreshed: 2026-08-07 (#5185 — `outbound/send_gate.rs` changes only inside `#[cfg(test)] mod send_source_tests`: two acquisitions of `config::shared_test_env_lock()` recover a poisoned guard with `unwrap_or_else(|poison| poison.into_inner())` instead of propagating the `PoisonError`. The widened PR library sweep measured one real failure reporting itself as eleven because every later acquirer of that mutex died on the poison; recovering at the acquisition site removes the cascade. No production code, delivery verb, transport, dedup identity, target grammar, or callsite coverage change — the callsite coverage map is unchanged. Recorded here because the `src/services/discord/outbound/**` touch rule is path-based and cannot see that the change is test-only.)

> Last refreshed: 2026-08-11 (#5264 PR-B — `outbound/delivery_record.rs` gains `record_pinned_delivery_metadata`, a third caller of the previously module-local `record_delivered_content_fingerprint_for_generation`, and `confirmed_delivery_receipt_exists` gains a `historical_pinned_delivery_exists` fast path. The metadata call is the pinned terminal path's post-commit epilogue: it writes a delivered-content fingerprint plus a completed-turn ledger entry, both addressed purely by the pinned source's CAPTURED identity, never by live source state, and both under their own per-path flock. The two writes are keyed by DIFFERENT captured channels, matching `shadow_mirror_delivered_frontier_inner`: the fingerprint by `offset_authority_channel_id` (plus the captured `generation_mtime_ns`), which is where both production readers — `tmux_watcher/turn_identity.rs` and `tmux_watcher/terminal_preflight.rs` — look it up; the completed-turn ledger entry by `delivery_channel_id` (plus the captured `user_msg_id`). It runs after the source-authority fence releases but before the delivery lease releases. No new delivery verb, transport, target grammar, or dedup identity, so the production callsite coverage map is unchanged. One known gap is recorded rather than closed: the receipt fast path skips `resolved_receipt_owner_channel`'s live-generation equality and split-receipt context check, which its own doc comment still describes as fail-closed. The earlier gap in this entry — the fingerprint written under `delivery_channel_id`, leaving it inert whenever owner and destination differ — was closed in `98c1e1b06`; both key choices are now pinned by assertions in `terminal_controller_cutover`'s two `pinned_codex_*_generation_flip_5264` barriers.)

> Last refreshed: 2026-08-20 (#5071 T1 S8-1r2 — `outbound/delivery_record.rs` splits each
> rollout flag's env read into a pure resolver (`resolve_shadow_flag` /
> `resolve_authority_flag`) returning `FlagResolution { enabled, source }`, widens the two
> `OnceLock<bool>` caches to `OnceLock<FlagResolution>`, and emits the new `flag_source`
> object in `delivery_record_rollout`'s health block. Enablement parsing is unchanged —
> absent is still OFF for both flags and a present value is still ON only for `1`/`true`
> (trimmed, case-insensitive) — so this is observation-only and a deploy no-op. `source` is
> decided by whether `std::env::var` yields a Unicode value; absent and non-Unicode values
> use `compiled_default`, while a present Unicode `=0` reports `env_override`. That is the
> point, since #5262 asks for repo-owned flags and once a compiled default agrees
> with a node-local `launchd.env` pin the two become indistinguishable by value. The
> `#[cfg(test)]` shadow/authority seams keep their `Option<bool>` shape and report
> `env_override`, so provenance assertions test the pure resolvers rather than the seams. No
> new delivery verb, transport, target grammar, dedup identity, or direct-send callsite: the
> production callsite coverage map is unchanged.)

> Last refreshed: 2026-08-21 (#5071 T1 S8-2 — `outbound/delivery_record.rs` promotes the relay
> authority rollout to a compiled default ON. `resolve_authority_flag` stops delegating to
> `resolve_opt_in_flag` and resolves `None` to `FlagResolution::compiled_default(true)`; the
> present-value branch is copied verbatim, so a present value is still `EnvOverride` and still
> ON only for `1`/`true` (trimmed, case-insensitive). NOT a deploy no-op — this is the rollout
> itself: on an unpinned node `effective_committed_offset` now fuses the current-generation
> durable `delivered_frontier` with the in-memory `committed_relay_offset` (`max`, so the dedup
> floor can only rise), and `authority_blocks_backward_inflight_write` now enforces the
> same-turn backward-write skip instead of observing it. Both were already reachable in
> production via the release node's `AGENTDESK_DELIVERY_RECORD_AUTHORITY=1` pin, which is what
> this flip makes repo-owned per #5262; `=0` becomes the rollback lever, and a blank or typo'd
> `launchd.env` line is now a silent rollback whose only signal is `flag_source: env_override`.
> The shadow axis is untouched (compiled default still OFF, still `resolve_opt_in_flag`), so an
> unpinned node reports `mode: authority_only` and swaps its one configuration warning from
> `delivery_record_authority_disabled` to `delivery_record_shadow_disabled`. No new delivery
> verb, transport, target grammar, dedup identity, or direct-send callsite, and no read/write
> path or health-field shape change: the production callsite coverage map is unchanged. Teardown
> accounting: **pure default transition — 0 legacy paths replaced, 0 `deprecated` markings.** The
> legacy in-memory `committed_relay_offset` read stays live as the `=0` rollback branch, so
> nothing was demoted and there is no T6 removal candidate here. (The §12-2 slice-DoD inventory
> in `t5-t6-removal-inventory.md` is scoped to #5071 T5 slices and is deliberately not amended by
> this T1 slice; this paragraph is the T1 equivalent record.) The
> `AGENTDESK_DELIVERY_RECORD_AUTHORITY=OFF, the default` clauses in the 2026-06-20 and
> 2026-06-28 entries above are superseded from this date — they remain accurate as of their own
> dates.)

> Last refreshed: 2026-11-02 (#7650 B2 — `AGENTDESK_DELIVERY_RECORD_AUTHORITY` is retired. The
> durable frontier is the only dedup authority: `effective_committed_offset` always fuses it with
> the in-memory `committed_relay_offset`, the same-turn backward-write guard always enforces, and
> the legacy Claude frontier view always reports it. The env value is no longer read, so a leftover
> `=0`/`=1` changes nothing. `delivery_record_rollout` keeps its health shape with the authority
> fields fixed (`authority_enabled: true`, `flag_source.authority: compiled_default`). On-disk
> delivery-record and inflight formats are unchanged.)

> Last refreshed: 2026-11-02 (#7650 B8 — `AGENTDESK_DELIVERY_RECORD_SHADOW` is retired with its
> divergence telemetry (the `delivered_frontier END diverged` error log). Confirmed frontier and
> receipt persistence never read it. `delivery_record_rollout` is now a fixed block:
> `shadow_enabled: false`, `mode: authority_only`, both `flag_source` axes `compiled_default`,
> `warning_count: 0`. A leftover env value changes nothing.)

> Last refreshed: 2026-12-01 (#7353 M-DL-2 — most of `src/services/discord/outbound/**` now compiles
> in the `adk-discord` crate. Files, module paths and callsites did not move; only item visibility
> and test gates changed, so the delivery callsite counts and categories above are unchanged.)
