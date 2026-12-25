----------------------------- MODULE RoutineRun -----------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Mode, Policy, OncePerWindow

VARIABLE s
vars == <<s>>
Runs == 1..2
Windows == {2, 4}
WindowEnd == [slot \in 0..4 |-> IF slot \in {1, 3} THEN slot + 1 ELSE 0]
CanCheck == ~OncePerWindow \/ (WindowEnd[s.now] # 0 /\ s.now >= s.quietUntil)
PreparedTarget == IF s.mode \in {"thread", "default"} THEN s.run ELSE 0
ScreenReconcile == Policy \in {"screen_reconcile_before", "screen_reconcile_fixed"}
ScreenMode == Policy = "screen_fixed" \/ ScreenReconcile
ReconcileMode == ScreenReconcile \/ Policy \in {"reconcile_before", "reconcile_fixed"}
AgentOwnerRequired == s.mode \in {"channel", "thread", "default"}
OwnerStates == {"unreconciled", "restart_pending", "ready"}
StartOwnerStates == IF ReconcileMode /\ ~ScreenReconcile THEN OwnerStates ELSE {"ready"}
OwnerEligible == ~AgentOwnerRequired \/ s.owner = "ready"
RunLimit == IF ReconcileMode THEN 1 ELSE 2
Nodes == {"node_a", "node_b"}
StartNodes == IF ReconcileMode THEN Nodes ELSE {"node_a"}
StartModes == IF Mode = "reconcile_modes"
              THEN {"channel", "thread", "default", "script", "agentless"} ELSE {Mode}
ScreenGenerationLimit == IF ScreenReconcile THEN 1 ELSE 2
WakeWatch == Policy \in {"node_once_expiry", "late_submit", "expire_admitted"}
Deadline == 3
LivePhases == {"claimed", "ready", "submitted", "admitted", "screen_wait", "screen_ready", "screen_resuming"}
PreSubmit == {"claimed", "ready"}
BeforeDeadline == ~WakeWatch \/ s.now < Deadline

Init ==
    \E owner \in StartOwnerStates, node \in StartNodes, mode \in StartModes:
    s = [mode |-> mode, run |-> 0, phase |-> "due", now |-> 0, seen |-> 0, quietUntil |-> 0,
         pending |-> 0, pendingEnd |-> 0, lateCheck |-> FALSE, checked |-> {},
         fires |-> [end \in Windows |-> 0], duplicateDetection |-> FALSE,
         posts |-> [run \in Runs |-> 0], target |-> [run \in Runs |-> 0],
         outcome |-> [run \in Runs |-> "none"], commit |-> 0, requiredUntil |-> 0,
         executor |-> "", placementAtClaim |-> "", closed |-> "none",
         submittedAt |-> 0, notice |-> [run \in Runs |-> "none"],
         receipts |-> {}, retried |-> {}, priorProgress |-> <<0, 0>>,
         screenGeneration |-> 0, screenRun |-> 0, screenDone |-> {}, screenClaims |-> {},
         screenCheckpoint |-> 0, screenConsumed |-> 0, screenExpired |-> FALSE,
         owner |-> owner, assignedNode |-> node, dueSlot |-> 1, slotClaims |-> [slot \in Runs |-> 0],
         unreadyDueClaim |-> FALSE, unreadyResumeClaim |-> FALSE, screenIntakes |-> 0]

Advance == ~ReconcileMode /\ s.now < 4 /\ s' = [s EXCEPT !.now = @ + 1]
PlacedNode == IF ReconcileMode THEN s.assignedNode ELSE IF s.run = 0 THEN "node_a" ELSE "node_b"
ResumeNode == IF ScreenReconcile THEN s.assignedNode ELSE s.placementAtClaim
OwnerReady ==
    /\ s.owner # "ready"
    /\ s' = [s EXCEPT !.owner = "ready"]

ClaimAt(node) ==
    /\ node = PlacedNode
    /\ s.phase = "due" /\ s.run < RunLimit /\ s.closed = "none"
    /\ (~WakeWatch \/ s.now < Deadline)
    /\ (OwnerEligible \/ Policy = "reconcile_before")
    /\ s' = [s EXCEPT !.run = @ + 1, !.phase = "claimed",
                      !.slotClaims[s.dueSlot] = @ + 1,
                      !.unreadyDueClaim = @ \/ ~OwnerEligible,
                      !.executor = node, !.placementAtClaim = PlacedNode,
                      !.priorProgress = <<s.seen, s.quietUntil>>, !.screenGeneration = 0, !.screenExpired = FALSE]
Claim == \E node \in Nodes: ClaimAt(node)

SkipCheck ==
    /\ s.phase = "claimed" /\ ~CanCheck /\ (~ScreenMode \/ s.screenGeneration = 0)
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "skipped"]

Check ==
    /\ s.phase = "claimed" /\ CanCheck /\ (~ScreenMode \/ s.screenGeneration = 0)
    /\ (~WakeWatch \/ s.now < Deadline)
    /\ \E detection \in 0..2:
        LET emits == ((s.mode \notin {"script", "agentless"} /\ ~ScreenMode) \/ Policy = "script_agent")
                    /\ (IF WakeWatch THEN detection # 0 ELSE detection \notin {0, s.seen})
        IN s' = [s EXCEPT !.checked = @ \cup {s.now}, !.lateCheck = @ \/ s.now < s.requiredUntil,
                          !.phase = IF emits THEN "ready" ELSE "terminal",
                          !.outcome[s.run] = IF emits THEN @ ELSE IF WakeWatch THEN "skipped" ELSE "script",
                          !.pending = detection,
                          !.pendingEnd = IF OncePerWindow THEN WindowEnd[s.now] ELSE 0]

Rollback ==
    /\ s.phase \in PreSubmit
    /\ \E result \in {"failed", "interrupted", "paused"}:
         s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = result]

PostPrompt(status) ==
    /\ s.phase = "ready" /\ s.notice[s.run] = "none"
    /\ s' = [s EXCEPT !.notice[s.run] = status,
                      !.posts[s.run] = IF Policy = "post_starts_turn" THEN @ + 1 ELSE @]
PostPromptOk == PostPrompt("ok")
PostPromptFailed == PostPrompt("failed")

SubmitTurn ==
    /\ s.phase = "ready" /\ (BeforeDeadline \/ Policy = "late_submit")
    /\ (Policy # "block_after_post_failure" \/ s.notice[s.run] # "failed")
    /\ s' = [s EXCEPT !.phase = "submitted", !.submittedAt = s.now]

AdmitTurn ==
    /\ s.phase = "submitted" /\ s.run \notin s.receipts
    /\ s' = [s EXCEPT !.phase = "admitted", !.posts[s.run] = @ + 1,
                      !.receipts = @ \cup {s.run},
                      !.target[s.run] = IF Policy = "shared_thread" THEN 1
                                        ELSE IF Policy = "primary_fallback" THEN 0
                                        ELSE PreparedTarget]

AdmitTurnRefused ==
    /\ s.phase = "submitted"
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "failed",
                      !.seen = IF Policy = "refusal_consumes_progress" THEN s.pending ELSE @,
                      !.quietUntil = IF Policy = "refusal_consumes_progress" THEN s.pendingEnd ELSE @]

RecoverInterrupted ==
    /\ s.phase \in {"submitted", "admitted"}
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "interrupted"]

Expire ==
    /\ WakeWatch /\ s.closed = "none" /\ s.now >= Deadline
    /\ s.phase \in ({"due", "terminal"} \cup PreSubmit)
        \/ (Policy = "expire_admitted" /\ s.phase = "admitted")
    /\ IF s.phase \in LivePhases
       THEN s' = [s EXCEPT !.phase = "terminal", !.closed = "expired", !.outcome[s.run] = "expired"]
       ELSE s' = [s EXCEPT !.phase = "terminal", !.closed = "expired"]

CommitTurnStarted ==
    /\ (s.phase = "admitted" \/ (Policy = "commit_without_receipt" /\ s.phase = "ready"))
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "input_enqueued",
                      !.closed = IF WakeWatch THEN "completed" ELSE @,
                      !.commit = s.pending, !.requiredUntil = s.pendingEnd,
                      !.seen = IF Policy = "drop_checkpoint" THEN @ ELSE s.pending,
                      !.quietUntil = IF Policy = "drop_quiet" THEN @ ELSE s.pendingEnd,
                      !.fires = IF s.pendingEnd = 0 THEN @
                                ELSE [@ EXCEPT ![s.pendingEnd] = @ + 1],
                      !.duplicateDetection = @ \/ s.pending = s.commit]

ReplayOrigin ==
    /\ s.run > 0 /\ s.phase = "terminal" /\ s.outcome[s.run] = "interrupted"
    /\ s.run \in s.receipts /\ s.run \notin s.retried
    /\ s' = [s EXCEPT !.retried = @ \cup {s.run},
                      !.posts[s.run] = IF Policy = "resend" THEN @ + 1 ELSE @]

NextRun == s.phase = "terminal" /\ s.run < RunLimit /\ s.closed = "none"
    /\ s' = [s EXCEPT !.phase = "due", !.dueSlot = @ + 1]

AskScreen ==
    /\ ScreenMode /\ s.phase = "claimed"
    /\ s.screenGeneration < ScreenGenerationLimit
    /\ s' = [s EXCEPT !.phase = "screen_wait", !.screenRun = s.run,
              !.screenGeneration = @ + 1, !.screenCheckpoint = s.screenGeneration + 1,
              !.screenExpired = FALSE]
CompleteScreen ==
    /\ s.phase = "screen_wait" /\ ~s.screenExpired
    /\ \E owner \in (IF ScreenReconcile THEN OwnerStates ELSE {s.owner}),
          node \in (IF ScreenReconcile THEN Nodes ELSE {s.assignedNode}):
        s' = [s EXCEPT !.phase = "screen_ready", !.screenDone = @ \cup {<<s.run, s.screenGeneration>>},
                     !.owner = owner, !.assignedNode = node]
ExpireScreen ==
    /\ s.phase \in {"screen_wait", "screen_ready"}
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "expired",
              !.screenExpired = TRUE]
ResumeClaimAt(node) ==
    /\ s.phase = "screen_ready"
    /\ node = ResumeNode
    /\ (OwnerEligible \/ Policy = "screen_reconcile_before")
    /\ <<s.run, s.screenGeneration>> \in s.screenDone
    /\ <<s.run, s.screenGeneration>> \notin s.screenClaims
    /\ s' = [s EXCEPT !.phase = "screen_resuming",
              !.screenClaims = @ \cup {<<s.run, s.screenGeneration>>},
              !.screenConsumed = s.screenCheckpoint, !.executor = node, !.placementAtClaim = ResumeNode,
              !.screenIntakes = @ + 1, !.unreadyResumeClaim = @ \/ ~OwnerEligible]
ResumeClaim == \E node \in Nodes: ResumeClaimAt(node)
ResumeTick ==
    /\ s.phase = "screen_resuming"
    /\ s' = [s EXCEPT !.phase = "claimed"]
RecoverScreenInterrupted ==
    /\ s.phase = "screen_resuming" \/ (ScreenMode /\ s.phase = "claimed" /\ s.screenGeneration > 0)
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "interrupted"]
FinishScreenRun ==
    /\ ScreenMode /\ s.phase = "claimed" /\ s.screenGeneration > 0
    /\ s' = [s EXCEPT !.phase = "terminal", !.outcome[s.run] = "script"]
ScreenWork == FinishScreenRun \/ AskScreen \/ CompleteScreen \/ ExpireScreen \/ ResumeClaim \/ ResumeTick \/ RecoverScreenInterrupted

Work == ScreenWork \/ SkipCheck \/ Check \/ Rollback \/ SubmitTurn \/ AdmitTurn \/ AdmitTurnRefused
        \/ RecoverInterrupted \/ Expire \/ CommitTurnStarted
Next == Advance \/ OwnerReady \/ Claim \/ Work \/ PostPromptOk \/ PostPromptFailed \/ NextRun \/ ReplayOrigin
Spec == Init /\ [][Next]_vars /\ WF_vars(Work)
ReconcileSpec == Spec /\ WF_vars(Claim)

NoDuplicateInput == \A run \in Runs: s.posts[run] <= 1
NoticeNeverAdmits ==
    \A run \in Runs: s.posts[run] > 0 => run \in s.receipts
SuccessRequiresAdmission ==
    \A run \in Runs: s.outcome[run] = "input_enqueued" => run \in s.receipts
AdmissionDisposition ==
    \A run \in s.receipts: s.outcome[run] \in {"input_enqueued", "interrupted"}
                            \/ (s.run = run /\ s.phase = "admitted")
NoProgressBeforeCompletion ==
    s.run > 0 /\ s.outcome[s.run] # "input_enqueued" =>
        <<s.seen, s.quietUntil>> = s.priorProgress
FailedNoticeKeepsSubmitEnabled ==
    s.phase = "ready" /\ s.notice[s.run] = "failed" /\ BeforeDeadline => ENABLED SubmitTurn
CheckpointCommitted == s.seen = s.commit
ReceiptHasExpectedTarget ==
    \A run \in Runs: s.posts[run] > 0 => s.target[run] = IF s.mode \in {"thread", "default"} THEN run ELSE 0
ScriptHasNoAgentInput == s.mode \in {"script", "agentless"} => (\A run \in Runs: s.posts[run] = 0)
WindowQuietHasNoCheck == ~s.lateCheck
WindowClosedHasNoCheck == OncePerWindow => s.checked \subseteq {1, 3}
WindowAtMostOneInput == \A end \in Windows: s.fires[end] <= 1
WindowConsecutiveIdsFireOnce == ~s.duplicateDetection
PlacementAtClaimMatches == s.executor = s.placementAtClaim
WakeClosesWithSuccess ==
    WakeWatch => (s.closed = "completed") = (\E run \in Runs: s.outcome[run] = "input_enqueued")
WakeSubmitsBeforeExpiry ==
    WakeWatch /\ (s.phase \in {"submitted", "admitted"} \/ s.closed = "completed") =>
        s.submittedAt < Deadline
ClaimEventuallyTerminates == (s.phase \in LivePhases) ~> (s.phase = "terminal")

SameRunOnResume == s.phase \in {"screen_wait", "screen_ready", "screen_resuming"} => s.run = s.screenRun
ScreenClaimHasCompletion == s.screenClaims \subseteq s.screenDone
ScreenCheckpointPreserved == s.phase = "screen_resuming" => s.screenConsumed = s.screenCheckpoint
ScreenNoOrdinaryInput == ScreenMode => s.receipts = {}
ScreenPlacementHeld == s.phase \in {"screen_wait", "screen_ready", "screen_resuming"} => s.executor = s.placementAtClaim
NoUnreadyDueClaim == ~s.unreadyDueClaim
NoUnreadyResumeClaim == ~s.unreadyResumeClaim
AtMostOneClaimPerSlot == \A slot \in Runs: s.slotClaims[slot] <= 1
UnclaimedSlotHasNoRun == s.phase = "due" =>
    /\ s.run = s.dueSlot - 1
    /\ s.slotClaims[s.dueSlot] = 0
    /\ s.outcome[s.dueSlot] = "none"
NoDuplicateScreenResume == s.screenIntakes = Cardinality(s.screenClaims)
ReadyLocalClaimEnabled == s.phase = "due" /\ OwnerEligible => ENABLED ClaimAt(PlacedNode)
NoNonlocalClaim == \A node \in Nodes: node # PlacedNode => ~ENABLED ClaimAt(node)
ReadyLocalResumeEnabled == s.phase = "screen_ready" /\ OwnerEligible =>
    ENABLED ResumeClaimAt(ResumeNode)
NoNonlocalResume == \A node \in Nodes: node # ResumeNode => ~ENABLED ResumeClaimAt(node)
ReadyDueEventuallyClaimed == \A slot \in Runs:
    (s.phase = "due" /\ s.dueSlot = slot /\ OwnerEligible)
        ~> (s.slotClaims[slot] = 1)
ReadyScreenEventuallySettles == \A run \in Runs, generation \in Runs:
    (s.phase = "screen_ready" /\ s.run = run /\ s.screenGeneration = generation /\ OwnerEligible)
        ~> (<<run, generation>> \in s.screenClaims \/ s.outcome[run] = "expired")
=============================================================================
