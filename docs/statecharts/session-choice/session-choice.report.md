# Session choice cards

Base commit `28b689d32e`. [State chart](session-choice.chart.mmd)

TLC 1.7.4 generated 18,606 states, explored 5,566 distinct states to depth 47 and left none pending. All five safety rules and the closing rule passed. Exit code 0.

The model follows three windows, three revisions and one restart. A window appears only from the host status, its hook details may come later, and it can be replaced or released at any step, including between the claim and the key. One stored card moves through click, claim, key, close, repaint and delete.

- `OneKeyPerRevision`, `OneKeyPerWindow`: a claimed click sends at most one key. A host refusal sends none and opens a new revision.
- `OneCardWithButtons`: the earlier card loses its buttons before the next window is posted.
- `OnlyThisBootPresses`: a click stored before a restart never sends a key.
- `ScreenNeverRead`: no action reads the screen.
- `ClosedCardLosesButtons`: a closed card is repainted, given that Discord eventually answers.

Two changed copies were checked by hand. Deleting a closed row before its repaint breaks `OneCardWithButtons`. Reopening the same revision after a key breaks `OneKeyPerRevision`.

The model does not rule out a terminal answer between the last check and the key. The code holds the composer lock there, but a person at the terminal does not take that lock.
