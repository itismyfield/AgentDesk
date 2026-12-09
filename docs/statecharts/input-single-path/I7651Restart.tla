--------------------------- MODULE I7651Restart ---------------------------
EXTENDS InputOwnership, FiniteSets

(* Retain the exact owner-drive and sweep transitions from the first design leg.
   Each bound interrupted episode has a durable notice identity. The queue's
   progress is independent of Discord recovering a notice receipt. *)
VARIABLE restartNotices, boots, bodyProbe, idlePartial
queueFrame == <<restartNotices, boots, bodyProbe, idlePartial>>
restartVars == <<vars, queueFrame>>
Episodes == 1..2

CBSweepInit == CompletionWakeInit /\ CB.op = "staleCancel" /\ CB.wake
CBSweepClear == CBCloseRow \/ CBLifecycleClears
CBSweepRecover == IF Mut = "cbNoSweep" THEN FALSE ELSE CBSweepClear \/ CBCloseBarrier
CBSweepNext == CBLook \/ CBNativeEnds \/ CBPaste \/ CBSettle \/ CBNothingLeft \/ CBSweepRecover

RestartInit == /\ CBSweepInit /\ boots = 0 /\ bodyProbe = "ready" /\ idlePartial = "unseen"
        /\ \E interrupted \in SUBSET Episodes :
             restartNotices = [e \in Episodes |-> [interrupted |-> e \in interrupted,
                 phase |-> "unseen", copies |-> 0, mayMiss |-> TRUE]]

RecoverNotice(e) ==
    /\ restartNotices[e].phase = "unseen"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF restartNotices[e].interrupted /\ Mut # "noNotice" THEN "owed" ELSE "closed"]
    /\ UNCHANGED <<vars, boots, bodyProbe, idlePartial>>

Prepare(e) ==
    /\ restartNotices[e].phase = "owed"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "prepared"]
    /\ UNCHANGED <<vars, boots, bodyProbe, idlePartial>>

(* Two copies already break the rule; the bound keeps a mutant's state space finite. *)
Create(e) ==
    /\ restartNotices[e].phase = "prepared" /\ restartNotices[e].copies < 2
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "uncertain", ![e].copies = @ + 1]
    /\ UNCHANGED <<vars, boots, bodyProbe, idlePartial>>

MissBeforeCreate(e) ==
    /\ restartNotices[e].phase = "prepared" /\ restartNotices[e].mayMiss
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "uncertain", ![e].mayMiss = FALSE]
    /\ UNCHANGED <<vars, boots, bodyProbe, idlePartial>>

(* A decisive answer: the exact POST response or a certain non-send. It may never come. *)
Resolve(e) ==
    /\ Mut # "unknownForever"
    /\ restartNotices[e].phase = "uncertain"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF restartNotices[e].copies = 0 THEN "owed" ELSE "closed"]
    /\ UNCHANGED <<vars, boots, bodyProbe, idlePartial>>

(* B0 keeps a history miss (NotFound, Ambiguous, Unresolved) as a terminal unknown: it never
   authorizes another CREATE, so the notice may stay unseen. The mutant re-owes it instead. *)
GiveUp(e) ==
    /\ Mut # "decisive"
    /\ restartNotices[e].phase = "uncertain"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF Mut = "notFoundRetry" THEN "owed" ELSE "unknown"]
    /\ UNCHANGED <<vars, boots, bodyProbe, idlePartial>>

(* The model's delivery port resolves an uncertain request before permitting
   any new create. One repeat boot may lose the prepared send permission while
   retaining its receipt or the fact that delivery is uncertain. *)
Reboot ==
    /\ boots = 0
    /\ boots' = 1
    /\ restartNotices' = [e \in Episodes |->
        IF restartNotices[e].phase = "uncertain" /\ Mut = "blindRetry"
        THEN [restartNotices[e] EXCEPT !.phase = "prepared"]
        ELSE IF restartNotices[e].phase = "prepared"
             THEN [restartNotices[e] EXCEPT !.phase = "owed"]
             ELSE restartNotices[e]]
    /\ UNCHANGED <<vars, bodyProbe, idlePartial>>

(* The idle tick encounters an unpinned Claude TUI partial without a receipt.
   The lifecycle sweep and its wake still run under their own authority. *)
IdlePartialTick ==
    /\ idlePartial = "unseen" /\ CB.native = "idle" /\ CB.phase = "open" /\ CB.row
    /\ idlePartial' = "kept"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe>>

Queue == IdlePartialTick \/ (CBSweepNext /\ UNCHANGED queueFrame)
DropInput ==
    /\ Mut = "dropInput" /\ CB.pending /\ CB.pastes = 0
    /\ observer' = [CB EXCEPT !.pending = FALSE]
    /\ UNCHANGED <<ObserverLegacy, queueFrame>>

(* One tick finds a Claude/Codex TUI backlog past grace. These actions neither
   settle the exact episode nor consume the waiting input; the sweep and owner
   drive do that. A legacy tmux wrapper turn keeps its reattach and is not modelled. *)
ProbeTick ==
    /\ bodyProbe = "ready" /\ CB.row
    /\ bodyProbe' = "stalled"
    /\ UNCHANGED <<vars, restartNotices, boots, idlePartial>>
NudgeExisting ==
    /\ bodyProbe = "stalled"
    /\ bodyProbe' = "nudged"
    /\ UNCHANGED <<vars, restartNotices, boots, idlePartial>>
NudgeUnavailable ==
    /\ bodyProbe = "stalled"
    /\ bodyProbe' = "declined"
    /\ UNCHANGED <<vars, restartNotices, boots, idlePartial>>
SettleProbe(allowReattach) ==
    /\ bodyProbe = "declined"
    /\ bodyProbe' = IF allowReattach THEN "reattachRequested" ELSE "kept"
    /\ UNCHANGED <<vars, restartNotices, boots, idlePartial>>

RestartNext(allowReattach) == Queue \/ Reboot \/ DropInput
        \/ ProbeTick \/ NudgeExisting \/ NudgeUnavailable \/ SettleProbe(allowReattach)
        \/ \E e \in Episodes : RecoverNotice(e) \/ Prepare(e) \/ Create(e) \/ MissBeforeCreate(e) \/ Resolve(e)
            \/ GiveUp(e)
RestartFairness ==
    /\ WF_restartVars(CBLook /\ UNCHANGED queueFrame)
    /\ WF_restartVars(CBNativeEnds /\ UNCHANGED queueFrame)
    /\ WF_restartVars(CBPaste /\ UNCHANGED queueFrame)
    /\ WF_restartVars(CBSettle /\ UNCHANGED queueFrame)
    /\ WF_restartVars(CBSweepRecover /\ UNCHANGED queueFrame)
    /\ \A e \in Episodes : WF_restartVars(RecoverNotice(e))
                          /\ WF_restartVars(Prepare(e))
                          /\ WF_restartVars(Create(e))
                          /\ WF_restartVars(Resolve(e) \/ GiveUp(e))

RestartBeforeD22 == RestartInit /\ [][RestartNext(TRUE)]_restartVars /\ RestartFairness
RestartSpec == RestartInit /\ [][RestartNext(FALSE)]_restartVars /\ RestartFairness
NoProbeBodyReattach == bodyProbe # "reattachRequested"

(* P2-1: duplicate suppression holds in every state; delivery is claimed only when closed. *)
NoticeAtMostOnce == \A e \in Episodes :
    restartNotices[e].copies <= (IF restartNotices[e].interrupted THEN 1 ELSE 0)
ClosedNoticeWasDelivered == \A e \in Episodes :
    restartNotices[e].phase = "closed" /\ restartNotices[e].interrupted => restartNotices[e].copies = 1
NoInputLoss == CB.pending \/ CB.pastes = 1
NextInputEventuallyProcessed == <>(CB.pastes = 1 /\ ~CB.pending)
IdleLegacyBodyNotPosted == idlePartial # "legacyRequest"
NoticesEventuallyClosed == <>(\A e \in Episodes : restartNotices[e].phase = "closed")
(* Every intent ends delivered or as a kept unknown; only a decisive port promises closed. *)
NoticesEventuallySettled ==
    <>(\A e \in Episodes : restartNotices[e].phase \in {"closed", "unknown"})
=============================================================================
