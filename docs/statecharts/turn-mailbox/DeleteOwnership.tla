-------------------------------- MODULE DeleteOwnership --------------------------------
\* One bot message m that common Discord cleanups may delete: E1 startup reclaim, E2 orphan
\* drain, and E4E5 the queued-card gate, which stays on its current policy in this slice.
\* Code coordinates: this slice's commit (see delete-ownership.report.md); ranges from design r2 2a and 5.
\*
\* Reach: cleanup_reach (tui_o/cutover/channel_gate/cleanup_reach.rs:16-41).
\* Active: consumers whose new check is on. Scope: consumers the safety rules judge.
\* Mut: "none" | "FailedAsAbsent" | "KnownLegacyAsOReach" | "LastRecheckDropped".
EXTENDS Naturals

CONSTANTS ReachSet, Active, Scope, Mut, MaxEnv

Mat == {"TM", "PS", "AM", "IF", "QCm", "QCd", "RA", "BN"}
\* Result reads: tui_direct_pending_start.rs:85, tui_direct_abort_marker/store.rs:135,
\* inflight.rs:925, queued_placeholders_store.rs:160, bound_notice_scan.rs:9.
Durable == {"PS", "AM", "IF", "QCd", "BN"}
\* recheck reads TM, PS, AM (delete_ownership.rs:115-133), then IF (:135-151), then
\* QCm, QCd (:154-170, OReach only), RA, BN (:172-183).
Head == {"TM", "PS", "AM"}
Tail(ext) == IF ext = "OReach" THEN {"QCm", "QCd", "RA", "BN"} ELSE {}

\* A material names m only by taking it over from one that already does (design r2 section 5,
\* delta review P2-3); no producer adopts a message nothing owns.
Handoffs ==
    { <<"PS", "IF">>    \* synthetic start publishes its row before dropping the pending start
    , <<"PS", "RA">>    \* the synthetic anchor recorded as the response anchor
    , <<"IF", "BN">>    \* turn_bridge/followup_requeue/attempt.rs:16-28 binds the row's card
    , <<"BN", "IF">>    \* intake_turn/placeholder_handoff.rs:48 reuses a bound notice as the intake anchor
    , <<"IF", "QCm">>   \* intake_turn/race_loss.rs:411-413 maps the intake placeholder
    , <<"QCm", "IF">>   \* a dequeued card becomes the turn's placeholder
    , <<"QCm", "QCd">>  \* queued_placeholders_store.rs persist
    , <<"IF", "AM">>    \* abort marker for the row's anchor
    , <<"IF", "TM">> }  \* terminal commit protects the answer anchor

VARIABLES reach, own, fail, pc, booted, record, deleted, bad, badFail, sawFail, ext, env
vars == <<reach, own, fail, pc, booted, record, deleted, bad, badFail, sawFail, ext, env>>

Cons == {"E1", "E2"}

TypeOK ==
    /\ reach \in ReachSet
    /\ own \in [Mat -> BOOLEAN]
    /\ fail \in [Durable -> BOOLEAN]
    /\ pc \in [Cons -> {"idle", "head", "if", "tail", "done"}]
    /\ booted \in BOOLEAN /\ record \in BOOLEAN /\ deleted \in BOOLEAN
    /\ bad \in [Cons \cup {"E4E5"} -> BOOLEAN]
    /\ badFail \in [Cons -> BOOLEAN] /\ sawFail \in [Cons -> BOOLEAN]
    /\ ext \in [Cons -> {"unset", "Base", "OReach", "none"}]
    /\ env \in [Cons -> 0..MaxEnv]

Init ==
    /\ reach \in ReachSet
    /\ own \in [Mat -> BOOLEAN]
    /\ fail = [d \in Durable |-> FALSE]
    /\ pc = [c \in Cons |-> "idle"]
    /\ booted = FALSE /\ record = TRUE /\ deleted = FALSE
    /\ bad = [c \in Cons \cup {"E4E5"} |-> FALSE]
    /\ badFail = [c \in Cons |-> FALSE] /\ sawFail = [c \in Cons |-> FALSE]
    /\ ext = [c \in Cons |-> "unset"]
    /\ env = [c \in Cons |-> 0]

Owned == \E x \in Mat : own[x]
Mid == \E c \in Cons : pc[c] \in {"head", "if", "tail"}

\* The extent a consumer reads: delete_ownership.rs:50-60 and :76-93.
Judged(c) == c \in Active /\ (reach # "Legacy" \/ Mut = "KnownLegacyAsOReach")
ExtentOf(c) ==
    IF Judged(c) /\ ~(c = "E2" /\ Mut = "LastRecheckDropped") THEN "OReach"
    ELSE IF c = "E1" THEN "Base" ELSE "none"
\* What the code before this slice reads: E1 Base (#8473), E2 only its first inflight read.
BeforeExtent(c) == IF c = "E1" THEN "Base" ELSE "none"

Seen(x) == ~(x \in Durable /\ fail[x]) /\ own[x]
Failed(S) == Mut # "FailedAsAbsent" /\ \E x \in S \cap Durable : fail[x]
Read(S) == IF \E x \in S : Seen(x) THEN "owned" ELSE IF Failed(S) THEN "unreadable" ELSE "absent"
AnyFail(S) == \E x \in S \cap Durable : fail[x]

ConsumerStep(c, pc2) ==
    /\ pc' = [pc EXCEPT ![c] = pc2]
    /\ env' = [env EXCEPT ![c] = 0]

\* A kept E2 record waits for the next drain; E1 keeps the message until the next boot.
Keep(c) == ConsumerStep(c, IF c = "E2" THEN "idle" ELSE "done")
\* Decision and DELETE are one step: no await between them (design r2 section 5 table).
Delete(c) ==
    /\ deleted' = TRUE
    /\ record' = (record /\ c # "E2")
    /\ bad' = [bad EXCEPT ![c] = Owned]
    /\ badFail' = [badFail EXCEPT ![c] = sawFail'[c]]
    /\ ConsumerStep(c, "done")
Still == UNCHANGED <<reach, own, fail, booted, record, deleted, bad, badFail>>

\* E1: one pass after boot (startup_reclaim.rs:280-349). Its scan plan protects ids in the rows
\* it loaded (:116-177); those folded reads are only a hint, the recheck decides.
E1Plan ==
    /\ booted /\ ~deleted /\ pc["E1"] = "idle"
    /\ ext' = [ext EXCEPT !["E1"] = ExtentOf("E1")]
    /\ sawFail' = [sawFail EXCEPT !["E1"] = FALSE]
    /\ ConsumerStep("E1", IF Seen("IF") \/ Seen("PS") THEN "done" ELSE "head")
    /\ Still

\* E2: one drain visit of the record (status_panel_orphan_store.rs:821-930). Its first read folds
\* a failed read into absence (:851, inflight.rs:893) and defers only on the row's card (:890).
E2Snap ==
    /\ record /\ ~deleted /\ pc["E2"] = "idle"
    /\ ext' = [ext EXCEPT !["E2"] = ExtentOf("E2")]
    /\ sawFail' = [sawFail EXCEPT !["E2"] = fail["IF"]]
    /\ CASE Seen("IF") -> Keep("E2") /\ Still
         [] ExtentOf("E2") = "none" -> Delete("E2") /\ UNCHANGED <<reach, own, fail, booted>>
         [] OTHER -> ConsumerStep("E2", "head") /\ Still

\* The last check: E1 startup_reclaim.rs:312-321, E2 status_panel_orphan_store.rs:893-903.
CheckHead(c) ==
    /\ pc[c] = "head" /\ ~deleted
    /\ sawFail' = [sawFail EXCEPT ![c] = AnyFail(Head)]
    /\ IF Read(Head) = "absent" THEN ConsumerStep(c, "if") ELSE Keep(c)
    /\ Still /\ UNCHANGED ext

CheckIf(c) ==
    /\ pc[c] = "if" /\ ~deleted
    /\ sawFail' = [sawFail EXCEPT ![c] = @ \/ AnyFail({"IF"})]
    /\ UNCHANGED ext
    /\ CASE Read({"IF"}) # "absent" -> Keep(c) /\ Still
         [] ext[c] = "Base" -> Delete(c) /\ UNCHANGED <<reach, own, fail, booted>>
         [] OTHER -> ConsumerStep(c, "tail") /\ Still

CheckTail(c) ==
    /\ pc[c] = "tail" /\ ~deleted
    /\ sawFail' = [sawFail EXCEPT ![c] = @ \/ AnyFail(Tail("OReach"))]
    /\ UNCHANGED ext
    /\ IF Read(Tail("OReach")) # "absent"
       THEN Keep(c) /\ Still
       ELSE Delete(c) /\ UNCHANGED <<reach, own, fail, booted>>

\* E4E5 on its current gate (placeholder_controller/queued_card_gate.rs:113-165): removing the
\* card from the queue map under the persist lock releases it when no other key maps it.
GateRelease ==
    /\ own["QCm"] /\ ~deleted /\ ~Mid
    /\ own' = [own EXCEPT !["QCm"] = FALSE]
    /\ deleted' = TRUE
    /\ bad' = [bad EXCEPT !["E4E5"] = \E x \in Mat \ {"QCm", "QCd"} : own[x]]
    /\ UNCHANGED env
    /\ UNCHANGED <<reach, fail, pc, booted, record, badFail, sawFail, ext>>

\* Producers. Between two reads of one synchronous check (no await, delete_ownership.rs:96-183)
\* at most MaxEnv producer steps run; other gaps are unbounded.
MidOf(c) == pc[c] \in {"head", "if", "tail"}
EnvOk == ~deleted /\ \A c \in Cons : MidOf(c) => env[c] < MaxEnv
EnvStep == env' = [c \in Cons |-> IF MidOf(c) THEN env[c] + 1 ELSE env[c]]
Publish(a, b) ==
    /\ EnvOk /\ <<a, b>> \in Handoffs /\ own[a] /\ ~own[b]
    /\ own' = [own EXCEPT ![b] = TRUE] /\ EnvStep
    /\ UNCHANGED <<reach, fail, pc, booted, record, deleted, bad, badFail, sawFail, ext>>
Release(x) ==
    /\ EnvOk /\ own[x]
    /\ own' = [own EXCEPT ![x] = FALSE] /\ EnvStep
    /\ UNCHANGED <<reach, fail, pc, booted, record, deleted, bad, badFail, sawFail, ext>>
BreakRead(d) ==
    /\ EnvOk /\ ~fail[d]
    /\ fail' = [fail EXCEPT ![d] = TRUE] /\ EnvStep
    /\ UNCHANGED <<reach, own, pc, booted, record, deleted, bad, badFail, sawFail, ext>>
MendRead(d) ==
    /\ EnvOk /\ fail[d]
    /\ fail' = [fail EXCEPT ![d] = FALSE] /\ EnvStep
    /\ UNCHANGED <<reach, own, pc, booted, record, deleted, bad, badFail, sawFail, ext>>
\* A restart loses TM and RA; the queue map is reloaded from its file.
Restart ==
    /\ ~booted /\ ~Mid
    /\ own' = [own EXCEPT !["TM"] = FALSE, !["RA"] = FALSE, !["QCm"] = own["QCd"]]
    /\ booted' = TRUE /\ UNCHANGED env
    /\ UNCHANGED <<reach, fail, pc, record, deleted, bad, badFail, sawFail, ext>>

Done == (deleted \/ (pc["E1"] = "done" /\ ~record)) /\ UNCHANGED vars

Next ==
    \/ E1Plan \/ E2Snap
    \/ \E c \in Cons : CheckHead(c) \/ CheckIf(c) \/ CheckTail(c)
    \/ GateRelease \/ Restart
    \/ \E a, b \in Mat : Publish(a, b)
    \/ \E x \in Mat : Release(x)
    \/ \E d \in Durable : BreakRead(d) \/ MendRead(d)
    \/ Done

Spec == Init /\ [][Next]_vars

\* Rules. Legacy channels keep the earlier decisions (LegacyUnchanged) and are judged by it.
NoOwnedDelete == \A c \in Scope : reach = "Legacy" \/ ~bad[c]
UnreadableNeverDeletes == \A c \in Scope \cap Cons : reach = "Legacy" \/ ~badFail[c]
LegacyUnchanged ==
    \A c \in Cons : (reach = "Legacy" /\ ext[c] # "unset") => ext[c] = BeforeExtent(c)
=========================================================================================
