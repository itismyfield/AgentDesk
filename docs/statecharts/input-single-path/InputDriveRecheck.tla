-------------------------- MODULE InputDriveRecheck --------------------------
EXTENDS Naturals, Sequences

CONSTANTS Backoff, Blocker, Once
VARIABLE drive

schedule == <<1, 2, 5, 10>>

External == Blocker \in {"externalBefore", "externalAfter"}

Init ==
    drive = [original |-> IF Blocker = "head" THEN "head" ELSE "items",
             hostReady |-> Blocker \in {"noGrant", "head"},
             ownerGate |-> Blocker \in {"noGrant", "head"},
             wake |-> TRUE, held |-> FALSE, probe |-> FALSE,
             retryArmed |-> (Blocker = "retryWait"),
             phase |-> IF External THEN "external-ready" ELSE "ready", step |-> 1, remaining |-> 0,
             hints |-> 2, sends |-> 0,
             busy |-> External, elapsed |-> FALSE, execution |-> 0,
             watched |-> 2, granted |-> 2, sentOn |-> 2,
             reason |-> "A", gen |-> 0, edges |-> 0, noted |-> <<>>, effects |-> 0]

HasInput == ~External /\ drive.original \in {"items", "head"}
HostAllows == HasInput /\ drive.hostReady /\ ~drive.ownerGate
DeliveryAllowed == HostAllows /\ ~drive.retryArmed

\* Readiness, the release of an exact claim, or settlement of an existing head can
\* make progress possible without publishing a wake. Settlement itself is authoritative.
HostReady ==
    /\ HasInput /\ ~drive.hostReady /\ drive.held
    /\ drive' = [drive EXCEPT !.hostReady = TRUE]

ReleaseOwnerGate ==
    /\ HasInput /\ drive.ownerGate /\ drive.held
    /\ drive' = [drive EXCEPT !.ownerGate = FALSE,
                 !.original = IF Blocker = "head" THEN "items" ELSE @]

\* Admission and turn/lifecycle boundaries can wake or be absent.
Wake ==
    /\ HasInput /\ drive.held /\ drive.hints > 0
    /\ drive' = [drive EXCEPT !.wake = TRUE, !.phase = "ready", !.remaining = 0,
                 !.step = 1, !.hints = @ - 1]

\* A hold's typed reason or the original's generation changes while it stays held; A->B->A
\* and a regenerated original are new holds.
Rehold ==
    /\ HasInput /\ drive.held /\ drive.edges < 2
    /\ \/ drive' = [drive EXCEPT !.reason = IF @ = "A" THEN "B" ELSE "A", !.edges = @ + 1]
       \/ drive' = [drive EXCEPT !.gen = 1 - @, !.edges = @ + 1]

\* A held look owes the hold's log, notice candidate, marker and watch arm once per episode.
HoldEffects == IF ~Once \/ drive.noted # <<drive.reason, drive.gen>> THEN 1 ELSE 0

Arm ==
    /\ HasInput /\ drive.held /\ Blocker = "handoff" /\ ~drive.probe /\ ~drive.hostReady
    /\ drive' = [drive EXCEPT !.probe = TRUE]

ProbeWake ==
    /\ drive.probe /\ DeliveryAllowed
    /\ drive' = [drive EXCEPT !.probe = FALSE, !.wake = TRUE,
                 !.phase = "ready", !.remaining = 0, !.step = 1]

ProofWake ==
    /\ drive.retryArmed /\ HostAllows
    /\ drive' = [drive EXCEPT !.retryArmed = FALSE, !.wake = TRUE,
                 !.phase = "ready", !.remaining = 0, !.step = 1]

\* The existing due can expire with either host verdict. It does not reset the
\* recheck interval; the mailbox consumes the armed wait before the next look.
ExactDue ==
    /\ HasInput /\ drive.held /\ drive.retryArmed /\ ~drive.wake
    /\ drive' = [drive EXCEPT !.retryArmed = FALSE, !.wake = TRUE,
                 !.phase = "ready", !.remaining = 0]

\* Monitor and timer only request a pass. One pass can hand off the original.
Look ==
    /\ HasInput /\ drive.wake
    /\ drive' = IF DeliveryAllowed
                 THEN [drive EXCEPT !.original = "delivered", !.sends = @ + 1,
                       !.wake = FALSE, !.held = FALSE, !.probe = FALSE,
                       !.phase = "stopped", !.step = 1, !.remaining = 0, !.noted = <<>>]
                 ELSE [drive EXCEPT !.wake = FALSE, !.held = TRUE,
                       !.effects = IF @ < 4 THEN @ + HoldEffects ELSE @, !.noted = <<drive.reason, drive.gen>>,
                       !.phase = IF Backoff THEN "waiting" ELSE "stopped",
                       !.remaining = IF Backoff THEN schedule[drive.step] ELSE 0]

Second ==
    /\ drive.phase = "waiting" /\ drive.remaining > 0
    /\ drive' = [drive EXCEPT !.remaining = @ - 1]

Due ==
    /\ drive.phase = "waiting" /\ drive.remaining = 0
    /\ drive' = [drive EXCEPT !.phase = "ready", !.wake = TRUE,
                 !.step = IF @ < Len(schedule) THEN @ + 1 ELSE @]

Cancel ==
    /\ HasInput /\ ~HostAllows /\ drive.held
    /\ drive' = [drive EXCEPT !.original = "removed", !.wake = FALSE,
                 !.held = FALSE, !.probe = FALSE, !.retryArmed = FALSE, !.phase = "stopped",
                 !.remaining = 0, !.step = 1, !.noted = <<>>]

ConfirmExternalTurn ==
    /\ drive.phase = "external-ready" /\ drive.busy
    /\ drive' = [drive EXCEPT !.phase = "turn-held", !.wake = FALSE,
                 !.watched = drive.execution]

PreparationDue ==
    /\ drive.phase = "turn-held" /\ ~drive.elapsed /\ drive.busy
    /\ drive' = [drive EXCEPT !.elapsed = TRUE,
                 !.original = IF Blocker = "externalBefore" THEN "refused" ELSE @,
                 !.phase = IF Blocker = "externalBefore" THEN "stopped" ELSE @]

ObserveIdle ==
    /\ drive.phase = "turn-held" /\ drive.busy
    /\ drive' = [drive EXCEPT !.busy = FALSE]

IdleWatchWake ==
    /\ drive.phase = "turn-held" /\ ~drive.busy /\ ~drive.wake
    /\ drive.watched = drive.execution
    /\ drive' = [drive EXCEPT !.wake = TRUE]

TerminalWake ==
    /\ drive.phase \in {"turn-held", "granted"} /\ ~drive.busy /\ drive.hints > 0
    /\ drive' = [drive EXCEPT !.wake = TRUE, !.hints = @ - 1]

GrantAfterIdle ==
    /\ drive.phase = "turn-held" /\ drive.wake /\ ~drive.busy
    /\ drive.watched = drive.execution
    /\ drive' = [drive EXCEPT !.phase = "granted", !.granted = drive.execution,
                 !.wake = FALSE]

MoveSource ==
    /\ drive.phase \in {"turn-held", "granted"} /\ drive.execution = 0
    /\ drive' = [drive EXCEPT !.execution = 1]

SubmitExternalFront ==
    /\ drive.phase = "granted" /\ drive.original = "items"
    /\ ~drive.busy /\ drive.granted = drive.execution
    /\ drive' = [drive EXCEPT !.phase = "stopped", !.original = "delivered",
                 !.sends = @ + 1, !.sentOn = drive.granted, !.wake = FALSE]

Next == HostReady \/ ReleaseOwnerGate \/ Wake \/ Rehold \/ Arm \/ ProbeWake \/ ProofWake
        \/ Look \/ Second \/ Due \/ ExactDue \/ Cancel
        \/ ConfirmExternalTurn \/ PreparationDue \/ ObserveIdle \/ IdleWatchWake
        \/ TerminalWake \/ GrantAfterIdle \/ MoveSource \/ SubmitExternalFront

\* Time and a runnable drive advance. Wake or a successful probe is never owed.
SpecWithoutExactDueFairness ==
    Init /\ [][Next]_drive /\ WF_drive(Look) /\ WF_drive(Second) /\ WF_drive(Due)
        /\ WF_drive(IdleWatchWake) /\ WF_drive(GrantAfterIdle) /\ WF_drive(SubmitExternalFront)

Spec == SpecWithoutExactDueFairness /\ SF_drive(ExactDue)

\* A ready host is owed delivery even while the drive still has to consume a retry due.
QueueEventuallyDelivered == HostAllows ~> (drive.original = "delivered")
EmptyHasNoWork == ~External /\ ~HasInput =>
    (drive.phase = "stopped" /\ ~drive.wake /\ ~drive.probe /\ drive.remaining = 0)
OneDelivery == drive.sends \in 0..1
NoDeliveryBeforeClear == ~External /\ drive.sends > 0 => drive.hostReady /\ ~drive.ownerGate /\ ~drive.retryArmed
\* Plain re-looks of one hold repeat none of its effects; only a new reason or generation does.
HoldSideEffectOnce == drive.effects <= drive.edges + 1
TimerBound == drive.step \in 1..Len(schedule)
              /\ drive.remaining \in 0..schedule[drive.step]
NoDisposalDuringTurn == External /\ drive.busy => drive.original \notin {"refused", "retained"}
NoStaleExternalSubmission == External /\ drive.sends > 0 => drive.sentOn = drive.execution
ExternalIdleEventuallySubmitted ==
    (External /\ drive.original = "items" /\ ~drive.busy /\ drive.execution = 0)
      ~> (drive.original = "delivered" \/ drive.execution # 0)
=============================================================================
