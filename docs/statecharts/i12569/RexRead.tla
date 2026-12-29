---------------------------- MODULE RexRead ----------------------------
EXTENDS Naturals
VARIABLES phase, epoch, report, evidence, retries
vars == <<phase, epoch, report, evidence, retries>>
Init == /\ phase = "Detached" /\ epoch = 0 /\ report = 0
        /\ evidence = "none" /\ retries = 0
Open == /\ phase \in {"Detached", "Lost"}
        /\ phase' = "Attached" /\ epoch' = 1 + (epoch % 2)
        /\ retries' = IF phase = "Lost" THEN retries + 1 ELSE 0
        /\ UNCHANGED <<report, evidence>>
Report == /\ phase = "Attached" /\ report' = epoch
          /\ UNCHANGED <<phase, epoch, evidence, retries>>
Observe == /\ phase = "Attached" /\ retries' = 0
           /\ UNCHANGED <<phase, epoch, report, evidence>>
Drop(to, reason) == /\ phase' = to /\ evidence' = reason /\ report' = 0
                    /\ UNCHANGED <<epoch, retries>>
Disconnect == /\ phase = "Attached" /\ retries = 0 /\ Drop("Lost", "none")
Fail == /\ phase \in {"Detached","Attached","Lost"} /\ Drop("Unknown","unreadable")
NextRead == /\ phase = "Unknown" /\ Drop("Detached","none")
Forget == /\ phase = "Attached" /\ Drop("Detached","none")
Exit == /\ phase = "Attached" /\ Drop("Gone","exit")
Missing == /\ phase \in {"Detached","Lost","Attached"} /\ Drop("Gone","missing")
Next == Open \/ Report \/ Observe \/ Disconnect \/ Fail \/ NextRead \/ Forget
        \/ Exit \/ Missing \/ (phase = "Gone" /\ UNCHANGED vars)
Confirmed == (phase = "Gone") <=> (evidence \in {"exit","missing"})
Fresh == report = 0 \/ (phase = "Attached" /\ report = epoch)
Bounded == retries <= 1
=============================================================================
