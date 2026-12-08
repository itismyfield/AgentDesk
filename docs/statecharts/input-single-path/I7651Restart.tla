--------------------------- MODULE I7651Restart ---------------------------
EXTENDS InputOwnership, FiniteSets

(* Retain the exact owner-drive and sweep transitions from the first design leg.
   Each bound interrupted episode has a durable notice identity. The queue's
   progress is independent of Discord recovering a notice receipt. *)
VARIABLE restartNotices, boots, bodyProbe
restartVars == <<vars, restartNotices, boots, bodyProbe>>
Episodes == 1..2
WatcherProviders == {"claude", "codex", "agy"}
NoticeSources == IF Mut \in {"none", "beforeD21"} THEN {"boot"} \cup WatcherProviders ELSE {"boot"}

CBSweepInit == CompletionWakeInit /\ CB.op = "staleCancel" /\ CB.wake
CBSweepClear == CBCloseRow \/ CBLifecycleClears
CBSweepRecover == IF Mut = "cbNoSweep" THEN FALSE ELSE CBSweepClear \/ CBCloseBarrier
CBSweepNext == CBLook \/ CBNativeEnds \/ CBPaste \/ CBSettle \/ CBNothingLeft \/ CBSweepRecover

RestartInit == /\ CBSweepInit /\ boots = 0 /\ bodyProbe = "ready"
        /\ \E interrupted \in SUBSET Episodes, source \in NoticeSources :
             restartNotices = [e \in Episodes |-> [interrupted |-> e \in interrupted,
                 source |-> source, phase |-> "unseen", copies |-> 0, mayMiss |-> TRUE,
                 partialPosted |-> FALSE]]

RecoverNotice(e) ==
    /\ restartNotices[e].phase = "unseen"
    /\ LET notice == restartNotices[e]
       IN IF notice.interrupted /\ notice.source \in WatcherProviders
          THEN \E result \in {"acked", "unknownLanded", "unknownMissed"} :
              LET landed == result # "unknownMissed"
              IN restartNotices' = [restartNotices EXCEPT
                  ![e].phase = IF result = "acked" THEN "closed" ELSE "unknown",
                  ![e].copies = IF landed THEN 1 ELSE 0,
                  ![e].partialPosted = landed /\ (notice.source = "agy" \/ Mut = "beforeD21")]
          ELSE restartNotices' = [restartNotices EXCEPT ![e].phase =
              IF notice.interrupted /\ Mut # "noNotice" THEN "owed" ELSE "closed"]
    /\ UNCHANGED <<vars, boots, bodyProbe>>

Prepare(e) ==
    /\ restartNotices[e].phase = "owed"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "prepared"]
    /\ UNCHANGED <<vars, boots, bodyProbe>>

(* Two copies already break the rule; the bound keeps a mutant's state space finite. *)
Create(e) ==
    /\ restartNotices[e].phase = "prepared" /\ restartNotices[e].copies < 2
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "uncertain", ![e].copies = @ + 1]
    /\ UNCHANGED <<vars, boots, bodyProbe>>

MissBeforeCreate(e) ==
    /\ restartNotices[e].phase = "prepared" /\ restartNotices[e].mayMiss
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "uncertain", ![e].mayMiss = FALSE]
    /\ UNCHANGED <<vars, boots, bodyProbe>>

(* A decisive answer: the exact POST response or a certain non-send. It may never come. *)
Resolve(e) ==
    /\ Mut # "unknownForever"
    /\ restartNotices[e].phase = "uncertain"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF restartNotices[e].copies = 0 THEN "owed" ELSE "closed"]
    /\ UNCHANGED <<vars, boots, bodyProbe>>

(* B0 keeps a history miss (NotFound, Ambiguous, Unresolved) as a terminal unknown: it never
   authorizes another CREATE, so the notice may stay unseen. The mutant re-owes it instead. *)
GiveUp(e) ==
    /\ Mut # "decisive"
    /\ restartNotices[e].phase = "uncertain"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF Mut = "notFoundRetry" THEN "owed" ELSE "unknown"]
    /\ UNCHANGED <<vars, boots, bodyProbe>>

(* The model's delivery port resolves an uncertain request before permitting
   any new create. One repeat boot may lose the prepared send permission while
   retaining its receipt or the fact that delivery is uncertain. The old PATCH
   keeps its marker/partial outcome, and the durable waiting input stays put. *)
Reboot ==
    /\ boots = 0
    /\ boots' = 1
    /\ restartNotices' = [e \in Episodes |->
        IF restartNotices[e].phase = "uncertain" /\ Mut = "blindRetry"
        THEN [restartNotices[e] EXCEPT !.phase = "prepared"]
        ELSE IF restartNotices[e].phase = "prepared"
             THEN [restartNotices[e] EXCEPT !.phase = "owed"]
             ELSE restartNotices[e]]
    /\ UNCHANGED <<vars, bodyProbe>>

\* Queue drive and sweep leave marker and partial publication independent.
Queue == CBSweepNext /\ UNCHANGED <<restartNotices, boots, bodyProbe>>
DropInput ==
    /\ Mut = "dropInput" /\ CB.pending /\ CB.pastes = 0
    /\ observer' = [CB EXCEPT !.pending = FALSE]
    /\ UNCHANGED <<ObserverLegacy, restartNotices, boots, bodyProbe>>

(* One tick finds a Claude/Codex TUI backlog past grace. These actions neither
   settle the exact episode nor consume the waiting input; the sweep and owner
   drive do that. A legacy tmux wrapper turn keeps its reattach and is not modelled. *)
ProbeTick ==
    /\ bodyProbe = "ready" /\ CB.row
    /\ bodyProbe' = "stalled"
    /\ UNCHANGED <<vars, restartNotices, boots>>
NudgeExisting ==
    /\ bodyProbe = "stalled"
    /\ bodyProbe' = "nudged"
    /\ UNCHANGED <<vars, restartNotices, boots>>
NudgeUnavailable ==
    /\ bodyProbe = "stalled"
    /\ bodyProbe' = "declined"
    /\ UNCHANGED <<vars, restartNotices, boots>>
SettleProbe(allowReattach) ==
    /\ bodyProbe = "declined"
    /\ bodyProbe' = IF allowReattach THEN "reattachRequested" ELSE "kept"
    /\ UNCHANGED <<vars, restartNotices, boots>>

RestartNext(allowReattach) == Queue \/ Reboot \/ DropInput
        \/ ProbeTick \/ NudgeExisting \/ NudgeUnavailable \/ SettleProbe(allowReattach)
        \/ \E e \in Episodes : RecoverNotice(e) \/ Prepare(e) \/ Create(e) \/ MissBeforeCreate(e) \/ Resolve(e)
            \/ GiveUp(e)
RestartFairness ==
    /\ WF_restartVars(CBLook /\ UNCHANGED <<restartNotices, boots, bodyProbe>>)
    /\ WF_restartVars(CBNativeEnds /\ UNCHANGED <<restartNotices, boots, bodyProbe>>)
    /\ WF_restartVars(CBPaste /\ UNCHANGED <<restartNotices, boots, bodyProbe>>)
    /\ WF_restartVars(CBSettle /\ UNCHANGED <<restartNotices, boots, bodyProbe>>)
    /\ WF_restartVars(CBSweepRecover /\ UNCHANGED <<restartNotices, boots, bodyProbe>>)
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
ClaudeCodexNoWatcherPartial == \A e \in Episodes :
    restartNotices[e].source \in {"claude", "codex"} => ~restartNotices[e].partialPosted
ClosedNoticeWasDelivered == \A e \in Episodes :
    restartNotices[e].phase = "closed" /\ restartNotices[e].interrupted => restartNotices[e].copies = 1
NoInputLoss == CB.pending \/ CB.pastes = 1
NextInputEventuallyProcessed == <>(CB.pastes = 1 /\ ~CB.pending)
NoticesEventuallyClosed == <>(\A e \in Episodes : restartNotices[e].phase = "closed")
(* Every intent ends delivered or as a kept unknown; only a decisive port promises closed. *)
NoticesEventuallySettled ==
    <>(\A e \in Episodes : restartNotices[e].phase \in {"closed", "unknown"})
=============================================================================
