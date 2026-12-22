# Chat card interaction

Base commit `cdeef2309e7377bba77a89c1b38588e94eb28719`. [State chart](chat-cards.chart.mmd)

TLC 1.7.4 generated 1,916 states, explored 88 distinct states to depth 11 and left none pending. All five safety rules passed. Exit code 0.

The model follows one card through two revision claims. Each click samples authorization, freshness and channel permission. Crash preserves the database tuple. Recovery resumes work that has yet to dispatch or display. A lost receipt freezes the revision. This safety model makes no availability guarantee for external services.
