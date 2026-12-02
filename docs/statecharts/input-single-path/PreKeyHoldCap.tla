---------------------------- MODULE PreKeyHoldCap ----------------------------
\* One queued original held before any key under the staged pre-key hold policy.
\* The clock counts only abnormal wait: an idle session with no readiness proof.
\* A live normal turn ends the episode, so time behind it is never counted.
\* Stage 1 and 2 are the 30 s and 2 min delay notices; CapT is the 10 min cap.
EXTENDS Naturals

CONSTANTS Cap, TurnStops, RestartKeeps, Revoke, EnforceNoticeDue

N1 == 1
N2 == 2
CapT == 3

VARIABLES input, session, clock, run, stage, posts, told, grant, sends
vars == <<input, session, clock, run, stage, posts, told, grant, sends>>

Init ==
    /\ input = "queued" /\ session = "unproven"
    /\ clock = 0 /\ run = 0 /\ stage = 0 /\ posts = 0 /\ told = 0
    /\ grant = FALSE /\ sends = 0

Queued == input = "queued"
NoticeTime(k) == IF k = 1 THEN N1 ELSE N2
NoticeDue ==
    /\ Queued /\ session = "unproven" /\ stage < 2
    /\ clock >= NoticeTime(stage + 1)

\* Abnormal wait: the stored hold's clock runs; `run` is the abnormal time of this episode.
Tick ==
    /\ Queued /\ session = "unproven" /\ clock < CapT
    /\ (~EnforceNoticeDue \/ ~NoticeDue)
    /\ clock' = clock + 1 /\ run' = IF run < CapT THEN run + 1 ELSE run
    /\ UNCHANGED <<input, session, stage, posts, told, grant, sends>>

\* Mutant only: time behind a live turn advances the clock.
TurnTick ==
    /\ ~TurnStops /\ Queued /\ session = "turn" /\ clock < CapT
    /\ clock' = clock + 1
    /\ UNCHANGED <<input, session, run, stage, posts, told, grant, sends>>

\* Evidence of a live turn ends the stored hold episode.
TurnStarts ==
    /\ Queued /\ session = "unproven"
    /\ session' = "turn" /\ run' = 0
    /\ clock' = IF TurnStops THEN 0 ELSE clock
    /\ UNCHANGED <<input, stage, posts, told, grant, sends>>

\* The turn ends: the next grant opens a new episode from zero.
TurnEnds ==
    /\ session = "turn" /\ session' \in {"unproven", "ready"}
    /\ UNCHANGED <<input, clock, run, stage, posts, told, grant, sends>>

Proven ==
    /\ session = "unproven" /\ session' = "ready"
    /\ UNCHANGED <<input, clock, run, stage, posts, told, grant, sends>>

Grant ==
    /\ Queued /\ ~grant /\ grant' = TRUE
    /\ UNCHANGED <<input, session, clock, run, stage, posts, told, sends>>

\* A reserve with the grant sends the key. Without revoke a stale grant still reaches it.
Deliver ==
    /\ grant /\ session = "ready" /\ (Queued \/ (~Revoke /\ input = "retained"))
    /\ input' = IF Queued THEN "delivered" ELSE input
    /\ sends' = sends + 1 /\ grant' = FALSE
    /\ UNCHANGED <<session, clock, run, stage, posts, told>>

Cancel ==
    /\ Queued /\ input' = "cancelled" /\ grant' = FALSE
    /\ UNCHANGED <<session, clock, run, stage, posts, told, sends>>

\* A delay notice stage is claimed once; its stage survives episodes and restarts.
Notice ==
    /\ NoticeDue
    /\ stage' = stage + 1 /\ posts' = posts + 1
    /\ UNCHANGED <<input, session, clock, run, told, grant, sends>>

\* tick at the cap: the unit is retained unsent and owes one notice; the grant is revoked.
CapRetain ==
    /\ Cap /\ Queued /\ clock >= CapT
    /\ (~EnforceNoticeDue \/ ~NoticeDue)
    /\ input' = "retained"
    /\ grant' = IF Revoke THEN FALSE ELSE grant
    /\ UNCHANGED <<session, clock, run, stage, posts, told, sends>>

\* The notice drain posts the retained notice once (attemptless_notice_enqueued).
Tell ==
    /\ input = "retained" /\ told = 0 /\ told' = 1
    /\ UNCHANGED <<input, session, clock, run, stage, posts, grant, sends>>

\* A restart without missed timer deadlines drops the grant and keeps the hold's start.
Restart ==
    /\ Queued
    /\ clock' = IF RestartKeeps THEN clock ELSE 0
    /\ grant' = FALSE
    /\ UNCHANGED <<input, session, run, stage, posts, told, sends>>

Next == Tick \/ TurnTick \/ TurnStarts \/ TurnEnds \/ Proven \/ Grant \/ Deliver \/ Cancel
        \/ Notice \/ CapRetain \/ Tell \/ Restart

Spec == Init /\ [][Next]_vars
        /\ WF_vars(Tick) /\ WF_vars(Notice) /\ WF_vars(CapRetain) /\ WF_vars(Tell)
        /\ WF_vars(Grant) /\ SF_vars(Deliver)

TypeOK ==
    /\ input \in {"queued", "delivered", "cancelled", "retained"}
    /\ session \in {"unproven", "turn", "ready"}
    /\ clock \in 0..CapT /\ run \in 0..CapT /\ stage \in 0..2
OneDelivery == sends <= 1
NoSendAfterRetain == ~(input = "retained" /\ sends > 0)
OneNoticeEach == posts = stage /\ told <= 1
ClockCountsOnlyAbnormal == clock <= run
RetainOnlyAtCap == input = "retained" => run >= CapT
NoticesBeforeNextDeadline ==
    /\ (clock >= N2 /\ run >= N2 => stage >= 1)
    /\ (clock >= CapT /\ run >= CapT => stage = 2)

\* An original held abnormally for good leaves the queue; a retained one is told.
HeldFrontLeaves == (<>[](session = "unproven")) => <>(input # "queued")
RetainedIsTold == (input = "retained") ~> (told = 1)
ReadyDelivers == (Queued /\ session = "ready") ~> (input # "queued")
DueNoticeSettles ==
    \A k \in 1..2 :
        (Queued /\ session = "unproven" /\ clock >= NoticeTime(k) /\ stage < k)
        ~> (stage >= k \/ input \in {"delivered", "cancelled"}
            \/ (Queued /\ session # "unproven"))
=============================================================================
