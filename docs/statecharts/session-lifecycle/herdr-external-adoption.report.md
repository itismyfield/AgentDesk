# Resume in a new thread (#11414)

`BindSpec` starts before registration. `Register` creates the first durable row. `Observe` samples the original writer, another writer, absence, missing history or an unreadable probe. `TryResume` reads that observation for each attempt. A failure leaves the same conversation registered. Only a managed execution can submit a queued message. `ClearConversation` requests release when the original process changes conversation. `Reboot` preserves the requested release and the answer in progress.

The bound covers two queued messages, one active answer, and arbitrary restarts. `cursor` counts submitted messages, `units` settled answers and `posts` successful posts. Failed delivery counts as settled. The model assumes eventual service and fair settling and release. Message contents, host protocols and OS reads are outside the model.

| Config | Expected result | Observed |
|---|---|---|
| HerdrExternalAdoptionBind | All invariants and ReleaseSurvivesRestart hold | Pass |
| HerdrExternalAdoptionBindBusy | Removing the turn fence violates ReleasedQuiet | ReleasedQuiet |
| HerdrExternalAdoptionBindReopen | Accepting old thread input violates NoOldThread | NoOldThread |
