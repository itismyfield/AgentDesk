-------------------------- MODULE ClaudeReadiness --------------------------
\* Readiness refinement; production code baseline 574af580b0c5d6e6ce280994f4ed243463de5d2d.
\* Idle submissions and the unchanged native busy queue have distinct actions.
EXTENDS Naturals, FiniteSets
CONSTANTS N, Mode
VARIABLE r
Ids == 1..N
Before == Mode = "ready-before-narrow"
Dual == Mode \in {"ready-dual-valid", "ready-dual-invalid", "ready-dual-recovery",
                   "ready-dual-stale-ledger", "ready-dual-bypass", "ready-dual-coupled"}
DualRecovery == Mode = "ready-dual-recovery"
DualBypass == Mode = "ready-dual-bypass"
DualCoupled == Mode = "ready-dual-coupled"
CurrentClear == Mode \in {"ready-current-clear-valid", "ready-current-clear-invalid",
    "ready-current-clear-toctou", "ready-current-clear-ignore-cert"}
CurrentToctou == Mode = "ready-current-clear-toctou"
CurrentIgnoreCert == Mode = "ready-current-clear-ignore-cert"
CertificateScenario == Dual \/ CurrentClear
Clear == Mode \in {"ready-clear", "ready-clear-before", "ready-clear-restart", "ready-clear-forged",
                    "ready-clear-no-revalidate", "ready-clear-drop-cursor", "ready-clear-split", "ready-clear-consumed",
                    "ready-clear-volatile", "ready-clear-volatile-before",
                    "ready-clear-replay", "ready-clear-replay-before", "ready-clear-old-output", "ready-clear-old-output-before", "ready-clear-unread"}
ClearHeld == Mode \in {"ready-clear-held-before", "ready-clear-held-after"}
ClearPreSource == Clear \/ ClearHeld \/ Mode \in {"ready-clear-pending-before", "ready-clear-pending-after", "ready-clear-pending-recheck"}
InputPreSource == ClearPreSource \/ CertificateScenario
\* A resumed run starts over its old transcript: a finished turn under exit metadata, or a turn cut short.
\* The daemon restarts over the resumed session and attaches the same transcript again: the start is
\* gone and a recovery floor stands at the transcript's end. Only the retaining modes end that wait.
\* An idle session whose turn ended before the restart: the code puts the same floor at its end.
\* The restored modes rebuild readiness from what the earlier incarnation recorded durably: a
\* closed, non-continuing turn of this execution, or this execution's resume start with no turn yet.
\* The terminal-only mutant trusts the transcript's last terminal alone.
\* A resume start is restored at observation. The late placement restores it only past the shared
\* observer's early return, which an old cut or permission-marked history never passes.
\* #8081 Herdr first input: the same execution's turn ended and a narrow pane still wraps its old
\* busy footer (staleFooter, never cleared). Hooks, transcript and the reservation decide the first
\* key; "before" let that footer hold the front (WaitCause::Screen, own_turn's screen read). The
\* mutants key on an older execution generation's reservation, or under a dialog.
HerdrFooterBefore == Mode = "ready-herdr-footer-before"
HerdrStaleReservation == Mode = "ready-herdr-footer-stale-reservation"
HerdrModalBypass == Mode = "ready-herdr-footer-modal-bypass"
HerdrFooter == HerdrFooterBefore \/ HerdrStaleReservation \/ HerdrModalBypass \/
               Mode = "ready-herdr-footer-after"
SharedExpiryBefore == Mode = "ready-shared-expiry-before"
SharedExpiry == SharedExpiryBefore \/ Mode = "ready-shared-expiry-after"
\* Herdr runs over the same restart floor: an ended turn with nothing in flight proves nothing.
IdleRestartFloor == Mode = "ready-idle-restart-before" \/ HerdrFooter
IdleRestartRestored == Mode \in {"ready-idle-restart-after", "ready-idle-restart-continuing",
                                 "ready-idle-restart-terminal-only"}
IdleRestart == IdleRestartFloor \/ IdleRestartRestored
ResumeRestartRestored == Mode \in {"ready-resume-restart-durable", "ready-resume-restart-durable-cut",
                                   "ready-resume-restart-durable-late", "ready-resume-restart-durable-person",
                                   "ready-resume-restart-durable-no-quiet", "ready-resume-restart-tmux",
                                   "ready-resume-restart-durable-marker", "ready-resume-restart-durable-marker-l0",
                                   "ready-resume-restart-durable-turn", "ready-resume-restart-durable-turn-no-quiet"}
\* A tmux resume before its start was recorded: the restart finds no record to restore from.
ResumeRestartUnrecorded == Mode = "ready-resume-restart-tmux-before"
\* A permission marker lands after the start, before or after the restart. The recorded start length
\* keeps it a turn of this run; the L0 mutant measures from the length at restore and absorbs one
\* that landed before the restart.
Marker == Mode \in {"ready-resume-restart-durable-marker", "ready-resume-restart-durable-marker-l0"}
MarkerL0 == Mode = "ready-resume-restart-durable-marker-l0"
LateRestore == Mode = "ready-resume-restart-durable-late"
\* This run closes a turn after the recorded start, then the daemon restarts. The no-quiet variant
\* restores the start without the quiet judgment and so withholds the closed turn's own proof.
TurnFirst == Mode \in {"ready-resume-restart-durable-turn", "ready-resume-restart-durable-turn-no-quiet"}
RestoreNoQuiet == Mode = "ready-resume-restart-durable-turn-no-quiet"
Restored == IdleRestartRestored \/ ResumeRestartRestored
RetainsUnproven == IdleRestart \/ ResumeRestartRestored \/ ResumeRestartUnrecorded \/
                   Mode \in {"ready-resume-restart-after", "ready-resume-restart-person",
                             "ready-resume-restart-any-timeout", "ready-resume-restart-cut"}
ResumeRestart == Mode \in {"ready-resume-restart-after", "ready-resume-restart-person",
                           "ready-resume-restart-any-timeout", "ready-resume-restart-cut",
                           "ready-resume-restart-before"}
ResumeAfter == ResumeRestart \/ ResumeRestartRestored \/ ResumeRestartUnrecorded \/
               Mode \in {"ready-resume-meta-after", "ready-resume-cut-after", "ready-resume-person-after"}
ResumeNoQuiet == Mode \in {"ready-resume-no-quiet", "ready-resume-restart-durable-no-quiet"}
ResumeCut == Mode \in {"ready-resume-cut-before", "ready-resume-cut-after", "ready-resume-restart-cut",
                       "ready-resume-restart-durable-cut", "ready-resume-restart-durable-late"}
\* #8161 restart idle: the daemon restarts over a live idle pane of an incarnation launched before it.
\* Inputs arrive only after the restart. Before: the floor waits for new pane activity and the budget
\* retains every input. Fixed: an incarnation older than the restart whose transcript ends in a hard
\* terminal, with no durable unsettled send and an idle empty screen, is ready without new activity.
RestartIdleBefore == Mode = "ready-restart-idle-before"
\* Q5 (Claude Code 2.1.325): a prompt whose UserPromptSubmit hook still runs shows the hook spinner;
\* its rows land only after the hook. "blind" is the counterfactual pane that shows nothing.
RestartLate == Mode \in {"ready-restart-late-after", "ready-restart-late-blind"}
LateBlind == Mode = "ready-restart-late-blind"
RestartRunning == Mode \in {"ready-restart-running-after", "ready-restart-running-ignore-screen"}
RestartDraft == Mode \in {"ready-restart-draft-after", "ready-restart-draft-no-watch"}
NoRestoredWatch == Mode = "ready-restart-draft-no-watch"
RestartHandoff == Mode \in {"ready-restart-handoff-after", "ready-restart-handoff-ignore-incarnation"}
RestartFixed == RestartLate \/ RestartRunning \/ RestartDraft \/ RestartHandoff \/
                Mode = "ready-restart-idle-after"
RestartIdle == RestartIdleBefore \/ RestartFixed
IgnoreScreen == Mode = "ready-restart-running-ignore-screen"
IgnoreIncarnation == Mode = "ready-restart-handoff-ignore-incarnation"
\* Both restart families retain originals whose source remains unproven.
Retains == RetainsUnproven \/ RestartIdle
ResumeHistory == ResumeAfter \/ ResumeNoQuiet \/ ResumeCut \/ Mode = "ready-resume-meta-before"
ResumePerson == Mode \in {"ready-resume-person-after", "ready-resume-no-quiet",
                          "ready-resume-restart-person", "ready-resume-restart-any-timeout",
                          "ready-resume-restart-durable-person", "ready-resume-restart-durable-no-quiet",
                          "ready-resume-restart-durable-turn", "ready-resume-restart-durable-turn-no-quiet"}
TrustBefore == Mode = "ready-trust-before"
Trust == TrustBefore \/ Mode = "ready-trust-fixed"
Dialog == Trust \/ Mode \in {"ready-late-dialog", "ready-preflight-only"}
Fresh == InputPreSource \/ ResumeHistory \/ Dialog \/ Mode \in {"ready-fresh", "ready-clear", "ready-resume"}
Permission == Mode \in {"ready-permission-later", "ready-permission-poison"}
Race == Mode \in {"ready-race", "ready-no-revalidate"}
Blind == Mode \in {"ready-unread", "ready-permanent-unread", "ready-draft-bypass", "ready-clear-unread"}
ManagedStash == Mode \in {"ready-stash-before", "ready-stash-after"}
CanPark == Mode = "ready-stash-after"
Person == ManagedStash \/ RestartDraft \/ Mode \in {"ready-draft", "ready-draft-bypass"}
NoWake == Mode = "ready-no-wake"
ModalWatch == Mode \in {"ready-modal-watch-before", "ready-modal-watch-after"}
Busy == Mode \in {"ready-busy-active", "ready-busy-native", "ready-block-busy", "ready-busy-finish-before",
                  "ready-busy-finish-after", "ready-busy-reexpose"}
Suppressed == Mode \in {"ready-suppressed-stop", "ready-no-latch",
                        "ready-suppressed-compact", "ready-no-latch-compact",
                        "ready-idle-restart-continuing", "ready-idle-restart-terminal-only"}
NoLatch == Mode \in {"ready-no-latch", "ready-no-latch-compact"}
CompactCompletion == Mode \in {"ready-compact-completion", "ready-compact-no-completion"}
DiscordCompact == Mode = "ready-discord-compact"
Compact == DiscordCompact \/ CompactCompletion \/ Mode \in {"ready-compact", "ready-busy-compact",
                     "ready-suppressed-compact", "ready-no-latch-compact"}
Initial ==
    [phase |-> IF SharedExpiry THEN "Idle" ELSE IF Fresh THEN "Booting" ELSE "Running",
     epoch |-> 1, turn |-> IF Fresh THEN 0 ELSE 1,
     observed |-> IF SharedExpiry THEN "Idle" ELSE "Unknown",
     seenEpoch |-> IF SharedExpiry THEN 1 ELSE 0, seenTurn |-> IF SharedExpiry THEN 1 ELSE 0,
     started |-> FALSE, needsStart |-> Fresh, terminal |-> IF SharedExpiry THEN 1 ELSE 0,
     oldBinding |-> InputPreSource, filePublished |-> ~InputPreSource,
     durableClear |-> IF Clear THEN Mode \in {"ready-clear-consumed", "ready-clear-volatile", "ready-clear-volatile-before"} ELSE InputPreSource,
     clearProof |-> Mode \notin {"ready-clear-forged", "ready-clear-no-revalidate"},
     proofReboots |-> IF Mode \in {"ready-clear-replay", "ready-clear-replay-before"} THEN 1 ELSE 0,
     clearDone |-> FALSE, clearConsumed |-> Mode = "ready-clear-consumed", oldCursor |-> 7,
     pendingSeq |-> IF InputPreSource THEN 1 ELSE 0,
     proofPending |-> 0, pendingChanges |-> IF Mode = "ready-clear-pending-recheck" THEN 1 ELSE 0,
     badClear |-> FALSE, heldOnce |-> FALSE,
     modalOpen |-> ModalWatch, modalHeld |-> FALSE, badModalWake |-> FALSE,
     tail |-> IF SharedExpiry THEN "hard" ELSE "none", continuing |-> FALSE, stopBoundary |-> 0, softStage |-> 0,
     stop |-> 0, oldStopLeft |-> IF ClearHeld \/ ModalWatch \/ RestartDraft THEN 0 ELSE 1, awake |-> TRUE,
     idleWakes |-> IF ClearHeld \/ ModalWatch \/ RestartDraft THEN 0 ELSE 2,
     human |-> Person \/ ClearHeld, draft |-> IF Blind THEN "Unread" ELSE IF Person \/ ClearHeld THEN "Person" ELSE "Empty",
     q |-> [i \in Ids |-> "queued"], effects |-> [i \in Ids |-> 0],
     writes |-> [i \in Ids |-> 0], busyWrites |-> [i \in Ids |-> 0],
     busyKeys |-> [i \in Ids |-> "none"],
     route |-> [i \in Ids |-> IF Busy /\ i = 1 THEN "busy" ELSE "idle"],
     head |-> 0, proofEpoch |-> 0, proofTurn |-> 0,
     nativeStarts |-> IF Race THEN 1 ELSE 0,
     restarts |-> IF Mode = "ready-restart" \/ ResumeRestart \/ IdleRestart \/ ResumeRestartRestored
                     \/ ResumeRestartUnrecorded \/ RestartIdle THEN 1 ELSE 0,
     durable |-> 0, restore |-> "none", base |-> 0, marks |-> IF Marker THEN 1 ELSE 0, marked |-> FALSE,
     lag |-> "none", inflight |-> FALSE, preSends |-> IF RestartLate \/ RestartRunning THEN 1 ELSE 0,
     oldIncarnation |-> TRUE, lostStarts |-> IF RestartHandoff THEN 1 ELSE 0,
     restored |-> IF SharedExpiry THEN "floor" ELSE "no", notices |-> [i \in Ids |-> 0], badExpire |-> FALSE,
     compactPending |-> Compact, compacts |-> 0,
     compactFence |-> FALSE, compactEvidence |-> FALSE, compactReady |-> FALSE,
     compactEpoch |-> IF DiscordCompact THEN 0 ELSE 1,
     compactHost |-> "none",
     compactKeys |-> 0, compactKeyEpoch |-> 0, compactResult |-> "pending",
     compactPreservesTurn |-> TRUE,
     stashRoundTrips |-> 0,
     badIdleRunning |-> FALSE, badDraft |-> FALSE, badEarly |-> FALSE,
     dialog |-> IF Dialog THEN "Boot" ELSE "None", dialogKeys |-> 0,
     trustNoEnter |-> FALSE, trustMoves |-> 0,
     permissionStage |-> 0, poisoned |-> FALSE,
     badCompact |-> FALSE, badContinuation |-> FALSE,
     ledgerCurrent |-> Mode # "ready-dual-stale-ledger",
     diskCurrent |-> Mode \in {"ready-dual-valid", "ready-dual-stale-ledger",
                                "ready-current-clear-valid", "ready-current-clear-toctou"},
     awaitingAdoption |-> CertificateScenario, adopted |-> FALSE,
     adoptionRefused |-> FALSE, repairLeft |-> DualRecovery,
     certificateObserved |-> FALSE, certificateChanged |-> FALSE,
     history |-> IF ResumeCut THEN "cut" ELSE IF ResumeHistory THEN "meta" ELSE "none",
     personTurns |-> IF ResumePerson THEN 1 ELSE 0,
     staleFooter |-> HerdrFooter \/ SharedExpiry, relaunches |-> IF HerdrFooter THEN 2 ELSE 0,
     herdrDialogs |-> IF HerdrFooter \/ SharedExpiry THEN 1 ELSE 0,
     sharedWindow |-> FALSE, badStaleKey |-> FALSE, badModalKey |-> FALSE]
Init == r = Initial
TerminalEligible ==
    /\ ~r.continuing
    /\ r.tail = "hard" \/ (r.tail = "summary" /\ r.stopBoundary = r.turn)
\* The start alone admits an empty transcript. Over old history it admits only while no turn of
\* this run exists; the no-quiet mutant drops that condition.
ResumedStart == r.started /\ ((ResumeAfter /\ r.turn = r.base) \/ ResumeNoQuiet)
CurrentEvidence ==
    /\ (r.observed = "Idle" /\ r.seenEpoch = r.epoch /\ r.seenTurn = r.turn) \/ ResumedStart
    /\ (~r.needsStart \/ r.started \/ r.restored = "passed")
    \* A restored resume start keeps the restart floor; only the start itself admits the first input.
    /\ r.restored # "floor" \/ (ResumeRestartRestored /\ ResumedStart)
    /\ ~r.continuing
    /\ ~r.compactFence
    /\ (r.started /\ r.turn = 0 /\ r.history = "none") \/ ResumedStart \/ r.compactReady \/
       (r.terminal = r.turn /\ r.turn > 0 /\ TerminalEligible)
\* The screen shows a turn unless the provider is idle or the turn left no trace yet ("both").
ScreenIdle == r.phase = "Idle" \/ r.lag = "both"
\* #8161 fixed: the restart floor stands in for new activity only on these combined proofs.
RestoredEvidence ==
    /\ RestartFixed /\ r.restored = "floor" /\ r.restarts = 0
    /\ r.oldIncarnation \/ IgnoreIncarnation
    /\ r.observed = "Idle" /\ r.seenEpoch = r.epoch /\ r.seenTurn = r.turn
    /\ r.terminal = r.turn /\ r.turn > 0 /\ r.tail = "hard" /\ ~r.continuing /\ ~r.compactFence
    /\ ~r.inflight
    /\ ScreenIdle \/ IgnoreScreen
Evidence == CurrentEvidence \/ RestoredEvidence
Ready == Evidence /\ ~Before /\ ~r.poisoned
    /\ (~Dual \/ (r.ledgerCurrent /\ (~DualCoupled \/ r.diskCurrent)))
    /\ (~CurrentClear \/ (r.ledgerCurrent /\ (r.diskCurrent \/ CurrentIgnoreCert)))
    /\ (~Clear \/ r.filePublished \/ (r.clearDone /\ (~r.clearConsumed \/ r.head # 0)))
    /\ (~r.oldBinding \/ (InputPreSource /\ Mode # "ready-clear-pending-before" /\ r.started /\ r.durableClear))
\* Idle bytes the wait has read, nothing in flight on them, and still no proof: only new activity
\* in the pane can change that, so no later look does.
\* It reads no screen and no restart proof, and it cannot see the provider's own phase.
Unproven == r.phase # "Booting" /\ r.observed = "Idle" /\ r.seenEpoch = r.epoch /\ r.seenTurn = r.turn
    /\ ~r.continuing /\ ~r.compactFence /\ ~CurrentEvidence
\* Restart scenarios: inputs arrive after the restart; a restored in-flight turn owns the channel.
Arrived == (~RestartIdle \/ r.restarts = 0) /\ ~r.inflight
\* Only the pre-#8081 Herdr wait reads the stale footer as a turn and holds instead of settling.
HerdrScreenHolds == HerdrFooterBefore /\ r.staleFooter
First == {i \in Ids : r.q[i] \in {"queued", "held"} /\
          \A j \in 1..(i-1) : r.q[j] \in {"done", "retained", "refused"}}
SessionStart ==
    /\ r.phase = "Booting"
    /\ Mode \notin {"ready-clear-volatile", "ready-clear-volatile-before"}
    /\ ~Dialog \/ r.dialog = "Dismissed"
    /\ r' = [r EXCEPT !.phase = IF Clear THEN @ ELSE "Idle", !.started = TRUE,
                     !.durableClear = @ \/ (Clear /\ r.clearProof), !.awake = TRUE, !.restored = "no"]
\* Restoring authenticated Pending retains the durable old source even if its volatile binding cache was lost.
ClearRetire ==
    /\ Clear /\ ~r.clearDone /\ ~r.clearConsumed
    /\ Mode \notin {"ready-clear-before", "ready-clear-volatile-before"}
    /\ (r.started \/ r.durableClear) /\ r.restarts = 0
    /\ r.clearProof \/ Mode = "ready-clear-no-revalidate"
    /\ r' = [r EXCEPT !.clearDone = TRUE, !.durableClear = TRUE, !.turn = 0,
                     !.phase = "Idle", !.started = TRUE, !.awake = TRUE,
                     !.oldBinding = IF Mode = "ready-clear-split" THEN FALSE ELSE @,
                     !.oldCursor = IF Mode = "ready-clear-drop-cursor" THEN 0 ELSE @,
                     !.badClear = @ \/ ~r.clearProof]
PollStartup ==
    /\ ~Trust
    /\ r.dialog = "Boot" \/ (r.dialog = "Picker" /\ Mode # "ready-preflight-only")
    /\ r' = [r EXCEPT !.dialog = IF @ = "Boot" THEN "Picker" ELSE "Dismissed",
                     !.dialogKeys = IF r.dialog = "Picker" THEN @ + 1 ELSE @]
PollTrust ==
    /\ Trust
    /\ CASE r.dialog = "Boot" ->
               \E shown \in {"No", "Yes", "Unread"} : r' = [r EXCEPT !.dialog = shown]
         [] r.dialog = "No" ->
               IF TrustBefore
               THEN r' = [r EXCEPT !.dialog = "Exited", !.dialogKeys = @ + 1, !.trustNoEnter = TRUE]
               ELSE IF r.trustMoves < 5
                    THEN r' = [r EXCEPT !.dialog = "Moved", !.trustMoves = @ + 1]
                    ELSE r' = [r EXCEPT !.dialog = "Unread"]
         [] r.dialog = "Moved" ->
               \E shown \in {"Yes", "No", "Unread", "Replaced"} : r' = [r EXCEPT !.dialog = shown]
         [] r.dialog = "Yes" -> r' = [r EXCEPT !.dialog = "Dismissed", !.dialogKeys = @ + 1]
         [] OTHER -> FALSE
PollDialog ==
    /\ Dialog /\ r.phase = "Booting"
    /\ PollStartup \/ PollTrust
PermissionRecord ==
    /\ Permission /\ r.permissionStage < 3 /\ r.phase = "Running"
    /\ r' = [r EXCEPT !.permissionStage = @ + 1, !.terminal = 0,
                     !.tail = IF r.permissionStage = 0 THEN "permission" ELSE "assistant",
                     !.poisoned = @ \/ Mode = "ready-permission-poison"]
Finish ==
    /\ r.phase = "Running" /\ ~r.compactFence
    /\ ~InputPreSource \/ r.filePublished \/ Mode = "ready-clear-old-output-before"
    /\ ~Busy \/ r.q[1] # "queued"
    /\ Mode # "ready-busy-finish-after" \/ r.writes[1] > 0
    /\ ~Suppressed \/ r.softStage >= 4
    /\ ~Permission \/ r.permissionStage = 3
    /\ r.lag = "none"
    /\ r' = [r EXCEPT !.phase = "Idle", !.terminal = r.turn, !.tail = "hard", !.durable = r.turn, !.inflight = FALSE,
                     !.badClear = @ \/ (InputPreSource /\ ~r.filePublished),
                     !.restored = IF @ = "floor" THEN "passed" ELSE @,
                     !.continuing = FALSE, !.softStage = IF Suppressed THEN 5 ELSE @]
\* A raw matching Stop boundary is recorded together with continuation disposition.
SuppressStop ==
    /\ Suppressed /\ r.softStage = 0 /\ r.phase = "Running"
    /\ r' = [r EXCEPT !.softStage = 1, !.stopBoundary = r.turn,
                     !.continuing = ~NoLatch]
SoftSummary ==
    /\ Suppressed /\ r.softStage = 1
    /\ r' = [r EXCEPT !.softStage = 2, !.tail = "summary", !.terminal = r.turn]
\* Shared observer may report Idle for a summary while the provider is still Running.
ObservedNow == IF r.tail = "summary" \/ r.lag # "none" THEN "Idle"
               ELSE IF r.phase = "Booting" THEN "Unknown"
               ELSE IF r.turn = 0 /\ r.history = "cut" THEN "Running" ELSE r.phase
\* The code's quiet judgment on the same tail: no turn record or marker after the recorded start
\* length (base). The no-quiet mutants skip it; the L0 mutant measures from the length at restore.
RecordQuiet == r.turn = r.base \/ ResumeNoQuiet \/ RestoreNoQuiet \/ MarkerL0
\* The same observation restores this execution's recorded resume start only when it is quiet; the
\* late placement only past an Idle observer. A restored start keeps the floor and so ends R1.
RestoresStart == r.restore = "pending" /\ RecordQuiet /\ (~LateRestore \/ ObservedNow = "Idle")
Observe ==
    /\ r' = [r EXCEPT !.observed = ObservedNow,
                     !.restore = IF RestoresStart THEN "done" ELSE @,
                     !.started = @ \/ RestoresStart,
                     !.restored = IF RestoresStart THEN "floor" ELSE @,
                     !.base = IF RestoresStart /\ MarkerL0 THEN r.turn ELSE @,
                     !.seenEpoch = r.epoch, !.seenTurn = r.turn,
                     !.softStage = IF Suppressed /\ r.softStage = 2 THEN 3 ELSE @,
                     !.awake = IF NoWake \/ ((ClearHeld \/ RestartDraft) /\ r.heldOnce) \/ (ModalWatch /\ r.modalHeld) THEN @ ELSE TRUE]
LateAssistant ==
    /\ Suppressed /\ r.softStage = 3
    /\ r' = [r EXCEPT !.softStage = 4, !.tail = "assistant", !.terminal = 0]
\* Stop replay can wake but cannot clear a continuation latch.
Stop ==
    /\ r.phase = "Idle" /\ r.terminal = r.turn /\ r.turn > 0 /\ r.stop # r.turn
    /\ Mode \notin {"ready-lost-stop", "ready-no-wake"}
    /\ r' = [r EXCEPT !.stop = r.turn, !.awake = TRUE]
OldStop ==
    /\ r.oldStopLeft > 0
    /\ r' = [r EXCEPT !.oldStopLeft = 0, !.awake = IF NoWake THEN @ ELSE TRUE]
RecoverDraft ==
    /\ r.draft = "Unread" /\ Mode # "ready-permanent-unread"
    /\ r' = [r EXCEPT !.draft = IF r.human THEN "Person" ELSE "Empty", !.awake = TRUE]
HumanClears ==
    /\ ~ManagedStash
    /\ r.human /\ r.draft = "Person" /\ (~ClearHeld \/ r.heldOnce)
    /\ r' = [r EXCEPT !.human = FALSE, !.draft = "Empty",
                     !.awake = IF ClearHeld \/ RestartDraft THEN @ ELSE TRUE]
ComposerPrepared == r.draft = "Empty" \/ (~Fresh /\ r.draft = "Unread") \/ (CanPark /\ r.draft = "Person")
Hold(i) ==
    /\ i \in First /\ r.route[i] = "idle" /\ r.head = 0 /\ r.awake /\ Arrived
    /\ ~ClearHeld \/ Ready
    /\ ~Ready \/ ~ComposerPrepared \/ ((ModalWatch \/ HerdrFooter) /\ r.modalOpen)
    \* A proof with a person's draft or modal holds; only a wait that found no proof expires.
    /\ ~(Retains /\ ~HerdrScreenHolds /\ Unproven /\ ~Ready)
    /\ r' = [r EXCEPT !.q[i] = "held", !.awake = FALSE,
                     !.heldOnce = @ \/ ClearHeld \/ RestartDraft,
                     !.modalHeld = @ \/ (ModalWatch /\ r.modalOpen)]
\* The readiness budget ends on an unproven source: the owner retains the original with one resend
\* ask and releases the front. The any-timeout mutant retains whatever the wait was for.
Expire(i) ==
    /\ Retains /\ ~HerdrScreenHolds /\ i \in First /\ r.route[i] = "idle" /\ r.head = 0 /\ r.awake /\ Arrived
    /\ (Unproven /\ ~Ready) \/ (Mode = "ready-resume-restart-any-timeout" /\ ~Ready)
    /\ r' = [r EXCEPT !.q[i] = "retained", !.notices[i] = @ + 1,
                     !.badExpire = @ \/ ~Unproven]
\* Source evidence and modal focus are independent; close itself emits no owner wake.
CloseModal ==
    /\ ModalWatch /\ r.modalHeld /\ r.modalOpen
    /\ r' = [r EXCEPT !.modalOpen = FALSE]
WatchModal ==
    /\ ModalWatch /\ r.modalHeld /\ ~r.awake /\ Ready
    /\ Mode = "ready-modal-watch-before" \/ ~r.modalOpen
    /\ r' = [r EXCEPT !.awake = TRUE, !.badModalWake = @ \/ r.modalOpen]
\* The held front's watch: clear certificate, or restart evidence with S1 (Ready holds both).
WatchHeld ==
    /\ ClearHeld \/ (RestartDraft /\ ~NoRestoredWatch)
    /\ r.heldOnce /\ r.draft = "Empty"
    /\ IF ClearHeld THEN r.q[1] = "held" ELSE \E i \in Ids : r.q[i] = "held"
    /\ Ready /\ (~r.oldBinding \/ Mode # "ready-clear-held-before")
    /\ r' = [r EXCEPT !.awake = TRUE]
Prepare(i) ==
    /\ ~(ModalWatch \/ SharedExpiry \/ (HerdrFooter /\ ~HerdrModalBypass)) \/ ~r.modalOpen
    /\ ~CompactCompletion \/ ~r.compactPending
    /\ i \in First /\ r.route[i] = "idle" /\ r.head = 0 /\ r.awake /\ Ready /\ Arrived
    /\ ComposerPrepared \/ Mode = "ready-draft-bypass"
    /\ r' = [r EXCEPT !.q[i] = "prepared", !.head = i,
                     !.proofEpoch = r.epoch, !.proofTurn = r.turn, !.proofPending = r.pendingSeq,
                     !.clearConsumed = IF Clear THEN TRUE ELSE @,
                     !.certificateObserved = @ \/ CurrentClear]
NativeStart ==
    /\ Race /\ r.head # 0 /\ r.nativeStarts > 0 /\ r.phase = "Idle"
    /\ r' = [r EXCEPT !.phase = "Running", !.turn = @ + 1, !.nativeStarts = 0,
                     !.tail = "assistant"]
ProofCurrent == Ready /\ r.proofEpoch = r.epoch /\ r.proofTurn = r.turn
    /\ (~InputPreSource \/ r.proofPending = r.pendingSeq)
ChangeClearPending ==
    /\ InputPreSource /\ r.head # 0 /\ r.pendingChanges > 0
    /\ r' = [r EXCEPT !.pendingSeq = @ + 1, !.pendingChanges = 0]
PublishClearFile ==
    /\ InputPreSource /\ r.filePublished /\ r.oldBinding
    /\ r' = [r EXCEPT !.oldBinding = FALSE]
\* Historical and current certificates share the last pre-key adoption check, not public readiness.
AdoptAwaitedClear ==
    /\ CertificateScenario /\ r.awaitingAdoption /\ r.head # 0 /\ Ready /\ r.diskCurrent
    /\ ~CurrentToctou \/ r.certificateChanged
    /\ r' = [r EXCEPT !.oldBinding = FALSE, !.awaitingAdoption = FALSE, !.adopted = TRUE]
RefuseAwaitedClear ==
    /\ CertificateScenario /\ ~DualBypass /\ r.awaitingAdoption /\ r.head # 0
    /\ Ready \/ (CurrentClear /\ r.certificateObserved)
    /\ ~r.diskCurrent
    /\ r' = [r EXCEPT !.q[r.head] = "held", !.head = 0,
                     !.awake = FALSE, !.adoptionRefused = TRUE]
RepairClearCertificate ==
    /\ DualRecovery /\ r.adoptionRefused /\ r.repairLeft
    /\ r' = [r EXCEPT !.diskCurrent = TRUE, !.repairLeft = FALSE, !.awake = TRUE]
\* The race occurs after proof observation and before adoption or the first key.
InvalidateObservedCertificate ==
    /\ CurrentToctou /\ r.head # 0 /\ r.certificateObserved /\ ~r.certificateChanged /\ ~r.adopted
    /\ r' = [r EXCEPT !.diskCurrent = FALSE, !.certificateChanged = TRUE]
Revoke ==
    /\ r.head # 0 /\ (~ProofCurrent \/ ~ComposerPrepared)
    /\ r' = [r EXCEPT !.q[r.head] = "held", !.head = 0, !.awake = FALSE]
Submit ==
    /\ (~CertificateScenario \/ ~r.awaitingAdoption \/ DualBypass)
    /\ (~InputPreSource \/ r.pendingChanges = 0)
    /\ r.head # 0 /\ (~Race \/ r.nativeStarts = 0)
    /\ ProofCurrent \/ Mode = "ready-no-revalidate" \/ HerdrStaleReservation
    /\ ComposerPrepared \/ Mode = "ready-draft-bypass"
    /\ r' = [r EXCEPT !.q[r.head] = "sent", !.effects[r.head] = @ + 1,
                     !.badStaleKey = @ \/ (HerdrFooter /\ r.proofEpoch # r.epoch),
                     !.badModalKey = @ \/ ((HerdrFooter \/ SharedExpiry) /\ r.modalOpen),
                     !.writes[r.head] = @ + 1, !.head = 0,
                     !.phase = "Running", !.turn = @ + 1, !.tail = "assistant",
                     !.compactReady = FALSE, !.awake = FALSE,
                     !.badIdleRunning = @ \/ r.phase = "Running",
                     !.badDraft = @ \/ (r.human /\ r.draft = "Person" /\ ~CanPark),
                     !.stashRoundTrips = @ + IF CanPark /\ r.human THEN 1 ELSE 0,
                     !.badEarly = @ \/ (r.needsStart /\ ~r.started /\ r.restored # "passed"),
                     !.badClear = @ \/ (r.oldBinding /\ (~r.started \/ ~r.durableClear \/ r.proofPending # r.pendingSeq)),
                     !.filePublished = IF InputPreSource THEN Mode \notin {"ready-clear-replay", "ready-clear-replay-before", "ready-clear-old-output", "ready-clear-old-output-before"} ELSE @,
                     !.badContinuation = @ \/ (Suppressed /\ r.softStage < 5)]
\* Selection, first mutation, and publication are separate; AnyTurn can write after Finish.
SelectBusy(i) ==
    /\ Busy /\ i \in First /\ r.route[i] = "busy" /\ r.phase = "Running"
    /\ r' = [r EXCEPT !.q[i] = "busy-selected"]
BusyInject(i) ==
    /\ Busy /\ Mode # "ready-block-busy" /\ r.q[i] = "busy-selected"
    /\ Mode # "ready-busy-finish-before" \/ r.phase = "Idle"
    /\ r.draft = "Empty" /\ r.head = 0
    /\ r' = [r EXCEPT !.q[i] = "busy-written", !.writes[i] = @ + 1,
                     !.busyWrites[i] = @ + 1, !.busyKeys[i] = "paste,Enter"]
BusyPublish(i) ==
    /\ r.q[i] = "busy-written"
    /\ Mode # "ready-busy-finish-after" \/ r.phase = "Idle"
    /\ r' = [r EXCEPT !.q[i] = "native-queued"]
IdleWake ==
    /\ r.phase = "Idle" /\ r.idleWakes > 0
    /\ r' = [r EXCEPT !.awake = TRUE, !.idleWakes = @ - 1]
ReexposeBusy(i) ==
    /\ Mode = "ready-busy-reexpose" /\ r.q[i] = "busy-written" /\ r.phase = "Idle"
    /\ r' = [r EXCEPT !.q[i] = "queued", !.route[i] = "idle", !.awake = TRUE]
BusyAbsorb(i) ==
    /\ r.q[i] = "native-queued" /\ r.phase = "Running"
    /\ r' = [r EXCEPT !.q[i] = "sent", !.effects[i] = @ + 1]
BusyConsume(i) ==
    /\ r.q[i] = "native-queued" /\ r.phase = "Idle"
    /\ r' = [r EXCEPT !.q[i] = "sent", !.effects[i] = @ + 1,
                     !.phase = "Running", !.turn = @ + 1, !.tail = "assistant"]
\* An untimestamped permission marker after the start opens a turn of this run.
PermissionMarker ==
    /\ r.marks > 0 /\ r.phase = "Idle" /\ r.turn = 0
    /\ r.started \/ r.restore = "pending"
    /\ r' = [r EXCEPT !.marks = 0, !.marked = TRUE, !.phase = "Running", !.turn = 1,
                     !.tail = "permission", !.terminal = 0]
\* A person types into the resumed pane before the queued input goes.
PersonTurn ==
    /\ r.personTurns > 0 /\ r.phase = "Idle" /\ (r.started \/ r.restored = "floor")
    /\ r' = [r EXCEPT !.phase = "Running", !.turn = @ + 1, !.tail = "assistant", !.personTurns = 0]
Receipt(i) ==
    /\ r.q[i] = "sent"
    /\ r' = [r EXCEPT !.q[i] = "done"]
\* What a restored restart may rebuild from: the closed turn the transcript still ends on, recorded
\* as this execution's final Stop, or this execution's resume start while no turn followed it.
RestoreProof ==
    IF Mode = "ready-idle-restart-terminal-only" THEN r.terminal = r.turn /\ r.turn > 0
    ELSE r.durable = r.turn /\ r.terminal = r.turn /\ r.turn > 0
\* Only pre-key daemon restart is refined here; post-key Unknown is never replayed.
\* The in-memory continuation latch does not survive the restart in the idle-restart modes.
Restart ==
    /\ r.restarts > 0 /\ r.head = 0
    /\ ~Clear \/ (r.durableClear /\ ~r.clearDone)
    /\ ~TurnFirst \/ (r.personTurns = 0 /\ r.phase = "Idle")
    /\ ~RestartIdle \/ r.preSends = 0 \/ RestartRunning
    /\ r' = [r EXCEPT !.epoch = @ + 1, !.observed = "Unknown",
                     !.restored = IF ResumeRestart \/ IdleRestartFloor \/ RestartIdle THEN "floor"
                                  ELSE IF Restored THEN (IF RestoreProof THEN "passed" ELSE "floor")
                                  ELSE @,
                     !.started = FALSE,
                     !.restore = IF ResumeRestartRestored /\ r.started THEN "pending" ELSE "none",
                     !.continuing = IF IdleRestart THEN FALSE ELSE @,
                     !.awake = FALSE, !.restarts = 0,
                     !.preSends = IF RestartRunning THEN @ ELSE 0,
                     \* herdr server restart or handoff: a new incarnation resumes the same transcript.
                     !.oldIncarnation = ~RestartHandoff,
                     !.phase = IF RestartHandoff THEN "Booting" ELSE @,
                     !.needsStart = IF RestartHandoff THEN TRUE ELSE @]
\* Keys reached the provider before the restart; neither transcript nor screen shows it yet, but the
\* durable in-flight record (V2 head, inflight turn, herdr input hold) survives the restart.
PreRestartSend ==
    /\ RestartLate /\ r.preSends > 0 /\ r.restarts > 0 /\ r.phase = "Idle" /\ r.head = 0
    /\ r' = [r EXCEPT !.phase = "Running", !.lag = IF LateBlind THEN "both" ELSE "transcript",
                     !.inflight = TRUE, !.preSends = 0]
\* A person's Enter or a provider continuation: no durable record, the screen shows the turn.
\* Only while the restart floor stands; after a passed floor this is the existing unreported-key window.
PersonLateSubmit ==
    /\ RestartRunning /\ r.preSends > 0 /\ r.phase = "Idle" /\ r.head = 0 /\ r.draft = "Empty"
    /\ r.restored = "floor"
    /\ r' = [r EXCEPT !.phase = "Running", !.lag = "transcript", !.preSends = 0]
\* Recovery row end (herdr_row_end.rs idle_read): the screen classifies ready on the same
\* execution and the transcript's last turn closed; with no row stamped after the input it settles
\* NoTerminal, removes the inflight row and wakes the owner. The input's own turn is not consulted.
RowEnd ==
    /\ r.inflight /\ r.restarts = 0 /\ ScreenIdle /\ r.tail = "hard" /\ r.terminal = r.turn
    /\ r' = [r EXCEPT !.inflight = FALSE, !.awake = TRUE]
\* The provider writes the late turn's first record.
LateRecord ==
    /\ r.lag # "none"
    /\ r' = [r EXCEPT !.lag = "none", !.turn = @ + 1, !.tail = "assistant"]
\* The new incarnation idles but its SessionStart never reached this run.
LostStart ==
    /\ RestartHandoff /\ r.lostStarts > 0 /\ r.phase = "Booting" /\ r.restarts = 0
    /\ r' = [r EXCEPT !.phase = "Idle", !.lostStarts = 0, !.awake = TRUE]
\* A daemon restart loses local readiness, but keeps the consumed Pending certificate.
RestartClaimed ==
    /\ Clear /\ r.clearConsumed /\ r.proofReboots > 0 /\ r.head = 0 /\ r.effects[1] = 1
    /\ r' = [r EXCEPT !.proofReboots = 0, !.clearDone = FALSE,
                     !.clearConsumed = Mode # "ready-clear-replay-before",
                     !.phase = "Booting", !.started = FALSE, !.observed = "Unknown",
                     !.q[1] = "queued", !.awake = TRUE]
Replay(i) ==
    /\ Mode = "ready-replay" /\ r.q[i] = "done" /\ r.effects[i] = 1
    /\ r' = [r EXCEPT !.q[i] = "queued", !.awake = TRUE]
RecordCompactStep(next) ==
    [next EXCEPT !.compactPreservesTurn = @ /\
        <<next.turn, next.inflight, next.q>> = <<r.turn, r.inflight, r.q>>]
CompactApprove ==
    /\ DiscordCompact /\ r.compactPending /\ r.compactEpoch = 0
    /\ \E host \in {"tmux", "herdr"} :
        r' = RecordCompactStep([r EXCEPT !.compactEpoch = r.epoch, !.compactHost = host])
CompactReplaceExecution ==
    /\ DiscordCompact /\ ~r.compactEvidence /\ r.compactEpoch = r.epoch
    /\ r' = RecordCompactStep([r EXCEPT !.epoch = @ + 1])
CompactRefuse ==
    /\ DiscordCompact /\ r.compactPending /\ r.compactEpoch # r.epoch
    /\ r' = RecordCompactStep([r EXCEPT !.compactPending = FALSE,
                     !.compactResult = IF r.compactKeys = 0 THEN "refused" ELSE "unknown"])
CompactComposerReady ==
    /\ r.draft = "Empty"
    /\ IF r.compactHost = "herdr"
          THEN ScreenIdle /\ ~r.modalOpen
          ELSE Ready /\ r.head = 0
CompactWriteText ==
    /\ DiscordCompact /\ r.compactPending /\ r.compactEpoch = r.epoch
    /\ CompactComposerReady /\ r.compactKeys = 0
    /\ r' = RecordCompactStep([r EXCEPT !.compactKeys = 1, !.compactKeyEpoch = r.epoch])
CompactResultUnknown ==
    /\ DiscordCompact /\ r.compactPending /\ r.compactEpoch = r.epoch
    /\ r.compactKeys = 1 \/ CompactComposerReady
    /\ r' = RecordCompactStep([r EXCEPT !.compactPending = FALSE, !.compactResult = "unknown",
                     !.compactKeys = @ + 1, !.compactKeyEpoch = r.epoch])
CompactReadinessTimeout ==
    /\ DiscordCompact /\ r.compactPending /\ r.compactEpoch = r.epoch
    /\ r.compactKeys = 0 /\ ~CompactComposerReady
    /\ r' = RecordCompactStep([r EXCEPT !.compactPending = FALSE, !.compactResult = "timeout"])
AutoCompactSubmit ==
    /\ r.head = 0 /\ r.draft = "Empty"
    /\ (Ready /\ r.terminal = r.turn /\ r.turn > 0) \/ Mode = "ready-busy-compact"
    /\ r' = [r EXCEPT !.compactPending = FALSE, !.compacts = @ + 1,
                     !.compactFence = CompactCompletion, !.compactReady = FALSE,
                     !.phase = "Running", !.turn = @ + 1, !.tail = "assistant", !.awake = FALSE,
                     !.badCompact = @ \/ r.phase # "Idle" \/ r.terminal # r.turn,
                     !.badContinuation = @ \/ (Suppressed /\ r.softStage < 5)]
CompactSubmit ==
    /\ r.compactPending /\ r.compactEpoch = r.epoch
    /\ IF DiscordCompact
          THEN /\ r.compactKeys = 1
               /\ r' = RecordCompactStep([r EXCEPT !.compactPending = FALSE, !.compacts = 1,
                                 !.compactKeys = 2, !.compactKeyEpoch = r.epoch,
                                 !.compactResult = "sent"])
          ELSE AutoCompactSubmit
\* A local command finishes without a native assistant/turn-duration record.
CompactCompletionEvidence ==
    /\ ~r.compactEvidence /\ r.compactEpoch = r.epoch
    /\ IF DiscordCompact
          THEN /\ r.compactKeys = 2 /\ r.compactResult \in {"sent", "unknown"}
               /\ r' = RecordCompactStep([r EXCEPT !.compactEvidence = TRUE])
          ELSE /\ CompactCompletion /\ r.compactFence
               /\ r' = [r EXCEPT !.compactEvidence = TRUE, !.phase = "Idle", !.tail = "local-output"]
FinishSelfCompactFence ==
    /\ r.compactFence /\ r.compactEvidence /\ r.compactEpoch = r.epoch
    /\ Mode # "ready-compact-no-completion"
    /\ r' = [r EXCEPT !.compactFence = FALSE, !.compactReady = TRUE, !.awake = TRUE]
\* #8081 Herdr: a relaunch is a new execution generation over the same pane; its old footer stays.
HerdrRelaunch ==
    /\ HerdrFooter /\ r.relaunches > 0 /\ r.restarts = 0
    /\ r' = [r EXCEPT !.relaunches = @ - 1, !.epoch = @ + 1, !.phase = "Booting",
                     !.needsStart = TRUE, !.started = FALSE, !.observed = "Unknown",
                     !.turn = 0, !.terminal = 0, !.tail = "none", !.restored = "no",
                     !.continuing = FALSE, !.awake = TRUE]
\* A dialog covers the composer before any reservation; its dismissal wakes the held watch.
HerdrDialogOpens ==
    /\ (HerdrFooter \/ SharedExpiry) /\ r.herdrDialogs > 0 /\ r.head = 0
    /\ r' = [r EXCEPT !.herdrDialogs = 0, !.modalOpen = TRUE]
HerdrDialogCloses ==
    /\ (HerdrFooter \/ SharedExpiry) /\ r.modalOpen
    /\ r' = [r EXCEPT !.modalOpen = FALSE, !.awake = TRUE]
SharedExpiryQuiet == r.sharedWindow /\ Unproven /\ ~Ready
SharedExpiryRequiet ==
    /\ r.q[1] = "queued" /\ ~r.sharedWindow /\ Unproven /\ ~Ready
    /\ r' = [r EXCEPT !.sharedWindow = TRUE]
SharedExpirySourceMoved ==
    /\ r.q[1] = "queued" /\ SharedExpiryQuiet
    /\ r' = [r EXCEPT !.q[1] = "held", !.epoch = @ + 1, !.phase = "Booting", !.observed = "Unknown"]
SharedExpiryConfirmedTurn ==
    /\ r.q[1] = "queued" /\ SharedExpiryQuiet
    /\ r' = [r EXCEPT !.q[1] = "held", !.phase = "Running", !.observed = "Running",
                     !.turn = @ + 1, !.tail = "assistant"]
SharedExpirySettle ==
    /\ r.q[1] = "queued" /\ SharedExpiryQuiet
    /\ r' = [r EXCEPT !.q[1] = IF SharedExpiryBefore /\ r.staleFooter THEN "held" ELSE "refused"]
SharedExpiryProof ==
    /\ r.q[1] = "refused" /\ r.restored = "floor"
    /\ r' = [r EXCEPT !.restored = "passed"]
SharedExpiryNext ==
    \/ SharedExpiryRequiet \/ SharedExpirySourceMoved \/ SharedExpiryConfirmedTurn \/ SharedExpirySettle
    \/ SharedExpiryProof \/ HerdrDialogOpens \/ HerdrDialogCloses \/ Submit
    \/ (\E i \in Ids : Prepare(i) \/ Receipt(i))
SharedExpiryFairness ==
    /\ WF_r(SharedExpiryRequiet) /\ WF_r(SharedExpirySettle) /\ WF_r(SharedExpiryProof)
    /\ WF_r(HerdrDialogCloses) /\ WF_r(Submit) /\ (\A i \in Ids : WF_r(Prepare(i)) /\ WF_r(Receipt(i)))
ExistingNext == HerdrRelaunch \/ HerdrDialogOpens \/ HerdrDialogCloses \/ AdoptAwaitedClear \/ RefuseAwaitedClear \/ RepairClearCertificate \/ InvalidateObservedCertificate \/ RestartClaimed \/ ClearRetire \/ CloseModal \/ WatchModal \/ WatchHeld \/ ChangeClearPending \/ PublishClearFile \/ CompactCompletionEvidence \/ FinishSelfCompactFence \/ PollDialog \/ PermissionRecord \/ SessionStart \/ Finish \/ Observe \/ Stop \/ OldStop \/ RecoverDraft \/ HumanClears \/
        CompactApprove \/ CompactReplaceExecution \/ CompactRefuse \/ CompactWriteText \/ CompactResultUnknown \/ CompactReadinessTimeout \/
        SuppressStop \/ SoftSummary \/ LateAssistant \/
        NativeStart \/ Revoke \/ Submit \/ Restart \/ CompactSubmit \/ IdleWake \/ PersonTurn \/ PermissionMarker \/
        PreRestartSend \/ PersonLateSubmit \/ LateRecord \/ LostStart \/ RowEnd \/
        (\E i \in Ids : Hold(i) \/ Expire(i) \/ Prepare(i) \/ SelectBusy(i) \/ BusyInject(i) \/ BusyPublish(i) \/ ReexposeBusy(i) \/ BusyAbsorb(i) \/ BusyConsume(i) \/ Receipt(i) \/ Replay(i))
ExistingFairness == WF_r(HerdrDialogCloses) /\ WF_r(AdoptAwaitedClear) /\ WF_r(RefuseAwaitedClear) /\ WF_r(RepairClearCertificate) /\ WF_r(InvalidateObservedCertificate) /\ WF_r(RestartClaimed) /\ WF_r(ClearRetire) /\ (ResumeHistory \/ WF_r(Restart)) /\ WF_r(CloseModal) /\ WF_r(WatchModal) /\ WF_r(WatchHeld) /\ WF_r(ChangeClearPending) /\ WF_r(PublishClearFile) /\ WF_r(CompactCompletionEvidence) /\ WF_r(FinishSelfCompactFence) /\ WF_r(PollDialog) /\ WF_r(PermissionRecord) /\ WF_r(SessionStart) /\ WF_r(Finish) /\ WF_r(Observe) /\ WF_r(Stop) /\
            WF_r(SuppressStop) /\ WF_r(SoftSummary) /\ WF_r(LateAssistant) /\
            WF_r(RecoverDraft) /\ WF_r(HumanClears) /\ WF_r(NativeStart) /\
            WF_r(Revoke) /\ WF_r(Submit) /\ WF_r(CompactSubmit) /\ WF_r(LateRecord) /\ WF_r(PreRestartSend) /\ WF_r(RowEnd) /\
            (\A i \in Ids : WF_r(Hold(i)) /\ WF_r(Expire(i)) /\ WF_r(Prepare(i)) /\
                    WF_r(SelectBusy(i)) /\ WF_r(BusyInject(i)) /\ WF_r(BusyPublish(i)) /\ WF_r(BusyAbsorb(i)) /\ WF_r(BusyConsume(i)) /\ WF_r(Receipt(i)))
Next == IF SharedExpiry THEN SharedExpiryNext ELSE ExistingNext
Fairness == IF SharedExpiry THEN SharedExpiryFairness ELSE ExistingFairness
Spec == Init /\ [][Next]_r /\ Fairness
TypeOK ==
    /\ r.q \in [Ids -> {"queued", "held", "prepared", "busy-selected", "busy-written", "native-queued", "sent", "done", "retained", "refused"}]
    /\ r.restored \in {"no", "floor", "passed"} /\ r.notices \in [Ids -> 0..2]
    /\ r.lag \in {"none", "both", "transcript"} /\ r.inflight \in BOOLEAN
    /\ r.effects \in [Ids -> 0..2] /\ r.writes \in [Ids -> 0..2] /\ r.head \in 0..N
    /\ r.phase \in {"Booting", "Idle", "Running"}
    /\ r.dialogKeys \in 0..1 /\ r.permissionStage \in 0..3
NoUnsafeClearRetire == ~r.badClear
ClearCursorPreserved == r.oldCursor = 7
ClearAtomic == ClearPreSource => (~r.filePublished => r.oldBinding)
NoModalOpenWake == ~r.badModalWake
ModalCloseEventuallySends == ModalWatch => ((r.modalHeld /\ ~r.modalOpen) ~> (r.effects[1] = 1))
NoDuplicate == \A i \in Ids : r.effects[i] <= 1 /\ r.writes[i] <= 1
NoSilentLoss == \A i \in Ids : r.q[i] = "done" => r.effects[i] = 1
NoIdleRunningInjection == ~r.badIdleRunning
NoHumanDraftExecution == ~r.badDraft
ManagedDraftPreserved == ManagedStash =>
    (r.human /\ r.draft = "Person" /\
     r.stashRoundTrips = Cardinality({i \in Ids : r.effects[i] > 0}))
NoEarlyInput == ~r.badEarly
TrustNoEnterOnNo == ~r.trustNoEnter
TrustConfirmAtMostOnce == r.dialogKeys <= 1
TrustNoPayloadBeforeConfirm == Trust =>
    (r.dialog # "Dismissed" => \A i \in Ids : r.writes[i] = 0)
TrustConfirmedEventuallySends == Trust => (r.dialog = "Dismissed" ~> r.writes[1] = 1)
NoClearAuthorityViolation == ~r.badClear
CompactAfterStopIdle == ~r.badCompact
CompactKeysUseApprovedExecution == r.compactKeys > 0 => r.compactKeyEpoch = r.compactEpoch
CompactAtMostOnce == r.compacts <= 1 /\ r.compactKeys <= 2
CompactUnverifiedNoKey == r.compactEpoch = 0 => r.compactKeys = 0
CompactRefusalNoKey == r.compactResult \in {"refused", "timeout"} => r.compactKeys = 0
CompactCompletedOnApprovedExecution == DiscordCompact /\ r.compactEvidence =>
    (r.compactKeys = 2 /\ r.compactEpoch = r.epoch)
CompactNoSyntheticTurn == r.compactPreservesTurn
NoContinuationEarlyInput == ~r.badContinuation
BusyKeyPlanPreserved == \A i \in Ids : r.busyWrites[i] > 0 =>
    (r.route[i] = "busy" /\ r.busyWrites[i] = 1 /\ r.busyKeys[i] = "paste,Enter")
ClearHeldEventuallySends == ClearHeld => ((r.heldOnce /\ r.draft = "Empty") ~> (r.effects[1] = 1))
PendingEventuallyExecutes == \A i \in Ids : (r.q[i] \in {"queued", "held", "prepared", "busy-selected", "busy-written", "native-queued"}) ~> (r.effects[i] >= 1)
CompactEventuallyExecutes == r.compactPending ~> (r.compacts = 1)
SelfCompactEventuallyReleases == (r.compacts = 1 /\ r.compactEvidence) ~> (\E i \in Ids : r.writes[i] > 0)
BusyEventuallyQueues == Busy => <>(r.busyWrites[1] = 1)
ClearAdoptionBeforeKey == Dual =>
    (\A i \in Ids : r.writes[i] > 0 => (r.adopted /\ ~r.awaitingAdoption))
ClearRefusalKeepsOriginal == (Dual /\ r.adoptionRefused /\ ~r.adopted) =>
    (r.oldBinding /\ (\A i \in Ids : r.writes[i] = 0 /\ r.q[i] \in {"queued", "held", "prepared"}))
LedgerRejectedNoKey == (Dual /\ ~r.ledgerCurrent) => (\A i \in Ids : r.writes[i] = 0)
PublicReadyDoesNotAdopt == (Dual /\ Ready /\ r.awaitingAdoption) => r.oldBinding
PublicLedgerReadyEventually == (Dual /\ r.ledgerCurrent) => <>Ready
InvalidCertificateEventuallyHeld == (Dual /\ r.ledgerCurrent /\ ~r.diskCurrent) =>
    <>(r.adoptionRefused /\ r.q[1] = "held")
LedgerRejectedEventuallyHeld == (Dual /\ ~r.ledgerCurrent) => <>(r.q[1] = "held")
CurrentReadyRequiresCertificate == (CurrentClear /\ Ready) => (r.ledgerCurrent /\ r.diskCurrent)
CurrentNoKeyWithoutCertificate == CurrentClear =>
    (\A i \in Ids : r.writes[i] > 0 => (r.diskCurrent /\ r.adopted /\ ~r.awaitingAdoption))
CurrentInvalidKeepsOriginal == (CurrentClear /\ ~r.diskCurrent) =>
    (r.oldBinding /\ (\A i \in Ids : r.writes[i] = 0))
CurrentToctouNoKey == (CurrentToctou /\ r.certificateChanged) =>
    (r.certificateObserved /\ r.oldBinding /\ (\A i \in Ids : r.writes[i] = 0))
CurrentReadyEventually == (Mode = "ready-current-clear-valid") => <>Ready
CurrentBlockedEventuallyHeld == (CurrentClear /\ ~r.diskCurrent) => <>(r.q[1] = "held")
CurrentObservedProofLosesCertificate == CurrentToctou =>
    <>(r.certificateObserved /\ r.certificateChanged /\ r.q[1] = "held")
\* A retained original took no key, owes exactly one resend ask, and never leaves custody again.
RetainedOnce == \A i \in Ids : r.notices[i] <= 1 /\ (r.notices[i] = 1 <=> r.q[i] = "retained")
    /\ (r.q[i] = "retained" => r.writes[i] = 0 /\ r.effects[i] = 0)
ExpiryOnlyUnproven == ~r.badExpire
\* #8081: no key goes on an older execution generation's reservation, nor under a dialog.
NoStaleReservationKey == ~r.badStaleKey
NoModalKey == ~r.badModalKey
SharedExpiryPreservesHolds == SharedExpiry =>
    /\ (r.epoch # 1 \/ r.observed = "Running") => r.q[1] = "held"
    /\ r.q[1] = "refused" => r.writes[1] = 0
SharedExpiryReleasesFront == SharedExpiry =>
    /\ SharedExpiryQuiet ~> (r.q[1] = "refused" \/ r.epoch # 1 \/ r.observed = "Running")
    /\ \A i \in Ids \ {1} : (r.q[1] = "refused") ~> (r.effects[i] = 1)
PendingEventuallySettles == \A i \in Ids : (r.q[i] \in {"queued", "held", "prepared"}) ~> (r.effects[i] >= 1 \/ r.q[i] = "retained")
\* After a daemon restart an idle session with an empty composer still takes an input.
RestartedIdleEventuallyReceives == (IdleRestart \/ ResumeRestartRestored \/ ResumeRestartUnrecorded) =>
    ((r.epoch > 1 /\ r.phase = "Idle" /\ r.draft = "Empty") ~> (\E i \in Ids : r.effects[i] >= 1))
\* #8161: an idle pane that outlived the daemon restart, with nothing unsettled, eventually takes input.
RestartIdleEventuallyReceives == RestartIdle =>
    ((r.restored = "floor" /\ r.restarts = 0 /\ r.phase = "Idle" /\ r.draft = "Empty" /\
      ~r.inflight /\ r.lag = "none" /\ r.oldIncarnation /\ r.preSends = 0)
     ~> (\E i \in Ids : r.effects[i] >= 1))
ResumedIdleEventuallyReceives == ResumeHistory =>
    ((r.started /\ r.phase = "Idle" /\ r.draft = "Empty") ~> (\E i \in Ids : r.effects[i] >= 1))
=============================================================================
