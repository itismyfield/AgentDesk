# Session choice cards

Repair base `53090e6ce0`. [State chart](session-choice.chart.mmd)

The model covers three windows, three actionable revisions per window and one restart. Revision zero can display a request without choices. The initial POST has no active buttons. Only a stored message can be activated by an edit. If the server stops between POST and storage, the disabled message may remain visible.

- `StoredBeforeActivation` and `OneCardWithButtons` require a single stored card to own every active button. A forbidden edit leaves the displayed revision and buttons unchanged. Settlement requires the final edit or confirmation that the message is gone.
- `OneKeyPerRevision` and `OneKeyPerWindow` bound delivery. A host refusal sends zero keys and opens a new revision.
- `OnlyThisBootPresses` excludes clicks from an earlier server. `KeysMatchWindow` compares the card and observed window at the final host check. Release and replacement are possible between claim and that check.
- `ScreenNeverRead` excludes screen reads.
- `ClosedCardLosesButtons` assumes the pending edit can eventually succeed. A persistent permissions failure leaves the old message recorded and prevents a replacement.

The final check represents the structured host observation immediately before key dispatch. HerdrCore and rex expose separate status and key operations. A terminal answer between these operations remains possible. The result shown to the user requires separate evidence from the matching tool call.

The previous run of 5,566 distinct states covered the earlier model. The revised configuration requires a new TLC run for `session-choice/SessionChoice.cfg`.
