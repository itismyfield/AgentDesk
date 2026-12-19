--------------------- MODULE HerdrWatcherCompletion ---------------------
\* InputOwnership.TurnEnds and MailboxReleases split at the watcher terminal boundary.
\* NativeCompletionRecord's native custody stays with the native recorder.
EXTENDS Naturals
CONSTANTS Mode, Scenario

VARIABLE st
vars == <<st>>

\* The exact fallback cases have a Some(0) prelaunch coordinate and a positive suffix start.
ExactCases == {"StoredAtFrameStart", "StoredInside"}
RejectedCases == {"OtherExecution", "OtherTurn", "OtherFile", "OtherSource", "UnpinnedFile",
                  "MissingStart", "OtherWatcherNonce", "Ownerless", "OrdinaryAtFrameEnd",
                  "StoredAtFrameEnd", "StoredBeforeFrame", "StoredInBufferedTail",
                  "NonPrelaunchBeforeFrame", "MissingOrdinaryStart", "OtherRelayOwner",
                  "OtherRuntime"}
FrameCases == IF Scenario = "Boundaries"
              THEN ExactCases \cup RejectedCases \cup {"OrdinaryInside"}
              ELSE ExactCases
StrictFailures == {"HandleMissing", "Paused", "PausedLive", "Unknown", "DoneWithoutOwnership"}
PersistentFailures == {"Paused", "PausedLive", "Unknown"}
\* A native-input turn: the watcher terminal defers to native settlement, which never lands.
NativeDeferred == Scenario \in {"NativeStall", "NativeStallSuccessor", "LateOutput"}
\* "NativeHold" leaves the stalled lease; "NativeRelease" releases the exact custody actor's lease.
ReleasesStall == Mode \in {"NativeRelease", "IgnoreActor", "VerifiedClosed"}
LateOutput == Scenario = "LateOutput"
Actors == IF Scenario = "NativeStallSuccessor" THEN {"Same", "Successor"} ELSE {"Same"}

Init == \E proof \in FrameCases, actor \in Actors :
    st = [host |-> "Busy", source |-> "Prelaunch", proof |-> proof, frame |-> "Unread",
          lease |-> TRUE, priorPosts |-> 0, front |-> "Queued", nextPosts |-> 0,
          probes |-> 0, deadline |-> "Far", recheck |-> "None", wake |-> FALSE,
          runtime |-> "Live", restarted |-> FALSE, actor |-> actor,
          outputResumed |-> FALSE, control |-> FALSE, inflight |-> TRUE, receipt |-> "None"]

NativeHandoff ==
    /\ st.runtime = "Live" /\ st.source = "Prelaunch"
    /\ st' = [st EXCEPT !.source = "Transcript"]

HostGoesIdle ==
    /\ st.runtime = "Live" /\ st.source = "Transcript" /\ st.host = "Busy"
    \* The presence transition supplies no queue wake while the lease exists.
    /\ st' = [st EXCEPT !.host = "Idle"]

PublishPriorAnswer ==
    /\ st.runtime = "Live" /\ st.source = "Transcript" /\ st.priorPosts = 0
    /\ st' = [st EXCEPT !.priorPosts = @ + 1]

OwnerHoldsFront ==
    /\ st.runtime = "Live" /\ st.host = "Idle" /\ st.lease /\ st.front = "Queued"
    /\ st' = [st EXCEPT !.front = "Held"]

FrameHasAuthority ==
    \/ st.proof = "OrdinaryInside"
    \/ Mode # "Before" /\ st.proof \in ExactCases
    \/ Mode = "IgnoreIdentity" /\ st.proof \in {"OtherExecution", "OtherTurn", "OtherFile"}

WatcherReadsFrame ==
    /\ st.runtime = "Live" /\ st.source = "Transcript"
    /\ st.frame = "Unread"
    /\ st' = [st EXCEPT !.frame = IF FrameHasAuthority THEN "Submitted" ELSE "Rejected"]

ProbeBackstop ==
    /\ st.runtime = "Live" /\ st.lease /\ st.deadline = "Far"
    /\ \/ st.frame = "Rejected"
       \/ NativeDeferred /\ st.frame = "Submitted"
    /\ st.priorPosts = 1
    /\ st' = [st EXCEPT !.probes = @ + 1,
                        !.deadline = IF st.probes = 1 THEN "Pulled" ELSE @]

\* The stall scenario's strict recheck keeps proving Done: screen Idle, transcript closed.
ExtendStrictDeadline ==
    /\ ~NativeDeferred /\ st.runtime = "Live" /\ st.deadline = "Pulled"
    /\ \E reason \in StrictFailures :
        st' = [st EXCEPT !.deadline = "Extended1800", !.probes = 0, !.recheck = reason]

\* A successful strict recheck can still leave native custody in charge.
KeepNativeCustody ==
    /\ (Scenario = "Boundaries" \/ NativeDeferred) /\ st.runtime = "Live" /\ st.deadline = "Pulled"
    /\ st' = [st EXCEPT !.deadline = "NativeCustody", !.recheck = "NativeInput"]

NaturalDeadlineRechecks ==
    /\ st.runtime = "Live" /\ st.deadline = "Extended1800"
    /\ st' = [st EXCEPT !.deadline = IF st.recheck \in PersistentFailures
                                       THEN "RetryFar" ELSE "BackstopTerminal"]

RetryFarDeadline ==
    /\ st.runtime = "Live" /\ st.deadline = "RetryFar"
    /\ st' = [st EXCEPT !.deadline = "Extended1800"]

\* After the native re-offers, the stalled lease is released only for the exact custody actor
\* and only while the strict recheck still proves the turn Done.
NativeStallRelease ==
    /\ Scenario # "ClosedIdleLease"
    /\ ~LateOutput /\ ReleasesStall /\ st.runtime = "Live" /\ st.deadline = "NativeCustody" /\ st.lease
    /\ st.host = "Idle" /\ st.priorPosts = 1
    /\ (Mode = "IgnoreActor" \/ st.actor = "Same")
    /\ st' = [st EXCEPT !.deadline = "NativeReleased"]

ResumeDuringRelease ==
    /\ LateOutput /\ st.deadline = "NativeCustody" /\ ~st.outputResumed
    /\ st' = [st EXCEPT !.outputResumed = TRUE, !.deadline = "FinalCheck"]

RefuseRelease ==
    /\ st.deadline = "FinalCheck"
    /\ st' = [st EXCEPT !.deadline = "Refused", !.control = (Mode = "AdmitBeforeCheck")]

ReconcileAfterRefusal ==
    /\ st.deadline = "Refused"
    /\ st' = [st EXCEPT !.deadline = "Reconciled", !.lease = ~st.control,
                        !.inflight = ~st.control, !.receipt = IF st.control THEN "Failed" ELSE @]

NativeCompletes ==
    /\ st.deadline = "Reconciled" /\ st.lease /\ st.inflight /\ ~st.control
    /\ st' = [st EXCEPT !.deadline = "NativeCompleted", !.lease = FALSE,
                        !.inflight = FALSE, !.receipt = "Completed", !.wake = TRUE]

TerminalAvailable == \/ st.frame = "Submitted" /\ ~NativeDeferred
                     \/ st.deadline \in {"BackstopTerminal", "NativeReleased", "NativeCompleted"}
CanonicalRelease ==
    /\ st.runtime = "Live" /\ TerminalAvailable /\ st.lease /\ st.priorPosts = 1
    /\ st' = [st EXCEPT !.lease = FALSE, !.wake = TRUE]

OwnerDeliversFront ==
    /\ st.runtime = "Live" /\ st.wake /\ ~st.lease /\ st.host = "Idle"
    /\ st.front \in {"Queued", "Held"}
    /\ st' = [st EXCEPT !.front = "Delivered", !.wake = FALSE]

PublishNextAnswer ==
    /\ st.front = "Delivered"
    /\ st' = [st EXCEPT !.front = "Answered", !.nextPosts = @ + 1]

Restart ==
    /\ Scenario = "Restart" /\ st.runtime = "Live" /\ ~st.restarted
    /\ st.source = "Transcript" /\ st.frame = "Unread"
    /\ st' = [st EXCEPT !.runtime = "Restoring", !.restarted = TRUE]

RestoreInflight ==
    /\ st.runtime = "Restoring"
    \* Reloads the same durable row/source/episode, including its pinned Herdr start.
    /\ st' = [st EXCEPT !.runtime = "Live"]

Next == NativeHandoff \/ HostGoesIdle \/ PublishPriorAnswer \/ OwnerHoldsFront \/ WatcherReadsFrame
     \/ ProbeBackstop \/ ExtendStrictDeadline \/ KeepNativeCustody \/ NaturalDeadlineRechecks
     \/ RetryFarDeadline \/ NativeStallRelease \/ CanonicalRelease
     \/ ResumeDuringRelease \/ RefuseRelease \/ ReconcileAfterRefusal \/ NativeCompletes
     \/ OwnerDeliversFront \/ PublishNextAnswer \/ Restart \/ RestoreInflight

Spec == Init /\ [][Next]_vars
    /\ WF_vars(NativeHandoff) /\ WF_vars(HostGoesIdle) /\ WF_vars(PublishPriorAnswer)
    /\ WF_vars(OwnerHoldsFront) /\ WF_vars(WatcherReadsFrame) /\ WF_vars(ProbeBackstop)
    /\ WF_vars(ExtendStrictDeadline) /\ WF_vars(NaturalDeadlineRechecks) /\ WF_vars(RetryFarDeadline)
    /\ WF_vars(CanonicalRelease) /\ WF_vars(OwnerDeliversFront)
    /\ WF_vars(PublishNextAnswer) /\ WF_vars(RestoreInflight)
    /\ WF_vars(KeepNativeCustody /\ NativeDeferred) /\ WF_vars(NativeStallRelease)
    /\ WF_vars(ResumeDuringRelease) /\ WF_vars(RefuseRelease)
    /\ WF_vars(ReconcileAfterRefusal) /\ WF_vars(NativeCompletes)

AnswerOnce == /\ st.priorPosts <= 1
              /\ st.nextPosts = (IF st.front = "Answered" THEN 1 ELSE 0)
ExactFrameAuthority == st.frame = "Submitted" => st.proof \in ExactCases \cup {"OrdinaryInside"}
ReleaseNeedsTerminal == ~st.lease => TerminalAvailable
NoSilentLoss == ~(st.host = "Idle" /\ st.priorPosts = 1 /\ st.front = "Held"
                  /\ st.proof \in ExactCases /\ st.deadline \in {"Extended1800", "RetryFar"}
                  /\ st.recheck \in PersistentFailures /\ ~st.wake)
\* A successor actor restored on the same episode keeps its lease.
SuccessorKeepsLease == st.actor = "Successor" => st.lease
HeldEventuallyDelivered == (st.host = "Idle" /\ st.priorPosts = 1 /\ st.front = "Held")
                          ~> st.front \in {"Delivered", "Answered"}
RefusalKeepsHistory == st.deadline = "Refused" => ~st.control
ReconcileKeepsLeaseAndRow == st.deadline = "Reconciled" =>
    st.lease /\ st.inflight /\ st.receipt = "None"
RefusedTurnEventuallyCompletes == st.deadline = "Refused" ~> st.receipt = "Completed"
DeliveredEventuallyAnswered == st.front = "Delivered" ~> st.front = "Answered"

ClosedInit ==
    /\ Scenario = "ClosedIdleLease"
    /\ \E owner \in {"Same", "Successor"}, case \in {"Closed", "Running", "MissingO"},
          pane \in {"Idle", "Busy"} :
        st = [runtime |-> "Live", restarted |-> FALSE, actor |-> owner, evidence |-> case,
              host |-> pane, lease |-> TRUE, controlCustody |-> TRUE, ticketOutcome |-> "None",
              ackLost |-> FALSE,
              closedBarrier |-> "None", bootReady |-> FALSE, inflight |-> TRUE,
              front |-> "Held", wake |-> FALSE, decrements |-> 0, injections |-> 0,
              deadline |-> "NativeCustody", priorPosts |-> IF case = "MissingO" THEN 0 ELSE 1]

ClosedReady == st.actor = "Same" /\ st.evidence = "Closed" /\ st.host = "Idle"
CollectClosed ==
    /\ st.runtime = "Live" /\ ClosedReady /\ Mode # "ClosedBefore"
    /\ st.lease /\ st.controlCustody /\ st.closedBarrier = "None"
    /\ st' = [st EXCEPT !.closedBarrier = "Proved"]

CommitClosed ==
    /\ st.runtime = "Live" /\ ClosedReady /\ st.closedBarrier = "Proved"
    /\ st.lease /\ st.controlCustody
    /\ st' = [st EXCEPT !.lease = FALSE, !.controlCustody = (Mode = "NoCustodyRelease"),
                        !.decrements = @ + 1]

LoseClosedAck ==
    /\ st.runtime = "Live" /\ st.closedBarrier = "Proved" /\ ~st.lease /\ ~st.ackLost
    /\ st' = [st EXCEPT !.ackLost = TRUE]

ReconcileClosedProof ==
    /\ st.runtime = "Live" /\ st.closedBarrier = "Proved" /\ ~st.lease
    /\ st' = [st EXCEPT !.closedBarrier = "Acked", !.inflight = FALSE, !.bootReady = TRUE,
                        !.wake = TRUE]

ClosedRestart ==
    /\ st.runtime = "Live" /\ ~st.restarted
    /\ st' = [st EXCEPT !.runtime = "Restoring", !.restarted = TRUE, !.bootReady = FALSE]

ClosedRestore ==
    /\ st.runtime = "Restoring"
    /\ st' = [st EXCEPT !.runtime = "Live", !.bootReady = (st.closedBarrier = "Acked")]

ClosedInject ==
    /\ st.runtime = "Live" /\ st.wake /\ st.bootReady /\ ~st.lease /\ st.front = "Held"
    /\ st' = [st EXCEPT !.front = "Delivered", !.wake = FALSE, !.injections = @ + 1]

ClosedNext == CollectClosed \/ CommitClosed \/ LoseClosedAck \/ ReconcileClosedProof \/ ClosedRestart
           \/ ClosedRestore \/ ClosedInject \/ NativeStallRelease
ClosedIdleLease == ClosedInit /\ [][ClosedNext]_vars
    /\ WF_vars(CollectClosed) /\ WF_vars(CommitClosed) /\ WF_vars(ReconcileClosedProof)
    /\ WF_vars(ClosedRestore) /\ WF_vars(ClosedInject)
ClosedOwnsLease == /\ st.lease = st.controlCustody
                   /\ (~st.lease => ClosedReady /\ st.closedBarrier # "None")
ClosedNoInterference ==
    /\ st.ticketOutcome = "None" /\ st.decrements <= 1 /\ st.injections <= 1
    /\ (st.injections = 1 => ~st.lease /\ ~st.inflight /\ st.closedBarrier = "Acked")
    /\ (st.bootReady => st.closedBarrier = "Acked")
    /\ st.deadline = "NativeCustody"
ClosedEventuallyDelivered == ClosedReady ~> (st.bootReady /\ st.front = "Delivered")

=============================================================================
