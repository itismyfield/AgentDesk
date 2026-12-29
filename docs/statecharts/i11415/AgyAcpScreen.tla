-------------------------- MODULE AgyAcpScreen --------------------------
EXTENDS Naturals, FiniteSets, Sequences
CONSTANT Version
Before == Version = "before"
VARIABLES phase, pending, taken, tool, ack, fresh, quiet, recovered, exited, owned, releasing
turn == <<phase,pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
vars == <<turn,releasing>>
Ids == 1..4
Tasks == {"foreground", "job/1"}
Words(i) == CASE i \in {1,4} -> <<"fox">>
              [] i = 2 -> <<"shade">>
              [] OTHER -> <<"one","two","three">>
Candidates(w) == {i \in pending : Words(i) = w}
First(w) == CHOOSE i \in Candidates(w) : \A j \in Candidates(w) : i <= j
Init == /\ releasing = FALSE
        /\ phase \in (IF Version = "fixed" THEN {"active","idle","assigned"} ELSE {"active"}) /\ pending = Ids /\ taken = <<>>
        /\ ack = "none" /\ fresh = FALSE /\ quiet = FALSE /\ exited = FALSE
        /\ recovered \in BOOLEAN /\ tool \in SUBSET Tasks /\ owned \in BOOLEAN
FirstPending == CHOOSE i \in pending : \A j \in pending : i <= j
Recognized(w) == /\ Candidates(w) # {}
                 /\ (~Before \/ (FirstPending \in Candidates(w) /\ w # Words(3)))
Ordered == SelectSeq(<<1,2,3,4>>, LAMBDA i : i \in pending)
Groups == {SubSeq(Ordered, 1, n) : n \in 2..Len(Ordered)}
Bodies(g) == [i \in DOMAIN g |-> Words(g[i])]
Records == {<<Words(i)>> : i \in Ids} \cup {Bodies(g) : g \in Groups}
           \cup {<<<<"outside">>>>, <<<<"onetwothree">>>>, <<Words(1),<<"outside">>,Words(2)>>}
Match(b) == IF Len(b) = 1
            THEN IF Recognized(b[1]) THEN <<First(b[1])>> ELSE <<>>
            ELSE IF Version = "fixed" /\ Len(b) <= Len(Ordered) /\ b = Bodies(SubSeq(Ordered, 1, Len(b)))
                 THEN SubSeq(Ordered, 1, Len(b)) ELSE <<>>
Consume == /\ phase = "active"
           /\ \E b \in Records :
                LET group == Match(b) IN
                IF group # <<>>
                THEN /\ pending' = pending \ {group[i] : i \in DOMAIN group}
                     /\ taken' = taken \o group /\ UNCHANGED phase
                ELSE /\ phase' = IF Len(b) = 1 /\ Candidates(b[1]) # {} THEN "wrongCut" ELSE "foreign"
                     /\ UNCHANGED <<pending,taken>>
           /\ UNCHANGED <<tool,ack,fresh,quiet,recovered,exited,owned>>
Stop == /\ phase = "active" /\ phase' = "stopping"
        /\ ack' \in {"confirmed","sent","stillWorking","failed"}
        /\ UNCHANGED <<pending,taken,tool,fresh,quiet,recovered,exited,owned>>
Observe == /\ phase \in {"stopping","boundary"}
           /\ \/ /\ quiet' = TRUE /\ fresh' \in {fresh, TRUE} /\ UNCHANGED <<tool,exited>>
              \/ /\ \E id \in Tasks \cup {"lateJob","job/10"} : tool' = tool \ {id}
                 /\ UNCHANGED <<quiet,fresh,exited>>
              \/ /\ phase = "stopping" /\ ~quiet
                 /\ \E id \in {"foreground","lateJob"} : tool' = tool \cup {id}
                 /\ UNCHANGED <<quiet,fresh,exited>>
              \/ /\ exited' = TRUE /\ UNCHANGED <<quiet,fresh,tool>>
           /\ UNCHANGED <<phase,pending,taken,ack,recovered,owned>>
Boundary == /\ phase = "stopping" /\ phase' = "boundary"
            /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Retry == /\ phase = "stopping" /\ recovered /\ tool # {} /\ ~exited
         /\ ack' \in {"confirmed","sent","stillWorking","failed"}
         /\ UNCHANGED <<phase,pending,taken,tool,fresh,quiet,recovered,exited,owned>>
Close == /\ phase = "stopping" /\ ~recovered /\ owned /\ phase' = "closed"
         /\ exited' = TRUE /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,owned>>
BackgroundReady == /\ phase = "stopping" /\ quiet /\ ack # "failed"
                   /\ tool = {"job/1"}
Proof == exited \/ BackgroundReady
         \/ (tool = {} /\ (phase = "boundary" \/ (quiet /\ (ack = "confirmed" \/ fresh))))
ReviewProof == exited \/ (quiet /\ tool = {} /\ (ack = "confirmed" \/ (ack = "sent" /\ fresh)))
Seal == /\ phase \in {"stopping","boundary","closed"}
        /\ CASE Before -> exited \/ quiet
                [] Version = "review" -> ReviewProof
                [] OTHER -> Proof
        /\ phase' = IF ack = "failed" /\ ~exited THEN "refused" ELSE "cancelled"
        /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Discover == /\ phase = "idle" /\ ~exited /\ owned
            /\ phase' = "typed"
            /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
PostInput == /\ phase = "typed" /\ phase' = "awaiting"
             /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Restart == /\ phase \in {"typed","awaiting"} /\ ~recovered /\ recovered' = TRUE
           /\ UNCHANGED <<phase,pending,taken,tool,ack,fresh,quiet,exited,owned>>
TypedExit == /\ phase = "awaiting" /\ ~exited /\ exited' = TRUE
             /\ UNCHANGED <<phase,pending,taken,tool,ack,fresh,quiet,recovered,owned>>
Provisional == /\ phase = "awaiting" /\ ~quiet /\ ~exited /\ fresh' = TRUE
               /\ UNCHANGED <<phase,pending,taken,tool,ack,quiet,recovered,exited,owned>>
TypedReady == /\ phase = "awaiting" /\ ~quiet /\ ~exited /\ quiet' = TRUE
              /\ UNCHANGED <<phase,pending,taken,tool,ack,fresh,recovered,exited,owned>>
FinishTyped == /\ phase = "awaiting" /\ (quiet \/ exited) /\ phase' = "settled"
               /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Admit == /\ ~releasing /\ phase \in {"idle","settled"} /\ phase' = "active"
         /\ fresh' = FALSE /\ quiet' = FALSE /\ exited' = FALSE
         /\ UNCHANGED <<pending,taken,tool,ack,recovered,owned>>
IdleAgain == /\ ~releasing /\ phase = "settled" /\ ~exited /\ phase' = "idle"
             /\ fresh' = FALSE /\ quiet' = FALSE
             /\ UNCHANGED <<pending,taken,tool,ack,recovered,exited,owned>>
DirectOwned == phase \in {"typed","awaiting","settled"} => owned /\ pending = Ids
DirectOrder == [][(phase \in {"typed","awaiting"}) => phase' # "active"]_vars
DirectEvidence == [][(phase = "awaiting" /\ phase' = "settled") => (quiet \/ exited)]_vars
ExitSettles == (phase = "awaiting" /\ exited) ~> (phase = "settled")
RequestUnbind == /\ phase = "awaiting" /\ ~releasing /\ releasing' = TRUE
                 /\ UNCHANGED turn
ReleaseWaits == [][(~releasing /\ releasing') => (phase' = "awaiting" /\ UNCHANGED <<exited,quiet>>)]_vars
Unbind == /\ phase = "settled" /\ releasing /\ phase' = "detached"
          /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Released == releasing ~> (phase = "detached")
TaskDoesNotBlock == (phase = "awaiting" /\ "job/1" \in tool /\ ~exited)
                     => IF quiet THEN ENABLED FinishTyped ELSE ENABLED TypedReady
LateReply == /\ phase = "settled" /\ ~exited /\ ~releasing /\ "job/1" \in tool
             /\ phase' = "awaiting" /\ fresh' = TRUE /\ quiet' = FALSE
             /\ tool' = tool \ {"job/1"}
             /\ UNCHANGED <<pending,taken,ack,recovered,exited,owned>>
ReplySettles == (phase = "awaiting" /\ fresh) ~> (phase = "settled")
Delegated == /\ phase = "assigned" /\ phase' \in {"working","stopped","failed"}
             /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
FirstReply == /\ phase = "working"
              /\ phase' = IF "job/1" \in tool THEN "waiting" ELSE "done"
              /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
FinishJob == /\ phase = "waiting" /\ \E id \in {"job/1","job/10"} : tool' = tool \ {id}
             /\ phase' = IF "job/1" \in tool' THEN "waiting" ELSE "done"
             /\ UNCHANGED <<pending,taken,ack,fresh,quiet,recovered,exited,owned>>
Submit == /\ phase \in {"done","failed","stopped"} /\ phase' \in {"sent","silent"}
          /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Confirm == /\ phase = "sent" /\ ack' \in {"none","recorded"}
           /\ phase' = IF ack' = "recorded" THEN "woken" ELSE "sent"
           /\ UNCHANGED <<pending,taken,tool,fresh,quiet,recovered,exited,owned>>
WaitForOwnJob == phase = "done" => "job/1" \notin tool
RecordedOnce == /\ (phase = "woken" <=> ack = "recorded")
                /\ (phase \in {"woken","silent"} => ~ENABLED Submit)
Advance == Delegated \/ FirstReply \/ FinishJob \/ Submit \/ Confirm
           \/ LateReply \/ TypedExit \/ Provisional \/ TypedReady \/ Unbind
           \/ Seal \/ Discover \/ PostInput \/ Restart \/ FinishTyped \/ Admit \/ IdleAgain \/ UNCHANGED turn
           \/ ((Version # "fixed" \/ ~BackgroundReady)
               /\ (Consume \/ Stop \/ Observe \/ Close \/ (Version = "fixed" /\ (Boundary \/ Retry))))
Next == RequestUnbind \/ (Advance /\ UNCHANGED releasing)
KnownRequest == /\ phase # "wrongCut"
                /\ \A g \in Groups : Match(Bodies(g)) = g
                /\ Match(<<Words(1),<<"outside">>,Words(2)>>) = <<>>
Accounting == /\ pending \cup {taken[i] : i \in DOMAIN taken} = Ids
              /\ Cardinality(pending) + Len(taken) = Cardinality(Ids)
              /\ 4 \notin pending => 1 \notin pending
ToolEnded == phase = "cancelled" => exited \/ tool = {} \/ (quiet /\ tool = {"job/1"})
SafeStop == phase = "cancelled" => exited \/ ack # "failed"
Evidence == [][(phase' = "cancelled" /\ phase # "cancelled") => Proof]_vars
Spec == Init /\ [][Next]_vars /\ WF_turn(Seal) /\ WF_turn(PostInput) /\ WF_turn(TypedReady) /\ WF_turn(FinishTyped) /\ WF_turn(Unbind)
TypedFinishes == (phase = "typed") ~> (phase = "settled")
RecoveredFinishes == /\ (recovered /\ phase \in {"stopping","boundary"} /\ quiet /\ fresh /\ tool = {})
                        ~> (phase \in {"cancelled","refused"})
                     /\ BackgroundReady ~> (phase = "cancelled")
Scope == phase = "closed" => owned /\ ~recovered
=============================================================================
