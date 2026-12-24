---- MODULE AgyAcpRestartDrain ----
EXTENDS Naturals

CONSTANT CountStart

VARIABLES server, input, saved, runs, fails
vars == <<server, input, saved, runs, fails>>

Alive == server \in {"up", "fenced", "acked", "booted"}

Init == server = "up" /\ input = "new" /\ saved = FALSE /\ runs = 0 /\ fails = 0

Start == /\ server \in {"up", "fenced", "booted"} /\ input \in {"new", "queued"}
         /\ input' = "preparing" /\ UNCHANGED <<server, saved, runs, fails>>

QueueWhileDraining == /\ server = "acked" /\ input = "new"
                      /\ input' = "queued" /\ saved' = TRUE /\ UNCHANGED <<server, runs, fails>>

PromptHandoff == /\ Alive /\ input = "preparing"
                 /\ input' = "prompted" /\ runs' = runs + 1 /\ UNCHANGED <<server, saved, fails>>

ReturnUnsent == /\ Alive /\ input = "preparing" /\ fails < 2
                /\ input' = "queued" /\ fails' = fails + 1 /\ UNCHANGED <<server, saved, runs>>

Fence == server = "up" /\ server' = "fenced" /\ UNCHANGED <<input, saved, runs, fails>>

DrainAndSave == /\ server = "fenced" /\ (CountStart => input # "preparing")
                /\ server' = "acked" /\ saved' = (input = "queued") /\ UNCHANGED <<input, runs, fails>>

Exit == server = "acked" /\ server' = "exited" /\ UNCHANGED <<input, saved, runs, fails>>

Boot == /\ server = "exited" /\ server' = "booted"
        /\ input' = IF input = "preparing" \/ (input = "queued" /\ ~saved) THEN "failed" ELSE input
        /\ UNCHANGED <<saved, runs, fails>>

Next == Start \/ QueueWhileDraining \/ PromptHandoff \/ ReturnUnsent \/ Fence \/ DrainAndSave \/ Exit \/ Boot

Spec == /\ Init /\ [][Next]_vars
        /\ WF_vars(Start) /\ WF_vars(PromptHandoff) /\ SF_vars(DrainAndSave) /\ WF_vars(Exit) /\ WF_vars(Boot)

RunsAtMostOnce == runs <= 1 /\ (input = "prompted" <=> runs = 1)
InputKept == input # "failed"
InputRuns == <>(runs = 1)
RestartCompletes == (server = "fenced") ~> (server = "booted")
====
