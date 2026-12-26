# Session choice cards

Repair base `fca147c3b6`. [State chart](session-choice.chart.mmd)

The model covers three windows, three actionable revisions per window and one restart. Revision zero can display a request without choices. The initial POST has no active buttons. Only a stored message can be activated by an edit. A failed store leaves the worker in `posting` with the original message ID. This is a stuttering step in the model. If the server stops before storage, the disabled message may remain visible with directions to answer in the terminal.

- `StoredBeforeActivation` and `OneCardWithButtons` require a single stored card to own every active button. A forbidden edit leaves the displayed revision and buttons unchanged. Settlement requires the final edit or confirmation that the message or its channel is gone.
- `OneKeyPerRevision` and `OneKeyPerWindow` bound delivery. A host refusal sends zero keys and opens a new revision.
- `OnlyThisBootPresses` excludes clicks from an earlier server. `KeysMatchWindow` compares the card and observed window at the final host check. Release and replacement are possible between claim and that check.
- `ScreenNeverRead` excludes screen reads.
- `ClosedCardLosesButtons` assumes the pending edit can eventually succeed. A persistent permissions failure leaves the old message recorded and prevents a replacement.

The final check represents the structured host observation immediately before key dispatch. HerdrCore and rex expose separate status and key operations. A terminal answer between these operations remains possible. A matching tool completion, including a failed execution, establishes that the tool ran. Without that evidence the card reports key delivery and window release separately from the outcome. A refusal before key dispatch reopens the same message with a new revision.

Landing CI for PR #11475 at `b94cd837f4` passed all eight Statecharts TLC shards (0–7), as recorded in review `rv-i8603-question-bundle-fx-fca147c`. This repair leaves `SessionChoice.tla` and `SessionChoice.cfg` unchanged.
