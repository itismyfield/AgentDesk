------------------- MODULE CampaignLedgerDeployCheck -------------------
EXTENDS Naturals, FiniteSets

CONSTANTS AttemptLimit, Timely, Mutation
VARIABLE job

vars == <<job>>
Attempts == 1..AttemptLimit
Generations == 0..1
Checks == 1..2
Tokens == Attempts \X Generations \X Checks
NoClaim == <<0, 0, 0>>
Verdicts == {"pass", "fail"}
ActivePhases == {"Armed", "Observed", "Claimed"}
WitnessPhases == {"Observed", "Claimed", "Passed", "Repair"}
WrongWitness == {"partial", "unauthenticated", "wrong-target", "wrong-rollout",
                 "old-boot", "wrong-sha", "wrong-digest", "missing"}
Active == job.phase \in ActivePhases

Init ==
    job = [phase |-> "Idle", attempt |-> 0, generation |-> 0,
           witness |-> "none", claim |-> NoClaim, passed |-> {},
           issued |-> {}, results |-> {}, repairs |-> [a \in Attempts |-> 0],
           due |-> FALSE, liveProof |-> "none", badResult |-> FALSE,
           badWitness |-> FALSE, handoffs |-> 0]

Arm ==
    /\ job.phase \in {"Idle", "Repair"}
    /\ job.attempt < AttemptLimit
    /\ job' = [job EXCEPT !.phase = "Armed", !.attempt = @ + 1,
              !.generation = 0, !.witness = "none", !.claim = NoClaim,
              !.passed = {}, !.due = FALSE, !.liveProof = "none"]

Observe(witness) ==
    /\ job.phase = "Armed" /\ ~job.due
    /\ witness = "exact" \/ Mutation = "untrusted-observation"
    /\ job' = [job EXCEPT !.phase = "Observed", !.witness = witness]

ObserveExact == Observe("exact")

IgnoreObservation ==
    /\ job.phase # "Idle"
    /\ UNCHANGED vars

IssueClosed == Active /\ UNCHANGED vars

Claim(check) ==
    LET ticket == <<job.attempt, job.generation, check>>
    IN /\ job.phase = "Observed" /\ ~job.due /\ check \notin job.passed
       /\ job' = [job EXCEPT !.phase = "Claimed", !.claim = ticket,
                 !.issued = @ \cup {ticket}, !.liveProof = "none"]

ClaimPending == \E check \in Checks : Claim(check)

Restart ==
    /\ job.phase \in {"Observed", "Claimed"} /\ job.generation = 0
    /\ job' = [job EXCEPT !.phase = "Observed", !.generation = 1,
              !.claim = NoClaim, !.liveProof = "none"]

Revalidate(proof) ==
    /\ job.phase = "Claimed" /\ ~job.due
    /\ (~Timely \/ proof = "exact")
    /\ job' = [job EXCEPT !.liveProof = proof]

RevalidateExact == Revalidate("exact")

Settle(ticket, verdict) ==
    LET done == job.passed \cup {job.claim[3]}
        phase == IF verdict = "fail" THEN "Repair"
                 ELSE IF done = Checks \/ Mutation = "one-check" THEN "Passed" ELSE "Observed"
    IN /\ job.phase = "Claimed" /\ ticket \in job.issued
       /\ (ticket = job.claim \/ Mutation = "old-claim")
       /\ (~job.due \/ Mutation = "late-receipt")
       /\ (job.liveProof = "exact" \/ Mutation = "skip-revalidate")
       /\ (~Timely \/ verdict = "pass")
       /\ job' = [job EXCEPT !.phase = phase, !.claim = NoClaim,
                 !.passed = IF verdict = "pass" THEN done ELSE @,
                 !.results = @ \cup {<<ticket, verdict>>},
                 !.repairs[job.attempt] = IF verdict = "fail" THEN @ + 1 ELSE @,
                 !.badResult = @ \/ ticket # job.claim \/ job.due,
                 !.badWitness = @ \/ job.liveProof # "exact", !.liveProof = "none"]

SettlePassing == \E ticket \in Tokens : Settle(ticket, "pass")

ReplayReceipt ==
    /\ job.results # {}
    /\ IF Mutation = "repair-replay" /\ job.phase = "Repair"
          /\ job.repairs[job.attempt] = 1
       THEN job' = [job EXCEPT !.repairs[job.attempt] = @ + 1]
       ELSE UNCHANGED vars

TickDeadline ==
    /\ ~Timely /\ Mutation # "no-expiry"
    /\ Active /\ ~job.due
    /\ job' = [job EXCEPT !.due = TRUE]

Expire ==
    /\ Active /\ job.due
    /\ job' = [job EXCEPT !.phase = "Expired", !.claim = NoClaim]

Handoff ==
    /\ job.handoffs = 0
    /\ (job.phase = "Passed" \/ (Mutation = "precommit-handoff" /\ Active))
    /\ job' = [job EXCEPT !.handoffs = @ + 1]

Done == job.phase \in {"Passed", "Repair", "Expired"} /\ UNCHANGED vars

Next ==
    \/ Arm \/ ObserveExact \/ IgnoreObservation \/ IssueClosed \/ ClaimPending \/ Restart
    \/ ReplayReceipt \/ TickDeadline \/ Expire \/ Handoff \/ Done
    \/ RevalidateExact \/ Revalidate("mismatch")
    \/ \E witness \in WrongWitness : Observe(witness)
    \/ \E ticket \in Tokens, verdict \in Verdicts : Settle(ticket, verdict)

Spec ==
    /\ Init /\ [][Next]_vars
    /\ WF_vars(TickDeadline) /\ WF_vars(Expire) /\ WF_vars(Handoff)
    /\ (Timely => (WF_vars(ObserveExact) /\ WF_vars(ClaimPending) /\ WF_vars(RevalidateExact)
                   /\ WF_vars(SettlePassing)))

ExactRolloutBeforeVerification == job.phase \in WitnessPhases => job.witness = "exact"
AllChecksBeforeCompletion == job.phase = "Passed" => job.passed = Checks
OnlyCurrentUnexpiredClaimSettles == ~job.badResult
CurrentWitnessRequiredAtSettlement == ~job.badWitness
OneResultPerTicket ==
    \A ticket \in Tokens : Cardinality({verdict \in Verdicts : <<ticket, verdict>> \in job.results}) <= 1
AtMostOneRepairPerAttempt == \A attempt \in Attempts : job.repairs[attempt] <= 1
DependentsWaitForPassingCommit == job.handoffs > 0 => job.phase = "Passed"
AtMostOneHandoff == job.handoffs \in 0..1
ArmedAttemptSettles == Active ~> ~Active
PassingCommitReleasesDependency == (job.phase = "Passed") ~> (job.handoffs = 1)
TimelyChecksPass == Active ~> (job.phase = "Passed")
=============================================================================
