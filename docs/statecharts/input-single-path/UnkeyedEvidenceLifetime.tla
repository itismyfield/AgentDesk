---- MODULE UnkeyedEvidenceLifetime ----
\* #8720: the queue owner's no-key rollback evidence for one pre-key held attempt.
\* Keep: the evidence outlives its original by a clock window (before the fix).
\* Fixed: the commit that takes the original out of the queue forgets the evidence.
EXTENDS Naturals

CONSTANT Mode

VARIABLES orig, evidence, native, commitsAfter

vars == <<orig, evidence, native, commitsAfter>>

Init ==
    /\ orig = "queued"
    /\ evidence = FALSE
    /\ native = "none"
    /\ commitsAfter = 0

Attempt ==
    /\ orig = "queued" /\ native = "none"
    /\ native' = "inflight"
    /\ UNCHANGED <<orig, evidence, commitsAfter>>

Hold ==
    /\ orig = "queued" /\ native = "inflight"
    /\ native' = "heldOpen" /\ evidence' = TRUE
    /\ UNCHANGED <<orig, commitsAfter>>

NoKeyRecorded ==
    /\ native = "heldOpen"
    /\ native' = "closed"
    /\ UNCHANGED <<orig, evidence, commitsAfter>>

Depart ==
    /\ orig = "queued" /\ native \in {"none", "closed"}
    /\ orig' = "departed"
    /\ evidence' = IF Mode = "Fixed" THEN FALSE ELSE evidence
    /\ UNCHANGED <<native, commitsAfter>>

LaterCommit ==
    /\ orig = "departed" /\ commitsAfter < 2
    /\ commitsAfter' = commitsAfter + 1
    /\ evidence' = IF Mode = "Fixed" THEN FALSE ELSE evidence
    /\ UNCHANGED <<orig, native>>

WindowElapsed ==
    /\ Mode = "Keep" /\ orig = "departed" /\ evidence
    /\ evidence' = FALSE
    /\ UNCHANGED <<orig, native, commitsAfter>>

Next == Attempt \/ Hold \/ NoKeyRecorded \/ Depart \/ LaterCommit \/ WindowElapsed

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(NoKeyRecorded) /\ WF_vars(Depart) /\ WF_vars(LaterCommit)

\* Safety: a boot that finds the exact attempt unsettled while its original waits finds the proof.
BootProofWhileWaiting == (native = "heldOpen" /\ orig = "queued") => evidence

\* Safety: no commit after the original left keeps its evidence (the incident's new turn and clear).
GoneAfterLaterCommit == (orig = "departed" /\ commitsAfter > 0) => ~evidence

\* Liveness: evidence of an original that left is eventually forgotten without a clock.
EventuallyForgotten == (orig = "departed") ~> ~evidence
====
