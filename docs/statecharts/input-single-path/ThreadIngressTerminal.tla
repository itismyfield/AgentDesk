--------------------- MODULE ThreadIngressTerminal ---------------------
EXTENDS Naturals, FiniteSets

CONSTANTS Contract, BodyOwner, Mutation, CanRestart
Ids == 1..2
Original == [i \in Ids |-> IF i = 1 THEN "imessage" ELSE "externalAPI"]
Watchdog == Contract = "watcherIdle"
Presenter == Contract = "boundGateway" \/ Watchdog

VARIABLES phase, effects, published, receipt, retained, bodyReady, origin,
          active, token, inflight, wake, epoch, captured, restarted,
          lateCleanupTried, idle, delivered, frontHeld, lateSkip
vars == <<phase, effects, published, receipt, retained, bodyReady, origin,
          active, token, inflight, wake, epoch, captured, restarted,
          lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

Init ==
    /\ phase = [i \in Ids |-> "queued"]
    /\ effects = [i \in Ids |-> 0]
    /\ published = [i \in Ids |-> 0]
    /\ receipt = [i \in Ids |-> FALSE]
    /\ retained = [i \in Ids |-> TRUE]
    /\ bodyReady = [i \in Ids |-> FALSE]
    /\ origin = Original
    /\ active = 0 /\ token = 0 /\ inflight = 0
    /\ wake = FALSE /\ epoch = 1
    /\ captured = [i \in Ids |-> 0]
    /\ restarted = FALSE /\ lateCleanupTried = FALSE
    /\ idle = [i \in Ids |-> FALSE]
    /\ delivered = [i \in Ids |-> FALSE]
    /\ frontHeld = FALSE /\ lateSkip = FALSE

Start(i) ==
    /\ phase[i] = "queued"
    /\ active = 0 /\ token = 0 /\ inflight = 0
    /\ (i = 1 \/ (phase[1] = "done" /\ wake /\ (~Watchdog \/ frontHeld)))
    /\ phase' = [phase EXCEPT ![i] = "running"]
    /\ effects' = [effects EXCEPT ![i] = @ + 1]
    /\ active' = i /\ token' = i /\ inflight' = i
    /\ captured' = [captured EXCEPT ![i] = epoch]
    /\ origin' = IF Mutation = "reclassify"
                 THEN [origin EXCEPT ![i] = "discordPerson"] ELSE origin
    /\ UNCHANGED <<published, receipt, retained, bodyReady, wake, epoch,
                   restarted, lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

NativeTerminal(i) ==
    /\ phase[i] = "running"
    /\ phase' = [phase EXCEPT ![i] = "terminal"]
    /\ bodyReady' = [bodyReady EXCEPT ![i] = TRUE]
    /\ UNCHANGED <<effects, published, receipt, retained, origin, active,
                   token, inflight, wake, epoch, captured, restarted,
                   lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

Admit(i) ==
    /\ ~Watchdog
    /\ phase[i] = "terminal" /\ token = i /\ captured[i] = epoch
    /\ phase' = [phase EXCEPT ![i] =
                  IF Presenter \/ Mutation = "headlessAuthority"
                  THEN "admitted" ELSE "rejected"]
    /\ UNCHANGED <<effects, published, receipt, retained, bodyReady, origin,
                   active, token, inflight, wake, epoch, captured,
                   restarted, lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

\* O reads the native source independently; admitting a frame is no publish ACK.
Publish(i) ==
    /\ bodyReady[i]
    /\ (BodyOwner = "O" \/ phase[i] = "admitted" \/ (Watchdog /\ idle[i]))
    /\ (published[i] = 0 \/
         (Mutation = "doublePublish" /\ published[i] = 1))
    /\ published' = [published EXCEPT ![i] = @ + 1]
    /\ UNCHANGED <<phase, effects, receipt, retained, bodyReady, origin,
                   active, token, inflight, wake, epoch, captured,
                   restarted, lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

\* Terminal receipt may settle before O publishes; the canonical native source remains O custody.
RecordReceipt(i) ==
    /\ ~receipt[i]
    /\ IF Watchdog
        THEN phase[i] = "idle" /\ idle[i] /\ delivered[i] /\ inflight = i
        ELSE phase[i] = "admitted" /\ (published[i] = 1 \/ (BodyOwner = "O" /\ bodyReady[i]))
    /\ receipt' = [receipt EXCEPT ![i] = TRUE]
    /\ UNCHANGED <<phase, effects, published, retained, bodyReady, origin,
                   active, token, inflight, wake, epoch, captured,
                   restarted, lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

ClearInflight(i) ==
    /\ receipt[i] /\ inflight = i
    /\ IF Watchdog
        THEN phase[i] = "idle" /\ idle[i] /\ delivered[i]
             /\ active = 0 /\ token = 0 /\ captured[i] = epoch
        ELSE phase[i] = "admitted"
    /\ Mutation # "keepInflight"
    /\ inflight' = 0
    /\ UNCHANGED <<phase, effects, published, receipt, retained, bodyReady,
                   origin, active, token, wake, epoch, captured,
                   restarted, lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

\* Live completion releases its captured allocation; a prior admitted row has no actor.
End(i) ==
    /\ receipt[i]
    /\ IF Watchdog
        THEN phase[i] = "idle" /\ active = 0 /\ token = 0 /\ delivered[i]
        ELSE phase[i] = "admitted"
             /\ (published[i] = 1 \/ (BodyOwner = "O" /\ bodyReady[i]))
             /\ ((captured[i] = epoch /\ token = i) \/
                  (captured[i] # epoch /\ token = 0))
    /\ (inflight = 0 \/ Mutation = "keepInflight")
    /\ phase' = [phase EXCEPT ![i] = "done"]
    /\ retained' = [retained EXCEPT ![i] = FALSE]
    /\ token' = 0 /\ active' = 0
    /\ UNCHANGED <<effects, published, receipt, bodyReady, origin,
                   inflight, wake, epoch, captured, restarted,
                   lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

WakeNext ==
    /\ phase[1] = "done" /\ ~wake /\ Mutation # "noWake"
    /\ wake' = TRUE
    /\ UNCHANGED <<phase, effects, published, receipt, retained, bodyReady,
                   origin, active, token, inflight, epoch, captured,
                   restarted, lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

Restart ==
    /\ CanRestart /\ ~restarted /\ active # 0
    /\ phase[active] = "admitted"
    /\ epoch' = 2 /\ restarted' = TRUE /\ token' = 0
    /\ UNCHANGED <<phase, effects, published, receipt, retained, bodyReady,
                   origin, active, inflight, wake, captured,
                   lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

\* A delayed end/probe for the previous input cannot clear its successor's custody.
LateCleanup ==
    /\ ~Watchdog /\ phase[1] = "done" /\ active = 2 /\ ~lateCleanupTried
    /\ lateCleanupTried' = TRUE
    /\ token' = IF Mutation = "staleCleanup" THEN 0 ELSE token
    /\ inflight' = IF Mutation = "staleCleanup" THEN 0 ELSE inflight
    /\ UNCHANGED <<phase, effects, published, receipt, retained, bodyReady,
                   origin, active, wake, epoch, captured, restarted, idle, delivered, frontHeld, lateSkip>>

DropCustody(i) ==
    /\ Mutation = "dropCustody" /\ phase[i] = "terminal"
    /\ published[i] = 0 /\ retained[i]
    /\ retained' = [retained EXCEPT ![i] = FALSE]
    /\ UNCHANGED <<phase, effects, published, receipt, bodyReady, origin,
                   active, token, inflight, wake, epoch, captured,
                   restarted, lateCleanupTried, idle, delivered, frontHeld, lateSkip>>

\* Native completion can leave a durable row after the mailbox releases its claim.
ObserveIdle(i) ==
    /\ Watchdog /\ phase[i] = "terminal" /\ active = i /\ token = i
    /\ phase' = [phase EXCEPT ![i] = "idle"]
    /\ idle' = [idle EXCEPT ![i] = TRUE]
    /\ active' = 0 /\ token' = 0
    /\ UNCHANGED <<effects, published, receipt, retained, bodyReady, origin, inflight,
                   wake, epoch, captured, restarted, lateCleanupTried, delivered, frontHeld, lateSkip>>

HoldFront ==
    /\ Watchdog /\ phase[1] = "idle" /\ inflight = 1 /\ phase[2] = "queued" /\ ~frontHeld
    /\ frontHeld' = TRUE
    /\ UNCHANGED <<phase, effects, published, receipt, retained, bodyReady, origin,
                   active, token, inflight, wake, epoch, captured, restarted,
                   lateCleanupTried, idle, delivered, lateSkip>>

DeliveryThroughEnd(i) ==
    /\ Watchdog /\ idle[i] /\ published[i] = 1 /\ ~delivered[i]
    /\ (i = 2 \/ frontHeld)
    /\ delivered' = [delivered EXCEPT ![i] = TRUE]
    /\ UNCHANGED <<phase, effects, published, receipt, retained, bodyReady, origin,
                   active, token, inflight, wake, epoch, captured, restarted,
                   lateCleanupTried, idle, frontHeld, lateSkip>>

\* Model a same-source covered late frame, or a frame from a different file generation.
\* Only the covered frame uses this skip; the ordinary frame route remains in Admit/Publish.
LateTerminal(covered) ==
    /\ Watchdog /\ phase[2] = "running" /\ inflight = 2 /\ ~lateCleanupTried
    /\ lateCleanupTried' = TRUE
    /\ lateSkip' = (covered /\ delivered[1] /\ receipt[1] /\ captured[1] = epoch)
    /\ UNCHANGED <<phase, effects, published, receipt, retained, bodyReady, origin,
                   active, token, inflight, wake, epoch, captured, restarted, idle, delivered, frontHeld>>

Next == (\E i \in Ids : Start(i) \/ NativeTerminal(i) \/ Admit(i) \/
                          Publish(i) \/ RecordReceipt(i) \/ ClearInflight(i) \/
                          End(i) \/ DropCustody(i) \/ ObserveIdle(i) \/ DeliveryThroughEnd(i)) \/
        WakeNext \/ Restart \/ LateCleanup \/ HoldFront \/
        (\E covered \in BOOLEAN : LateTerminal(covered)) \/ UNCHANGED vars

Spec == Init /\ [][Next]_vars
        /\ (\A i \in Ids : WF_vars(Start(i)) /\ WF_vars(NativeTerminal(i))
             /\ WF_vars(Admit(i)) /\ WF_vars(Publish(i))
             /\ WF_vars(RecordReceipt(i)) /\ WF_vars(ClearInflight(i))
             /\ WF_vars(End(i)) /\ WF_vars(ObserveIdle(i)) /\ WF_vars(DeliveryThroughEnd(i)))
        /\ WF_vars(WakeNext) /\ WF_vars(HoldFront)

TypeOK ==
    /\ phase \in [Ids -> {"queued", "running", "terminal", "admitted",
                          "rejected", "idle", "done"}]
    /\ effects \in [Ids -> 0..1] /\ published \in [Ids -> 0..2]
    /\ receipt \in [Ids -> BOOLEAN] /\ retained \in [Ids -> BOOLEAN]
    /\ bodyReady \in [Ids -> BOOLEAN]
    /\ origin \in [Ids -> {"imessage", "externalAPI", "discordPerson"}]
    /\ active \in 0..2 /\ token \in 0..2 /\ inflight \in 0..2
    /\ epoch \in 1..2 /\ captured \in [Ids -> 0..2]
    /\ wake \in BOOLEAN /\ restarted \in BOOLEAN
    /\ lateCleanupTried \in BOOLEAN
    /\ idle \in [Ids -> BOOLEAN] /\ delivered \in [Ids -> BOOLEAN]
    /\ frontHeld \in BOOLEAN /\ lateSkip \in BOOLEAN

ExactlyOneReply == \A i \in Ids : published[i] <= 1
NoSilentLoss == \A i \in Ids : retained[i] \/ published[i] >= 1 \/
                 (receipt[i] /\ BodyOwner = "O" /\ bodyReady[i])
NoResidueAfterEnd == \A i \in Ids : phase[i] = "done" =>
                       (token # i /\ inflight # i /\ receipt[i])
TerminalRequiresPresenter == \A i \in Ids :
                              phase[i] \in {"admitted", "done"} => Presenter
SourcePreserved == origin = Original
LiveCustody == \A i \in Ids : phase[i] \in {"running", "terminal"} =>
                (token = i /\ inflight = i /\ captured[i] = epoch)

KeepsUndelivered == \A i \in Ids : idle[i] /\ ~delivered[i] => inflight = i /\ ~receipt[i]
SuccessorProtected == lateCleanupTried /\ phase[2] = "running" => inflight = 2 /\ token = 2
LateSkipNeedsDelivery == lateSkip => delivered[1] /\ published[1] = 1 /\ receipt[1]
DeliveredFrontProgress == delivered[1] ~> (effects[2] = 1)

EachReply == \A i \in Ids : <>(published[i] = 1)
EachEnds == \A i \in Ids : <>(phase[i] = "done")
NextProgress == <>(effects[2] = 1)
EventuallyDrained == <>(phase[2] = "done" /\ token = 0 /\ inflight = 0)
=============================================================================
