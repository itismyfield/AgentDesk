# Herdr thread placement after T3

Code baseline: stacked i8118 23f0f1a812f1eb59214e06fa4b3b94e94fff2067, projected through
T3 managed-host retirement. The executable specification is [ThreadHostS1b](ThreadHostS1b.tla).

| Cell | Observation | Contract |
|---|---|---|
| NewThread | Verified Herdr parent and first queued input | One child placement, durable output reservation, one first submit |
| RetryNew | Same prerequisite; owned replay enters without normal ingress | Same reservation before key; no second pane/key |
| DispatchNew | Reset intent still pending | Reset resolves before the first key; same placement gate |
| UnconfiguredParent | Parent known but no interactive host configured | No child or key; never reclassified as a missing parent |
| ParentReadFailed | Parent relationship or host observation unresolved | Hold without create, key or destructive command |
| StaleBound | Retained row with an ended execution on restart | Retire before starting consumers; another channel eventually runs |
| RestartVacant | Restart of a confirmed vacant thread | Acquire the local V2 owner and admit the initial turn once |

FirstInputResolves requires an actual first submit and is used for all positive W2 cases.
EligibleInputResolves also accepts a held result; mixed-entry configs use it.
ThreadHostOnly restricts held cases to UnconfiguredParent and ParentReadFailed.
The control spec checks that verified Bound authorizes a Herdr command, vacant configured
children still need consent, and neither missing-parent judgment may start a host.

TLC 1.7.4, one worker, W2 config restricted to each named entry:

| Entry | Generated | Distinct | Exit |
|---|---:|---:|---:|
| NewThread | 479 | 306 | 0 |
| RetryNew | 479 | 306 | 0 |
| DispatchNew | 497 | 318 | 0 |

MutS2NoBootResolve removes unplaced boot resolution. A restart interrupts an admitted
Pending/Placed input; without its parent's endpoint it is refused instead of adopted.
MutS2NoPermit removes the scoped first-input permit. A late fresh child whose ordinary
writer is not ready is refused before its first key. Both break NoInputRefused and the
strict FirstInputResolves, rather than merely reaching a held state.

The [chart](thread-host-s2.chart.mmd) shows the NewThread projection: 306 states, 457 steps,
8 displayed states and 10 arrows. It merges 280 steps that leave the display unchanged.
The model abstracts one thread and its first input; it does not exercise network transport,
OS process races, database transaction isolation or runtime E2E.
