---- MODULE UnkeyedEvidenceLifetime ----
\* #8720: the queue owner's no-key rollback evidence for one pre-key held attempt.
\* Keep: the evidence outlives its original by a clock window (before the fix).
\* Departure: the commit that takes the original out forgets it even while its native record is open.
\* Fixed: a commit forgets it once its original is out and its native no-key record is closed.
EXTENDS Naturals

CONSTANT Mode

VARIABLES orig, evidence, native, commitsAfter

vars == <<orig, evidence, native, commitsAfter>>

Init ==
    /\ orig = "queued"
    /\ evidence = FALSE
    /\ native = "none"
    /\ commitsAfter = 0

Forgets(e) ==
    CASE Mode = "Keep" -> e
      [] Mode = "Departure" -> FALSE
      [] OTHER -> e /\ native = "heldOpen"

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
    /\ orig = "queued"
    /\ orig' = "departed"
    /\ evidence' = Forgets(evidence)
    /\ UNCHANGED <<native, commitsAfter>>

LaterCommit ==
    /\ orig = "departed" /\ native # "heldOpen" /\ commitsAfter < 2
    /\ commitsAfter' = commitsAfter + 1
    /\ evidence' = Forgets(evidence)
    /\ UNCHANGED <<orig, native>>

WindowElapsed ==
    /\ Mode = "Keep" /\ orig = "departed" /\ evidence
    /\ evidence' = FALSE
    /\ UNCHANGED <<orig, native, commitsAfter>>

Next == Attempt \/ Hold \/ NoKeyRecorded \/ Depart \/ LaterCommit \/ WindowElapsed

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(NoKeyRecorded) /\ WF_vars(Depart) /\ WF_vars(LaterCommit)

\* Safety: a boot that finds the exact attempt's native record unsettled finds the proof.
BootProofWhileUnsettled == native = "heldOpen" => evidence

\* Safety: no commit after the original left and its record closed keeps its evidence.
GoneAfterLaterCommit == (orig = "departed" /\ commitsAfter > 0) => ~evidence

\* Liveness: evidence of an original that left is eventually forgotten without a clock.
EventuallyForgotten == (orig = "departed") ~> ~evidence
====
