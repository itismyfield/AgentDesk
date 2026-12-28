-------------------------- MODULE AgyAcpScreen --------------------------
EXTENDS Naturals, FiniteSets, Sequences
CONSTANT Version
Before == Version = "before"
VARIABLES phase, pending, taken, tool, ack, fresh, quiet, recovered, exited, owned
vars == <<phase,pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Ids == 1..4
Words(i) == CASE i \in {1,4} -> <<"fox">>
              [] i = 2 -> <<"shade">>
              [] OTHER -> <<"one","two","three">>
Candidates(w) == {i \in pending : Words(i) = w}
First(w) == CHOOSE i \in Candidates(w) : \A j \in Candidates(w) : i <= j
Init == /\ phase = "active" /\ pending = Ids /\ taken = <<>>
        /\ ack = "none" /\ fresh = FALSE /\ quiet = FALSE /\ exited = FALSE
        /\ recovered \in BOOLEAN /\ tool \in BOOLEAN /\ owned \in BOOLEAN
FirstPending == CHOOSE i \in pending : \A j \in pending : i <= j
Recognized(w) == /\ Candidates(w) # {}
                 /\ (~Before \/ (FirstPending \in Candidates(w) /\ w # Words(3)))
Consume == /\ phase = "active"
           /\ \E w \in {Words(i) : i \in Ids} \cup {<<"outside">>,<<"onetwothree">>} :
                IF Recognized(w)
                THEN /\ pending' = pending \ {First(w)}
                     /\ taken' = Append(taken, First(w)) /\ UNCHANGED phase
                ELSE /\ phase' = IF Candidates(w) = {} THEN "foreign" ELSE "wrongCut"
                     /\ UNCHANGED <<pending,taken>>
           /\ UNCHANGED <<tool,ack,fresh,quiet,recovered,exited,owned>>
Stop == /\ phase = "active" /\ phase' = "stopping"
        /\ ack' \in {"confirmed","sent","stillWorking","failed"}
        /\ UNCHANGED <<pending,taken,tool,fresh,quiet,recovered,exited,owned>>
Observe == /\ phase \in {"stopping","boundary"}
           /\ \/ /\ quiet' = TRUE /\ fresh' \in {fresh, TRUE} /\ UNCHANGED <<tool,exited>>
              \/ /\ tool' = FALSE /\ UNCHANGED <<quiet,fresh,exited>>
              \/ /\ exited' = TRUE /\ UNCHANGED <<quiet,fresh,tool>>
           /\ UNCHANGED <<phase,pending,taken,ack,recovered,owned>>
Boundary == /\ phase = "stopping" /\ phase' = "boundary"
            /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Retry == /\ phase = "stopping" /\ recovered /\ tool /\ ~exited
         /\ ack' \in {"confirmed","sent","stillWorking","failed"}
         /\ UNCHANGED <<phase,pending,taken,tool,fresh,quiet,recovered,exited,owned>>
Close == /\ phase = "stopping" /\ ~recovered /\ owned /\ phase' = "closed"
         /\ exited' = TRUE /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,owned>>
Proof == exited \/ (~tool /\ (phase = "boundary" \/ (quiet /\ (ack = "confirmed" \/ fresh))))
ReviewProof == exited \/ (quiet /\ ~tool /\ (ack = "confirmed" \/ (ack = "sent" /\ fresh)))
Seal == /\ phase \in {"stopping","boundary","closed"}
        /\ CASE Before -> exited \/ quiet
                [] Version = "review" -> ReviewProof
                [] OTHER -> Proof
        /\ phase' = IF ack = "failed" /\ ~exited THEN "refused" ELSE "cancelled"
        /\ UNCHANGED <<pending,taken,tool,ack,fresh,quiet,recovered,exited,owned>>
Next == Consume \/ Stop \/ Observe \/ Close \/ Seal \/ UNCHANGED vars
        \/ (Version = "fixed" /\ (Boundary \/ Retry))
KnownRequest == phase # "wrongCut"
Accounting == /\ pending \cup {taken[i] : i \in DOMAIN taken} = Ids
              /\ Cardinality(pending) + Len(taken) = Cardinality(Ids)
              /\ 4 \notin pending => 1 \notin pending
ToolEnded == phase = "cancelled" => exited \/ ~tool
SafeStop == phase = "cancelled" => exited \/ ack # "failed"
Evidence == [][(phase' = "cancelled" /\ phase # "cancelled") => Proof]_vars
Spec == Init /\ [][Next]_vars /\ WF_vars(Seal)
RecoveredFinishes == (recovered /\ phase \in {"stopping","boundary"} /\ quiet /\ fresh /\ ~tool)
                     ~> (phase \in {"cancelled","refused"})
Scope == phase = "closed" => owned /\ ~recovered
=============================================================================
