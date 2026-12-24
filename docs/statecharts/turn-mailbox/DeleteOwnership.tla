-------------------------------- MODULE DeleteOwnership --------------------------------
\* One bot message m that the orphan drain (E2) may delete; the queued-card gate (E4E5) may
\* delete it too, on its own policy.
\* Code coordinates: see delete-ownership.report.md.
\*
\* Reach: cleanup_reach (tui_o/cutover/channel_gate/cleanup_reach.rs).
\* Active: the drain's last ownership check is on.
\* Mut: "none" | "FailedAsAbsent" | "KnownLegacyAsOReach" | "LastRecheckDropped".
EXTENDS Naturals

CONSTANTS ReachSet, Active, Mut, MaxEnv

\* PS pending start, QCm and QCd the queued card in memory and on disk, BN bound notice.
\* delete_ownership.rs `recheck` reads them one by one in this order.
Order == <<"PS", "QCm", "QCd", "BN">>
Mat == {Order[i] : i \in 1..4}
\* Result reads: tui_direct_pending_start.rs `holds_for_retention`,
\* queued_placeholders_store.rs `load_channel_queued_placeholders_checked`,
\* busy_followup_retry_store.rs `notice_bound_in_channel_checked`.
Durable == {"PS", "QCd", "BN"}

\* A material names m only by taking it over from one that already does; no producer adopts a
\* message nothing owns.
Handoffs == {<<"QCm", "QCd">>}  \* queued_placeholders_store.rs persist

VARIABLES reach, own, fail, pc, booted, record, deleted, bad, badFail, sawFail, chk, env
vars == <<reach, own, fail, pc, booted, record, deleted, bad, badFail, sawFail, chk, env>>

TypeOK ==
    /\ reach \in ReachSet
    /\ own \in [Mat -> BOOLEAN]
    /\ fail \in [Durable -> BOOLEAN]
    /\ pc \in 0..4
    /\ booted \in BOOLEAN /\ record \in BOOLEAN /\ deleted \in BOOLEAN
    /\ bad \in BOOLEAN /\ badFail \in BOOLEAN /\ sawFail \in BOOLEAN
    /\ chk \in {"unset", "read", "skipped"}
    /\ env \in 0..MaxEnv

\* pc 0 waits for the next drain visit; pc i reads Order[i] next.
Init ==
    /\ reach \in ReachSet
    /\ own \in [Mat -> BOOLEAN]
    /\ fail = [d \in Durable |-> FALSE]
    /\ pc = 0
    /\ booted = FALSE /\ record = TRUE /\ deleted = FALSE
    /\ bad = FALSE /\ badFail = FALSE /\ sawFail = FALSE
    /\ chk = "unset"
    /\ env = 0

Owned == \E x \in Mat : own[x]

\* delete_ownership.rs `delete_permitted`: a Legacy channel skips the check.
Judged == Active /\ (reach # "Legacy" \/ Mut = "KnownLegacyAsOReach") /\ Mut # "LastRecheckDropped"

Failed(x) == x \in Durable /\ fail[x]
Read(x) == IF Failed(x) THEN (IF Mut = "FailedAsAbsent" THEN "absent" ELSE "unreadable")
           ELSE IF own[x] THEN "owned" ELSE "absent"

\* The last read and the DELETE are one step: no await between them.
Delete ==
    /\ deleted' = TRUE /\ record' = FALSE
    /\ bad' = Owned /\ badFail' = sawFail'
    /\ pc' = 0 /\ env' = 0

\* One drain visit of the record (status_panel_orphan_store.rs `drain_one`). A kept record waits
\* for the next drain.
Visit ==
    /\ record /\ ~deleted /\ pc = 0
    /\ chk' = IF Judged THEN "read" ELSE "skipped"
    /\ UNCHANGED <<reach, own, fail, booted>>
    /\ IF Judged
       THEN /\ sawFail' = FALSE /\ pc' = 1 /\ env' = 0
            /\ UNCHANGED <<record, deleted, bad, badFail>>
       ELSE /\ sawFail' = \E d \in Durable : fail[d]
            /\ Delete

Check ==
    /\ pc \in 1..4 /\ ~deleted
    /\ sawFail' = (sawFail \/ Failed(Order[pc]))
    /\ UNCHANGED <<reach, own, fail, booted, chk>>
    /\ IF Read(Order[pc]) # "absent"
       THEN pc' = 0 /\ env' = 0 /\ UNCHANGED <<record, deleted, bad, badFail>>
       ELSE IF pc = 4 THEN Delete
       ELSE pc' = pc + 1 /\ env' = 0 /\ UNCHANGED <<record, deleted, bad, badFail>>

\* E4E5 (placeholder_controller/queued_card_gate.rs): removing the card from the queue map under
\* the persist lock releases it when no other key maps it.
GateRelease ==
    /\ own["QCm"] /\ ~deleted /\ pc = 0
    /\ own' = [own EXCEPT !["QCm"] = FALSE]
    /\ deleted' = TRUE
    /\ UNCHANGED <<reach, fail, pc, booted, record, bad, badFail, sawFail, chk, env>>

\* Producers. Between two reads of one synchronous check at most MaxEnv producer steps run;
\* other gaps are unbounded.
EnvOk == ~deleted /\ (pc = 0 \/ env < MaxEnv)
EnvStep == env' = IF pc = 0 THEN env ELSE env + 1
Publish(a, b) ==
    /\ EnvOk /\ <<a, b>> \in Handoffs /\ own[a] /\ ~own[b]
    /\ own' = [own EXCEPT ![b] = TRUE] /\ EnvStep
    /\ UNCHANGED <<reach, fail, pc, booted, record, deleted, bad, badFail, sawFail, chk>>
Release(x) ==
    /\ EnvOk /\ own[x]
    /\ own' = [own EXCEPT ![x] = FALSE] /\ EnvStep
    /\ UNCHANGED <<reach, fail, pc, booted, record, deleted, bad, badFail, sawFail, chk>>
BreakRead(d) ==
    /\ EnvOk /\ ~fail[d]
    /\ fail' = [fail EXCEPT ![d] = TRUE] /\ EnvStep
    /\ UNCHANGED <<reach, own, pc, booted, record, deleted, bad, badFail, sawFail, chk>>
MendRead(d) ==
    /\ EnvOk /\ fail[d]
    /\ fail' = [fail EXCEPT ![d] = FALSE] /\ EnvStep
    /\ UNCHANGED <<reach, own, pc, booted, record, deleted, bad, badFail, sawFail, chk>>
\* A restart reloads the queue map from its file.
Restart ==
    /\ ~booted /\ pc = 0
    /\ own' = [own EXCEPT !["QCm"] = own["QCd"]]
    /\ booted' = TRUE
    /\ UNCHANGED <<reach, fail, pc, record, deleted, bad, badFail, sawFail, chk, env>>

Done == deleted /\ UNCHANGED vars

Next ==
    \/ Visit \/ Check \/ GateRelease \/ Restart
    \/ \E a, b \in Mat : Publish(a, b)
    \/ \E x \in Mat : Release(x)
    \/ \E d \in Durable : BreakRead(d) \/ MendRead(d)
    \/ Done

Spec == Init /\ [][Next]_vars

\* Rules. A Legacy channel is left on the drain's own decision (LegacyUnchanged).
NoOwnedDelete == reach = "Legacy" \/ ~bad
UnreadableNeverDeletes == reach = "Legacy" \/ ~badFail
LegacyUnchanged == (reach = "Legacy" /\ chk # "unset") => chk = "skipped"
=========================================================================================
