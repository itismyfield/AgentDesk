# First input after ACP completion (#8339)

A second request is queued while the first turn is active. Both `Complete` and `Failed` end the first turn. Prior custody can outlive either disposition. The model covers the reconnect path for an existing bound pane.

## Code boundaries

| Step | Boundary |
|---|---|
| EndFirst and SettleCustody | `store/agy_delivery.rs` records the terminal disposition separately from release. `herdr_row_end/owner.rs` handles prior inflight ownership. |
| GateHead | `queue_dispatch.rs` checks prior custody. The common first-input gate in `herdr_reader.rs` can require reconnection before dequeue. |
| Probe | `herdr/transport.rs` checks the socket, PID and start identity against the test daemon owner. A matching witness allows the read-only `session.snapshot` request. |
| VerifyResident | `herdr_gate.rs` checks the snapshot protocol and pane presence, then checks process evidence from the same server. |
| Backstop and Kickoff | `wait_for_dependency` in `queue_io/auto_queue_eligibility.rs` rechecks a held head; settled custody wakes it through `queue_io/backstop.rs`. The KICKOFF event in `queue_dispatch/kickoff.rs` precedes provider start. |
| PrepareResident | `writer/agy_delivery/producer.rs` checks prior delivery and resident execution evidence. |

## Targeted TLC results

| Configuration | Result |
|---|---|
| AgyAcpFirstInputBefore | Denying an owned snapshot violates `NoOwnedSnapshotDenied` and `QueueEventuallyKicksOff`. The retry loop returns to `ProbeFailed`. |
| AgyAcpFirstInput | All invariants and properties hold. Once custody settles and the witness matches, the snapshot permits the resident check. |
| AgyAcpFirstInputUnverified | All invariants and properties hold. Without a matching witness the queue can remain held. No snapshot, kickoff or start is allowed. |

`scripts/ci/statecharts_tlc.py` checked these three configurations in isolation. All three matched their expectations with zero incomplete checks.

The model assumes a stable witness once established, a valid resident pane and process, successful downstream readiness checks and fair retries. The unverified case removes eventual witness availability. The Mac ACP run must establish whether the second turn actually starts.
