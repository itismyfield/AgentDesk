---- MODULE HerdrIdleMeta ----
\* One exact source, owner front and live pane; only the transcript tail changes.
EXTENDS Naturals
CONSTANTS Policy, Turn, Mutant
VARIABLE r
vars == <<r>>

TurnOpen == Turn \in {"tool", "streaming", "compacting", "new-prompt", "tool-result", "unknown", "torn",
             "bracket-talk", "bracket-unclosed", "tail-opener", "tail-torn",
             "hard-opener"}
\* bracket-*: a record inside a compaction that its notice closed (or, unclosed, did not close).
\* tail-*: a record after the completed reply and outside any compaction: a kind no reader names,
\* a record that opens a turn, a torn last line, or an opener that lands after the unnamed kind.
\* hard-*: the same past a hard end (turn_duration or an interrupt), where the standard walk reads
\* through an unread opener to that end: its state is Idle and no proof goes with it. The busy- and
\* start- ones are first seen running; start- is an input that never joins a running turn.
HardLife == Turn \in {"hard-late-opener", "busy-hard-opener", "start-hard-opener"}
StartCase == Turn = "start-hard-opener"
UnreadOpener == \/ Turn = "hard-opener"
                \/ HardLife /\ r.ended /\ r.openerVisible /\ ~r.talk
Unproven == IF Mutant = "UnprovenIsIdle" THEN "Idle"
            ELSE IF Mutant = "UnprovenIsHeld" THEN "Held" ELSE "IdleUnproven"
StopCase == Turn \in {"stop-continuation", "quiet-stop"}
Observed == IF UnreadOpener THEN Unproven
            ELSE IF HardLife
               THEN IF r.continuationComplete THEN "Idle"
                    ELSE IF r.ended /\ ~r.openerVisible THEN "Idle" ELSE "Busy"
            ELSE IF Turn = "hard-unlisted"
               THEN IF Mutant = "TailListedOnly" THEN Unproven ELSE "Idle"
            ELSE IF Turn = "stop-continuation"
               THEN IF r.continuationComplete THEN "Idle"
                    ELSE IF r.openerVisible THEN "Busy"
                    ELSE IF Policy = "BroadStop" THEN "Idle" ELSE "Busy"
            ELSE IF Turn = "quiet-stop" THEN "Idle"
            ELSE IF Mutant = "AnyMetaIdle" THEN "Idle"
            ELSE IF Turn = "closed" /\ Policy = "Fixed" THEN "Idle"
            ELSE IF Turn = "bracket-unlisted" /\ Policy = "Fixed" /\ Mutant # "ListedOnly" THEN "Idle"
            ELSE IF Turn = "tail-unlisted" /\ Policy = "Fixed" /\ Mutant # "TailListedOnly" THEN "Idle"
            ELSE IF Turn = "tail-opener" /\ Mutant = "TailPassAll" THEN "Idle"
            ELSE IF Turn = "tail-torn" /\ Mutant = "TailTornPass" THEN "Idle"
            ELSE IF Turn = "tail-late-opener" /\ Policy = "Fixed" /\ Mutant # "TailListedOnly"
               THEN IF r.continuationComplete \/ ~r.openerVisible \/ Mutant = "TailPassAll"
                       THEN "Idle" ELSE "Busy"
            ELSE IF Turn = "tool" THEN "Busy" ELSE "Held"
\* Idle readiness returns before source capture. A previously captured busy operation
\* therefore refuses, then its shared probe wakes the owner to take the Idle route.
IdleVerified == Observed = "Idle" /\ (Policy \in {"Fixed", "BroadStop"} \/ Mutant = "AnyMetaIdle")
ReadSource == ~IdleVerified
Admitted == /\ \/ Observed \in {"Idle", "Busy"}
               \/ Observed = "IdleUnproven" /\ Mutant # "UnprovenRefuses"
            /\ ReadSource
ProbeReady == \/ Observed = "Busy" \/ IdleVerified
              \/ Observed = "IdleUnproven" /\ Mutant = "UnprovenWakes"

Init == r = [phase |-> "before-tail", queued |-> FALSE,
    observed |-> "none", source |-> TRUE, idleVerified |-> FALSE,
    admits |-> FALSE, probe |-> "none", verdict |-> "none",
    route |-> "none", delivered |-> FALSE, explainedEnd |-> FALSE,
    idlePastes |-> 0, busyFrames |-> 0,
    continuingStop |-> FALSE, openerVisible |-> FALSE, continuationComplete |-> FALSE,
    pasteOnOpen |-> FALSE, talk |-> FALSE, rewoken |-> FALSE,
    ended |-> Turn \notin {"busy-hard-opener", "start-hard-opener"},
    unprovenWake |-> FALSE, unprovenRefused |-> FALSE]
AppendNeutralTail == /\ r.phase = "before-tail" /\ ~StopCase
                     /\ r' = [r EXCEPT !.phase = "tail"]
AppendStopOutput == /\ r.phase = "before-tail" /\ StopCase
                    /\ r' = [r EXCEPT !.phase = "tail",
                        !.continuingStop = Turn = "stop-continuation"]
\* The CLI persists hook_success before its next hook_additional_context opener.
ContinuationOpener == /\ r.continuingStop /\ ~r.openerVisible
                      /\ r' = [r EXCEPT !.openerVisible = TRUE]
\* An opener nobody announced (a request, a scheduled fire, an event poll) may land at any time.
TailOpener == /\ Turn = "tail-late-opener" \/ (HardLife /\ r.ended)
              /\ r.phase # "before-tail" /\ ~r.openerVisible
              /\ r' = [r EXCEPT !.openerVisible = TRUE]
TurnEnds == /\ HardLife /\ ~r.ended /\ r.phase # "before-tail"
            /\ r' = [r EXCEPT !.ended = TRUE]
\* The opened turn's first conversation record; until it lands only the opener shows the turn.
TurnSpeaks == /\ HardLife /\ r.openerVisible /\ ~r.talk
              /\ r' = [r EXCEPT !.talk = TRUE]
ContinuationFinishes == /\ r.openerVisible /\ ~r.continuationComplete /\ (HardLife => r.talk)
                        /\ r' = [r EXCEPT !.continuationComplete = TRUE]
OwnerInput == /\ r.phase = "tail"
              /\ r' = [r EXCEPT !.phase = "queued", !.queued = TRUE]
\* An unproven Idle enters the idle driver, or is held when a managed turn is active (`running`).
UnprovenEntry == /\ r.phase = "queued" /\ Observed = "IdleUnproven" /\ ~StartCase
                 /\ \E next \in {"idle-driver", "held"}:
                      r' = [r EXCEPT !.phase = next, !.observed = Observed]
\* A start reads both Idle values as Ready, for its first look and for its watch.
StartEntry == /\ r.phase = "queued" /\ StartCase
              /\ r' = [r EXCEPT !.observed = Observed,
                    !.phase = IF Observed \in {"Idle", "IdleUnproven"} THEN "idle-driver" ELSE "held"]
StartWatch == /\ r.phase = "held" /\ StartCase
              /\ LET ready == Observed \in {"Idle", "IdleUnproven"}
                 IN r' = [r EXCEPT !.observed = Observed,
                      !.probe = IF ready THEN "Ready" ELSE "Unknown",
                      !.verdict = IF ready THEN "Wake" ELSE "Keep",
                      !.phase = IF ready THEN "woken" ELSE "held"]
\* The idle driver reserves only on a proof. Without one it holds the front for its own watch, which
\* reads nothing but the proof, or retains it with a resend ask when nothing moved or shows a turn.
DriverProves == /\ r.phase = "idle-driver" /\ (IdleVerified \/ Mutant = "DriverSkipsProof")
                /\ r' = [r EXCEPT !.phase = "idle-ready", !.route = "idle",
                                  !.idleVerified = IdleVerified]
DriverRefuses == /\ r.phase = "idle-driver" /\ ~IdleVerified
                 /\ r' = [r EXCEPT !.phase = "driver-held", !.idleVerified = FALSE]
DriverRetains == /\ r.phase = "idle-driver" /\ Observed = "IdleUnproven"
                 /\ r' = [r EXCEPT !.phase = "done", !.explainedEnd = TRUE, !.idleVerified = FALSE]
DriverWatch == /\ r.phase = "driver-held"
               /\ LET ready == IdleVerified /\ Mutant # "NoDriverWatch"
                  IN r' = [r EXCEPT !.observed = Observed,
                       !.probe = IF ready THEN "Ready" ELSE "Unknown",
                       !.verdict = IF ready THEN "Wake" ELSE "Keep",
                       !.phase = IF ready THEN "woken" ELSE "driver-held"]
\* A turn boundary or another input may send a held front through its entry again.
BoundaryWake == /\ HardLife /\ r.phase \in {"held", "driver-held"} /\ ~r.rewoken
                /\ r' = [r EXCEPT !.phase = "queued", !.rewoken = TRUE]
CheckAdmits == /\ r.phase = "queued" /\ Observed # "IdleUnproven" /\ ~StartCase
               /\ r' = [r EXCEPT !.observed = Observed, !.source = ReadSource,
                   !.idleVerified = IdleVerified, !.admits = Admitted,
                   !.phase = IF Admitted THEN "busy-ready" ELSE "held",
                   !.route = IF Admitted THEN "busy" ELSE "none"]
HeldWatch == /\ r.phase = "held" /\ ~StartCase
             /\ r' = [r EXCEPT !.observed = Observed, !.idleVerified = IdleVerified,
                 !.probe = IF ProbeReady THEN "Ready" ELSE "Unknown",
                 !.verdict = IF ProbeReady THEN "Wake" ELSE "Keep",
                 !.unprovenWake = @ \/ (ProbeReady /\ UnreadOpener),
                 !.phase = IF ProbeReady THEN "woken" ELSE "held"]
OwnerRetry == /\ r.phase = "woken"
              /\ \E next \in (IF IdleVerified THEN {"idle-ready"}
                             ELSE IF Observed # "IdleUnproven" THEN {"held"}
                             ELSE IF StartCase THEN {"idle-driver"} ELSE {"idle-driver", "held"}):
                   r' = [r EXCEPT !.phase = next,
                                  !.route = IF IdleVerified THEN "idle" ELSE "none"]
IdlePaste == /\ r.phase = "idle-ready"
             /\ IdleVerified \/ Mutant \in {"DriverSkipsProof", "SkipFirstKeyCheck"}
             /\ r' = [r EXCEPT !.phase = "done", !.delivered = TRUE,
                               !.idlePastes = @ + 1,
                               !.pasteOnOpen = ~r.ended \/ (r.openerVisible /\ ~r.continuationComplete)]
\* Existing busy framing is an intentional running-turn route, never an Idle paste.
BusyFrame == /\ r.phase = "busy-ready" /\ Admitted
             /\ r' = [r EXCEPT !.phase = "done", !.delivered = TRUE,
                               !.busyFrames = @ + 1]
RevalidateIdle == /\ r.phase = "idle-ready" /\ ~IdleVerified
                  /\ r' = [r EXCEPT !.phase = IF HardLife THEN "driver-held" ELSE "held",
                                    !.idleVerified = FALSE]
RevalidateBusy == /\ r.phase = "busy-ready" /\ ~Admitted
                  /\ r' = [r EXCEPT !.phase = "held", !.idleVerified = IdleVerified,
                                    !.unprovenRefused = @ \/ UnreadOpener]
Done == /\ r.phase = "done" /\ UNCHANGED vars
Next == AppendNeutralTail \/ AppendStopOutput \/ ContinuationOpener \/ ContinuationFinishes \/ OwnerInput \/ CheckAdmits \/ HeldWatch
        \/ TailOpener \/ TurnEnds \/ TurnSpeaks \/ UnprovenEntry \/ StartEntry \/ StartWatch
        \/ DriverProves \/ DriverRefuses \/ DriverRetains \/ DriverWatch \/ BoundaryWake
        \/ OwnerRetry \/ IdlePaste \/ BusyFrame \/ RevalidateIdle \/ RevalidateBusy \/ Done
Fairness == WF_vars(AppendNeutralTail) /\ WF_vars(AppendStopOutput)
            /\ WF_vars(ContinuationOpener) /\ WF_vars(ContinuationFinishes) /\ WF_vars(OwnerInput)
            /\ WF_vars(CheckAdmits) /\ WF_vars(HeldWatch)
            /\ WF_vars(OwnerRetry) /\ WF_vars(IdlePaste) /\ WF_vars(BusyFrame)
            /\ WF_vars(RevalidateIdle) /\ WF_vars(RevalidateBusy)
            /\ WF_vars(TurnEnds) /\ WF_vars(TurnSpeaks) /\ WF_vars(UnprovenEntry)
            /\ WF_vars(StartEntry) /\ WF_vars(StartWatch) /\ WF_vars(DriverProves)
            /\ WF_vars(DriverRefuses) /\ WF_vars(DriverWatch)
Spec == Init /\ [][Next]_vars /\ Fairness

TypeOK == r.phase \in {"before-tail", "tail", "queued", "busy-ready", "held",
                       "woken", "idle-driver", "driver-held", "idle-ready", "done"}
          /\ r.idlePastes \in 0..1 /\ r.busyFrames \in 0..1
NoIdlePasteOnRunningTurn == TurnOpen => r.idlePastes = 0
NoRunningIdleDelegation == TurnOpen => ~r.idleVerified
IdleNeedsClosedReply == r.idleVerified => Turn \in {"closed", "quiet-stop", "bracket-unlisted",
                                                    "tail-unlisted", "tail-late-opener",
                                                    "hard-unlisted", "hard-late-opener",
                                                    "busy-hard-opener", "start-hard-opener"}
    \/ (Turn = "stop-continuation" /\ r.continuationComplete)
AtMostOneDelivery == r.idlePastes + r.busyFrames <= 1
NoIdlePasteDuringStopContinuation == r.continuingStop /\ ~r.continuationComplete => r.idlePastes = 0
NoProofBeforeStopContinuationOpener == r.continuingStop /\ ~r.openerVisible => ~r.idleVerified
NoIdlePasteAfterTailOpener == ~r.pasteOnOpen
NoWakeOnUnprovenIdle == ~r.unprovenWake
CapturedBusyAdmitsUnprovenIdle == ~r.unprovenRefused
WakeRequiresReady == r.verdict = "Wake" => r.probe = "Ready"
ScenarioReached == <> r.queued
IdleInputEventuallyResolves == r.queued ~> (r.delivered \/ r.explainedEnd)
=============================================================================
