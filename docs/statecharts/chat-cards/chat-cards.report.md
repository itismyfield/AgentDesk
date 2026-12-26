# Chat card interaction

Review base `204845b12f`. [State chart](chat-cards.chart.mmd)

The model follows two revision claims. Each click samples authorization, freshness and channel permission. A request that passed authorization may attempt to reserve its origin even after a concurrent rejection, restart or new click. Reservation and refusal compete for the same ledger entry. A lost response leaves the result there for recovery. The receiver can reject an admitted request before delivery or record an uncertain outcome that freezes the revision.

The default configuration permits one delivery across the whole card. The reusable configuration permits one delivery per origin, including cards posted before the default changed. Both configurations check eight invariants and expect no violations. The model allows a pending edit before or after restart. Settlement makes the final edit due even if the sending indicator was already displayed. Expired cards stop recovery. The model makes no availability guarantee for external services.
