------------------------- MODULE ProjectRecall -------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fixed
VARIABLES turn, ticket, receipt, age, access, plan, number, accepted, reboot, deferred
vars == <<turn, ticket, receipt, age, access, plan, number, accepted, reboot, deferred>>
Init == /\ turn \in {"running", "legacy"}
        /\ ticket = {}
        /\ receipt = IF turn = "legacy" THEN {0} ELSE {}
        /\ age = 0 /\ access = "busy" /\ plan = "waiting"
        /\ number = 1 /\ accepted = {} /\ reboot = FALSE /\ deferred = FALSE

Reserve == /\ turn = "running" /\ turn' = "reserved"
           /\ ticket' = IF Fixed THEN {1, 2} ELSE {}
           /\ UNCHANGED <<receipt, age, access, plan, number, accepted, reboot, deferred>>
Confirm == /\ turn = "reserved" /\ turn' \in {"joined", "refused"}
           /\ UNCHANGED <<ticket, receipt, age, access, plan, number, accepted, reboot, deferred>>
JoinedEnds == {"done", "cancelled", "classifier"}
Close == /\ turn \in {"joined", "refused"}
         /\ receipt' = {0} \cup (IF turn = "joined" THEN ticket \cap {1} ELSE {})
         /\ turn' \in (IF turn = "joined" THEN JoinedEnds ELSE {"declined"})
         /\ UNCHANGED <<ticket, age, access, plan, number, accepted, reboot, deferred>>
Closed == turn \in JoinedEnds \cup {"legacy", "declined"}
Time == /\ age < 2 /\ age' = age + 1
        /\ UNCHANGED <<turn, ticket, receipt, access, plan, number, accepted, reboot, deferred>>
Observe == /\ Closed
           /\ access' \in {"idle","busy","unreadable","queued","handoff","full","aborted","collected"}
           /\ UNCHANGED <<turn, ticket, receipt, age, plan, number, accepted, reboot, deferred>>
Waiting == plan \in {"waiting","blocked"}
Due == age >= 1 /\ (deferred \/ 1 \in receipt) /\ access # "full"
Free == access \in {"idle","aborted","collected"}
Recover == Fixed /\ age = 2 /\ Free
Schedule == /\ Waiting /\ (Due \/ Recover)
            /\ number' = IF deferred THEN number ELSE number + 1
            /\ plan' = "ready"
            /\ UNCHANGED <<turn, ticket, receipt, age, access, accepted, reboot, deferred>>
Block == /\ Fixed /\ Waiting /\ age = 2 /\ ~(Due \/ Recover)
         /\ plan' = "blocked"
         /\ UNCHANGED <<turn, ticket, receipt, age, access, number, accepted, reboot, deferred>>
Postpone == /\ plan = "ready" /\ ~deferred /\ accepted = {}
            /\ deferred' = TRUE /\ plan' = "waiting" /\ age' = 0
            /\ UNCHANGED <<turn, ticket, receipt, access, number, accepted, reboot>>
Admit == /\ plan = "ready" /\ accepted' = accepted \cup {number}
         /\ plan' = "admitted"
         /\ UNCHANGED <<turn, ticket, receipt, age, access, number, reboot, deferred>>
Save == /\ plan = "admitted" /\ plan' = "sent"
        /\ UNCHANGED <<turn, ticket, receipt, age, access, number, accepted, reboot, deferred>>
Restart == /\ ~reboot /\ reboot' = TRUE
           /\ plan' = IF plan = "admitted" THEN "ready" ELSE plan
           /\ UNCHANGED <<turn, ticket, receipt, age, access, number, accepted, deferred>>
Next == Reserve \/ Confirm \/ Close \/ Time \/ Observe \/ Schedule \/ Block \/ Postpone \/ Admit \/ Save \/ Restart
Spec == Init /\ [][Next]_vars /\ WF_vars(Schedule) /\ WF_vars(Block) /\ WF_vars(Admit) /\ WF_vars(Save)
Exact == (turn \in JoinedEnds => receipt = {0,1}) /\ (turn = "declined" => receipt = {0}) /\ 2 \notin receipt
Once == number <= 2 /\ accepted \subseteq {2} /\ (plan = "sent" => Cardinality(accepted) = 1)
Timed == (plan \in {"ready","admitted","sent"} => age >= 1 /\ (deferred \/ 1 \in receipt \/ age = 2))
         /\ (plan = "blocked" => age = 2)
Guarded == [][(Waiting /\ plan' = "ready") => (Due \/ (age = 2 /\ Free))]_vars
Progress == (<>[](Due \/ (age = 2 /\ Free))) => <>(plan = "sent")
Visible == (<>[](age = 2 /\ Waiting /\ ~Due /\ ~Free)) => <>(plan = "blocked")
========================================================================
