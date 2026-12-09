# Stale Herdr turn release and admission receipts

Baseline code SHA `d2123a75c29ca4239695869ba513685098b22a80`. The baseline uses `admin_host_guard::turn_release_refusal` for both intake gates and drains the oldest V2 receipts without checking custody.

`hosted-cleanup` models destructive hosted-session cleanup, and `input-single-path/HerdrWatcherCompletion` models the normal watcher terminal. This model covers the intake fallback when that terminal does not release the mailbox and the independent commit-time receipt eviction. `Cap` abstracts the receipt at the oldest end of the 256-entry budget. A retained attempt represents late confirmation of its original delivery. Session replacement and process restore remove the observed proof's authority. Boot row recovery has its own owner in production, and the model's restore transition represents a fresh reading, without asserting that intake can reclaim a prior-generation row.

| Configuration | Result | Counterexample or checked property |
|---|---|---|
| `StaleTurnBefore.cfg` | Expected RED | `VerifiedHoldReleases`. Same execution closes, then the old host gate refuses and the queued original stays held. |
| `StaleTurnReceiptBefore.cfg` | Expected RED | `CustodyReceipt`. The oldest receipt disappears while its original is queued or retained. |
| `StaleTurnAfter.cfg` | GREEN | The verified current turn releases, an owned receipt survives overflow and the input delivers once. |
| `StaleTurnReplacement.cfg` | GREEN | Busy, unreadable and replaced executions retain the mailbox. Restore invalidates the pre-boot proof. |

Scoped TLC 1.7.4 returned `STEP_RC=0` for all four expected result sets. The chart projects the model's release and custody transitions. The configured statechart renderer was absent on WSL, so the chart was written from the checked actions.

The product confirmation uses the saved turn nonce and source file identity, an exact hosted row and matching runtime generation, and the current server's verified provider process and idle composer. The normal finalizer persists the terminal receipt and releases its captured mailbox episode. For V2, durable queued and retained originals protect their admission receipts. Settled or withdrawn entries can be evicted from the admission cache while their existing bind or withdrawal deadlines continue to apply.
