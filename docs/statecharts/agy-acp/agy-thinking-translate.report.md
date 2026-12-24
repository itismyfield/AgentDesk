# agy thought card translation

[State chart](agy-thinking-translate.chart.mmd) · Code baseline
8d1df68ea15c3834ca76ad291e8cb2859f5c8ed0 · Refs #9771.

The model follows one visible thought card in a normally completed turn. Its English
POST is confirmed before a Korean PATCH can target that message. While the turn
is open the translated payload is durable, so recapture cannot restore English.
If the first recovery snapshot is already terminal, seal admits missing requests
for both newly captured cards and existing untranslated receipts. A durable
translation, hidden card or disabled endpoint does not need a new request.

| Transition | Code under `src/services/tui_o/writer/agy_delivery/` |
|---|---|
| Normal capture, including terminal | `producer.rs` · `Writer::observed` starts the returned thoughts before testing whether the prompt is terminal. |
| Restart while open / first snapshot already terminal | `recovery.rs` · `ResumedTurn::observed` and `recover_custody` share `resumed_cards`. Already posted English cards remain eligible even after display is disabled; newly hidden cards do not. |
| Admit a request / receive a result | `translate.rs` · `Translations::start` owns agy jobs; the shared `../translate.rs` resolves the endpoint, selects English and validates the result. |
| Confirm, queue or persist a live edit | `live.rs` · `LiveReplay::queue`, `apply_translation`, `drain_all`. An unconfirmed POST retains its original identity. |
| Seal and release before translation completes | `recovery.rs` · `finish_recorded` advances the plan to completion before handing off late work. |
| Late result | `live.rs` · `finish_translations` checks the completed turn and its captured bot/message/channel, English content and owner epoch. Only the matching receipt is edited; the sealed journal and subsequent turn are untouched. |

| Config | Expected result |
|---|---|
| Before | RED: without the durable translation, recapture reverts to English (`NoEnglishRevert`). |
| BeforeTerminal | RED: sealing before starting a needed request strands an eligible English card (`TerminalRequestsEligibleCard`). |
| MutantDrop | RED: discarding a valid late result leaves its verified English receipt unchanged (`MatchedLateReceiptGetsKorean`). |
| MutantLate | RED: writing the closed journal damages custody and misses the receipt edit (`NoDamageOnLateArrival`, `MatchedLateReceiptGetsKorean`). |
| MutantWait | RED: waiting for HTTP before sealing can prevent the body from finishing (`TurnFinishesWithoutTranslation`). |
| Fixed | GREEN: no violations. |

The model does not assume the translator responds. Delivery progress assumes
existing POST/PATCH writes settle. For a valid late result, receipt matching
and a successful transport edit are abstracted into `FinishLate`; missing
authority, changed content or another message do not authorize an edit.
A late edit is best effort in the implementation, not a durable retry guarantee.

Targeted TLC 1.7.4: 6/6 configs matched expectations; 0 incomplete, STEP_RC=0.
The Rust regression `first_recovery_after_terminal_translates_both_existing_and_new_receipts`
waits for the recorded relay to end before the first settle, holds both
translations until body/footer and next-input release, then compares the
complete message list including both original IDs. Rust execution and the
post-deployment count of English cards on resumed turns are separate checks.

## Native published thought cards

Claude and Codex use the same translator only for text already posted by the bot. Claude keeps its public thought label. Codex identifies public assistant messages by the `commentary` phase of a `response_item`. The original text and its translation need no display label. Final answers, messages without a phase and private reasoning records stay outside translation. The writer edits the original message in place.

The native turn owns its pending results: close discards them. Before PATCH the writer records the Korean body and evidence for the original English receipt. Replay still checks the immutable initial post, and a card already edited to Korean is not submitted again. This does not change the agy-only verified late-receipt transition above.
