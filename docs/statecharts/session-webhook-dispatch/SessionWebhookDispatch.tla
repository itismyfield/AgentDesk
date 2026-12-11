------------------------ MODULE SessionWebhookDispatch ------------------------
EXTENDS Integers

None == "none"
Dispatches == {"D1", "D2", "same-time", "other-card", "unknown-card", "unknown-time"}
Ids == Dispatches \cup {None}

Card(id) == CASE id = "other-card" -> "other"
              [] id \in {None, "unknown-card"} -> None
              [] OTHER -> "card"

Created(id) == CASE id \in {None, "unknown-time"} -> 0
                 [] id = "D1" -> 1
                 [] OTHER -> 2

CanReplace(old, new) ==
    IF Card(old) = None \/ Card(new) # Card(old) \/
        Created(old) = 0 \/ Created(new) = 0
    THEN FALSE
    ELSE Created(new) > Created(old)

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

NewerDispatch(id) ==
    /\ link \notin {None, id}
    /\ CanReplace(link, id)
    /\ Record(id, "newer-dispatch", id, TRUE)

IgnoreReport(id) ==
    /\ link \notin {None, id}
    /\ ~CanReplace(link, id)
    /\ Record(id, "ignored", link, FALSE)

Metadata == Record(None, "metadata", link, TRUE)

Disconnect(id) ==
    /\ id = None \/ link = None \/ link = id \/ CanReplace(link, id)
    /\ Record(id, "disconnect", None, TRUE)

WrongNonce(id) == Record(id, "wrong-nonce", link, FALSE)

Next ==
    \/ Metadata
    \/ \E id \in Dispatches:
        \/ EmptyLink(id)
        \/ SameDispatch(id)
        \/ NewerDispatch(id)
        \/ IgnoreReport(id)
    \/ \E id \in Ids: Disconnect(id) \/ WrongNonce(id)

RejectedReportsPreserveLink ==
    last \in {"ignored", "wrong-nonce"} => link = prior /\ ~stateEffects

UnsafeReportHasNoEffects ==
    (prior \notin {None, report} /\ report # None /\ ~CanReplace(prior, report))
        => link = prior /\ ~stateEffects

AcceptedOutcomeMatchesReport ==
    /\ (last \in {"empty-link", "same-dispatch", "newer-dispatch"}
        => link = report /\ stateEffects)
    /\ (last = "metadata" => link = prior /\ stateEffects)
    /\ (last = "disconnect" => link = None /\ stateEffects)

=============================================================================
