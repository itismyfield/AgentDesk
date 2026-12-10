---- MODULE RefusedDisposition ----
\* One input whose readiness wait ended without evidence, followed past that end: where its body
\* stands, its reporting obligation, a daemon restart at any point and a retry of its ticket.
EXTENDS Naturals
CONSTANTS Policy, Mutant, Restarts
VARIABLES place, body, continuationBody, told, posting, outbox, restartsLeft, returned, keys,
          origin, failureReceipts
vars == <<place, body, continuationBody, told, posting, outbox, restartsLeft, returned, keys,
          origin, failureReceipts>>

\* "Before": the end is the retained proven-unsent input, which a restart requeues until it is
\* told. "Fixed": the end is a refusal for good that keeps no body.
Final == Policy = "Fixed"
Automatic == origin = "automatic"
Report == <<origin, failureReceipts>>

\* The earlier reserved-input scenario includes a continuation carrying the original.
InitFor(sources, continuation) ==
    /\ place = "head" /\ body = TRUE /\ continuationBody = continuation
    /\ told = FALSE /\ posting = FALSE /\ outbox = 0 /\ failureReceipts = 0
    /\ restartsLeft = Restarts /\ returned = FALSE /\ keys = 0
    /\ origin \in sources

\* The unreserved deadline proves no key went out. A reserved leaf needs its own NotSent proof.
\* An automatic removal owes a failure receipt in the same commit that satisfies its notice.
Settle == /\ place = "head"
          /\ place' = IF Final THEN "refused" ELSE "retained"
          /\ body' = ~Final
          /\ continuationBody' = (continuationBody /\ (~Final \/ Mutant = "RetainContinuation"))
          /\ told' = Automatic
          /\ failureReceipts' = IF Automatic THEN failureReceipts + 1 ELSE failureReceipts
          /\ UNCHANGED <<origin, posting, outbox, restartsLeft, returned, keys>>
\* The drain posts the owed notice; the outbox key keeps a repeat to one row.
Post == /\ place \in {"refused", "retained"} /\ ~told /\ ~posting
        /\ ~(Mutant = "DrainSkipsRefused" /\ place = "refused")
        /\ posting' = TRUE
        /\ outbox' = IF outbox = 0 \/ Mutant = "NoDedupe" THEN outbox + 1 ELSE outbox
        /\ UNCHANGED <<place, body, continuationBody, told, restartsLeft, returned, keys, Report>>
\* The owner records that its notice went out.
Mark == /\ posting /\ posting' = FALSE /\ told' = TRUE
        /\ UNCHANGED <<place, body, continuationBody, outbox, restartsLeft, returned, keys, Report>>
\* Recovery requeues before it drains; only an untold body the owner still keeps goes back.
Restart == /\ restartsLeft > 0 /\ place # "head"
           /\ restartsLeft' = restartsLeft - 1 /\ posting' = FALSE
           /\ IF place = "retained" /\ body /\ ~told
                 THEN place' = "items" /\ returned' = TRUE
                 ELSE UNCHANGED <<place, returned>>
           /\ UNCHANGED <<body, continuationBody, told, outbox, keys, Report>>
\* The caller retries its ticket. The receipt and the kept identity answer; only the mutant
\* admits the copy the caller brought.
Retry == /\ place = "refused" /\ Mutant = "RetryAdmits"
         /\ place' = "items" /\ returned' = TRUE
         /\ UNCHANGED <<body, continuationBody, told, posting, outbox, restartsLeft, keys, Report>>
\* A prior claim is revoked by Settle. Sending a key then requires a returned queue entry.
Drive == /\ place = "items" /\ place' = "sent" /\ keys' = keys + 1
         /\ UNCHANGED <<body, continuationBody, told, posting, outbox, restartsLeft, returned, Report>>
Quiet == /\ place # "head" /\ UNCHANGED vars

Next == Settle \/ Post \/ Mark \/ Restart \/ Retry \/ Drive \/ Quiet
Flow == [][Next]_vars /\ WF_vars(Settle) /\ WF_vars(Post) /\ WF_vars(Mark)
Spec == InitFor({"human"}, TRUE) /\ Flow
ReadinessSpec == InitFor({"human", "automatic"}, FALSE) /\ Flow

TypeOK == /\ place \in {"head", "retained", "refused", "items", "sent"}
          /\ body \in BOOLEAN /\ continuationBody \in BOOLEAN
          /\ origin \in {"human", "automatic"} /\ failureReceipts \in 0..1
          /\ outbox \in 0..(Restarts + 1) /\ restartsLeft \in 0..Restarts /\ keys \in 0..1
\* A refused input never returns to the queue.
RefusedStaysOut == ~returned
NoBodyOnceSettled == place # "head" => (~body /\ ~continuationBody)
NoKeyAfterEnd == keys = 0
NoticeAtMostOnce == outbox <= 1
AutomaticFailureOnly == Automatic /\ place # "head" => failureReceipts = 1 /\ outbox = 0
\* The human notice becomes one outbox row and is marked. Automatic reporting stays off the outbox.
NoticeExactlyOnce == <>[](told /\ outbox = (IF Automatic THEN 0 ELSE 1))
=============================================================================
