# agy thought card translation

[State chart](agy-thinking-translate.chart.mmd) · Code baseline
7c44e7736100cf80b44c6afb1a7eea94fd5c7d42 · Refs #9771.

The model covers a single completed thought card, from English POST through
receipt confirmation, optional Korean translation, the same-message PATCH and
terminal delivery. The POST receipt keeps its original English identity:
a result arriving before confirmation is staged as desired Korean, not used to
replace the outstanding POST. A durable Korean payload wins against English
on later captures, including after a writer restart. A sealed turn may drain
an already-staged edit but cannot accept a newly arrived translation.

| Config | Result | Counterexample |
|---|---|---|
| Before | RED | Without the saved payload, recapture of the original thought restores English after the edit: NoEnglishRevert. |
| MutantLate | RED | A valid result handled by the regular closed-turn activity mutation becomes journal damage: NoDamageOnLateArrival. |
| MutantWait | RED | If sealing requires a finished translation request, a server that never responds leaves the body undelivered: TurnFinishesWithoutTranslation. |
| Fixed | GREEN | No rules break. At most one Korean edit, no English reversion, no damage on a late result and no new translation admitted after seal. |

Post and edit confirmation, sealing and terminal delivery are weakly fair
when enabled. The model deliberately does not assume progress from the
translator: body delivery is independent of the HTTP job, but still subject to
the pre-existing activity-write settlement rules. Discord deduplication,
authority loss, transport errors and HTTP response validation are not modeled.

Code boundaries: LiveReplay::capture, queue, apply_translation and drain_all
in src/services/tui_o/writer/agy_delivery/live.rs; the writer's observe and
background hooks in src/services/tui_o/writer/agy_delivery/producer.rs;
the durable Card in src/services/tui_o/store/agy_delivery.rs.

Targeted TLC 1.7.4, one job, 4/4 matched expectations, 0 incomplete, 7.9 seconds,
STEP_RC=0. This is model evidence, not an executed Rust/Discord regression.
