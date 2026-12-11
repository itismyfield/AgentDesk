--------------------------- MODULE I7651Restart ---------------------------
EXTENDS InputOwnership, FiniteSets

(* Retain the exact owner-drive and sweep transitions from the first design leg.
   Each bound interrupted episode has a durable notice identity. The queue's
   progress is independent of Discord recovering a notice receipt. *)
VARIABLE restartNotices, boots, bodyProbe, committedAnchor, idlePartial, liveHandoff
restartState == <<boots, bodyProbe, committedAnchor, idlePartial, liveHandoff>>
restartVars == <<vars, restartNotices, restartState>>
Episodes == 1..2
WatcherProviders == {"claude", "codex", "agy"}
NoticeSources == IF Mut \in {"none", "beforeD21"} THEN {"boot"} \cup WatcherProviders ELSE {"boot"}
W35 == Mut \in {"w35Before", "w35After"}
D13 == Mut \in {"d13Before", "d13After"}
LiveReceiptSettled == liveHandoff \in {"outside", "settled", "restartCut"}

CBSweepInit == CompletionWakeInit /\ CB.op = "staleCancel" /\ CB.wake
CBSweepClear == CBCloseRow \/ CBLifecycleClears
CBSweepRecover == IF Mut = "cbNoSweep" THEN FALSE ELSE CBSweepClear \/ CBCloseBarrier
SweepReady == committedAnchor \in {"outside", "mailboxDone"}
CBSweepNext == CBLook \/ CBNativeEnds \/ CBPaste \/ CBSettle \/ CBNothingLeft
        \/ (SweepReady /\ CBSweepRecover)

RestartInit == /\ CBSweepInit /\ boots = 0
        /\ bodyProbe = (IF W35 THEN "outside" ELSE "ready")
        /\ committedAnchor = (IF W35 THEN "committed" ELSE "outside")
        /\ idlePartial = (IF W35 THEN "outside" ELSE "unseen")
        /\ liveHandoff = (IF D13 THEN "running" ELSE "outside")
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
    /\ UNCHANGED <<vars, restartState>>

Prepare(e) ==
    /\ restartNotices[e].phase = "owed"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "prepared"]
    /\ UNCHANGED <<vars, restartState>>

(* Two copies already break the rule; the bound keeps a mutant's state space finite. *)
Create(e) ==
    /\ restartNotices[e].phase = "prepared" /\ restartNotices[e].copies < 2
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "uncertain", ![e].copies = @ + 1]
    /\ UNCHANGED <<vars, restartState>>

MissBeforeCreate(e) ==
    /\ restartNotices[e].phase = "prepared" /\ restartNotices[e].mayMiss
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase = "uncertain", ![e].mayMiss = FALSE]
    /\ UNCHANGED <<vars, restartState>>

(* A decisive answer: the exact POST response or a certain non-send. It may never come. *)
Resolve(e) ==
    /\ Mut # "unknownForever"
    /\ restartNotices[e].phase = "uncertain"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF restartNotices[e].copies = 0 THEN "owed" ELSE "closed"]
    /\ UNCHANGED <<vars, restartState>>

(* B0 keeps a history miss (NotFound, Ambiguous, Unresolved) as a terminal unknown: it never
   authorizes another CREATE, so the notice may stay unseen. The mutant re-owes it instead. *)
GiveUp(e) ==
    /\ Mut # "decisive"
    /\ restartNotices[e].phase = "uncertain"
    /\ restartNotices' = [restartNotices EXCEPT ![e].phase =
         IF Mut = "notFoundRetry" THEN "owed" ELSE "unknown"]
    /\ UNCHANGED <<vars, restartState>>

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
    /\ liveHandoff' = IF LiveReceiptSettled THEN liveHandoff ELSE "restartCut"
    /\ UNCHANGED <<vars, bodyProbe, committedAnchor, idlePartial>>

(* W35 models an already committed TUI row with a matching Gone anchor after boot.
   In both versions mailbox completion precedes the guarded clear and queue wake. *)
DecideCommittedAnchor ==
    /\ boots = 1 /\ committedAnchor = "committed"
    /\ committedAnchor' = (IF Mut = "w35Before" THEN "reposted" ELSE "skipped")
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, idlePartial, liveHandoff>>

FinishCommittedMailbox ==
    /\ committedAnchor \in {"reposted", "skipped"}
    /\ committedAnchor' = "mailboxDone"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, idlePartial, liveHandoff>>

(* The idle tick encounters an unpinned Claude TUI partial without a receipt.
   The lifecycle sweep and its wake still run under their own authority. *)
IdlePartialTick ==
    /\ idlePartial = "unseen" /\ CB.native = "idle" /\ CB.phase = "open" /\ CB.row
    /\ idlePartial' = "kept"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, liveHandoff>>

(* D13: a live Claude/Codex TUI turn's RuntimeReady arrives after its terminal read. It may
   name the existing run or a new one, find the row re-owned by a successor (the stamp is
   refused), or never come because the run ended right after start. Before the cut, an owned
   stamp claims an output watcher that holds the terminal receipt and may resume past the body,
   so nothing promises it ends. After the cut the stamp only records the locator and the bridge
   settles the receipt itself; the queue moves on that receipt. *)
LiveRuntimeReady ==
    /\ liveHandoff = "running"
    /\ \E run \in {"existingRun", "newRun", "reowned"} :
         liveHandoff' = IF run = "reowned" \/ Mut # "d13Before" THEN "ready" ELSE "watcherOwned"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial>>
LiveEndsBeforeReady ==
    /\ liveHandoff = "running"
    /\ liveHandoff' = "ready"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial>>
BridgeSettlesReceipt ==
    /\ liveHandoff = "ready"
    /\ liveHandoff' = "settled"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial>>
WatcherSettlesReceipt ==
    /\ liveHandoff = "watcherOwned"
    /\ liveHandoff' = "settled"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial>>
Live == LiveRuntimeReady \/ LiveEndsBeforeReady \/ BridgeSettlesReceipt \/ WatcherSettlesReceipt

\* Queue drive and sweep leave marker and partial publication independent.
QueueStep(A) == LiveReceiptSettled /\ A /\ UNCHANGED <<restartNotices, restartState>>
Queue == IdlePartialTick \/ QueueStep(CBSweepNext)
DropInput ==
    /\ Mut = "dropInput" /\ CB.pending /\ CB.pastes = 0
    /\ observer' = [CB EXCEPT !.pending = FALSE]
    /\ UNCHANGED <<ObserverLegacy, restartNotices, restartState>>

(* One tick finds a Claude/Codex TUI backlog past grace. These actions neither
   settle the exact episode nor consume the waiting input; the sweep and owner
   drive do that. A legacy tmux wrapper turn keeps its reattach and is not modelled. *)
ProbeTick ==
    /\ bodyProbe = "ready" /\ CB.row
    /\ bodyProbe' = "stalled"
    /\ UNCHANGED <<vars, restartNotices, boots, committedAnchor, idlePartial, liveHandoff>>
NudgeExisting ==
    /\ bodyProbe = "stalled"
    /\ bodyProbe' = "nudged"
    /\ UNCHANGED <<vars, restartNotices, boots, committedAnchor, idlePartial, liveHandoff>>
NudgeUnavailable ==
    /\ bodyProbe = "stalled"
    /\ bodyProbe' = "declined"
    /\ UNCHANGED <<vars, restartNotices, boots, committedAnchor, idlePartial, liveHandoff>>
SettleProbe(allowReattach) ==
    /\ bodyProbe = "declined"
    /\ bodyProbe' = IF allowReattach THEN "reattachRequested" ELSE "kept"
    /\ UNCHANGED <<vars, restartNotices, boots, committedAnchor, idlePartial, liveHandoff>>

RestartNext(allowReattach) == Queue \/ Live \/ Reboot \/ DropInput
        \/ DecideCommittedAnchor \/ FinishCommittedMailbox
        \/ ProbeTick \/ NudgeExisting \/ NudgeUnavailable \/ SettleProbe(allowReattach)
        \/ \E e \in Episodes : RecoverNotice(e) \/ Prepare(e) \/ Create(e) \/ MissBeforeCreate(e) \/ Resolve(e)
            \/ GiveUp(e)
RestartFairness ==
    /\ WF_restartVars(QueueStep(CBLook))
    /\ WF_restartVars(QueueStep(CBNativeEnds))
    /\ WF_restartVars(QueueStep(CBPaste))
    /\ WF_restartVars(QueueStep(CBSettle))
    /\ WF_restartVars(QueueStep(SweepReady /\ CBSweepRecover))
    /\ WF_restartVars(LiveRuntimeReady \/ LiveEndsBeforeReady)
    /\ WF_restartVars(BridgeSettlesReceipt)
    /\ (W35 => WF_restartVars(Reboot))
    /\ WF_restartVars(DecideCommittedAnchor)
    /\ WF_restartVars(FinishCommittedMailbox)
    /\ \A e \in Episodes : WF_restartVars(RecoverNotice(e))
                          /\ WF_restartVars(Prepare(e))
                          /\ WF_restartVars(Create(e))
                          /\ WF_restartVars(Resolve(e) \/ GiveUp(e))

RestartBeforeD22 == RestartInit /\ [][RestartNext(TRUE)]_restartVars /\ RestartFairness
RestartSpec == RestartInit /\ [][RestartNext(FALSE)]_restartVars /\ RestartFairness
NoProbeBodyReattach == bodyProbe # "reattachRequested"
NoLiveRuntimeWatcher == liveHandoff # "watcherOwned"
LiveReceiptEventuallySettled == <>LiveReceiptSettled

(* P2-1: duplicate suppression holds in every state; delivery is claimed only when closed. *)
NoticeAtMostOnce == \A e \in Episodes :
    restartNotices[e].copies <= (IF restartNotices[e].interrupted THEN 1 ELSE 0)
ClaudeCodexNoWatcherPartial == \A e \in Episodes :
    restartNotices[e].source \in {"claude", "codex"} => ~restartNotices[e].partialPosted
ClosedNoticeWasDelivered == \A e \in Episodes :
    restartNotices[e].phase = "closed" /\ restartNotices[e].interrupted => restartNotices[e].copies = 1
NoInputLoss == CB.pending \/ CB.pastes = 1
NoCommittedAnchorRepost == committedAnchor # "reposted"
NextInputEventuallyProcessed == <>(CB.pastes = 1 /\ ~CB.pending)
IdleLegacyBodyNotPosted == idlePartial # "legacyRequest"
NoticesEventuallyClosed == <>(\A e \in Episodes : restartNotices[e].phase = "closed")
(* Every intent ends delivered or as a kept unknown; only a decisive port promises closed. *)
NoticesEventuallySettled ==
    <>(\A e \in Episodes : restartNotices[e].phase \in {"closed", "unknown"})
=============================================================================
