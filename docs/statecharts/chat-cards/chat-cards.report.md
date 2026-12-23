# Chat card interaction

Base commit `d0397dd630f1c5242bdaf009b2b877eca1d950e5`. [State chart](chat-cards.chart.mmd)

TLC 1.7.4 generated 5,097 states, explored 222 distinct states to depth 11 and left none pending. All five safety rules passed. Exit code 0.

The model follows one card through two revision claims. Each click samples authorization, freshness and channel permission. Crash preserves the database tuple. Recovery resumes work that has yet to dispatch or display. Refusals and lost receipts retry the same origin through the admission ledger. An uncertain admission freezes the revision. A forbidden or missing message ends edit recovery. This safety model makes no availability guarantee for external services.
