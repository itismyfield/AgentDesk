---- MODULE PreKeyHoldCapRowEnd ----
EXTENDS PreKeyHoldCap
CONSTANTS RowEndFixed, DedicatedRow

RowEndInit == input = "queued" /\ session = (IF DedicatedRow THEN "recovering" ELSE "unproven")
              /\ clock = 0 /\ run = 0 /\ told = "none"
              /\ grant = FALSE /\ sends = 0 /\ awaitRead = FALSE

RecoveryTick == /\ ~RowEndFixed /\ Queued /\ session \in {"recovering", "watched"} /\ clock < CapT
                /\ clock' = clock + 1 /\ run' = run + 1
                /\ UNCHANGED <<input, session, told, grant, sends, awaitRead>>
ArmRecovery == /\ Queued /\ session \in {"recovering", "released"}
               /\ session' = IF session = "recovering" THEN "watched" ELSE "woken"
               /\ UNCHANGED <<input, clock, run, told, grant, sends, awaitRead>>
ReleaseRow == /\ session \in {"recovering", "watched"}
              /\ session' = IF session = "recovering" THEN "released" ELSE "woken"
              /\ UNCHANGED <<input, clock, run, told, grant, sends, awaitRead>>
WakeRead == /\ Queued /\ session = "woken"
            /\ session' = "ready"
            /\ UNCHANGED <<input, clock, run, told, grant, sends, awaitRead>>
RegisterOther == /\ Queued /\ session \in {"woken", "ready"}
                 /\ session' = "registered"
                 /\ grant' = FALSE
                 /\ UNCHANGED <<input, clock, run, told, sends, awaitRead>>
OtherEnds == /\ session = "registered" /\ session' = "ready"
             /\ UNCHANGED <<input, clock, run, told, grant, sends, awaitRead>>
AdmitAgain == session = "ready" /\ Grant
RemoveFront == /\ Queued /\ input' = "removed" /\ grant' = FALSE
               /\ UNCHANGED <<session, clock, run, told, sends, awaitRead>>
RowEndNext == RecoveryTick \/ ArmRecovery \/ ReleaseRow \/ WakeRead \/ RegisterOther \/ OtherEnds
              \/ AdmitAgain \/ Deliver \/ RemoveFront \/ Tick \/ CapRetain \/ Tell
RowEndSpec == RowEndInit /\ [][RowEndNext]_vars
              /\ WF_vars(ArmRecovery) /\ WF_vars(WakeRead) /\ WF_vars(OtherEnds) /\ SF_vars(AdmitAgain)
              /\ SF_vars(Deliver) /\ WF_vars(Tick) /\ WF_vars(CapRetain)
NoRecoveryCap == DedicatedRow => clock = 0 /\ input # "retained"
NoEarlyRowSend == sends > 0 => session = "ready"
NoSendAfterRemove == input = "removed" => sends = 0
ReleasedFrontLeaves ==
    (Queued /\ session \in {"released", "woken"}) ~> (input \in {"delivered", "write-uncertain", "removed"})
UnknownKeepsCap ==
    (Queued /\ session = "unproven") ~> (input \in {"retained", "removed"})
=============================================================================
