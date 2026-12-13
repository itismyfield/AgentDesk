---- MODULE HerdrIdleMeta ----
EXTENDS Naturals
CONSTANTS Policy, Turn, Mutant
VARIABLE r
vars == <<r>>

Manual == Turn \in {"manual-compacting", "manual-closed", "manual-closed-unlisted",
                    "manual-then-prompt", "manual-unfinished-stderr"}
ManualClosed == Turn \in {"manual-closed", "manual-closed-unlisted"} /\ r.output
ResumeCase == Turn = "permission-resume"
ResumeIdle == ResumeCase /\ r.resumeEnd \in {"duration", "quiet-stop"} /\ ~r.newPrompt
TurnOpen == (ResumeCase /\ r.newPrompt) \/ (Manual /\ ~ManualClosed) \/ Turn \in {"tool", "streaming", "compacting", "new-prompt", "tool-result", "unknown", "torn",
             "bracket-talk", "bracket-unclosed"}
\* bracket-*: a record inside a compaction that its notice closed (or, unclosed, did not close).
StopCase == Turn \in {"stop-continuation", "quiet-stop"}
MonitorCase == Turn \in {"monitor-parent", "monitor-parent-wide", "monitor-other-evidence"}
MonitorCallScope == IF Turn # "monitor-other-evidence" THEN {"current"}
                    ELSE {"previous-turn", "other-source", "wrong-tool", "missing-result"}
MonitorParentClosed == MonitorCase /\ r.monitorClosed
MonitorEvidence == MonitorParentClosed /\ r.monitorCall = "current" /\ r.monitorResult = "matched"
BeyondDecidingWindow == Turn \in {"closed-beyond-window", "closed-beyond-cap"}
ManualReading ==
    IF ~r.output THEN IF Mutant = "ManualCloseOnSummary" THEN "Idle" ELSE "Held"
    ELSE IF Turn = "manual-then-prompt" /\ Mutant = "ManualNoTalkGuard" THEN "Idle"
    ELSE IF ~ManualClosed THEN "Held"
    ELSE IF Policy = "Before" THEN IF r.marker THEN "Held" ELSE "Busy"
    ELSE IF Turn = "manual-closed-unlisted" /\ Mutant = "ManualListedOnly" THEN "Held"
    ELSE "Idle"
Observed == IF ResumeCase THEN
                IF r.newPrompt THEN "Busy"
                ELSE IF r.marker /\ ResumeIdle /\ Policy \in {"TranscriptOnly", "Fixed"} THEN "Idle" ELSE "Unknown"
            ELSE IF MonitorCase THEN IF MonitorParentClosed THEN "Idle" ELSE "Busy"
            ELSE IF Manual THEN ManualReading
            ELSE IF Turn = "stop-continuation"
               THEN IF r.continuationComplete THEN "Idle"
                    ELSE IF r.openerVisible THEN "Busy"
                    ELSE IF Policy = "BroadStop" THEN "Idle" ELSE "Busy"
            ELSE IF Turn = "quiet-stop" THEN "Idle"
            ELSE IF Mutant = "AnyMetaIdle" THEN "Idle"
            ELSE IF Turn \in {"closed", "closed-beyond-window"} /\ Policy = "Fixed" THEN "Idle"
            ELSE IF Turn = "bracket-unlisted" /\ Policy = "Fixed" /\ Mutant # "ListedOnly" THEN "Idle"
            ELSE IF Turn = "tool" THEN "Busy" ELSE "Held"
WriterObserved == IF ResumeCase /\ Policy = "Fixed" /\ ~r.submitProof THEN "Busy"
                  ELSE IF Observed = "Unknown" THEN IF Policy = "Before" THEN "Held" ELSE "Busy"
                  ELSE IF BeyondDecidingWindow THEN "Held" ELSE Observed
\* Idle readiness returns before source capture. A previously captured busy operation
\* therefore refuses, then its shared probe wakes the owner to take the Idle route.
\* The long metadata cases leave the independent 256 KiB readiness scan without a reply.
IdleVerified == MonitorParentClosed \/
                (Observed = "Idle" /\ ~BeyondDecidingWindow /\ (~ResumeCase \/ r.submitProof)
                 /\ (Policy \in {"Fixed", "TranscriptOnly", "BroadStop"} \/ Mutant = "AnyMetaIdle"))
MonitorInWindow == Turn # "monitor-parent-wide" \/ Policy = "Fixed"
ReadSource == IF ResumeCase THEN WriterObserved = "Busy"
              ELSE IF MonitorCase THEN MonitorEvidence /\ MonitorInWindow
                                    /\ Policy \in {"NarrowMonitor", "Fixed"}
              ELSE ~IdleVerified
Admitted(source) == WriterObserved \in {"Idle", "Busy"} /\ source
ProbeReady == ~MonitorCase /\ (WriterObserved = "Busy" \/ IdleVerified)

Init == r = [output |-> FALSE, marker |-> FALSE, phase |-> "before-tail", queued |-> FALSE,
    observed |-> "none", source |-> TRUE, idleVerified |-> FALSE,
    admits |-> FALSE, probe |-> "none", verdict |-> "none",
    route |-> "none", delivered |-> FALSE, explainedEnd |-> FALSE,
    idlePastes |-> 0, busyFrames |-> 0,
    continuingStop |-> FALSE, openerVisible |-> FALSE, continuationComplete |-> FALSE,
    resumeEnd |-> "none", newPrompt |-> FALSE, submitProof |-> FALSE,
    monitorCall |-> "none", monitorResult |-> "none", monitorClosed |-> FALSE]
ResumeTerminal == /\ ResumeCase /\ r.resumeEnd = "none"
                  /\ \E identity \in {"duration", "quiet-stop", "continuing-stop", "foreign", "result"}:
                        r' = [r EXCEPT !.resumeEnd = identity,
                              !.submitProof = identity \in {"duration", "quiet-stop"}]
LoseSubmitProof == /\ ResumeCase /\ r.phase = "tail" /\ r.submitProof
                   /\ r' = [r EXCEPT !.submitProof = FALSE]
InterveningPrompt == /\ ResumeCase /\ r.resumeEnd # "none" /\ ~r.marker /\ ~r.newPrompt
                     /\ r' = [r EXCEPT !.newPrompt = TRUE, !.submitProof = FALSE]
AppendResumeTail == /\ ResumeCase /\ r.resumeEnd # "none" /\ ~r.marker
                    /\ r' = [r EXCEPT !.phase = "tail", !.marker = TRUE]
AppendNeutralTail == /\ r.phase = "before-tail" /\ ~StopCase /\ ~MonitorCase /\ ~ResumeCase
                     /\ r' = [r EXCEPT !.phase = "tail"]
\* Output and the trailing session marker can arrive on either side of an owner read.
CompactOutput == /\ Manual /\ Turn # "manual-compacting" /\ ~r.output
                 /\ r.phase # "before-tail"
                 /\ r' = [r EXCEPT !.output = TRUE]
SessionStateBlock == /\ r.output /\ ~r.marker
                     /\ r' = [r EXCEPT !.marker = TRUE]
AppendStopOutput == /\ r.phase = "before-tail" /\ StopCase
                    /\ r' = [r EXCEPT !.phase = "tail",
                        !.continuingStop = Turn = "stop-continuation"]
\* The CLI persists hook_success before its next hook_additional_context opener.
ContinuationOpener == /\ r.continuingStop /\ ~r.openerVisible
                      /\ r' = [r EXCEPT !.openerVisible = TRUE]
ContinuationFinishes == /\ r.openerVisible /\ ~r.continuationComplete
                        /\ r' = [r EXCEPT !.continuationComplete = TRUE]
AppendMonitorCall == /\ MonitorCase /\ r.monitorCall = "none"
                     /\ \E scope \in MonitorCallScope:
                           r' = [r EXCEPT !.monitorCall = scope]
AppendMonitorResult == /\ r.monitorCall # "none" /\ r.monitorResult = "none"
                       /\ r' = [r EXCEPT !.monitorResult =
                             CASE r.monitorCall = "wrong-tool" -> "mismatched"
                               [] r.monitorCall = "missing-result" -> "missing"
                               [] OTHER -> "matched"]
AppendMonitorClose == /\ r.monitorResult # "none" /\ r.phase = "before-tail"
                      /\ r' = [r EXCEPT !.phase = "tail", !.monitorClosed = TRUE]
OwnerInput == /\ r.phase = "tail"
              /\ r' = [r EXCEPT !.phase = "queued", !.queued = TRUE]
CheckAdmits == /\ r.phase = "queued"
               /\ LET source == ReadSource
                      admits == Admitted(source)
                      idle == ResumeCase /\ WriterObserved = "Idle"
                  IN r' = [r EXCEPT !.observed = Observed, !.source = source,
                       !.idleVerified = IdleVerified, !.admits = admits,
                       !.phase = IF idle THEN "idle-ready" ELSE IF admits THEN "busy-ready" ELSE "held",
                       !.route = IF idle THEN "idle" ELSE IF admits THEN "busy" ELSE "none"]
HeldWatch == /\ r.phase = "held"
             /\ r' = [r EXCEPT !.observed = Observed, !.idleVerified = IdleVerified,
                 !.probe = IF ProbeReady THEN "Ready" ELSE "Unknown",
                 !.verdict = IF ProbeReady THEN "Wake" ELSE "Keep",
                 !.phase = IF ProbeReady THEN "woken" ELSE "held"]
OwnerRetry == /\ r.phase = "woken"
              /\ r' = [r EXCEPT !.phase = IF IdleVerified THEN "idle-ready" ELSE "held",
                                !.route = IF IdleVerified THEN "idle" ELSE "none"]
IdlePaste == /\ r.phase = "idle-ready" /\ IdleVerified
             /\ r' = [r EXCEPT !.phase = "done", !.delivered = TRUE,
                               !.idlePastes = @ + 1]
\* Existing busy framing is an intentional running-turn route, never an Idle paste.
BusyFrame == /\ r.phase = "busy-ready" /\ r.source /\ Admitted(ReadSource)
             /\ r' = [r EXCEPT !.phase = "done", !.delivered = TRUE,
                               !.busyFrames = @ + 1]
RevalidateIdle == /\ r.phase = "idle-ready" /\ ~IdleVerified
                  /\ r' = [r EXCEPT !.phase = IF ResumeCase THEN "done" ELSE "held",
                                !.explainedEnd = ResumeCase, !.idleVerified = FALSE]
RevalidateBusy == /\ r.phase = "busy-ready" /\ ~Admitted(ReadSource)
                  /\ r' = [r EXCEPT !.phase = "held", !.idleVerified = IdleVerified]
Done == /\ r.phase = "done" /\ UNCHANGED vars
Next == ResumeTerminal \/ InterveningPrompt \/ AppendResumeTail \/ LoseSubmitProof
        \/ CompactOutput \/ SessionStateBlock \/ AppendNeutralTail \/ AppendStopOutput \/ ContinuationOpener \/ ContinuationFinishes \/ OwnerInput \/ CheckAdmits \/ HeldWatch
        \/ OwnerRetry \/ IdlePaste \/ BusyFrame \/ RevalidateIdle \/ RevalidateBusy \/ Done
        \/ AppendMonitorCall \/ AppendMonitorResult \/ AppendMonitorClose
Fairness == WF_vars(ResumeTerminal) /\ WF_vars(AppendResumeTail)
            /\ WF_vars(CompactOutput) /\ WF_vars(SessionStateBlock) /\ WF_vars(AppendNeutralTail) /\ WF_vars(AppendStopOutput)
            /\ WF_vars(ContinuationOpener) /\ WF_vars(ContinuationFinishes) /\ WF_vars(OwnerInput)
            /\ WF_vars(CheckAdmits) /\ WF_vars(HeldWatch)
            /\ WF_vars(OwnerRetry) /\ WF_vars(IdlePaste) /\ WF_vars(BusyFrame)
            /\ WF_vars(RevalidateIdle) /\ WF_vars(RevalidateBusy)
            /\ WF_vars(AppendMonitorCall) /\ WF_vars(AppendMonitorResult) /\ WF_vars(AppendMonitorClose)
Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK == r.phase \in {"before-tail", "tail", "queued", "busy-ready", "held",
                       "woken", "idle-ready", "done"}
          /\ r.idlePastes \in 0..1 /\ r.busyFrames \in 0..1
NoIdlePasteOnRunningTurn == TurnOpen => r.idlePastes = 0
NoRunningIdleDelegation == TurnOpen => ~r.idleVerified
NoBusyFrameOnClosedCompact == ManualClosed => r.busyFrames = 0
IdleNeedsClosedReply == (r.idleVerified \/ (BeyondDecidingWindow /\ r.observed = "Idle"))
    => ResumeIdle \/ ManualClosed \/ Turn \in {"closed", "closed-beyond-window", "quiet-stop", "bracket-unlisted"}
       \/ (Turn = "stop-continuation" /\ r.continuationComplete) \/ MonitorParentClosed
AtMostOneDelivery == r.idlePastes + r.busyFrames <= 1
MonitorAdmissionNeedsExactEvidence == (MonitorCase /\ (r.admits \/ r.delivered)) => MonitorEvidence
MonitorLeaseUsesReceiptFrame == MonitorCase => r.idlePastes = 0
NoIdlePasteDuringStopContinuation == r.continuingStop /\ ~r.continuationComplete => r.idlePastes = 0
NoProofBeforeStopContinuationOpener == r.continuingStop /\ ~r.openerVisible => ~r.idleVerified
WakeRequiresReady == r.verdict = "Wake" => r.probe = "Ready"
WideReplyNeedsReadiness == BeyondDecidingWindow => r.idlePastes + r.busyFrames = 0
BeyondCapStaysHeld == Turn = "closed-beyond-cap" => r.observed \in {"none", "Held"}
ResumeNeedsTerminal == (ResumeCase /\ (r.observed = "Idle" \/ r.idlePastes > 0)) => ResumeIdle
ResumeRouteNeedsProof == (ResumeIdle /\ r.delivered) =>
    IF r.submitProof THEN r.idlePastes = 1 ELSE r.busyFrames = 1
IdleInputEventuallyDelivered == (r.queued /\ ResumeIdle) ~> r.delivered
ResumeIdleEventuallyObserved == (r.queued /\ ResumeIdle) ~> (r.observed = "Idle")
ScenarioReached == <> r.queued
IdleInputEventuallyResolves == r.queued ~> (r.delivered \/ r.explainedEnd)
CompletedTailEventuallyObserved == r.queued ~> (r.observed = "Idle")
=============================================================================
