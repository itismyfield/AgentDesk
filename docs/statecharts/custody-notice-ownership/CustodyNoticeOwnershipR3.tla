--------------------- MODULE CustodyNoticeOwnershipR3 ---------------------
\* Code SHA: 62e8191c3c (base) + 6dde4bbc02 (S1) / 8b4a40114d (fix3) / design r1 (d1) / r2.
\* r2 adds node roles: the message_outbox loop runs on the cluster leader only
\* (worker_registry.rs:258-271, registry.rs:236-249, 527-569), while the boot
\* custody pass runs on every provider runtime (boot_reaper.rs:132-134).
\* r3 adds the provider gateway role of A (gateway / standby) apart from the
\* cluster leader, a target thread whose parent alone is allowlisted, channel
\* runtime selection apart from provider registration, and the retry budget
\* (server/mod.rs:51-53, 1622-1638) ending in failed.
\* Node A holds every custody copy; node B holds none. "G" is an ordinary row.
EXTENDS Naturals, FiniteSets, Sequences
CONSTANTS Mode, Mut, Notices, Legacy, Limit, InitLeader, MaxMoves,
          ThreadTarget, AGatewayInit, MaxRetry
ASSUME Mode \in {"base", "fix3", "d1", "r2", "r3"}
ASSUME Mut \in {"none", "noOwnerDrain", "noHandOff", "noKeepStamp", "noFenceHold",
                "noGcExpiry", "noRegenGuard", "gcIgnoresLease", "noRestSelect"}
ASSUME ThreadTarget \in BOOLEAN /\ AGatewayInit \in BOOLEAN /\ MaxRetry \in 0..4
ASSUME Notices \subseteq 1..4 /\ Legacy \subseteq Notices
ASSUME Limit \in 1..10 /\ InitLeader \in {"A", "B"} /\ MaxMoves \in 0..2

Nodes == {"A", "B"}
G == 0
Items == Notices \cup {G}
Loops == {"main", "own"}
Lease(x, l) == x \o l          \* "Amain", "Aown", "Bmain", "Bown"
Leases == {Lease(x, l) : x \in Nodes, l \in Loops}

VARIABLES st, own, lease, fenced, exp, late, needed, aged, gst, glease,
          upA, leader, todoA, busy, posts, postBy, bClaims, gcDel, liveDel,
          crashes, moves, downAtAge, aGateway, retries
vars == <<st, own, lease, fenced, exp, late, needed, aged, gst, glease,
          upA, leader, todoA, busy, posts, postBy, bClaims, gcDel, liveDel,
          crashes, moves, downAtAge, aGateway, retries>>
rowVars == <<st, own, lease, fenced, exp, late, retries>>
envVars == <<needed, aged, upA, leader, crashes, moves, downAtAge, aGateway>>

\* -- code facts ------------------------------------------------------------
OwnerCol == Mode \in {"fix3", "d1", "r2", "r3"}
Design == Mode \in {"d1", "r2", "r3"}
Drain == Mode \in {"r2", "r3"}
Guard == Design /\ Mut # "noRegenGuard"                        \* R8
Wanted(n) == needed[n] /\ ~(Guard /\ aged)
StampOnKeep == Design /\ Mut # "noKeepStamp"                    \* R3
Up(x) == IF x = "A" THEN upA ELSE TRUE
\* Which loops a node runs: main only on the leader; r2 adds the owner drain
\* (WorkerLocal) on every node.
Runs(x, l) == Up(x) /\ (IF l = "main" THEN leader = x
                        ELSE Drain /\ Mut # "noOwnerDrain")
Open(n) == st[n] = "pending" \/ (st[n] = "processing" /\ lease[n] = "stale")
Scope(x, l, n) ==
    IF l = "own" THEN own[n] = x
    ELSE IF Mode = "base" THEN TRUE
    ELSE own[n] \in {"null", x}                       \* fix3 filter = R4 (r2 MainClaimsOwned)
GOpen == gst = "pending" \/ (gst = "processing" /\ glease = "stale")
Cands(x, l) == {n \in Notices : Open(n) /\ Scope(x, l, n)}
               \cup (IF l = "main" /\ GOpen THEN {G} ELSE {})
Rank(i) == IF i = G THEN 5 ELSE IF late[i] THEN 10 + i ELSE i
Batch(x, l) == {i \in Cands(x, l) :
                  Cardinality({j \in Cands(x, l) : Rank(j) < Rank(i)}) < Limit}
Min2(k) == IF k >= 2 THEN 2 ELSE k
\* Channel runtime selection for the target (session_notice_delivery.rs:61-70 ->
\* runtime_resolve.rs:173-230, 301-306). Provider registration alone is not enough:
\* an exact allowlisted channel or a gateway context matches; a thread whose
\* parent alone is allowlisted on a standby runtime matches only under r3 R10.
\* B stands for the gateway leader and always selects.
Select(x) == x = "B" \/ ~ThreadTarget \/ aGateway
             \/ (Mode = "r3" /\ Mut # "noRestSelect")
\* Work a node can do right now. Seven days do not pass while any exists.
Work == \/ upA /\ todoA # {}
        \/ \E x \in Nodes, l \in Loops :
              Runs(x, l) /\ (busy[x][l] # {} \/ Batch(x, l) # {})

Init ==
    /\ st = [n \in Notices |-> IF n \in Legacy THEN "pending" ELSE "none"]
    /\ own = [n \in Notices |-> "null"]
    /\ lease = [n \in Notices |-> "none"]
    /\ fenced = [n \in Notices |-> FALSE]
    /\ exp = [n \in Notices |-> FALSE]
    /\ late = [n \in Notices |-> n \notin Legacy]
    /\ needed = [n \in Notices |-> TRUE]
    /\ aged = FALSE
    /\ gst = "pending" /\ glease = "none"
    /\ upA = TRUE /\ leader = InitLeader /\ todoA = Notices
    /\ busy = [x \in Nodes |-> [l \in Loops |-> {}]]
    /\ posts = [n \in Notices |-> 0]
    /\ postBy = [n \in Notices |-> {}]
    /\ bClaims = [n \in Notices |-> 0]
    /\ gcDel = [n \in Notices |-> FALSE]
    /\ liveDel = FALSE
    /\ crashes = [x \in Nodes |-> 0]
    /\ moves = 0
    /\ downAtAge = FALSE
    /\ aGateway = AGatewayInit
    /\ retries = [n \in Notices |-> 0]

\* -- delivery.rs::reconcile on A (holds the copy) --------------------------
Keep(n) ==
    /\ st' = [st EXCEPT ![n] = IF st[n] = "held" THEN "pending" ELSE st[n]]
    /\ exp' = [exp EXCEPT ![n] = FALSE]
    /\ own' = [own EXCEPT ![n] = IF StampOnKeep THEN "A" ELSE own[n]]
    /\ UNCHANGED <<lease, fenced, late, retries>>
Cancel(n) ==
    /\ st' = [st EXCEPT ![n] = "cancelled"]
    /\ lease' = [lease EXCEPT ![n] = "none"]
    /\ fenced' = [fenced EXCEPT ![n] = FALSE]
    /\ exp' = [exp EXCEPT ![n] = FALSE]
    /\ UNCHANGED <<own, late, retries>>
Enqueue(n) ==
    /\ st' = [st EXCEPT ![n] = "pending"]
    /\ own' = [own EXCEPT ![n] = IF OwnerCol THEN "A" ELSE "null"]
    /\ lease' = [lease EXCEPT ![n] = "none"]
    /\ fenced' = [fenced EXCEPT ![n] = FALSE]
    /\ exp' = [exp EXCEPT ![n] = FALSE]
    /\ late' = [late EXCEPT ![n] = TRUE]
    /\ retries' = [retries EXCEPT ![n] = 0]
\* lock_notice: failed and cancelled rows are not found (delivery.rs:79-86).
\* lock_notice: held, pending, or processing whose lease has not passed the fence.
Editable(n) == st[n] \in {"pending", "held"} \/ (st[n] = "processing" /\ ~fenced[n])

\* custody_notice.rs boot pass, on every provider runtime (leader or not).
BootA(n) ==
    /\ upA /\ n \in todoA
    /\ todoA' = todoA \ {n}
    /\ IF st[n] = "sent" \/ (st[n] = "processing" /\ fenced[n]) THEN UNCHANGED rowVars
       ELSE IF Editable(n)
       THEN IF Wanted(n) THEN Keep(n) ELSE Cancel(n)
       ELSE IF Wanted(n) THEN Enqueue(n) ELSE UNCHANGED rowVars
    /\ UNCHANGED <<gst, glease, busy, posts, postBy, bClaims, gcDel, liveDel>>
    /\ UNCHANGED envVars

\* -- claim.rs (main: leader only; own: owner drain, every node in r2) -------
Claim(x, l) ==
    /\ Runs(x, l) /\ busy[x][l] = {} /\ Batch(x, l) # {}
    /\ LET b == Batch(x, l) IN
       /\ st' = [n \in Notices |-> IF n \in b THEN "processing" ELSE st[n]]
       /\ lease' = [n \in Notices |-> IF n \in b THEN Lease(x, l) ELSE lease[n]]
       /\ fenced' = [n \in Notices |-> IF n \in b THEN FALSE ELSE fenced[n]]
       /\ bClaims' = [n \in Notices |->
                        IF n \in b /\ x = "B" /\ st[n] = "pending"
                        THEN Min2(bClaims[n] + 1) ELSE bClaims[n]]
       /\ gst' = IF G \in b THEN "processing" ELSE gst
       /\ glease' = IF G \in b THEN Lease(x, l) ELSE glease
       /\ busy' = [busy EXCEPT ![x][l] = b]
    /\ UNCHANGED <<own, exp, late, retries, todoA, posts, postBy, gcDel, liveDel>>
    /\ UNCHANGED envVars

Drop(x, l, i) == busy' = [busy EXCEPT ![x][l] = busy[x][l] \ {i}]
Mine(x, l, n) == st[n] = "processing" /\ lease[n] = Lease(x, l)

\* fence_delivery -> fence_custody_notice -> fence_claimed_delivery.
Fence(x, l, i) ==
    /\ Runs(x, l) /\ i \in busy[x][l]
    /\ ~(i # G /\ Mine(x, l, i) /\ fenced[i])    \* a fenced row waits for its POST
    /\ IF i = G
       THEN /\ IF gst = "processing" /\ glease = Lease(x, l)
               THEN gst' = "sent" /\ glease' = "none" ELSE UNCHANGED <<gst, glease>>
            /\ Drop(x, l, i)
            /\ UNCHANGED <<rowVars, posts, postBy>>
       ELSE IF ~Mine(x, l, i)
       THEN /\ Drop(x, l, i) /\ UNCHANGED <<rowVars, gst, glease, posts, postBy>>
       ELSE IF x = "A"
       \* find_notice Some -> S1 re-judge -> reconcile(Some(id)).
       THEN IF Wanted(i)
            THEN /\ fenced' = [fenced EXCEPT ![i] = TRUE]
                 /\ own' = [own EXCEPT ![i] = IF StampOnKeep THEN "A" ELSE own[i]]
                 /\ UNCHANGED <<st, lease, exp, late, retries, busy, gst, glease, posts, postBy>>
            ELSE /\ Cancel(i) /\ Drop(x, l, i) /\ UNCHANGED <<gst, glease, posts, postBy>>
       \* B: find_notice None -> Verdict::Unresolved -> validate_shared_claim.
       ELSE IF Mode = "base" \/ (Design /\ Mut = "noFenceHold")
            THEN /\ fenced' = [fenced EXCEPT ![i] = TRUE]
                 /\ UNCHANGED <<st, own, lease, exp, late, retries, busy, gst, glease, posts, postBy>>
       ELSE IF Mode = "fix3"
            THEN /\ st' = [st EXCEPT ![i] = "pending"]
                 /\ lease' = [lease EXCEPT ![i] = "none"]
                 /\ Drop(x, l, i)
                 /\ UNCHANGED <<own, fenced, exp, late, retries, gst, glease, posts, postBy>>
       \* r2 R5': a row another node owns goes back to that owner's drain.
       ELSE IF Drain /\ Mut # "noHandOff" /\ own[i] \notin {"null", x}
            THEN /\ st' = [st EXCEPT ![i] = "pending"]
                 /\ lease' = [lease EXCEPT ![i] = "none"]
                 /\ Drop(x, l, i)
                 /\ UNCHANGED <<own, fenced, exp, late, retries, gst, glease, posts, postBy>>
            \* R5: the existing expirable held (dedupe_expires_at = created_at + 7d).
            ELSE /\ st' = [st EXCEPT ![i] = "held"]
                 /\ lease' = [lease EXCEPT ![i] = "none"]
                 /\ exp' = [exp EXCEPT ![i] = TRUE]
                 /\ Drop(x, l, i)
                 /\ UNCHANGED <<own, fenced, late, retries, gst, glease, posts, postBy>>
    /\ UNCHANGED <<todoA, bClaims, gcDel, liveDel>>
    /\ UNCHANGED envVars

\* POST after the fence, then mark_message_outbox_sent_pg under the same lease.
Post(x, l, n) ==
    /\ Runs(x, l) /\ n \in busy[x][l] /\ Mine(x, l, n) /\ fenced[n] /\ Select(x)
    /\ posts' = [posts EXCEPT ![n] = Min2(posts[n] + 1)]
    /\ postBy' = [postBy EXCEPT ![n] = postBy[n] \cup {x}]
    /\ st' = [st EXCEPT ![n] = "sent"]
    /\ lease' = [lease EXCEPT ![n] = "none"]
    /\ Drop(x, l, n)
    /\ UNCHANGED <<own, fenced, exp, late, retries, todoA, gst, glease, bClaims, gcDel, liveDel>>
    /\ UNCHANGED envVars

\* Runtime selection fails (503): retry with backoff, then failed after the budget
\* (message_outbox_failure_action, server/mod.rs:1622-1638; retry :2145-2173, failed :2092-2117).
PostFail(x, l, n) ==
    /\ Runs(x, l) /\ n \in busy[x][l] /\ Mine(x, l, n) /\ fenced[n] /\ ~Select(x)
    /\ st' = [st EXCEPT ![n] = IF retries[n] < MaxRetry THEN "pending" ELSE "failed"]
    /\ retries' = [retries EXCEPT ![n] = IF retries[n] < MaxRetry THEN retries[n] + 1 ELSE retries[n]]
    /\ lease' = [lease EXCEPT ![n] = "none"]
    /\ fenced' = [fenced EXCEPT ![n] = FALSE]
    /\ Drop(x, l, n)
    /\ UNCHANGED <<own, exp, late, todoA, gst, glease, posts, postBy, bClaims, gcDel, liveDel>>
    /\ UNCHANGED envVars

\* -- gc_stale_outbox_rows: inside the leader-only outbox loop ---------------
HeldExpired(n) == (st[n] = "held" /\ exp[n] /\ aged) \/ (st[n] = "failed" /\ aged)
OwnedExpired(n) ==
    /\ Design /\ Mut # "noGcExpiry"
    /\ own[n] = "A" /\ aged
    /\ \/ st[n] = "pending"
       \/ st[n] = "processing" /\ (lease[n] = "stale" \/ Mut = "gcIgnoresLease")
GC(n) ==
    /\ Runs(leader, "main")
    /\ HeldExpired(n) \/ OwnedExpired(n)
    /\ liveDel' = (liveDel \/ (st[n] = "processing" /\ lease[n] \in Leases))
    /\ st' = [st EXCEPT ![n] = "deleted"]
    /\ lease' = [lease EXCEPT ![n] = "none"]
    /\ exp' = [exp EXCEPT ![n] = FALSE]
    /\ gcDel' = [gcDel EXCEPT ![n] = TRUE]
    /\ UNCHANGED <<own, fenced, late, retries, gst, glease, todoA, busy, posts, postBy, bClaims>>
    /\ UNCHANGED envVars

\* -- environment ------------------------------------------------------------
\* created_at + 7d passes; seven days only pass while no node has work at hand.
Tick ==
    /\ ~aged /\ ~Work
    /\ aged' = TRUE
    /\ downAtAge' = ~upA
    /\ UNCHANGED <<rowVars, needed, upA, leader, crashes, moves, aGateway, gst, glease,
                   todoA, busy, posts, postBy, bClaims, gcDel, liveDel>>
Delivered(n) ==
    /\ needed[n] /\ needed' = [needed EXCEPT ![n] = FALSE]
    /\ UNCHANGED <<rowVars, aged, upA, leader, crashes, moves, downAtAge, aGateway, gst,
                   glease, todoA, busy, posts, postBy, bClaims, gcDel, liveDel>>
StaleOf(x) ==
    /\ lease' = [n \in Notices |-> IF lease[n] \in {Lease(x, "main"), Lease(x, "own")}
                                   THEN "stale" ELSE lease[n]]
    /\ glease' = IF glease \in {Lease(x, "main"), Lease(x, "own")} THEN "stale" ELSE glease
    /\ busy' = [busy EXCEPT ![x] = [l \in Loops |-> {}]]
CrashA ==
    /\ upA /\ crashes["A"] < 1
    /\ upA' = FALSE /\ StaleOf("A")
    /\ leader' = "B"                               \* leadership moves to a live node
    /\ crashes' = [crashes EXCEPT !["A"] = 1]
    /\ aGateway' = FALSE
    /\ UNCHANGED <<st, own, fenced, exp, late, retries, needed, aged, moves, downAtAge, gst,
                   todoA, posts, postBy, bClaims, gcDel, liveDel>>
\* A new incarnation of the same host and runtime root: same owner key.
StartA ==
    /\ ~upA /\ upA' = TRUE /\ todoA' = Notices
    /\ aGateway' \in BOOLEAN                       \* B may keep the gateway lease
    /\ UNCHANGED <<rowVars, needed, aged, leader, crashes, moves, downAtAge, gst,
                   glease, busy, posts, postBy, bClaims, gcDel, liveDel>>
RestartB ==
    /\ crashes["B"] < 1 /\ StaleOf("B")
    /\ crashes' = [crashes EXCEPT !["B"] = 1]
    /\ UNCHANGED <<st, own, fenced, exp, late, retries, needed, aged, upA, leader, moves,
                   downAtAge, aGateway, gst, todoA, posts, postBy, bClaims, gcDel, liveDel>>
\* The leader loses leadership; its leader-only future is dropped (registry.rs:552-569).
LeaderMove ==
    /\ moves < MaxMoves
    /\ LET next == IF leader = "A" THEN "B" ELSE "A" IN
       /\ Up(next) /\ leader' = next
       /\ lease' = [n \in Notices |-> IF lease[n] = Lease(leader, "main")
                                      THEN "stale" ELSE lease[n]]
       /\ glease' = IF glease = Lease(leader, "main") THEN "stale" ELSE glease
       /\ busy' = [busy EXCEPT ![leader]["main"] = {}]
    /\ moves' = moves + 1
    /\ UNCHANGED <<st, own, fenced, exp, late, retries, needed, aged, upA, crashes, downAtAge,
                   aGateway, gst, todoA, posts, postBy, bClaims, gcDel, liveDel>>

Next ==
    \/ Tick \/ CrashA \/ StartA \/ RestartB \/ LeaderMove
    \/ \E n \in Notices : BootA(n) \/ GC(n) \/ Delivered(n)
    \/ \E x \in Nodes, l \in Loops :
          Claim(x, l) \/ \E i \in Items : Fence(x, l, i) \/ (i # G /\ Post(x, l, i))
    \/ \E x \in Nodes, l \in Loops, n \in Notices : PostFail(x, l, n)

Fairness ==
    /\ WF_vars(Tick)
    /\ \A n \in Notices : WF_vars(GC(n)) /\ WF_vars(BootA(n))
    /\ \A x \in Nodes, l \in Loops :
          /\ WF_vars(Claim(x, l))
          /\ \A i \in Items : WF_vars(Fence(x, l, i))
          /\ \A n \in Notices : WF_vars(Post(x, l, n)) /\ WF_vars(PostFail(x, l, n))
Spec == Init /\ [][Next]_vars /\ Fairness

\* -- rules ------------------------------------------------------------------
TypeOK ==
    /\ \A n \in Notices : st[n] \in {"none", "pending", "processing", "held", "sent",
                                       "cancelled", "failed", "deleted"}
    /\ leader \in Nodes /\ gst \in {"pending", "processing", "sent"}
    /\ \A n \in Notices : own[n] \in {"null", "A"}
                          /\ lease[n] \in {"none", "stale"} \cup Leases
NoCopylessPost == \A n \in Notices : "B" \notin postBy[n]
NoImmediateReclaim == \A n \in Notices : bClaims[n] <= 1
NoDuplicatePost == \A n \in Notices : posts[n] <= 1
ExpiredStaysEnded == \A n \in Notices : gcDel[n] => st[n] = "deleted"
LiveLeaseProtected == ~liveDel
\* r2 new: an input notice row someone owns is POSTed only under its owner's lease.
OwnedPostByOwner == \A n \in Notices : own[n] = "A" /\ fenced[n] /\ st[n] = "processing" /\ lease[n] \in Leases
                                        => lease[n] \in {Lease("A", "main"), Lease("A", "own")}

Ended(n) == st[n] \in {"none", "sent", "cancelled", "deleted"}
NoticesEnd == \A n \in Notices : <>[]Ended(n)
GeneralSent == <>(gst = "sent")
\* r2 new: an owner that is up (or back before the deadline) sends every notice still needed.
OwnerAliveSends ==
    \A n \in Notices : ([]needed[n] /\ <>[]upA /\ []~downAtAge) => <>(st[n] = "sent")
=============================================================================
