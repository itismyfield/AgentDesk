---------------------------- MODULE WriterSpoolGc ----------------------------
EXTENDS Naturals
CONSTANTS KeepEnded, GlobalUnsealed, ExtendProof, HaltBeforeCollect, Fault
VARIABLES bytes, base, through, owed, held, open, proof, prefix, retired, seal,
          rotated, grown, original, posts, up, boots
vars == <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,rotated,grown,original,posts,up,boots>>

\* "done" is settled but its last rows owe nothing, "only" announced a body that never
\* got its sealing record, "fork" is the parent of the live source and of "child".
\* proof "open" still misses rows, or lists a row that was settled without a new proof.
\* prefix: this run verified the parent prefix that the scope of "child" needs.
\* held: the unit of "done" is an input notice the ledger holds back from the queue.
Ended == {"done", "only", "fork", "child"}
Sources == Ended \cup {"live"}
Units == {"done", "late", "seal"}
Cap == 5
Used == bytes["done"] + bytes["only"] + bytes["fork"] + bytes["child"] + bytes["live"]
Room == Used < Cap

Init == /\ bytes = [s \in Sources |-> CASE s = "done" -> 2 [] s = "live" -> 0 [] OTHER -> 1]
        /\ base = [s \in Ended |-> 0]
        /\ through = [s \in Ended |-> IF s = "done" THEN 2 ELSE 1]
        /\ owed \in {{}, {"done"}} /\ held \in {h \in BOOLEAN : h => owed # {}}
        /\ open = {"only", "live"}
        /\ proof \in {p \in [Ended -> {"open", "end"}] : p["only"] = "end" /\ p["fork"] = "end"}
        /\ prefix \in BOOLEAN
        /\ retired \in {r \in [Ended -> BOOLEAN] : r["child"]}
        /\ seal = "unread" /\ rotated = FALSE /\ grown = FALSE /\ original = TRUE
        /\ posts = [u \in Units |-> IF u = "done" /\ owed = {} THEN 1 ELSE 0]
        /\ up = "run" /\ boots = 2

Queue == IF held THEN owed \ {"done"} ELSE owed
QueueEmpty == Queue = {} /\ seal # "spooled"
Sealed(s) == IF GlobalUnsealed THEN open = {} ELSE Fault = "unsealed" \/ s \notin open
Certified(s) == proof[s] = "end" \/ (ExtendProof /\ (s = "child" => prefix))
CanCollect(s) == /\ Fault = "owed" \/ QueueEmpty
                 /\ retired[s] /\ (Fault = "parent" \/ s # "fork") /\ Sealed(s)
                 /\ bytes[s] > 0 /\ KeepEnded = 0
                 /\ (s = "done" /\ held) => Fault = "notice"
                 /\ Certified(s) \/ (Fault = "proof" /\ s = "child")
Collect(s) == /\ up = "run" /\ CanCollect(s)
              /\ bytes' = [bytes EXCEPT ![s] = 0]
              /\ base' = [base EXCEPT ![s] = through[s]]
              /\ proof' = [proof EXCEPT ![s] = IF Certified(s) THEN "end" ELSE @]
              /\ UNCHANGED <<through,owed,held,open,prefix,retired,seal,rotated,grown,original,posts,up,boots>>
Retire(s) == /\ up = "run" /\ ~retired[s] /\ retired' = [retired EXCEPT ![s] = TRUE]
             /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,seal,rotated,grown,original,posts,up,boots>>
Deliver == /\ up = "run"
           /\ \E u \in Queue : /\ owed' = owed \ {u}
                               /\ posts' = [posts EXCEPT ![u] = @ + 1]
           /\ UNCHANGED <<bytes,base,through,held,open,proof,prefix,retired,seal,rotated,grown,original,up,boots>>
Release == /\ up = "run" /\ held /\ held' = FALSE
           /\ UNCHANGED <<bytes,base,through,owed,open,proof,prefix,retired,seal,rotated,grown,original,posts,up,boots>>
\* The sealing record of the open sentence is spooled only when the cap leaves room.
SpoolSeal == /\ up = "run" /\ seal = "unread" /\ Room
             /\ seal' = "spooled" /\ open' = open \ {"live"}
             /\ bytes' = [bytes EXCEPT !["live"] = 1]
             /\ UNCHANGED <<base,through,owed,held,proof,prefix,retired,rotated,grown,original,posts,up,boots>>
PostSeal == /\ up = "run" /\ seal = "spooled" /\ seal' = "posted"
            /\ posts' = [posts EXCEPT !["seal"] = @ + 1]
            /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,rotated,grown,original,up,boots>>
\* A clear puts the live source behind its successor while its record still waits.
Clear == /\ up = "run" /\ seal = "unread" /\ ~rotated /\ ~held
         /\ \A s \in Ended : retired[s]
         /\ rotated' = TRUE
         /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,grown,original,posts,up,boots>>
Halt == /\ up = "run" /\ rotated /\ seal = "unread" /\ ~Room /\ open # {}
        /\ HaltBeforeCollect \/ (QueueEmpty /\ \A s \in Ended : ~CanCollect(s))
        /\ up' = "halt"
        /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,rotated,grown,original,posts,boots>>
\* An ended source with no segment reopens at its cursor and spools the late row there.
Grow == /\ up = "run" /\ ~grown /\ original /\ retired["done"] /\ bytes["done"] = 0 /\ Room
        /\ base["done"] = through["done"]
        /\ grown' = TRUE /\ retired' = [retired EXCEPT !["done"] = FALSE]
        /\ through' = [through EXCEPT !["done"] = 3]
        /\ bytes' = [bytes EXCEPT !["done"] = 1] /\ owed' = IF Fault = "noReread" THEN owed ELSE owed \cup {"late"}
        /\ proof' = [proof EXCEPT !["done"] = "open"]
        /\ UNCHANGED <<base,held,open,prefix,seal,rotated,original,posts,up,boots>>

\* Boot derives work only from retained rows and drops what the ledger already posted.
\* An empty fork without a whole proof would need its parent file at every boot.
At(u) == IF u = "done" THEN 1 ELSE 3
Replayed == {u \in {"done", "late"} : base["done"] < At(u) /\ At(u) <= through["done"]}
Opens(s) == IF bytes[s] > 0 THEN base[s] < through[s]
            ELSE base[s] = through[s] /\ (s = "child" => proof[s] = "end")
Restart == /\ boots > 0 /\ boots' = boots - 1
           /\ up' = IF \A s \in Ended : Opens(s) THEN "run" ELSE "halt"
           /\ original' \in (IF grown THEN {original, FALSE} ELSE {original})
           /\ owed' = {u \in Replayed : posts[u] = 0 /\ (u = "late" => (original' /\ Fault # "noReread"))} \cup (IF held THEN {"done"} ELSE {})
           /\ open' = (IF bytes["only"] > 0 THEN {"only"} ELSE {})
                      \cup (IF seal = "unread" THEN {"live"} ELSE {})
           /\ prefix' \in BOOLEAN
           /\ \E whole \in BOOLEAN : proof' = [s \in Ended |->
                IF whole /\ retired[s] /\ open' = {} /\ bytes[s] > 0 /\ (s = "child" => prefix')
                THEN "end" ELSE proof[s]]
           /\ UNCHANGED <<bytes,base,through,held,retired,seal,rotated,grown,posts>>

Step == \/ \E s \in Ended : Collect(s) \/ Retire(s)
        \/ Deliver \/ Release \/ SpoolSeal \/ PostSeal \/ Clear \/ Halt \/ Grow \/ Restart
Next == Step \/ UNCHANGED vars
Spec == /\ Init /\ [][Next]_vars
        /\ \A s \in Ended : WF_vars(Collect(s)) /\ WF_vars(Retire(s))
        /\ WF_vars(Deliver) /\ WF_vars(Release) /\ WF_vars(SpoolSeal) /\ WF_vars(PostSeal)

UnpublishedKept ==
    /\ posts["done"] = 0 => (bytes["done"] > 0 /\ base["done"] = 0)
    /\ (grown /\ original /\ posts["late"] = 0) => bytes["done"] > 0
    /\ bytes["only"] > 0
ParentKept == bytes["fork"] > 0
EmptySourceOpens == \A s \in Ended : Opens(s)
NoDuplicatePost == \A u \in Units : posts[u] <= 1
EndedSpoolFreed == /\ (retired["done"] /\ posts["done"] = 1) ~> (bytes["done"] = 0)
                   /\ (up = "run" /\ prefix) ~> (bytes["child"] = 0 \/ ~prefix)
SentenceContinues == (seal = "unread") ~> (seal = "posted")
LateRowPosts == (grown /\ original) ~> (posts["late"] = 1 \/ ~original)
=============================================================================
