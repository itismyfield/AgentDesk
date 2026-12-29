------------------------- MODULE ProjectRecall -------------------------
EXTENDS Naturals, FiniteSets
CONSTANT Fixed
VARIABLES turn, ticket, receipt, age, access, plan, number, accepted, reboot
vars == <<turn, ticket, receipt, age, access, plan, number, accepted, reboot>>
Init == /\ turn \in {"running", "legacy"}
        /\ ticket = {}
        /\ receipt = IF turn = "legacy" THEN {0} ELSE {}
        /\ age = 0 /\ access = "busy" /\ plan = "waiting"
        /\ number = 1 /\ accepted = {} /\ reboot = FALSE

Reserve == /\ turn = "running" /\ turn' = "reserved"
           /\ ticket' = IF Fixed THEN {1, 2} ELSE {}
           /\ UNCHANGED <<receipt, age, access, plan, number, accepted, reboot>>
Confirm == /\ turn = "reserved" /\ turn' \in {"joined", "refused"}
           /\ UNCHANGED <<ticket, receipt, age, access, plan, number, accepted, reboot>>
Close == /\ turn \in {"joined", "refused"}
         /\ receipt' = {0} \cup (IF turn = "joined" THEN ticket \cap {1} ELSE {})
         /\ turn' = IF turn = "joined" THEN "done" ELSE "declined"
         /\ UNCHANGED <<ticket, age, access, plan, number, accepted, reboot>>
Closed == turn \in {"legacy", "done", "declined"}
Time == /\ age < 2 /\ age' = age + 1
        /\ UNCHANGED <<turn, ticket, receipt, access, plan, number, accepted, reboot>>
Observe == /\ Closed /\ access' \in {"idle","busy","unreadable","queued","full"}
           /\ UNCHANGED <<turn, ticket, receipt, age, plan, number, accepted, reboot>>
Waiting == plan \in {"waiting","blocked"}
Due == age >= 1 /\ 1 \in receipt /\ access # "full"
Recover == Fixed /\ age = 2 /\ access = "idle"
Schedule == /\ Waiting /\ (Due \/ Recover)
            /\ number' = number + 1 /\ plan' = "ready"
            /\ UNCHANGED <<turn, ticket, receipt, age, access, accepted, reboot>>
Block == /\ Fixed /\ Waiting /\ age = 2 /\ ~(Due \/ Recover)
         /\ plan' = "blocked"
         /\ UNCHANGED <<turn, ticket, receipt, age, access, number, accepted, reboot>>
Admit == /\ plan = "ready" /\ accepted' = accepted \cup {number}
         /\ plan' = "admitted"
         /\ UNCHANGED <<turn, ticket, receipt, age, access, number, reboot>>
Save == /\ plan = "admitted" /\ plan' = "sent"
        /\ UNCHANGED <<turn, ticket, receipt, age, access, number, accepted, reboot>>
Restart == /\ ~reboot /\ reboot' = TRUE
           /\ plan' = IF plan = "admitted" THEN "ready" ELSE plan
           /\ UNCHANGED <<turn, ticket, receipt, age, access, number, accepted>>
Next == Reserve \/ Confirm \/ Close \/ Time \/ Observe \/ Schedule \/ Block \/ Admit \/ Save \/ Restart
Spec == Init /\ [][Next]_vars /\ WF_vars(Schedule) /\ WF_vars(Block) /\ WF_vars(Admit) /\ WF_vars(Save)
Exact == (turn = "done" => receipt = {0,1}) /\ (turn = "declined" => receipt = {0}) /\ 2 \notin receipt
Once == number <= 2 /\ accepted \subseteq {2} /\ (plan = "sent" => Cardinality(accepted) = 1)
Timed == number = 2 => age >= 1 /\ (1 \in receipt \/ age = 2)
Guarded == [][(number' > number) => (Due \/ (age = 2 /\ access = "idle"))]_vars
Progress == (<>[](Due \/ (age = 2 /\ access = "idle"))) => <>(plan = "sent")
Visible == (<>[](age = 2 /\ Waiting /\ ~Due /\ access # "idle")) => <>(plan = "blocked")
========================================================================
