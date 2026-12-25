# ACP held delivery retry
<!-- doc-path-refs: removed src/services/discord/inflight/removal/boot_reaper/recorded_recovery.rs -->

[State chart](agy-acp-held-retry.chart.mmd) · Code baseline `b89c07369d5d220930655509d487bebe6b88abe9`.

[The queue completion model](AgyAcpQueueCompletion.tla) models a retry after the
queue wake itself is held. This model covers the earlier terminal delivery
boundary: starting from Held in a continuously running process, does the
existing periodic loop offer another confirmation attempt?

| Configuration | Held eventually retried | Utility catch-up remains off |
|---|---|---|
| AgyAcpHeldRetryBefore | RED: Utility bot can stutter forever in Held | Pass |
| AgyAcpHeldRetry | GREEN: each Held state eventually enters Retry | Pass |

The periodic action assumes the current loop keeps running and the ACP bot
meets the existing recovery prerequisites. Boot and restart are absent from the
model. A retry may return to Held without exact evidence; neither the model
nor a retry alone guarantees a receipt or permits another POST. Utility bots
skip catch-up even as the periodic path calls recovery.

Code boundary: `run_bot_spawn_periodic_catch_up` in
`src/services/discord/runtime_bootstrap/spawns.rs`, with recovery eligibility
checked by `recover_pending` in
`src/services/discord/inflight/removal/boot_reaper/recorded_recovery.rs`.

Targeted TLC: 2/2 configurations matched expectations, 0 incomplete,
3.0 s, exit 0. This is model evidence, not an observed Discord retry.
