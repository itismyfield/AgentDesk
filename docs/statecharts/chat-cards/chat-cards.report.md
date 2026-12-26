# Chat card interaction

Base commit `8b5cc0d035`. [State chart](chat-cards.chart.mmd)

TLC 1.7.4 generated 13,728 states, explored 592 distinct states to depth 11 and left none pending. All six safety rules passed. Exit code 0.

The model follows one card through two revision claims. Each click samples authorization, freshness and channel permission. Crash preserves the database tuple. Recovery resumes work that has yet to dispatch or display. Transient refusals and lost receipts retry the same origin through the admission ledger. A definite rejection revives the card only when the ledger holds no admission for that origin; otherwise it counts as unknown. An uncertain admission freezes the revision, and the card is edited to say so. A forbidden or missing message ends edit recovery. This safety model makes no availability guarantee for external services.
