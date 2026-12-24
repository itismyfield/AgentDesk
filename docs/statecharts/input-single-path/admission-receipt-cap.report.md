# Admission receipts under a full budget (#8905)

The V2 queue owner keeps the receipt of every admitted ticket, at most 256 of them. A receipt lets a
repeated ticket be recognised and lets a late confirmation find its input. The model follows one input
whose receipt is the oldest when a commit goes over the budget.

Baseline code SHA `d2123a75c29ca4239695869ba513685098b22a80`, which evicted the oldest receipt without
looking at custody. The coordinates below are those of the #7651 commit that carries this report.

| Transition | Code |
|---|---|
| `Overflow` | `src/services/turn_orchestrator/queued_head/v2/commit.rs` `cap_admission_receipts`, called by `Owner::commit` |
| `Retain` | `src/services/turn_orchestrator/queued_head/v2.rs`, an attempt that ends without proof stays in `retained_inputs` |
| `Deliver` | `src/services/turn_orchestrator/queued_head/v2/source_admission.rs`, the ticket check refuses a missing receipt |
| `linked` | a ticket split by an older snapshot names a larger original than the member still in custody |

| Configuration | Result | Meaning |
|---|---|---|
| `AdmissionReceiptCapAfter` (current code) | GREEN | A receipt of a queued or retained input survives the overflow, so the input is delivered once |
| `AdmissionReceiptCapBefore` | RED as expected: `CustodyReceipt`, `HeldInputDelivers` | The oldest receipt goes while its input is still in custody |
| `AdmissionReceiptCapUnlinkedBefore` | RED as expected: `CustodyReceipt`, `HeldInputDelivers` | A custody check that compares only whole digests misses the split ticket |

The regression is `receipt_cap_keeps_a_partitioned_ticket_from_an_older_snapshot` in
`src/services/turn_orchestrator/queued_head/v2/source_admission/tests.rs`.

This model replaces [`StaleTurnRelease`](https://github.com/itismyfield/AgentDesk/blob/f14b651e980aadfe25982efb0bbdfc413c8b7d6e/docs/statecharts/stale-turn-release/stale-turn-release.report.md).
Its other half described how intake released a finished Herdr turn from its in-flight row. #7651 deleted
that row and the release with it.
