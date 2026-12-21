---- MODULE CodexHerdrBusySource ----
EXTENDS Naturals
CONSTANTS Policy, Scenario, Mutant
VARIABLE s
vars == <<s>>
Absent == 0
Old == 1
Current == 2

Init == s = [life |-> "running", rowPath |-> Absent, binding |-> Old, bound |-> TRUE,
             knownBusy |-> TRUE, input |-> "none", queuedProven |-> FALSE,
             request |-> Absent, effects |-> 0, used |-> Absent, reason |-> "none"]

\* /clear or !clear, then the next turn's launch: a new pane lives, its row seeds no path, the
\* binding the old session left stays, and a Herdr row is Pending until its attach.
Clear == /\ s.life = "running"
         /\ s' = [s EXCEPT !.life = "window", !.rowPath = Absent, !.bound = FALSE,
                  !.knownBusy = Scenario # "unknown"]
\* The new session's hook publishes its source; a Herdr attach then binds the row. A rejected
\* hook (unverified) leaves the old binding and no attach.
Prove == /\ s.life = "window"
         /\ s' = [s EXCEPT !.life = "proven",
                  !.binding = IF Scenario = "unverified" THEN s.binding ELSE Current,
                  !.bound = Scenario # "unverified"]
\* A person's input may arrive inside the clear window or after the proof.
PersonInput == /\ s.life \in {"window", "proven"} /\ s.input = "none"
               /\ s' = [s EXCEPT !.input = "queued", !.queuedProven = (s.life = "proven")]
HerdrGate == ~s.bound /\ Mutant # "NoBoundGate"
Request == IF Policy = "Now" THEN s.rowPath
           ELSE IF Policy = "FixAnyHost" /\ s.binding # Absent THEN s.binding
           ELSE IF Policy = "FixHerdr" /\ s.binding # Absent
                   /\ (s.bound \/ Mutant = "NoBoundGate") THEN s.binding
           ELSE s.rowPath
Select == /\ s.input = "queued"
          /\ IF ~s.knownBusy /\ Mutant # "UnknownBusy"
             THEN s' = [s EXCEPT !.input = "refused", !.reason = "turn_state_unknown"]
             ELSE IF HerdrGate
             THEN s' = [s EXCEPT !.input = "refused", !.reason = "busy_turn_unobserved"]
             ELSE s' = [s EXCEPT !.input = "captured", !.request = Request]
\* read_turn opens the path; an absent one is NotSent("busy_turn: transcript unavailable").
Submit == /\ s.input = "captured"
          /\ IF s.request = Absent
             THEN s' = [s EXCEPT !.input = "refused", !.reason = "transcript_unavailable"]
             ELSE s' = [s EXCEPT !.input = "sent", !.effects = @ + 1, !.used = s.request]
Wait == UNCHANGED vars
Next == Clear \/ Prove \/ PersonInput \/ Select \/ Submit \/ Wait
Spec == Init /\ [][Next]_vars /\ WF_vars(Clear) /\ WF_vars(Prove) /\ WF_vars(PersonInput)
        /\ WF_vars(Select) /\ WF_vars(Submit)

TypeOK == s.life \in {"running", "window", "proven"}
          /\ s.input \in {"none", "queued", "captured", "refused", "sent"}
          /\ s.effects \in 0..1
AtMostOnce == s.effects <= 1
\* A key goes only with the current session's rollout (history, append and receipt attribution).
NoForeignSourceKey == s.effects > 0 => s.used = Current
NoKeyWithoutKnownBusy == s.effects > 0 => s.knownBusy
\* Every refusal carries its reason; nothing parks without one.
RefusalExplained == s.input = "refused" => s.reason # "none"
\* The input ends delivered or refused with a reason, never held without an end.
ScenarioReached == <> (s.input \in {"refused", "sent"})
\* Rule: a Herdr input queued after the proof, with a running turn, enters that turn.
HerdrProvenInjected == [] ((s.input = "queued" /\ s.queuedProven /\ s.binding = Current
                            /\ s.knownBusy) => <> (s.input = "sent"))
\* Without a proved source or a known running turn it is refused with a reason.
UnverifiedRefused == <> (s.input = "refused" /\ s.reason # "none")
=============================================================================
