--------------------------- MODULE I7651Restart ---------------------------
EXTENDS InputOwnership, FiniteSets

(* Retain the exact owner-drive and sweep transitions from the first design leg.
   Each bound interrupted episode has a durable notice identity. The queue's
   progress is independent of Discord recovering a notice receipt. *)
VARIABLE restartNotices, boots, bodyProbe, committedAnchor, idlePartial, owner, liveHandoff, watchdogTick
restartState == <<boots, bodyProbe, committedAnchor, idlePartial, owner, liveHandoff, watchdogTick>>
VARIABLE codexSource
restartVars == <<vars, restartNotices, restartState, codexSource>>
D16 == Mut \in {"d16Before", "d16After", "d16Failed", "d16Sibling", "d16Evict"}
Episodes == IF D16 THEN {1} ELSE 1..2
WatcherProviders == {"claude", "codex", "agy"}
NoticeSources == {"boot"} \cup (IF Mut \in {"none", "beforeD20", "beforeD21"} THEN WatcherProviders ELSE {})
                          \cup (IF Mut = "none" THEN {"neutral"} ELSE {})
D11 == Mut \in {"d11Before", "d11After"}
CodexCanLook == codexSource \in {"ready", "watcherReady"}
W35 == Mut \in {"w35Before", "w35After"}
D13 == Mut \in {"d13Before", "d13After"}
D15 == Mut \in {"beforeD15", "d15After"}
LiveReceiptSettled == liveHandoff \in {"outside", "settled", "restartCut"}

CBSweepInit == CompletionWakeInit /\ CB.op = (IF D16 THEN "finalizer" ELSE "staleCancel") /\ CB.wake
CBSweepClear == CBCloseRow \/ CBLifecycleClears
CBSweepRecover == IF Mut = "cbNoSweep" THEN FALSE ELSE CBSweepClear \/ CBCloseBarrier
SweepReady == /\ committedAnchor \in {"outside", "mailboxDone"}
              /\ \A e \in Episodes : restartNotices[e].source = "neutral" =>
                     restartNotices[e].phase \in {"closed", "unknown"}
CBSweepNext == (CodexCanLook /\ CBLook) \/ CBNativeEnds \/ CBPaste \/ CBSettle \/ CBNothingLeft
        \/ (SweepReady /\ CBSweepRecover)

RestartInit == /\ CBSweepInit /\ boots = 0 /\ owner = "session"
        /\ codexSource = (IF D11 THEN "bootPending" ELSE "ready")
        /\ bodyProbe = (IF W35 \/ D11 THEN "outside" ELSE "ready")
        /\ committedAnchor = (IF W35 THEN "committed" ELSE "outside")
        /\ idlePartial = (IF W35 \/ D11 THEN "outside" ELSE "unseen")
        /\ liveHandoff = (IF D13 THEN "running" ELSE "outside")
        /\ watchdogTick = (IF D15 THEN "ready" ELSE "outside")
        /\ \E interrupted \in (IF D11 THEN {{}} ELSE SUBSET Episodes), source \in NoticeSources :
             restartNotices = [e \in Episodes |-> [interrupted |-> e \in interrupted,
                 source |-> source, phase |-> "unseen", copies |-> 0, mayMiss |-> TRUE,
                 dispatch |-> IF D16 THEN "pending" ELSE "outside",
                 request |-> "new", proof |-> "none", bot |-> "sibling", report |-> FALSE,
                 custody |-> "waiting", prior |-> "outside",
                 partialPosted |-> FALSE, postReserved |-> FALSE]]

RecoverNotice(e) ==
    /\ restartNotices[e].phase = "unseen"
    /\ restartNotices[e].source # "neutral"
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

NeutralBegin(e) ==
    /\ restartNotices[e].source = "neutral" /\ restartNotices[e].phase = "unseen"
    /\ \E card \in BOOLEAN :
         restartNotices' = [restartNotices EXCEPT ![e].phase =
             IF ~restartNotices[e].interrupted THEN "closed" ELSE IF card THEN "edit" ELSE "noCard"]
    /\ UNCHANGED <<vars, restartState>>

NeutralEdit(e) ==
    /\ restartNotices[e].phase = "edit"
    /\ \E result \in {"acked", "gone", "unknownLanded", "unknownMissed"} :
         restartNotices' = [restartNotices EXCEPT
             ![e].phase = CASE result = "gone" -> "noCard"
                            [] result = "acked" -> "closed"
                            [] OTHER -> "edit",
             ![e].copies = CASE result = "gone" -> 0
                             [] result = "unknownMissed" -> @
                             [] OTHER -> 1]
    /\ UNCHANGED <<vars, restartState>>

NeutralReserve(e) ==
    /\ restartNotices[e].phase = "noCard"
    /\ restartNotices' = [restartNotices EXCEPT
           ![e].phase = IF restartNotices[e].postReserved THEN "unknown" ELSE "post",
           ![e].postReserved = TRUE]
    /\ UNCHANGED <<vars, restartState>>

NeutralPost(e) ==
    /\ restartNotices[e].phase = "post"
    /\ \E result \in {"acked", "unknownLanded", "unknownMissed"} :
         restartNotices' = [restartNotices EXCEPT
             ![e].phase = IF result = "acked" THEN "closed" ELSE "noCard",
             ![e].copies = @ + (IF result = "unknownMissed" THEN 0 ELSE 1)]
    /\ UNCHANGED <<vars, restartState>>

NeutralNotice(e) == NeutralBegin(e) \/ NeutralEdit(e) \/ NeutralReserve(e) \/ NeutralPost(e)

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
        IF restartNotices[e].phase = "reserved"
        THEN [restartNotices[e] EXCEPT !.phase = "unknown"]
        ELSE IF restartNotices[e].phase = "post"
        THEN [restartNotices[e] EXCEPT !.phase = "noCard"]
        ELSE IF restartNotices[e].phase = "uncertain" /\ Mut = "blindRetry"
        THEN [restartNotices[e] EXCEPT !.phase = "prepared"]
        ELSE IF restartNotices[e].phase = "prepared"
             THEN [restartNotices[e] EXCEPT !.phase = "owed"]
             ELSE restartNotices[e]]
    /\ liveHandoff' = IF LiveReceiptSettled THEN liveHandoff ELSE "restartCut"
    /\ UNCHANGED <<vars, bodyProbe, committedAnchor, idlePartial, owner, watchdogTick>>

(* W35 models an already committed TUI row with a matching Gone anchor after boot.
   In both versions mailbox completion precedes the guarded clear and queue wake. *)
DecideCommittedAnchor ==
    /\ boots = 1 /\ committedAnchor = "committed"
    /\ committedAnchor' = (IF Mut = "w35Before" THEN "reposted" ELSE "skipped")
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, idlePartial, owner, liveHandoff, watchdogTick>>

FinishCommittedMailbox ==
    /\ committedAnchor \in {"reposted", "skipped"}
    /\ committedAnchor' = "mailboxDone"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, idlePartial, owner, liveHandoff, watchdogTick>>

IdleCaptured == CB.native = "idle" /\ CB.phase = "open" /\ CB.row

IdlePartialTick ==
    /\ IdleCaptured /\ idlePartial = "unseen"
    /\ \E provider \in {"claude", "codex"} :
        idlePartial' = IF provider = "codex" /\ Mut = "beforeD20" THEN "legacyRequest" ELSE "kept"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, owner, liveHandoff, watchdogTick>>

ConfirmIdleReceipt ==
    /\ IdleCaptured /\ idlePartial \in {"unseen", "kept"}
    /\ idlePartial' = "confirmed"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, owner, liveHandoff, watchdogTick>>

SettleIdleReceipt ==
    /\ IdleCaptured /\ idlePartial = "confirmed" /\ CBCloseRow
    /\ idlePartial' = "settled"
    /\ UNCHANGED <<restartNotices, boots, bodyProbe, committedAnchor, owner, liveHandoff, watchdogTick>>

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
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial, owner, watchdogTick>>
LiveEndsBeforeReady ==
    /\ liveHandoff = "running"
    /\ liveHandoff' = "ready"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial, owner, watchdogTick>>
BridgeSettlesReceipt ==
    /\ liveHandoff = "ready"
    /\ liveHandoff' = "settled"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial, owner, watchdogTick>>
WatcherSettlesReceipt ==
    /\ liveHandoff = "watcherOwned"
    /\ liveHandoff' = "settled"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial, owner, watchdogTick>>
Live == LiveRuntimeReady \/ LiveEndsBeforeReady \/ BridgeSettlesReceipt \/ WatcherSettlesReceipt

\* Queue drive and sweep leave marker and partial publication independent.
QueueStep(A) == LiveReceiptSettled /\ A /\ UNCHANGED <<restartNotices, restartState>>
Queue == IdlePartialTick \/ ConfirmIdleReceipt \/ SettleIdleReceipt \/ QueueStep(CBSweepNext)
DropInput ==
    /\ Mut = "dropInput" /\ CB.pending /\ CB.pastes = 0
    /\ observer' = [CB EXCEPT !.pending = FALSE]
    /\ UNCHANGED <<ObserverLegacy, restartNotices, restartState>>

Reattach ==
    /\ owner = "session"
    /\ owner' = IF Mut = "reattachReclaim" THEN "ownerless" ELSE "tried"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial, liveHandoff, watchdogTick>>
LegacyPost ==
    /\ owner = "ownerless" /\ CB.pending /\ CB.pastes = 0
    /\ observer' = [CB EXCEPT !.pending = FALSE]
    /\ owner' = "posted"
    /\ UNCHANGED <<ObserverLegacy, restartNotices, boots, bodyProbe, committedAnchor, idlePartial, liveHandoff, watchdogTick>>

(* One tick finds a Claude/Codex TUI backlog past grace. These actions neither
   settle the exact episode nor consume the waiting input; the sweep and owner
   drive do that. A legacy tmux wrapper turn keeps its reattach and is not modelled. *)
ProbeTick ==
    /\ bodyProbe = "ready" /\ CB.row
    /\ bodyProbe' = "stalled"
    /\ UNCHANGED <<vars, restartNotices, boots, committedAnchor, idlePartial, owner, liveHandoff, watchdogTick>>
NudgeExisting ==
    /\ bodyProbe = "stalled"
    /\ bodyProbe' = "nudged"
    /\ UNCHANGED <<vars, restartNotices, boots, committedAnchor, idlePartial, owner, liveHandoff, watchdogTick>>
NudgeUnavailable ==
    /\ bodyProbe = "stalled"
    /\ bodyProbe' = "declined"
    /\ UNCHANGED <<vars, restartNotices, boots, committedAnchor, idlePartial, owner, liveHandoff, watchdogTick>>
SettleProbe(allowReattach) ==
    /\ bodyProbe = "declined"
    /\ bodyProbe' = IF allowReattach THEN "reattachRequested" ELSE "kept"
    /\ UNCHANGED <<vars, restartNotices, boots, committedAnchor, idlePartial, owner, liveHandoff, watchdogTick>>
WatchdogNativeCandidate ==
    /\ watchdogTick = "ready" /\ CB.row
    /\ watchdogTick' = IF Mut = "beforeD15" THEN "reattachRequested" ELSE "kept"
    /\ UNCHANGED <<vars, restartNotices, boots, bodyProbe, committedAnchor, idlePartial, owner, liveHandoff>>

RestartCore(allowReattach) == Queue \/ Live \/ Reboot \/ DropInput \/ Reattach \/ LegacyPost
        \/ DecideCommittedAnchor \/ FinishCommittedMailbox
        \/ WatchdogNativeCandidate \/ ProbeTick \/ NudgeExisting \/ NudgeUnavailable \/ SettleProbe(allowReattach)
        \/ \E e \in Episodes : RecoverNotice(e) \/ Prepare(e) \/ Create(e) \/ MissBeforeCreate(e) \/ Resolve(e)
            \/ GiveUp(e) \/ NeutralNotice(e)
(* Boot restore sees no transcript. Late discovery publishes the local owner and source;
   before D11 only a subsequent watcher retry lets presence admit the queued head. *)
CodexBootRestore ==
    /\ codexSource = "bootPending"
    /\ codexSource' = "watcherUnbound"
    /\ UNCHANGED <<vars, restartNotices, restartState>>
CodexRehydrate ==
    /\ codexSource = "watcherUnbound"
    /\ codexSource' = (IF Mut = "d11Before" THEN "retryPending" ELSE "ready")
    /\ UNCHANGED <<vars, restartNotices, restartState>>
CodexWatcherRetry ==
    /\ Mut = "d11Before" /\ codexSource = "retryPending"
    /\ codexSource' = "watcherReady"
    /\ UNCHANGED <<vars, restartNotices, restartState>>
RestartNext(allowReattach) == (RestartCore(allowReattach) /\ UNCHANGED codexSource)
        \/ CodexBootRestore \/ CodexRehydrate \/ CodexWatcherRetry
NoCodexWatcherRetry == codexSource \notin {"retryPending", "watcherReady"}

RestartFairness ==
    /\ (D11 => /\ WF_codexSource(CodexBootRestore)
               /\ WF_codexSource(CodexRehydrate)
               /\ WF_codexSource(CodexWatcherRetry))
    /\ (D13 => /\ WF_liveHandoff((LiveRuntimeReady \/ LiveEndsBeforeReady) /\ UNCHANGED codexSource)
               /\ WF_liveHandoff(BridgeSettlesReceipt /\ UNCHANGED codexSource))
    /\ (W35 => /\ WF_boots(Reboot /\ UNCHANGED codexSource)
               /\ WF_committedAnchor(DecideCommittedAnchor /\ UNCHANGED codexSource)
               /\ WF_committedAnchor(FinishCommittedMailbox /\ UNCHANGED codexSource))
    /\ WF_observer(QueueStep(CodexCanLook /\ CBLook) /\ UNCHANGED codexSource)
    /\ WF_observer(QueueStep(CBNativeEnds) /\ UNCHANGED codexSource)
    /\ WF_observer(QueueStep(CBPaste) /\ UNCHANGED codexSource)
    /\ WF_observer(QueueStep(CBSettle) /\ UNCHANGED codexSource)
    /\ WF_observer(QueueStep(SweepReady /\ CBSweepRecover) /\ UNCHANGED codexSource)
    /\ \A e \in Episodes : WF_restartNotices(RecoverNotice(e) /\ UNCHANGED codexSource)
                          /\ ("neutral" \in NoticeSources =>
                                WF_restartNotices(NeutralNotice(e) /\ UNCHANGED codexSource))
                          /\ WF_restartNotices(Prepare(e) /\ UNCHANGED codexSource)
                          /\ WF_restartNotices(Create(e) /\ UNCHANGED codexSource)
                          /\ WF_restartNotices((Resolve(e) \/ GiveUp(e)) /\ UNCHANGED codexSource)

Cut == restartNotices[1]
DowntimeUpdate(n) ==
    /\ restartNotices' = [restartNotices EXCEPT ![1] = n]
    /\ UNCHANGED <<vars, restartState, codexSource>>

DowntimePrepare ==
    /\ Cut.request = "new"
    /\ DowntimeUpdate([Cut EXCEPT !.request = "prepared", !.report = TRUE])
DowntimeCommit ==
    /\ Cut.request = "prepared"
    /\ DowntimeUpdate([Cut EXCEPT !.request = "alpha", !.proof = "alpha"])
DowntimeCancel ==
    /\ Cut.request = "prepared"
    /\ DowntimeUpdate([Cut EXCEPT !.request = "cancelled"])
DowntimeBeta ==
    /\ Cut.request = "cancelled"
    /\ DowntimeUpdate([Cut EXCEPT !.request = "alpha", !.proof = "beta"])
DowntimeReject ==
    /\ Cut.proof = "beta" /\ Cut.request = "alpha" /\ Cut.phase = "unseen"
    /\ DowntimeUpdate([Cut EXCEPT !.request = "beta"])
DowntimeOwner ==
    /\ Cut.proof # "none" /\ Cut.bot = "sibling" /\ Cut.phase = "unseen"
    /\ DowntimeUpdate([Cut EXCEPT !.bot = "owner"])
DowntimeRestore ==
    /\ CB.native = "idle" /\ Cut.phase = "unseen" /\ Cut.proof # "none"
    /\ Cut.request = Cut.proof \/ Mut \in {"d16Before", "d16Failed"}
    /\ Cut.bot = "owner" \/ Mut \in {"d16Before", "d16Sibling"}
    /\ \E prior \in {"outside", "cache", "unsettled"} :
        DowntimeUpdate([Cut EXCEPT
            !.prior = prior,
            !.phase = IF Mut = "d16Before" THEN "relayed" ELSE "reserved",
            !.partialPosted = Mut = "d16Before" /\ prior = "outside",
            !.copies = IF Mut = "d16Before" /\ prior # "outside" THEN 1 ELSE 0])
DowntimeCapture ==
    /\ Cut.phase # "unseen" /\ Cut.custody = "waiting"
    /\ Cut.prior \notin {"unsettled", "proven"} \/ (Cut.prior = "unsettled" /\ Mut \in {"d16Before", "d16Evict"})
    /\ DowntimeUpdate([Cut EXCEPT
          !.custody = IF Cut.prior = "outside" THEN "failedReceipt" ELSE "captured",
          !.prior = CASE Cut.prior = "unsettled" -> "lost"
                      [] Cut.prior = "cache" -> "evicted"
                      [] OTHER -> @])
DowntimeProof ==
    /\ Cut.prior = "unsettled"
    /\ DowntimeUpdate([Cut EXCEPT !.prior = "proven"])
DowntimeReceipt ==
    /\ Cut.prior = "proven"
    /\ DowntimeUpdate([Cut EXCEPT !.prior = "completed"])
DowntimeFlush ==
    /\ Cut.report /\ Cut.proof # "none"
    /\ DowntimeUpdate([Cut EXCEPT !.report = FALSE])

DowntimeAttempt ==
    /\ restartNotices[1].phase = "reserved"
    /\ \E result \in {"acked", "unknownLanded", "unknownMissed"} :
        restartNotices' = [restartNotices EXCEPT
            ![1].phase = IF result = "acked" THEN "closed" ELSE "unknown",
            ![1].copies = IF result = "unknownMissed" THEN 0 ELSE 1]
    /\ UNCHANGED <<vars, restartState, codexSource>>

DowntimeDispatch ==
    /\ Cut.custody # "waiting"
    /\ LET status == restartNotices[1].dispatch IN
        /\ status = "pending" \/ (status = "retry" /\ boots = 1)
        /\ \E result \in (IF boots = 0 THEN {"settled", "retry"} ELSE {"settled"}) :
            restartNotices' = [restartNotices EXCEPT ![1].dispatch = result]
    /\ UNCHANGED <<vars, restartState, codexSource>>

DowntimeRetry == /\ restartNotices[1].dispatch = "retry"
                 /\ Reboot /\ UNCHANGED codexSource
DispatchKeepsRecovery == restartNotices[1].dispatch # "settled" => CB.token /\ CB.row /\ CB.barrier

DowntimeStep(A) == QueueStep(A) /\ UNCHANGED codexSource
DowntimeClose == /\ restartNotices[1].dispatch = "settled"
                 /\ DowntimeStep(CBCloseToken \/ CBCloseRow \/ CBCloseBarrier)
DowntimeRequest == DowntimePrepare \/ DowntimeCommit \/ DowntimeCancel \/ DowntimeBeta
DowntimeNext == DowntimeRequest \/ DowntimeReject \/ DowntimeOwner \/ DowntimeRestore
    \/ DowntimeAttempt \/ DowntimeCapture \/ DowntimeProof \/ DowntimeReceipt
    \/ DowntimeFlush \/ DowntimeDispatch \/ DowntimeClose
    \/ (Reboot /\ UNCHANGED codexSource)
    \/ DowntimeStep(CBNativeEnds \/ CBLook \/ CBPaste \/ CBSettle \/ CBNothingLeft)
DowntimeSpec == /\ D16 /\ RestartInit /\ restartNotices[1].interrupted
    /\ [][DowntimeNext]_restartVars
    /\ WF_restartVars(DowntimeStep(CBNativeEnds))
    /\ WF_restartVars(DowntimeRequest) /\ WF_restartVars(DowntimeReject)
    /\ WF_restartVars(DowntimeOwner) /\ WF_restartVars(DowntimeCapture)
    /\ WF_restartVars(DowntimeProof) /\ WF_restartVars(DowntimeReceipt)
    /\ WF_restartVars(DowntimeRestore) /\ WF_restartVars(DowntimeAttempt)
    /\ WF_restartVars(DowntimeDispatch) /\ WF_restartVars(DowntimeRetry)
    /\ WF_restartVars(DowntimeClose) /\ WF_restartVars(DowntimeStep(CBLook))
    /\ WF_restartVars(DowntimeStep(CBPaste)) /\ WF_restartVars(DowntimeStep(CBSettle))
CommittedRequestOnly == Cut.phase # "unseen" => Cut.request = Cut.proof
OwnerReservesOnly == Cut.phase # "unseen" => Cut.bot = "owner"
OriginKeptUntilReceipt == Cut.prior # "lost"
CustodyBeforeClose == Cut.custody = "waiting" => CB.row /\ CB.token /\ CB.barrier
NoDowntimeBodyPost == ~restartNotices[1].partialPosted

RestartBeforeD22 == RestartInit /\ [][RestartNext(TRUE)]_restartVars /\ RestartFairness
RestartSpec == RestartInit /\ [][RestartNext(FALSE)]_restartVars /\ RestartFairness
NoProbeBodyReattach == bodyProbe # "reattachRequested"
NoWatchdogBodyReattach == watchdogTick # "reattachRequested"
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
OriginalKept == owner \in {"session", "tried"}
NextInputEventuallyProcessed == <>(CB.pastes = 1 /\ ~CB.pending)
IdleLegacyBodyNotPosted == idlePartial # "legacyRequest"
IdleReceiptRetiresRow == idlePartial = "settled" => ~CB.row
NoticesEventuallyClosed == <>(\A e \in Episodes : restartNotices[e].phase = "closed")
(* Every intent ends delivered or as a kept unknown; only a decisive port promises closed. *)
NoticesEventuallySettled ==
    <>(\A e \in Episodes : restartNotices[e].phase \in {"closed", "unknown"})
=============================================================================
