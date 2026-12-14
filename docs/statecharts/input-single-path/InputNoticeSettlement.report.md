# Input notice settlement and iMessage echo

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
| Channel start | [agents.rs L660](https://github.com/itismyfield/AgentDesk/blob/a2fdbaf6c52190a8cb1d6b45989fe9f76eb12433/src/server/routes/agents.rs#L660), [L769](https://github.com/itismyfield/AgentDesk/blob/a2fdbaf6c52190a8cb1d6b45989fe9f76eb12433/src/server/routes/agents.rs#L769), [L802](https://github.com/itismyfield/AgentDesk/blob/a2fdbaf6c52190a8cb1d6b45989fe9f76eb12433/src/server/routes/agents.rs#L802), [L776](https://github.com/itismyfield/AgentDesk/blob/a2fdbaf6c52190a8cb1d6b45989fe9f76eb12433/src/server/routes/agents.rs#L776) | all backend Ok statuses accept; rejected start has no echo |
| DM start | [agents.rs L695](https://github.com/itismyfield/AgentDesk/blob/a2fdbaf6c52190a8cb1d6b45989fe9f76eb12433/src/server/routes/agents.rs#L695), [L788](https://github.com/itismyfield/AgentDesk/blob/a2fdbaf6c52190a8cb1d6b45989fe9f76eb12433/src/server/routes/agents.rs#L788) | excluded from channel echo; delegated to HTTP tests |
| Start status domain | `src/services/turn_orchestrator/headless_start.rs:37` | accepted, started, consumed are abstracted as Ok |
| Deliver, origin, obligations ON | `src/server/routes/agents_turn_deliver.rs:212`, `:223` | only winner executes and enqueues; replay has no enqueue |
| Deliver, origin, obligations OFF | `src/server/routes/agents_turn_deliver.rs:208`; `agents_turn_deliver/legacy_origin.rs:18`, `:23`, `:26`, `:35` | preflight, existing replay, race replay, winner |
| Deliver, no origin, obligations OFF | `src/server/routes/agents_turn_deliver.rs:227` | accepted request enqueues; per-request identity delegated to tests |
| Deliver, no origin, obligations ON | `src/server/routes/agents_turn_deliver.rs:148` | existing 400 remains a rejection |
| Handoff | `src/server/routes/agents.rs` `agent_handoff`, `settle_delegation_route` | same accepted-start abstraction; resolved channel delegated to tests |
| Scheduled message creation (removed in #8710) | Former scheduled REST and owner-input paths | Metadata supplied the scheduled execution source, outside echo |
| Discord send | `src/services/discord/outbound/send_api.rs:57` | outbound producer source, outside native input |
| Send-to-agent / send-DM | `src/server/routes/domains/ops.rs:43`, `:46` | outbound routes; no native input source contract |
| Agent message | `src/server/routes/agents/message.rs` `AgentMessageBody`, `agent_message` | no source-bearing input DTO |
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
   `src/services/discord/router/message_handler/headless_turn.rs:1197` maps owner Pending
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
`/home/adk/adk/lane-runs/i7811/report-1.md`.
