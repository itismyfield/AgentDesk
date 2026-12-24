------------------------ MODULE SessionWebhookDispatch ------------------------
None == "none"
Dispatches == {"D1", "D2", "D3"}
Ids == Dispatches \cup {None}

VARIABLES link, prior, report, last, stateEffects
vars == <<link, prior, report, last, stateEffects>>

Init ==
    /\ link = None
    /\ prior = None
    /\ report = None
    /\ last = "init"
    /\ stateEffects = FALSE

Record(id, action, nextLink, published) ==
    /\ prior' = link
    /\ report' = id
    /\ last' = action
    /\ link' = nextLink
    /\ stateEffects' = published

EmptyLink(id) ==
    /\ link = None
    /\ Record(id, "empty-link", id, TRUE)

SameDispatch(id) ==
    /\ link = id
    /\ Record(id, "same-dispatch", id, TRUE)

IgnoreReport(id) ==
    /\ link \notin {None, id}
    /\ Record(id, "ignored", link, FALSE)

Metadata == Record(None, "metadata", link, TRUE)

Disconnect(id) ==
    /\ id = None \/ link = None \/ link = id
    /\ Record(id, "disconnect", None, TRUE)

WrongNonce(id) == Record(id, "wrong-nonce", link, FALSE)

Next ==
    \/ Metadata
    \/ \E id \in Dispatches:
        \/ EmptyLink(id)
        \/ SameDispatch(id)
        \/ IgnoreReport(id)
    \/ \E id \in Ids: Disconnect(id) \/ WrongNonce(id)

RejectedReportsPreserveLink ==
    last \in {"ignored", "wrong-nonce"} => link = prior /\ ~stateEffects

UnsafeReportHasNoEffects ==
    (prior \notin {None, report} /\ report # None)
        => link = prior /\ ~stateEffects

AcceptedOutcomeMatchesReport ==
    /\ (last \in {"empty-link", "same-dispatch"}
        => link = report /\ stateEffects)
    /\ (last = "metadata" => link = prior /\ stateEffects)
    /\ (last = "disconnect" => link = None /\ stateEffects)

=============================================================================
