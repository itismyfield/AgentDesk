# Input notice settlement and iMessage echo
<!-- doc-path-refs: removed src/server/routes/messages.rs -->

## #8813 HTTP turn start

`POST /api/agents/{id}/turn/start` maps to `Http(q, "start")` in
[`InputNoticeSettlement.tla`](InputNoticeSettlement.tla#L89-L107). The table compares
main at `05fa014d1f` with the merged implementation at `0c37157ffe`.

| Transition | Before #8813 | After #8813 and model correspondence | Implementation after merge |
|---|---|---|---|
| DM rejection | A valid DM recipient could start a DM turn without a channel echo. | A non-null top-level `dm_user_id` causes `start_metadata` to return HTTP 400. The handler calls `not_echoed` and returns before target resolution. Neither a DM nor a channel turn starts. The model's `Err409` shares the disabled `Enqueue` transition but does not model the 400 status. | `src/server/routes/agents_turn_target.rs:153-167`, `src/server/routes/agents.rs:424-435` |
| Channel start | Only the non-DM branch called `start_headless_turn_on_target`. | After target checks, this is the sole start call. Every backend `Ok` maps to `Http(1, "start")`. A conflict maps to `Http(2, "start")`. All backend errors call `not_echoed`. | `src/server/routes/agents.rs:516-526`, `src/server/routes/agents.rs:541-557` |
| iMessage echo | Successful starts called `echo` only when the DM recipient was absent. | Every `Ok` calls `echo` with the resolved channel and `turn:{turn_id}`. Only an iMessage notice triggers the outbox enqueue attempt. In `After`, `Enqueue(1)` enables a separate `Send(1)`. | `src/server/routes/agents.rs:558-571`, `src/server/routes/imessage_input_notice.rs:58-68`, `src/server/routes/imessage_input_notice.rs:82-101` |

The model, configs and [recorded results](../expected/input-single-path/InputNoticeSettlement.tsv)
are unchanged across #8813. In the original #7811 checks, `Before` violated
`OwnedEventuallyExcluded` and `AcceptedEventuallyEchoed`. `After` had no violations,
including for `EchoOncePerAccepted` and `AcceptedEventuallyEchoed`. `AcceptanceGap`
still exposes loss between acceptance and enqueue. The targeted recheck matched all four
recorded expectations. The original valid-ID rejection is covered by
`turn_start_rejects_dm_user_id_without_starting_in_the_channel_pg`.
`imessage_start_rejects_nonnull_dm_user_id_without_effects_pg` compares non-null
JSON types and target overrides against the same 400, with no DM creation, owner
adoption, queue or inflight row, or notice enqueue. The existing iMessage start
tests cover omission and null with one echo, and conflict with no echo.

## Original #7811 design

Code SHA: `a2fdbaf6c52190a8cb1d6b45989fe9f76eb12433`.
Design: #7811 design 3 plus independent review's implementation additions 1–11.
This is a design model; the production change and Rust regression tests have not been implemented.

### 상태 차트

The model has two registered attempts, two original sources, two registered native rows and
one later direct twin, two logical HTTP requests (one accepted and one rejected), replay and
at most one restart. Truth about which row came from an injection is a separate fixture function;
the computed owner is paired from source, offset, occupied attempts and exact UUID receipts.
An enqueue receipt never counts as a native user receipt. Census completion precedes ordering.

| Entry or branch | Code at the stated SHA | Modeled contract |
|---|---|---|
| Channel start | `src/server/routes/agents.rs:660`, `:769`, `:802`, `:776` | all backend Ok statuses accept; rejected start has no echo |
| DM start | `src/server/routes/agents.rs:695`, `:788` | excluded from channel echo; delegated to HTTP tests |
| Start status domain | `src/services/turn_orchestrator/headless_start.rs:37` | accepted, started, consumed are abstracted as Ok |
| Deliver, origin, obligations ON | `src/server/routes/agents_turn_deliver.rs:212`, `:223` | only winner executes and enqueues; replay has no enqueue |
| Deliver, origin, obligations OFF | `src/server/routes/agents_turn_deliver.rs:208`; `agents_turn_deliver/origin_admission.rs` | preflight, existing replay, race replay, winner |
| Deliver, no origin, obligations OFF | `src/server/routes/agents_turn_deliver.rs:227` | accepted request enqueues; per-request identity delegated to tests |
| Deliver, no origin, obligations ON | `src/server/routes/agents_turn_deliver.rs:148` | existing 400 remains a rejection |
| Handoff | `src/server/routes/agents.rs` `agent_handoff` | same accepted-start abstraction; resolved channel delegated to tests |
| Scheduled message creation (removed in #8710) | Former scheduled REST and owner-input paths | Metadata supplied the scheduled execution source, outside echo |
| Discord send | `src/services/discord/outbound/send_api.rs:57` | outbound producer source, outside native input |
| Send-to-agent | `src/server/routes/domains/ops.rs:43` at the design SHA, `:27` after #8813 | outbound route; no native input source contract |
| Agent message | `src/server/routes/agents.rs` `AgentMessageBody`, `agent_message` | no source-bearing input DTO |
| Messages | `src/server/routes/messages.rs:36` | message storage DTO has no source |
| Stop/cancel/resume/queue | `src/server/routes/domains/runtime.rs:90`, `:122` | no new source-bearing prompt; no new model action |

The endpoint strings start/deliver are the only HTTP route values in the model; handoff shares
the start acceptance contract. Display parsing, source spelling, DM suppression, all deliver
outcome variants and real durable dedupe identities require route tests, not this abstraction.

| cfg | Expected broken safety | Expected broken liveness |
|---|---|---|
| Before | — | OwnedEventuallyExcluded, AcceptedEventuallyEchoed |
| BeforeKnown | NoFalseExcludeDirect | — |
| After | — | — |
| AcceptanceGap | — | AcceptedEventuallyEchoed |

The final four-config check matched this matrix exactly: 12.5 s / 9.7 s / 5.0 s / 2.1 s
respectively (AcceptanceGap / After / Before / BeforeKnown), with no checker errors.
This uses the repository checker's `check_cfg` function, including the actual fairness precheck,
all safety reruns and singleton temporal-property runs. The full repository suite was started
before the final model correction and then stopped; no full-suite PASS is claimed.

Each PROPERTY config uses a fairness-bearing SPECIFICATION and no SYMMETRY.
After checks NoRepostOwned, DirectAtMostOnce, OwnerSameSource, OwnerInjective,
SettledIsPostedOrExcluded, NoSettleWithoutProof, EchoOncePerAccepted, RestartKeepsDurable,
NoFalseExcludeDirect and NoDoublePublisher, plus all three liveness properties.
NoSettleWithoutProof checks that a settle has its modeled proof path; BeforeKnown deliberately
accepts global known as that path and the separate NoFalseExcludeDirect rule rejects its scope.
Restart leaves notice states, native evidence, attempt occupancy, outbox identities and posted
counts unchanged. The invariant also checks that restart snapshots of durable outbox and POST
counts remain preserved.

Counterexample correspondence with the baseline:

1. Register → native row after enqueue-only receipt → Pending forever: admission's Pending
   branch (`src/services/tui_o/writer/input_notices/admission.rs:81`) waits for a receipt;
   `history.rs:488` does not perform the new bounded source attribution. No user receipt for
   attempt 1 is manufactured by the model. R1/R2/R3/R8a still require actual writer RED tests.
2. Global known after an attempt was consumed → direct twin Excluded: this is a forbidden
   shortcut, **not baseline behavior**. `src/services/tui_input/human_frame/history.rs:354`
   compares class hashes globally; using it as ownership would lose the source/UUID distinction.
   R5b must distinguish the current baseline Pending from the proposed fix Posted.
3. Backend accepted → crash before enqueue, or backend effect with error/409 → no echo:
   `src/services/imsg_reply/admission.rs:196` explicitly permits an error after effects, and
   `src/services/discord/router/message_handler/headless_turn.rs` maps owner Pending
   to conflict. This is the accepted design gap, requiring diagnostic logging in the implementation.

Transport recovery and execution through the accepted-to-enqueue interval are assumptions of
After. AcceptanceGap removes the latter: crash can lose an unqueued accepted echo, and a
rejected response can retain backend effects. The property named AcceptedEventuallyEchoed
quantifies backend effects in this gap config so the latter case remains visible.
Ambiguous same-offset registrations, missing files/bindings, V1/V2 reconstruction, historical
receipt preservation outside a sparse census, raw GC, final-admission races and real PG behavior
are delegated to the required regression tests. None has been run in this lane yet.

Reproduce: `TLA2TOOLS=~/.cache/tla2tools/tla2tools.jar python3 scripts/ci/statecharts_tlc.py`.
TLC 1.7.4 SHA256: `936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88`.
Raw per-run logs and the lane's incomplete implementation status are recorded in
`/home/example/adk/lane-runs/i7811/report-1.md`.

## #9054 channel notice reader

The historical pairing modes above are unchanged. `Channel` reads the
committed channel receipt for each observed row; without one, the matching
attempt remains pending. Only a complete view without an eligible matching
attempt can prove a direct row. `ChannelReceiptOnly` forbids inferring that
a row belongs to an earlier attempt merely because its text matches.
The existing two-source/three-row fixture also checks a later direct twin and
restarts. Absorbed membership is another exact proof in production; the model
abstracts that proof as an exact receipt.

| Model action | Current code boundary |
|---|---|
| Register, ObserveReceipt | `src/services/discord/queue_io/input_owner/cold.rs:165,297` takes the existing channel registrations for the scoped send; `src/services/turn_orchestrator/native_settlement/state.rs:2266-2306` projects confirmed registrations and `record_exact_receipt` commits a membership. |
| Attribute | `src/services/discord/turn_finalizer/active_supply.rs:83-126,951-992` selects the channel, full execution nonce, source identity, offset, physical UUID or exact absorbed range. The input notice projection and admission (`src/services/tui_o/writer/input_notices.rs:108-134`, `input_notices/admission.rs:138-164`) defer unavailable/Busy evidence rather than treating a legacy lookup as proof. |
| Re-observe | `src/services/tui_o/writer/actor/notice_settlement.rs:130-143` reads the channel work revision. `src/services/tui_input/human_frame/history/notice_owner/generation.rs:147-172` keys the revisit to that revision instead of the shared history path; previously defined retry windows and source fingerprint checks stay unchanged. |
| Settle | `src/services/tui_o/writer/actor/notice_work.rs:368-381` does not invoke the old census or absorption fallback in native execution. `input_notices/admission.rs:147-153` excludes an exact injected input or admits an unowned one. |
| Restart | `src/services/discord/runtime_bootstrap/native_input.rs:24-84` activates the channel owner before admitting input. A temporarily unreadable/reopening owner is Pending, not Unowned. |

The actual hook observation (`src/services/tui_prompt_dedupe/hosted_source/observation.rs:11-29`)
has no transcript UUID. The deleted `row_owner`/hand-off reader was reachable
only from old scanner test fixtures. Existing hook classification without a
row, non-Unix ownership fallback and the boot adoption remain: this slice does
not claim that old global readers or persisted data are all retired. Removing
the boot reader specifically requires evidence from both deployment nodes.
The Claude adapter's mixed-row guard now reads the scoped channel registration
snapshot, including full target/source identity and registration offset; it
does not infer settlement from a text match.

The five configurations for this model, and only these configurations, were
checked against their own expectation table: 5/5, 0 incomplete, STEP_RC=0.
`Channel` and `After` had no violated properties; the existing Before,
BeforeKnown and AcceptanceGap controls failed only their expected properties.
Rust execution was not performed.
