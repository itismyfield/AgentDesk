---------------------------- MODULE WriterSpoolGc ----------------------------
EXTENDS Naturals
CONSTANTS KeepEnded, GlobalUnsealed, ExtendProof, HaltBeforeCollect, Fault, Expiry
VARIABLES bytes, base, through, owed, held, open, proof, prefix, retired, seal,
          rotated, grown, posts, up, boots, x
vars == <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,rotated,grown,posts,up,boots,x>>

\* "done" is settled but its last rows owe nothing, "only" announced a body that never
\* got its sealing record, "fork" is the parent of the live source and of "child".
\* proof "open" still misses rows, or lists a row that was settled without a new proof.
\* prefix: this run verified the parent prefix that the scope of "child" needs.
\* held: the unit of "done" is an input notice the ledger holds back from the queue.
\*
\* Expiry {} is the first seven days, when nothing expires. With "on", x follows an ended
\* source past them:
\*   last    the source the binding log names last; "wait" while a Pending names none yet
\*   view    the source this writer applied last, behind: events of the log it has not applied
\*   quiet   sources whose last spool write is seven days old
\*   keyed   the held notice of "done" has its UUID
\*   shut    units closed without a post, and "only" once its open turn was dropped
\*   again   the unit whose post came back not found, until the ledger has sent it once more
\*   wrong, leaked   a close of the source the log names last, a post of a quiet replaced one
Ended == {"done", "only", "fork", "child"}
Sources == Ended \cup {"live"}
Units == {"done", "late", "seal"}
Cap == 5
Used == bytes["done"] + bytes["only"] + bytes["fork"] + bytes["child"] + bytes["live"]
Room == Used < Cap
Aging == "on" \in Expiry

\* With expiry the live sentence is posted and "child" is freed: only "done" and "only" age.
Init == /\ bytes = [s \in Sources |-> CASE s = "done" -> 2
                                         [] s = "live" -> IF Aging THEN 1 ELSE 0
                                         [] s = "child" -> IF Aging THEN 0 ELSE 1 [] OTHER -> 1]
        /\ base = [s \in Ended |-> IF s = "child" /\ Aging THEN 1 ELSE 0]
        /\ through = [s \in Ended |-> IF s = "done" THEN 2 ELSE 1]
        /\ owed \in {{}, {"done"}} /\ held \in {h \in BOOLEAN : h => owed # {}}
        /\ open = IF Aging THEN {"only"} ELSE {"only", "live"}
        /\ proof \in {p \in [Ended -> {"open", "end"}] : p["only"] = "end" /\ p["fork"] = "end"
                                                       /\ (Aging => p["child"] = "end")}
        /\ prefix \in {TRUE, Aging}
        /\ retired \in {r \in [Ended -> BOOLEAN] : r["child"] /\ (Aging => \A s \in Ended : r[s])}
        /\ seal = (IF Aging THEN "posted" ELSE "unread") /\ rotated = FALSE /\ grown = FALSE
        /\ posts = [u \in Units |-> IF (u = "done" /\ owed = {}) \/ (u = "seal" /\ Aging) THEN 1 ELSE 0]
        /\ up = "run" /\ boots = IF Aging THEN 1 ELSE 2
        /\ \E k \in {k \in BOOLEAN : k \/ (Aging /\ held)} :
             x = [last |-> "live", view |-> "live", behind |-> FALSE, quiet |-> {}, keyed |-> k,
                  shut |-> {}, again |-> {}, binds |-> IF Aging THEN 2 ELSE 0, wrong |-> FALSE, leaked |-> FALSE]

Queue == (IF held THEN owed \ {"done"} ELSE owed) \cup x.again
QueueEmpty == Queue = {} /\ seal # "spooled"
Sealed(s) == IF GlobalUnsealed THEN open = {} ELSE Fault = "unsealed" \/ s \notin open
Certified(s) == proof[s] = "end" \/ (ExtendProof /\ (s = "child" => prefix))
CanCollect(s) == /\ Fault = "owed" \/ QueueEmpty
                 /\ ~x.behind /\ x.view # s
                 /\ retired[s] /\ (Fault = "parent" \/ s # "fork") /\ Sealed(s)
                 /\ bytes[s] > 0 /\ KeepEnded = 0
                 /\ (s = "done" /\ held) => Fault = "notice"
                 /\ Certified(s) \/ (Fault = "proof" /\ s = "child")
Collect(s) == /\ up = "run" /\ CanCollect(s)
              /\ bytes' = [bytes EXCEPT ![s] = 0]
              /\ base' = [base EXCEPT ![s] = through[s]]
              /\ proof' = [proof EXCEPT ![s] = IF Certified(s) THEN "end" ELSE @]
              /\ UNCHANGED <<through,owed,held,open,prefix,retired,seal,rotated,grown,posts,up,boots,x>>
Retire(s) == /\ up = "run" /\ ~retired[s] /\ x.view # s /\ retired' = [retired EXCEPT ![s] = TRUE]
             /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,seal,rotated,grown,posts,up,boots,x>>
\* Both queued units come from "done". Once it is quiet they wait until the applied log says
\* whether it is still the latest source. The writer holds back only what is in its queue.
Postable(u) == \/ "unheld" \in Expiry \/ "done" \notin x.quiet \/ u \notin owed
               \/ (~x.behind /\ x.view = "done")
Deliver == /\ up = "run"
           /\ \E u \in IF x.again = {} THEN Queue ELSE x.again :
                /\ Postable(u) /\ owed' = owed \ {u} /\ posts' = [posts EXCEPT ![u] = @ + 1]
           /\ x' = [x EXCEPT !.again = {}, !.leaked = @ \/ ("done" \in x.quiet /\ x.last # "done")]
           /\ UNCHANGED <<bytes,base,through,held,open,proof,prefix,retired,seal,rotated,grown,up,boots>>
\* A post that came back not found is sent once more, before the rest of the queue. The unit
\* keeps its place until then. The mutant gives the place up.
Miss == /\ up = "run" /\ Aging /\ "row" \notin Expiry /\ x.again = {}
        /\ \E u \in Queue : /\ Postable(u) /\ x' = [x EXCEPT !.again = {u}]
                            /\ owed' = IF "forget" \in Expiry THEN owed \ {u} ELSE owed
        /\ UNCHANGED <<bytes,base,through,held,open,proof,prefix,retired,seal,rotated,grown,posts,up,boots>>
\* A row seven days old is refused, and one without a UUID cannot be admitted.
Release == /\ up = "run" /\ held /\ x.keyed /\ "done" \notin x.quiet /\ held' = FALSE
           /\ UNCHANGED <<bytes,base,through,owed,open,proof,prefix,retired,seal,rotated,grown,posts,up,boots,x>>
\* The sealing record of the open sentence is spooled only when the cap leaves room.
SpoolSeal == /\ up = "run" /\ seal = "unread" /\ Room
             /\ seal' = "spooled" /\ open' = open \ {"live"}
             /\ bytes' = [bytes EXCEPT !["live"] = 1]
             /\ UNCHANGED <<base,through,owed,held,proof,prefix,retired,rotated,grown,posts,up,boots,x>>
PostSeal == /\ up = "run" /\ seal = "spooled" /\ seal' = "posted"
            /\ posts' = [posts EXCEPT !["seal"] = @ + 1]
            /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,rotated,grown,up,boots,x>>
\* A clear puts the live source behind its successor while its record still waits.
Clear == /\ up = "run" /\ seal = "unread" /\ ~rotated /\ ~held /\ ~Aging
         /\ \A s \in Ended : retired[s]
         /\ rotated' = TRUE
         /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,grown,posts,up,boots,x>>
Halt == /\ up = "run" /\ rotated /\ seal = "unread" /\ ~Room /\ open # {}
        /\ HaltBeforeCollect \/ (QueueEmpty /\ \A s \in Ended : ~CanCollect(s))
        /\ up' = "halt"
        /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,rotated,grown,posts,boots,x>>
\* An ended source with no segment reopens at its cursor and spools the late row there.
Grow == /\ up = "run" /\ ~grown /\ (retired["done"] \/ x.view = "done") /\ bytes["done"] = 0 /\ Room
        /\ base["done"] = through["done"]
        /\ grown' = TRUE /\ retired' = [retired EXCEPT !["done"] = FALSE]
        /\ through' = [through EXCEPT !["done"] = 3]
        /\ bytes' = [bytes EXCEPT !["done"] = 1] /\ owed' = owed \cup {"late"}
        /\ proof' = [proof EXCEPT !["done"] = "open"]
        /\ x' = [x EXCEPT !.quiet = @ \ {"done"}]
        /\ UNCHANGED <<base,held,open,prefix,seal,rotated,posts,up,boots>>

Bind == /\ up = "run" /\ x.binds > 0 /\ x.last # "wait"
        /\ \E s \in {"live", "done", "wait"} \ {x.last} :
             x' = [x EXCEPT !.last = s, !.behind = TRUE, !.binds = @ - 1]
        /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,rotated,grown,posts,up,boots>>
Resolve == /\ x.last = "wait" /\ \E s \in {"live", "done"} : x' = [x EXCEPT !.last = s]
           /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,rotated,grown,posts,up,boots>>
Follow == /\ up = "run" /\ x.behind /\ x.last # "wait"
          /\ x' = [x EXCEPT !.view = x.last, !.behind = FALSE]
          /\ retired' = [retired EXCEPT !["done"] = @ /\ x.last # "done"]
          /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,seal,rotated,grown,posts,up,boots>>
Quiet(s) == /\ Aging /\ s \notin x.quiet /\ bytes[s] > 0
            /\ x' = [x EXCEPT !.quiet = @ \cup {s}]
            /\ UNCHANGED <<bytes,base,through,owed,held,open,proof,prefix,retired,seal,rotated,grown,posts,up,boots>>

\* A close by record needs no UUID, and the log must be applied before it. The mutants close
\* on the writer's own view, need the UUID, or close by the age of the row alone.
Closes(s) == IF s # "done" THEN {}
             ELSE owed \ (IF "keyed" \in Expiry /\ held /\ ~x.keyed THEN {"done"} ELSE {})
Shut(s, units) == /\ owed' = owed \ units /\ open' = open \ {s}
                  /\ held' = (held /\ "done" \notin units)
                  /\ x' = [x EXCEPT !.shut = @ \cup units \cup (open \cap {s}), !.again = @ \ units,
                                    !.wrong = @ \/ x.last \in {s, "wait"}]
                  /\ UNCHANGED <<bytes,base,through,proof,prefix,retired,seal,rotated,grown,posts,up,boots>>
Expire(s) == /\ up = "run" /\ s \in x.quiet /\ x.view # s /\ ("stale" \in Expiry \/ ~x.behind)
             /\ Closes(s) # {} \/ s \in open
             /\ Shut(s, Closes(s))
CloseRow == /\ up = "run" /\ "row" \in Expiry /\ held /\ x.keyed /\ "done" \in x.quiet
            /\ Shut("done", {"done"})
\* The UUID of a retained row can arrive after its record was closed.
Key == /\ up = "run" /\ ~x.keyed /\ x' = [x EXCEPT !.keyed = TRUE]
       /\ owed' = owed \cup (IF "reopen" \in Expiry THEN x.shut \cap {"done"} ELSE {})
       /\ UNCHANGED <<bytes,base,through,held,open,proof,prefix,retired,seal,rotated,grown,posts,up,boots>>

\* Boot derives work only from retained rows and drops what the ledger already posted.
\* An empty fork without a whole proof would need its parent file at every boot.
At(u) == IF u = "done" THEN 1 ELSE 3
Replayed == {u \in {"done", "late"} : base["done"] < At(u) /\ At(u) <= through["done"]}
Opens(s) == IF bytes[s] > 0 THEN base[s] < through[s]
            ELSE base[s] = through[s] /\ (s = "child" => proof[s] = "end")
Restart == /\ boots > 0 /\ boots' = boots - 1
           /\ up' = IF \A s \in Ended : Opens(s) THEN "run" ELSE "halt"
           /\ owed' = {u \in Replayed \ x.shut : posts[u] = 0} \cup (IF held THEN {"done"} ELSE {})
           /\ x' = [x EXCEPT !.behind = Aging, !.again = @ \ x.shut]
           /\ open' = (IF bytes["only"] > 0 THEN {"only"} ELSE {})
                      \cup (IF seal = "unread" THEN {"live"} ELSE {})
           /\ prefix' \in {TRUE, Aging}
           /\ \E whole \in BOOLEAN : proof' = [s \in Ended |->
                IF whole /\ retired[s] /\ open' = {} /\ bytes[s] > 0 /\ (s = "child" => prefix')
                THEN "end" ELSE proof[s]]
           /\ UNCHANGED <<bytes,base,through,held,retired,seal,rotated,grown,posts>>

Step == \/ \E s \in Ended : Collect(s) \/ Retire(s)
        \/ Deliver \/ Miss \/ Release \/ SpoolSeal \/ PostSeal \/ Clear \/ Halt \/ Grow \/ Restart
        \/ Bind \/ Resolve \/ Follow \/ CloseRow \/ Key
        \/ \E s \in {"done", "only"} : Quiet(s) \/ Expire(s)
Next == Step \/ UNCHANGED vars
Spec == /\ Init /\ [][Next]_vars
        /\ \A s \in Ended : WF_vars(Collect(s)) /\ WF_vars(Retire(s))
        /\ WF_vars(Deliver) /\ WF_vars(Release) /\ WF_vars(SpoolSeal) /\ WF_vars(PostSeal)
        /\ WF_vars(Follow) /\ WF_vars(Expire("done")) /\ WF_vars(Expire("only"))

UnpublishedKept ==
    /\ (posts["done"] = 0 /\ "done" \notin x.shut) => (bytes["done"] > 0 /\ base["done"] = 0)
    /\ (grown /\ posts["late"] = 0 /\ "late" \notin x.shut) => bytes["done"] > 0
    /\ bytes["only"] > 0 \/ "only" \in x.shut
ParentKept == bytes["fork"] > 0
EmptySourceOpens == \A s \in Ended : Opens(s)
NoDuplicatePost == \A u \in Units : posts[u] <= 1
LatestNeverExpires == ~x.wrong
QuietEndedNeverPosts == ~x.leaked
ExpiredStaysClosed == \A u \in x.shut \cap Units : posts[u] = 0
EndedSpoolFreed == /\ (retired["done"] /\ posts["done"] = 1) ~> (bytes["done"] = 0)
                   /\ (up = "run" /\ prefix) ~> (bytes["child"] = 0 \/ ~prefix)
SentenceContinues == (seal = "unread") ~> (seal = "posted")
LateRowPosts == grown ~> (posts["late"] = 1 \/ "late" \in x.shut \/ x.last = "wait")
QuietEndedFreed == \A s \in {"done", "only"} :
    (s \in x.quiet /\ x.last \notin {s, "wait"})
        ~> (bytes[s] = 0 \/ s \notin x.quiet \/ x.last \in {s, "wait"})
=============================================================================
