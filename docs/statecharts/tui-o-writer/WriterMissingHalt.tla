--------------------------- MODULE WriterMissingHalt ---------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS HoldMissing, ObserveResume, Case, RetireMarkerLoss
VARIABLES phase, claim, ready, boots, evidence, consumed, sourcePresent,
          presence, nonce, binding, otherPaneLive, changed, retired,
          metadataReadable, ioSeen, orphan, cycle
legacy == <<phase, claim, ready, boots, evidence, consumed, sourcePresent,
          presence, nonce, binding, otherPaneLive, changed, retired,metadataReadable,ioSeen,orphan>>
vars == <<legacy, cycle>>

CycleInit(proof) ==
    [state |-> "initial", owner |-> TRUE, claim |-> TRUE, actors |-> 1,
     cause |-> "none", retries |-> 0, tried |-> {}, checked |-> FALSE, fresh |-> FALSE,
     freshProof |-> proof,
     bound |-> FALSE, cursorRetired |-> FALSE, post |-> "pending", sends |-> 0, notices |-> 0,
     slot |-> FALSE, effect |-> "idle"]

Init == /\ \E proof \in (CASE Case = "cycle-progress" -> {TRUE}
                                 [] Case = "cycle" -> BOOLEAN
                                 [] OTHER -> {FALSE}): cycle = CycleInit(proof)
        /\ phase = "booting" /\ claim = TRUE /\ ready = FALSE /\ boots = 1
        /\ evidence = 0 /\ consumed = 0
        /\ sourcePresent \in (IF Case = "dormant" THEN BOOLEAN ELSE {FALSE})
        /\ presence \in (CASE Case = "orphan" -> {"unknown"}
                             [] Case = "dormant" -> {"absent", "present", "unknown"}
                             [] OTHER -> {"unknown", "present"})
        /\ nonce = 0
        /\ binding \in (IF Case = "dormant" THEN {"none", "pending", "bound", "unreadable"} ELSE {0})
        /\ otherPaneLive = FALSE /\ changed = FALSE /\ retired = FALSE
        /\ metadataReadable \in (IF Case = "dormant" THEN BOOLEAN ELSE {TRUE}) /\ ioSeen = FALSE
        /\ orphan = IF Case = "orphan" THEN "bound" ELSE "none"
Halt == /\ phase = "booting" /\ ~sourcePresent /\ phase' = "halted"
        /\ ready' = FALSE
        /\ UNCHANGED <<claim,boots,evidence,consumed,sourcePresent,presence,
                        nonce,binding,otherPaneLive,changed,retired,metadataReadable,ioSeen,orphan>>
Run == /\ phase = "booting" /\ sourcePresent /\ phase' = "running"
       /\ ready' = TRUE /\ consumed' = evidence
       /\ UNCHANGED <<claim,boots,evidence,sourcePresent,presence,
                       nonce,binding,otherPaneLive,changed,retired,metadataReadable,ioSeen,orphan>>
Hold == /\ phase = "halted" /\ HoldMissing /\ phase' = "held"
        /\ UNCHANGED <<claim,ready,boots,evidence,consumed,sourcePresent,presence,
                        nonce,binding,otherPaneLive,changed,retired,metadataReadable,ioSeen,orphan>>
End == /\ phase = "halted" /\ ~HoldMissing
       /\ phase' = "ended" /\ claim' = FALSE
       /\ UNCHANGED <<ready,boots,evidence,consumed,sourcePresent,presence,
                       nonce,binding,otherPaneLive,changed,retired,metadataReadable,ioSeen,orphan>>
Boot == /\ phase = "ended" /\ ~claim /\ ~retired /\ boots < 3
        /\ phase' = "booting" /\ claim' = TRUE /\ boots' = boots + 1
        /\ consumed' = evidence
        /\ UNCHANGED <<ready,evidence,sourcePresent,presence,nonce,binding,
                        otherPaneLive,changed,retired,metadataReadable,ioSeen,orphan>>
Wake == /\ phase = "held" /\ ObserveResume /\ evidence > consumed /\ ~retired
        /\ metadataReadable
        /\ phase' = "booting" /\ boots' = boots + 1 /\ consumed' = evidence
        /\ UNCHANGED <<claim,ready,evidence,sourcePresent,presence,nonce,binding,
                        otherPaneLive,changed,retired,metadataReadable,ioSeen,orphan>>
NewEvidence == /\ ~changed /\ Case \notin {"stable", "orphan"} /\ ~retired
               /\ (Case # "early" \/ phase \in {"booting", "halted"})
               /\ evidence' = evidence + 1 /\ changed' = TRUE
               /\ sourcePresent' = (Case = "source" \/ Case = "early")
               /\ presence' = IF Case \in {"presence", "metadata"} THEN "absent" ELSE presence
               /\ nonce' = IF Case = "nonce" THEN 1 ELSE nonce
               /\ binding' = IF Case = "binding" THEN 1 ELSE binding
               /\ UNCHANGED <<phase,claim,ready,boots,consumed,otherPaneLive,retired,metadataReadable,ioSeen,orphan>>
OtherPane == /\ ~otherPaneLive /\ otherPaneLive' = TRUE
             /\ UNCHANGED <<phase,claim,ready,boots,evidence,consumed,sourcePresent,
                             presence,nonce,binding,changed,retired,metadataReadable,ioSeen,orphan>>
Retire == /\ ~retired /\ phase = "held" /\ Case # "orphan" /\ retired' = TRUE
          /\ phase' = "ended" /\ claim' = FALSE
          /\ UNCHANGED <<ready,boots,evidence,consumed,sourcePresent,presence,
                          nonce,binding,otherPaneLive,changed,metadataReadable,ioSeen,orphan>>
ReadFailure == /\ Case = "metadata" /\ ~ioSeen /\ phase = "held" /\ evidence > consumed
               /\ metadataReadable' = FALSE /\ ioSeen' = TRUE
               /\ UNCHANGED <<phase,claim,ready,boots,evidence,consumed,sourcePresent,
                               presence,nonce,binding,otherPaneLive,changed,retired,orphan>>
ReadRecovery == /\ ~metadataReadable /\ metadataReadable' = TRUE
                /\ UNCHANGED <<phase,claim,ready,boots,evidence,consumed,sourcePresent,
                                presence,nonce,binding,otherPaneLive,changed,retired,ioSeen,orphan>>
RetireOrphan == /\ Case = "orphan" /\ RetireMarkerLoss
                /\ phase = "held" /\ orphan = "bound" /\ orphan' = "retired"
                /\ UNCHANGED <<phase,claim,ready,boots,evidence,consumed,sourcePresent,
                                presence,nonce,binding,otherPaneLive,changed,retired,metadataReadable,ioSeen>>
PresenceRecovery == /\ orphan = "retired" /\ orphan' = "absent"
                    /\ presence' = "absent" /\ evidence' = evidence + 1
                    /\ UNCHANGED <<phase,claim,ready,boots,consumed,sourcePresent,
                                    nonce,binding,otherPaneLive,changed,retired,metadataReadable,ioSeen>>
NormalInput == /\ orphan = "absent" /\ orphan' = "launched"
               /\ nonce' = 1 /\ evidence' = evidence + 1
               /\ UNCHANGED <<phase,claim,ready,boots,consumed,sourcePresent,
                               presence,binding,otherPaneLive,changed,retired,metadataReadable,ioSeen>>
AttachNewSource == /\ orphan = "launched" /\ orphan' = "source"
                   /\ sourcePresent' = TRUE /\ presence' = "present" /\ evidence' = evidence + 1
                   /\ UNCHANGED <<phase,claim,ready,boots,consumed,nonce,binding,
                                   otherPaneLive,changed,retired,metadataReadable,ioSeen>>
Rest == UNCHANGED vars
Next == /\ UNCHANGED cycle
        /\ (RetireOrphan \/ PresenceRecovery \/ NormalInput \/ AttachNewSource
            \/ ReadFailure \/ ReadRecovery \/ Rest \/ Halt \/ Run \/ Hold
            \/ End \/ Boot \/ Wake \/ NewEvidence \/ OtherPane \/ Retire)
Spec == Init /\ [][Next]_vars /\ WF_vars(Halt /\ UNCHANGED cycle) /\ WF_vars(Run /\ UNCHANGED cycle)
        /\ WF_vars(Hold /\ UNCHANGED cycle) /\ WF_vars(End /\ UNCHANGED cycle) /\ WF_vars(Boot /\ UNCHANGED cycle) /\ WF_vars(Wake /\ UNCHANGED cycle)
        /\ WF_vars(ReadRecovery /\ UNCHANGED cycle) /\ WF_vars(RetireOrphan /\ UNCHANGED cycle) /\ WF_vars(PresenceRecovery /\ UNCHANGED cycle)
        /\ WF_vars(NormalInput /\ UNCHANGED cycle) /\ WF_vars(AttachNewSource /\ UNCHANGED cycle)
NoUnchangedReboot == boots <= evidence + 1
HeldOwnsClaim == phase = "held" => (claim /\ ~ready)
HaltVisible == phase \in {"held", "halted"} => ~ready
RetiredCannotBoot == retired => phase = "ended"
EvidenceResumes == (evidence > consumed /\ ~retired) ~> (consumed = evidence \/ retired)
OrphanRecovers == Case = "orphan" => <>(orphan = "source" /\ phase = "running")

\* Single-channel joined actor, with the launch authorization separate from POST.
Announce(c) == IF c.slot THEN c ELSE [c EXCEPT !.slot = TRUE, !.notices = @ + 1]

CycleHalt ==
    /\ cycle.state \in {"initial", "booting", "ready"}
    /\ \E cause \in (CASE Case = "cycle-progress" -> {"missing"}
                       [] Case = "cycle-before" -> {"missing", "io"}
                       [] OTHER -> {"missing", "io", "unknown", "tail"}):
        /\ cycle.state = "initial" \/ Case # "cycle-progress"
        /\ cause # "unknown" \/ cycle.post # "posted"
        /\ LET stopped == [cycle EXCEPT !.state = "halted", !.actors = 0,
                      !.cause = cause, !.checked = FALSE,
                      !.post = IF cause = "unknown" THEN "unknown" ELSE @,
                      !.effect = "idle"]
           IN cycle' = IF cause = "missing" THEN stopped ELSE Announce(stopped)

ReasonTried == cycle.cause \in cycle.tried

CheckLedger ==
    /\ cycle.state = "halted"
    /\ LET safe == cycle.post # "unknown"
           restartable == cycle.cause \in {"missing", "io"}
           isolates == ~safe \/ ReasonTried \/ ~restartable
           checked == [cycle EXCEPT
                 !.state = IF isolates THEN "isolated" ELSE "waiting",
                 !.checked = safe /\ restartable, !.effect = "idle"]
       IN cycle' = IF isolates /\ restartable THEN Announce(checked) ELSE checked

FreshStart ==
    /\ cycle.state \in {"waiting", "isolated"}
    /\ cycle.checked /\ cycle.freshProof /\ cycle.owner /\ cycle.claim /\ ~cycle.fresh
    /\ cycle' = [cycle EXCEPT !.fresh = TRUE, !.effect = "start"]

ConfirmEvidence ==
    /\ cycle.state = "waiting" /\ ~ReasonTried
    /\ cycle.cause \in {"missing", "io"}
    /\ (cycle.cause = "io" \/ cycle.fresh \/ Case # "cycle-progress")
    /\ cycle' = [cycle EXCEPT !.state = "evidence", !.bound = TRUE, !.effect = "idle"]

ReplayLedger ==
    /\ cycle.state = "evidence" /\ cycle.post # "unknown"
    /\ cycle' = [cycle EXCEPT !.state = "replayed", !.effect = "idle"]

RetireMissingCursor ==
    /\ cycle.state = "replayed" /\ cycle.claim /\ cycle.owner
    /\ cycle.cause = "missing" /\ cycle.checked /\ cycle.fresh /\ cycle.bound
    /\ cycle.post # "unknown" /\ ~cycle.cursorRetired
    /\ cycle' = [cycle EXCEPT !.cursorRetired = TRUE, !.effect = "retire"]

RestartClaimed ==
    /\ cycle.state = "replayed" /\ cycle.claim /\ cycle.owner
    /\ ((cycle.cause = "missing" /\ cycle.fresh) => cycle.cursorRetired)
    /\ ~ReasonTried /\ cycle.actors = 0
    /\ cycle' = [cycle EXCEPT !.state = "booting", !.actors = 1, !.retries = @ + 1,
                 !.tried = @ \union {cycle.cause}, !.effect = "idle"]

RestoreReady ==
    /\ cycle.state = "booting" /\ cycle.cause # "tail"
    /\ cycle.bound \/ (Case = "dormant" /\ cycle.cursorRetired)
    /\ cycle' = [cycle EXCEPT !.state = "ready", !.effect = "idle", !.notices = 0,
                 !.slot = (Case = "cycle-before" /\ @)]

PublishOnce ==
    /\ cycle.state = "ready" /\ cycle.owner /\ cycle.claim /\ cycle.actors = 1
    /\ cycle.post = "pending"
    /\ cycle' = [cycle EXCEPT !.post = "posted", !.sends = @ + 1, !.effect = "publish"]

LoseOwnership ==
    /\ Case # "cycle-progress" /\ cycle.owner
    /\ cycle' = [cycle EXCEPT !.owner = FALSE, !.effect = "idle"]

StopHost ==
    /\ Case # "cycle-progress" /\ cycle.claim
    /\ cycle' = [cycle EXCEPT !.state = "released", !.owner = FALSE,
                 !.claim = FALSE, !.actors = 0, !.effect = "idle"]

CycleStep ==
    /\ UNCHANGED legacy
    /\ (CycleHalt \/ CheckLedger \/ FreshStart \/ ConfirmEvidence \/ ReplayLedger
        \/ RetireMissingCursor \/ RestartClaimed \/ RestoreReady \/ PublishOnce \/ LoseOwnership \/ StopHost \/ UNCHANGED cycle)

CycleSpec == Init /\ [][CycleStep]_vars
    /\ WF_vars(CycleHalt /\ UNCHANGED legacy) /\ WF_vars(CheckLedger /\ UNCHANGED legacy) /\ WF_vars(FreshStart /\ UNCHANGED legacy)
    /\ WF_vars(ConfirmEvidence /\ UNCHANGED legacy) /\ WF_vars(ReplayLedger /\ UNCHANGED legacy)
    /\ WF_vars(RetireMissingCursor /\ UNCHANGED legacy) /\ WF_vars(RestartClaimed /\ UNCHANGED legacy)
    /\ WF_vars(RestoreReady /\ UNCHANGED legacy) /\ WF_vars(PublishOnce /\ UNCHANGED legacy)

SingleWriter ==
    /\ cycle.actors \in 0..1
    /\ cycle.actors = 1 => cycle.claim
    /\ cycle.state \in {"halted", "waiting", "isolated", "released"} => cycle.actors = 0
OneRestart ==
    /\ cycle.tried \subseteq {"missing", "io"}
    /\ cycle.retries = Cardinality(cycle.tried)
    /\ (cycle.state = "isolated" /\ cycle.cause \in {"missing", "io"} /\ cycle.post # "unknown")
       => ReasonTried
IsolationAnnounced ==
    /\ cycle.notices <= 1
    /\ cycle.state = "isolated" => cycle.notices = 1
FreshNeedsProof == cycle.fresh => cycle.freshProof
NoUnknownResend == cycle.sends <= 1 /\ (cycle.post = "unknown" => cycle.sends = 0)
OwnerOnlyEffects == cycle.effect \in {"start", "retire", "publish"} => cycle.owner /\ cycle.claim
MissingCursorNeedsSuccessor ==
    cycle.cursorRetired => (cycle.bound /\ cycle.fresh)
DurableFreshResume ==
    (cycle.state \in {"booting", "ready"} /\ cycle.cause = "missing" /\ cycle.fresh)
    => cycle.cursorRetired
NoUnreadTailPost == cycle.cause = "tail" => cycle.effect # "publish"
FreshDelivers == <>(cycle.fresh /\ cycle.sends = 1)

DormantHalt ==
    /\ cycle.state = "initial" /\ CycleHalt /\ cycle'.cause # "io"

DormantFacts ==
    /\ metadataReadable /\ ~sourcePresent /\ presence = "absent" /\ binding = "none"

RetireDormantCursor ==
    /\ cycle.state = "waiting" /\ cycle.claim /\ cycle.owner
    /\ cycle.checked /\ cycle.cause = "missing" /\ cycle.post # "unknown"
    /\ DormantFacts
    /\ cycle' = [cycle EXCEPT !.state = "replayed", !.cursorRetired = TRUE, !.effect = "retire"]

PublishMissing ==
    /\ cycle.state = "waiting" /\ cycle.cause = "missing"
    /\ cycle.checked /\ cycle.claim /\ cycle.owner /\ ~cycle.freshProof
    /\ metadataReadable /\ ~sourcePresent
    /\ (binding = "pending" \/ (binding = "none" /\ presence # "absent"))
    /\ cycle' = [cycle EXCEPT !.freshProof = TRUE]

DormantStep ==
    /\ UNCHANGED legacy
    /\ (DormantHalt \/ CheckLedger \/ PublishMissing \/ FreshStart
        \/ RetireDormantCursor \/ RestartClaimed \/ (cycle.owner /\ RestoreReady)
        \/ LoseOwnership \/ StopHost \/ UNCHANGED cycle)

DormantRaceSpec == Init /\ [][DormantStep]_vars

DormantSpec == Init /\ [][DormantStep /\ UNCHANGED cycle.owner]_vars
    /\ WF_vars(DormantHalt /\ UNCHANGED legacy) /\ WF_vars(CheckLedger /\ UNCHANGED legacy)
    /\ WF_vars(RetireDormantCursor /\ UNCHANGED legacy)
    /\ WF_vars(RestartClaimed /\ UNCHANGED legacy) /\ WF_vars(RestoreReady /\ UNCHANGED legacy)

DormantAdmissionSafe == DormantFacts => (~cycle.freshProof /\ ~cycle.fresh)

DormantRetirementSafe ==
    cycle.cursorRetired => (metadataReadable /\ ~sourcePresent /\ presence = "absent"
        /\ binding = "none" /\ cycle.cause = "missing" /\ cycle.post # "unknown"
        /\ cycle.checked /\ ~cycle.fresh /\ ~cycle.bound)

DormantResumes ==
    (cycle.state = "halted" /\ cycle.cause = "missing" /\ DormantFacts)
    ~> (cycle.state = "ready" /\ cycle.cursorRetired /\ cycle.claim /\ cycle.sends = 0)

=============================================================================
