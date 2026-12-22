# Delegation: exact stop and one settlement card (#8540, bundle 1)

Code base: `1fe8dcbad9a382d7347ef9f8f84a28612e5c673b` plus the bundled changes. [Chart](delegation-settlement.chart.mmd), [model](DelegationSettlement.tla) and [expectations](../expected/delegation/DelegationSettlement.tsv).

The queue owns a waiting origin. A stop cannot downgrade an execution mismatch to a channel-wide stop. A receipt owns settlement; the server always queues a result card, and the selected reporter alone owns the detailed body. One deadline notice wakes the requester, without stopping or retrying the worker.

| Transition | Production boundary |
| --- | --- |
| ObserveWaiting / Start | `src/server/routes/agents_input_result.rs:30` resolves the recorded target. `src/services/agents/input_result.rs:104` reads only its queued input, inflight execution and terminal receipt; other inputs retain their normal binding lookup. |
| CancelWaiting | `src/services/discord/health/waiting_inputs.rs:90` resolves the owning runtime; `src/services/discord/queue_io.rs:85` asks the mailbox to remove exactly one origin and record its owed cancellation. |
| QueueMiss / RefreshFence | `src/server/routes/queue_api/delegation.rs:67` re-reads once after a queue miss. A new running result supplies the only admissible execution fence; a terminal is a no-op. |
| Rotate / CancelExecution | `src/server/routes/queue_api/delegation.rs:34` checks requester, recorded target and supplied execution. `src/services/discord/turn_stop/judged_stop.rs:361` checks the active message, token and nonce before any local stop effect. Replacement invalidates the old fence. |
| Finish | `src/services/agents/input_result.rs:306` separates receipt outcome, validated answer and absence reason. `src/db/session_transcripts/event.rs:132` validates the terminal transcript boundary. |
| Publish / CheckDeadline | `src/services/agents/delegation.rs:781` publishes the one server result to the verified requester. `src/services/agents/delegation.rs:1037` checks the deadline and never cancels the worker; `src/server/routes/agents.rs:1033` submits a stable next-turn input. |

TLC 1.7.4: six selected configurations, six matched (`STEP_RC=0`). The normal model reached 1,392 distinct states and held the five invariants and `SettlementPublishes`. The negative controls reached the intended rule only:

| Control | Counterexample |
| --- | --- |
| Foreign | Observe waiting → allow a foreign requester or destination → drop the input; breaks `AuthorizedStop`. |
| Fence | Start → observe execution → rotate execution → stop replacement; breaks `ExecutionFence`. |
| Empty | Start → settle without verified body as success; breaks `NonemptySuccess`. |
| Duplicate | Settle → queue server card → queue it again; breaks `OneCard`. |
| Reporter | Settle → publish with all three detail owners; breaks `OneReporter`. |

The chart is a manual projection of the normal model because the statechart generator's 500-state budget is below the verified state count. It omits deadline changes in the same visible state and hidden reporting details, not the accepted-to-running race. Publication liveness assumes a fair local database/outbox sweep and ends at the durable queue. It does not prove Discord delivery, provider behavior, network failure recovery or the implementation. The Rust regressions replay the observable seams separately.
