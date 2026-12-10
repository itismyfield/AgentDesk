--------------------------- MODULE I7651Restart ---------------------------
EXTENDS InputOwnership, FiniteSets

(* Retain the exact owner-drive and sweep transitions from the first design leg.
   Each bound interrupted episode has a durable notice identity. The queue's
   progress is independent of Discord recovering a notice receipt. *)
VARIABLE restartNotices, boots, owner
restartVars == <<vars, restartNotices, boots, owner>>
Episodes == 1..2

CBSweepInit == CompletionWakeInit /\ CB.op = "staleCancel" /\ CB.wake
CBSweepClear == CBCloseRow \/ CBLifecycleClears
CBSweepRecover == IF Mut = "cbNoSweep" THEN FALSE ELSE CBSweepClear \/ CBCloseBarrier
CBSweepNext == CBLook \/ CBNativeEnds \/ CBPaste \/ CBSettle \/ CBNothingLeft \/ CBSweepRecover

RestartInit == /\ CBSweepInit /\ boots = 0 /\ owner = "session"
        /\ \E interrupted \in SUBSET Episodes :
             restartNotices = [e \in Episodes |-> [interrupted |-> e \in interrupted,
                 phase |-> "unseen", copies |-> 0, mayMiss |-> TRUE]]

RecoverNotice(e) ==
    /\ restartNotices[e].phase = "unseen"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF restartNotices[e].interrupted /\ Mut # "noNotice" THEN "owed" ELSE "closed"]
    /\ UNCHANGED <<vars, boots, owner>>

Prepare(e) ==
    /\ restartNotices[e].phase = "owed"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "prepared"]
    /\ UNCHANGED <<vars, boots, owner>>

(* Two copies already break the rule; the bound keeps a mutant's state space finite. *)
Create(e) ==
    /\ restartNotices[e].phase = "prepared" /\ restartNotices[e].copies < 2
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "uncertain", ![e].copies = @ + 1]
    /\ UNCHANGED <<vars, boots, owner>>

MissBeforeCreate(e) ==
    /\ restartNotices[e].phase = "prepared" /\ restartNotices[e].mayMiss
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "uncertain", ![e].mayMiss = FALSE]
    /\ UNCHANGED <<vars, boots, owner>>

(* A decisive answer: the exact POST response or a certain non-send. It may never come. *)
Resolve(e) ==
    /\ Mut # "unknownForever"
    /\ restartNotices[e].phase = "uncertain"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF restartNotices[e].copies = 0 THEN "owed" ELSE "closed"]
    /\ UNCHANGED <<vars, boots, owner>>

(* B0 keeps a history miss (NotFound, Ambiguous, Unresolved) as a terminal unknown: it never
   authorizes another CREATE, so the notice may stay unseen. The mutant re-owes it instead. *)
GiveUp(e) ==
    /\ Mut # "decisive"
    /\ restartNotices[e].phase = "uncertain"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF Mut = "notFoundRetry" THEN "owed" ELSE "unknown"]
    /\ UNCHANGED <<vars, boots, owner>>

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
    /\ UNCHANGED <<vars, owner>>

Queue == CBSweepNext /\ UNCHANGED <<restartNotices, boots, owner>>
DropInput ==
    /\ Mut = "dropInput" /\ CB.pending /\ CB.pastes = 0
    /\ observer' = [CB EXCEPT !.pending = FALSE]
    /\ UNCHANGED <<ObserverLegacy, restartNotices, boots, owner>>

(* #7651 D6: the watchdog (watcher_respawn.rs:652 -> health.rs:747) or manual reattach
   (relay_recovery_reattach_apply.rs:32) of the interrupted original's SessionBoundRelay row.
   The attempt may fail and leaves the row's owner and execution identity unchanged. Mutant
   "reattachReclaim" is the deleted pre-reattach downgrade (watcher_respawn.rs:649-665 and
   orphan_relay_reclaim.rs:263-312 before D6): the row turns ownerless before the attempt. *)
Reattach ==
    /\ owner = "session"
    /\ owner' = IF Mut = "reattachReclaim" THEN "ownerless" ELSE "tried"
    /\ UNCHANGED <<vars, restartNotices, boots>>
(* The idle legacy relay posts an ownerless original and consumes the waiting front unpasted. *)
LegacyPost ==
    /\ owner = "ownerless" /\ CB.pending /\ CB.pastes = 0
    /\ observer' = [CB EXCEPT !.pending = FALSE]
    /\ owner' = "posted"
    /\ UNCHANGED <<ObserverLegacy, restartNotices, boots>>

RestartNext == Queue \/ Reboot \/ DropInput \/ Reattach \/ LegacyPost
        \/ \E e \in Episodes : RecoverNotice(e) \/ Prepare(e) \/ Create(e) \/ MissBeforeCreate(e) \/ Resolve(e)
            \/ GiveUp(e)
RestartSpec == RestartInit /\ [][RestartNext]_restartVars
    /\ WF_restartVars(CBLook /\ UNCHANGED <<restartNotices, boots, owner>>)
    /\ WF_restartVars(CBNativeEnds /\ UNCHANGED <<restartNotices, boots, owner>>)
    /\ WF_restartVars(CBPaste /\ UNCHANGED <<restartNotices, boots, owner>>)
    /\ WF_restartVars(CBSettle /\ UNCHANGED <<restartNotices, boots, owner>>)
    /\ WF_restartVars(CBSweepRecover /\ UNCHANGED <<restartNotices, boots, owner>>)
    /\ \A e \in Episodes : WF_restartVars(RecoverNotice(e))
                          /\ WF_restartVars(Prepare(e))
                          /\ WF_restartVars(Create(e))
                          /\ WF_restartVars(Resolve(e) \/ GiveUp(e))

(* P2-1: duplicate suppression holds in every state; delivery is claimed only when closed. *)
NoticeAtMostOnce == \A e \in Episodes :
    restartNotices[e].copies <= (IF restartNotices[e].interrupted THEN 1 ELSE 0)
ClosedNoticeWasDelivered == \A e \in Episodes :
    restartNotices[e].phase = "closed" /\ restartNotices[e].interrupted => restartNotices[e].copies = 1
NoInputLoss == CB.pending \/ CB.pastes = 1
(* A reattach attempt keeps the original with its relay owner. *)
OriginalKept == owner \in {"session", "tried"}
NextInputEventuallyProcessed == <>(CB.pastes = 1 /\ ~CB.pending)
NoticesEventuallyClosed == <>(\A e \in Episodes : restartNotices[e].phase = "closed")
(* Every intent ends delivered or as a kept unknown; only a decisive port promises closed. *)
NoticesEventuallySettled ==
    <>(\A e \in Episodes : restartNotices[e].phase \in {"closed", "unknown"})
=============================================================================
