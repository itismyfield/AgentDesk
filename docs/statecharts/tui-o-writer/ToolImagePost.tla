---- MODULE ToolImagePost ----
\* #8397 tool images, r6: new-turn images only, on top of S2a. The S2 writer writes only
\* ordinary ledger rows (Excluded mark, Prepared, Posted, Unresolved), so main (.prev) is
\* modelled as a reader of those rows: it derives no image, settles an open Prepared by lookup
\* (alarm, no stop) and stops on any Rejected row (ledger.rs:406 blocked).
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
  Rec,              \* rows [k, h]: "img" tool result with one image of hash h, "txt" a body
                    \* piece of the same episode, "i" a turn end, anything else a fact row
  Boundary,         \* the deriver skips rows whose ToolResult Excluded it was built with
  HashKey,          \* key image:{sha}; FALSE = r2 in-memory per-turn set, one key per row
  PostedOnly,       \* mutation: only Posted ends an image (re-attempt on an unknown result)
  SingleRequest,    \* the attachment POST is one HTTP request (no Serenity re-send)
  RefuseUnresolved, \* an attachment refusal is recorded Unresolved, never Rejected
  FilterSplit,      \* an open image Prepared does not defer the replay filter
  BootClose,        \* writer construction closes an open image Prepared as Unresolved
  Verified,         \* the verified FIFO: a lookup (permit) before every piece
  Start, MaxRestarts, MaxFail, MaxFlips

N == Len(Rec)
Rows == 1..N
IsImg(r) == Rec[r].k = "img"
IsTxt(r) == Rec[r].k = "txt"
InputBoundary(r) == Rec[r].k \in {"o", "i", "s", "p", "u"}
ImgRows == {r \in Rows : IsImg(r)}
TxtRows == {r \in Rows : IsTxt(r)}
H(r) == Rec[r].h
Call(r) == Rec[r].call
UserUploadRead(r) ==
  \E p \in 1..(r-1) :
    /\ Rec[p].k = "u" /\ H(p) = H(r)
    /\ \A n \in (p+1)..(r-1) : ~InputBoundary(n)
    /\ \E c \in (p+1)..(r-1) : Rec[c].k = "call" /\ Call(c) = Call(r)
Hashes == {H(r) : r \in ImgRows}
Key(r) == IF HashKey THEN H(r) ELSE 100 + r
Keys == {Key(r) : r \in ImgRows}
MinOf(S) == CHOOSE x \in S : \A y \in S : x <= y
NoInput == [hashes |-> {}, calls |-> {}]

VARIABLES
  bin, cap, committed, pre, bodyPosted, excl, outcome, rej, open, pending,
  posts, rowPosts, sends, tried, pos, q, filtered, deferredF, snap, mem, input, stage, permit,
  opened, stopped, viol, restarts, fails, flips

vars == <<bin, cap, committed, pre, bodyPosted, excl, outcome, rej, open, pending, posts,
          rowPosts, sends, tried, pos, q, filtered, deferredF, snap, mem, input, stage, permit, opened,
          stopped, viol, restarts, fails, flips>>

\* r6: the mark is Excluded{image:{sha}}, which owed::acked already reads as done.
Tried(r) == IF PostedOnly THEN outcome[Key(r)] = "posted" ELSE Key(r) \in excl

Init ==
  /\ bin = Start /\ cap = 0
  /\ committed = [r \in Rows |-> FALSE] /\ pre = [r \in Rows |-> FALSE]
  /\ bodyPosted = [r \in Rows |-> FALSE]
  /\ excl = {} /\ outcome = [k \in Keys |-> "none"] /\ rej = {} /\ open = 0 /\ pending = FALSE
  /\ posts = [h \in Hashes |-> 0] /\ rowPosts = [r \in Rows |-> 0]
  /\ sends = [h \in Hashes |-> 0] /\ tried = {}
  /\ pos = 0 /\ q = <<>> /\ filtered = FALSE /\ deferredF = FALSE /\ snap = {} /\ mem = {}
  /\ input = NoInput
  /\ stage = "idle" /\ permit = TRUE /\ opened = FALSE /\ stopped = FALSE /\ viol = FALSE
  /\ restarts = 0 /\ fails = 0 /\ flips = 0

\* A process start of binary nb: memory and the permit are lost; a POST in flight lands or not.
Boot(nb) ==
  /\ bin' = nb /\ opened' = FALSE
  /\ pos' = 0 /\ q' = <<>> /\ filtered' = FALSE /\ deferredF' = FALSE /\ mem' = {}
  /\ input' = NoInput
  /\ stage' = "idle" /\ permit' = FALSE /\ snap' = {r \in ImgRows : committed[r]}
  /\ pending' = FALSE
  /\ \E landed \in BOOLEAN :
       /\ (landed => pending)
       /\ posts' = IF landed THEN [posts EXCEPT ![H(open)] = @ + 1] ELSE posts
       /\ rowPosts' = IF landed THEN [rowPosts EXCEPT ![open] = @ + 1] ELSE rowPosts
  /\ UNCHANGED <<cap, committed, pre, bodyPosted, excl, outcome, rej, open, sends, tried,
                 stopped, viol, fails>>

Restart ==
  /\ restarts < MaxRestarts /\ restarts' = restarts + 1 /\ Boot(bin) /\ UNCHANGED flips
\* Deploy (main -> s2) or rollback (s2 -> main).
Flip ==
  /\ flips < MaxFlips /\ flips' = flips + 1
  /\ Boot(IF bin = "s2" THEN "main" ELSE "s2") /\ UNCHANGED restarts

\* Store open and writer construction (deliver.rs:297-311).
Open ==
  /\ ~opened /\ opened' = TRUE
  /\ IF bin = "s2" /\ BootClose /\ open # 0
     THEN /\ open' = 0 /\ outcome' = [outcome EXCEPT ![Key(open)] = "unknown"]
     ELSE UNCHANGED <<open, outcome>>
  /\ stopped' = (stopped \/ (bin = "main" /\ rej # {}))
  /\ UNCHANGED <<bin, cap, committed, pre, bodyPosted, excl, rej, pending, posts, rowPosts,
                 sends, tried, pos, q, filtered, deferredF, snap, mem, input, stage, permit, viol,
                 restarts, fails, flips>>

Capture ==
  /\ cap < N /\ cap' = cap + 1
  /\ UNCHANGED <<bin, committed, pre, bodyPosted, excl, outcome, rej, open, pending, posts,
                 rowPosts, sends, tried, pos, q, filtered, deferredF, snap, mem, input, stage, permit,
                 opened, stopped, viol, restarts, fails, flips>>

RowDone(r) == IF IsImg(r) THEN committed[r] ELSE bodyPosted[r]
\* main derives no image: posts bodies and records each ToolResult Excluded in order.
OldCommit ==
  /\ bin = "main" /\ opened /\ ~stopped /\ ~viol /\ open = 0
  /\ LET U == {r \in ImgRows \cup TxtRows : r <= cap /\ ~RowDone(r)} IN
     /\ U # {}
     /\ IF IsImg(MinOf(U))
        THEN /\ committed' = [committed EXCEPT ![MinOf(U)] = TRUE]
             /\ pre' = [pre EXCEPT ![MinOf(U)] = (MinOf(U) \notin tried)]
             /\ UNCHANGED bodyPosted
        ELSE /\ bodyPosted' = [bodyPosted EXCEPT ![MinOf(U)] = TRUE]
             /\ UNCHANGED <<committed, pre>>
  /\ UNCHANGED <<bin, cap, excl, outcome, rej, open, pending, posts, rowPosts, sends, tried,
                 pos, q, filtered, deferredF, snap, mem, input, stage, permit, opened, stopped, viol,
                 restarts, fails, flips>>

Live == bin = "s2" /\ opened /\ ~stopped /\ ~viol
Ready == Live /\ filtered /\ q # <<>>
Front == q[1]
HeadReaches == Front.k \in {"commit", "uploaded"} \/ ~Verified \/ permit

\* settle_open: main looks the open piece up (alarm, no stop); s2 closes an image Unresolved
\* without a lookup, only from deliver_admitted (the queue head).
Settle ==
  /\ opened /\ ~stopped /\ ~viol /\ open # 0 /\ ~pending
  /\ (bin = "main" \/ (Ready /\ stage = "idle" /\ HeadReaches))
  /\ open' = 0
  /\ outcome' = [outcome EXCEPT ![Key(open)] =
                   IF bin = "main" /\ rowPosts[open] > 0 THEN "posted" ELSE "unknown"]
  /\ UNCHANGED <<bin, cap, committed, pre, bodyPosted, excl, rej, pending, posts, rowPosts,
                 sends, tried, pos, q, filtered, deferredF, snap, mem, input, stage, permit, opened,
                 stopped, viol, restarts, fails, flips>>

Derive ==
  /\ Live /\ pos < cap
  /\ LET r == pos + 1
         stale == Boundary /\ r \in snap
         dup == ~HashKey /\ H(r) \in mem
         uploaded == H(r) \in input.hashes /\ Call(r) \in input.calls
         commit == [k |-> "commit", r |-> r]
     IN /\ pos' = r
        /\ input' = CASE Rec[r].k = "u" -> [NoInput EXCEPT !.hashes = {H(r)}]
                     [] InputBoundary(r) -> NoInput
                     [] Rec[r].k = "call" /\ input.hashes # {} ->
                          [input EXCEPT !.calls = @ \cup {Call(r)}]
                     [] OTHER -> input
        /\ IF IsTxt(r)
           THEN /\ q' = Append(q, [k |-> "body", r |-> r]) /\ mem' = mem
           ELSE IF ~IsImg(r)
           THEN /\ q' = q /\ mem' = IF Rec[r].k = "i" THEN {} ELSE mem
           ELSE /\ q' = IF stale \/ dup THEN Append(q, commit)
                        ELSE q \o << [k |-> IF uploaded THEN "uploaded" ELSE "img", r |-> r], commit >>
                /\ mem' = IF ~HashKey /\ ~stale THEN mem \cup {H(r)} ELSE mem
  /\ UNCHANGED <<bin, cap, committed, pre, bodyPosted, excl, outcome, rej, open, pending, posts,
                 rowPosts, sends, tried, filtered, deferredF, snap, stage, permit, opened,
                 stopped, viol, restarts, fails, flips>>

Acked(it) == CASE it.k = "commit" -> committed[it.r]
             [] it.k = "body" -> bodyPosted[it.r]
             [] OTHER -> Tried(it.r)

\* replay.rs:22 filter after derivation; main code defers on any open Prepared.
Filter ==
  /\ Live /\ ~filtered /\ pos = cap /\ filtered' = TRUE
  /\ IF open # 0 /\ ~FilterSplit
     THEN /\ q' = q /\ deferredF' = TRUE
     ELSE /\ q' = SelectSeq(q, LAMBDA it : ~Acked(it)) /\ deferredF' = FALSE
  /\ UNCHANGED <<bin, cap, committed, pre, bodyPosted, excl, outcome, rej, open, pending, posts,
                 rowPosts, sends, tried, pos, snap, mem, input, stage, permit, opened, stopped, viol,
                 restarts, fails, flips>>

Refilter ==
  /\ Live /\ deferredF /\ open = 0 /\ deferredF' = FALSE
  /\ q' = SelectSeq(q, LAMBDA it : ~Acked(it))
  /\ UNCHANGED <<bin, cap, committed, pre, bodyPosted, excl, outcome, rej, open, pending, posts,
                 rowPosts, sends, tried, pos, filtered, snap, mem, input, stage, permit, opened,
                 stopped, viol, restarts, fails, flips>>

Keep == UNCHANGED <<bin, cap, pos, filtered, deferredF, snap, mem, input, permit, opened, restarts,
                    flips, pre>>

DeliverCommit ==
  /\ Ready /\ stage = "idle" /\ open = 0 /\ Front.k = "commit"
  /\ committed' = [committed EXCEPT ![Front.r] = TRUE] /\ q' = Tail(q)
  /\ Keep
  /\ UNCHANGED <<bodyPosted, excl, outcome, rej, open, pending, posts, rowPosts, sends, tried,
                 stage, stopped, viol, fails>>

DeliverBody ==
  /\ Ready /\ stage = "idle" /\ open = 0 /\ Front.k = "body" /\ (~Verified \/ permit)
  /\ bodyPosted' = [bodyPosted EXCEPT ![Front.r] = TRUE] /\ q' = Tail(q)
  /\ Keep
  /\ UNCHANGED <<committed, excl, outcome, rej, open, pending, posts, rowPosts, sends, tried,
                 stage, stopped, viol, fails>>

DeliverSkip ==
  /\ Ready /\ stage = "idle" /\ open = 0
  /\ Front.k = "uploaded" \/ (Front.k = "img" /\ Tried(Front.r) /\ HeadReaches)
  /\ q' = Tail(q)
  /\ Keep
  /\ UNCHANGED <<committed, bodyPosted, excl, outcome, rej, open, pending, posts, rowPosts,
                 sends, tried, stage, stopped, viol, fails>>

\* Inside the admitted gate, before OutputOrigin and Prepared.
Mark ==
  /\ Ready /\ stage = "idle" /\ open = 0 /\ Front.k = "img" /\ ~Tried(Front.r)
  /\ (~Verified \/ permit)
  /\ excl' = excl \cup {Key(Front.r)} /\ stage' = "marked"
  /\ Keep
  /\ UNCHANGED <<q, committed, bodyPosted, outcome, rej, open, pending, posts, rowPosts, sends,
                 tried, stopped, viol, fails>>

Send ==
  /\ Ready /\ stage = "marked"
  /\ LET r == Front.r IN
     IF open # 0
     THEN /\ viol' = TRUE /\ UNCHANGED <<outcome, open, pending, sends, tried, stage>>
     ELSE /\ open' = r /\ outcome' = [outcome EXCEPT ![Key(r)] = "open"] /\ pending' = TRUE
          /\ sends' = [sends EXCEPT ![H(r)] = @ + 1] /\ tried' = tried \cup {r}
          /\ stage' = "sent" /\ UNCHANGED viol
  /\ Keep
  /\ UNCHANGED <<q, committed, bodyPosted, excl, rej, posts, rowPosts, stopped, fails>>

Post(r, n) ==
  /\ posts' = [posts EXCEPT ![H(r)] = @ + n] /\ rowPosts' = [rowPosts EXCEPT ![r] = @ + n]
NoPost == UNCHANGED <<posts, rowPosts>>
Out(r, o) == outcome' = [outcome EXCEPT ![Key(r)] = o]

Land ==
  /\ Ready /\ stage = "sent" /\ pending
  /\ LET r == Front.r IN
     \/ /\ Post(r, 1) /\ Out(r, "posted") /\ UNCHANGED <<fails, sends, rej>>
     \/ /\ fails < MaxFail /\ fails' = fails + 1 /\ NoPost /\ Out(r, "refused")
        /\ rej' = (IF RefuseUnresolved THEN rej ELSE rej \cup {Key(r)}) /\ UNCHANGED sends
     \/ /\ fails < MaxFail /\ fails' = fails + 1
        /\ Post(r, 1) /\ Out(r, "unknown") /\ UNCHANGED <<sends, rej>>
     \/ /\ fails < MaxFail /\ fails' = fails + 1
        /\ NoPost /\ Out(r, "unknown") /\ UNCHANGED <<sends, rej>>
     \/ /\ ~SingleRequest /\ fails < MaxFail /\ fails' = fails + 1
        /\ Post(r, 2) /\ sends' = [sends EXCEPT ![H(r)] = @ + 1] /\ Out(r, "posted")
        /\ UNCHANGED rej
  /\ open' = 0 /\ pending' = FALSE /\ stage' = "done"
  /\ Keep
  /\ UNCHANGED <<q, committed, bodyPosted, excl, tried, stopped, viol>>

Finish ==
  /\ Ready /\ stage = "done" /\ stage' = "idle"
  /\ q' = IF ~Verified \/ Tried(Front.r) THEN Tail(q) ELSE q
  /\ Keep
  /\ UNCHANGED <<committed, bodyPosted, excl, outcome, rej, open, pending, posts, rowPosts,
                 sends, tried, stopped, viol, fails>>

Next == Restart \/ Flip \/ Open \/ Capture \/ OldCommit \/ Settle \/ Derive \/ Filter
        \/ Refilter \/ DeliverCommit \/ DeliverBody \/ DeliverSkip \/ Mark \/ Send \/ Land
        \/ Finish

Spec == Init /\ [][Next]_vars
        /\ WF_vars(Capture) /\ WF_vars(Open) /\ WF_vars(OldCommit) /\ WF_vars(Settle)
        /\ WF_vars(Derive) /\ WF_vars(Filter) /\ WF_vars(Refilter) /\ WF_vars(DeliverCommit)
        /\ WF_vars(DeliverBody) /\ WF_vars(DeliverSkip) /\ WF_vars(Mark) /\ WF_vars(Send)
        /\ WF_vars(Land) /\ WF_vars(Finish)

\* DoD 1: no image is posted again after a restart or deploy, and none for a row an older
\* binary already committed.
RestartRepostZero == \A r \in Rows : rowPosts[r] <= 1 /\ (pre[r] => rowPosts[r] = 0)
\* DoD 2: one ledger (one node, restarts and rollbacks included) posts and sends a hash once.
SameHashOnce == \A h \in Hashes : posts[h] <= 1 /\ sends[h] <= 1
UserUploadPostZero == \A r \in ImgRows : UserUploadRead(r) => rowPosts[r] = 0 /\ r \notin tried
UserUploadCommit == \A r \in ImgRows : UserUploadRead(r) => [](r <= cap => <>committed[r])
UploadAttribution == \A i \in 1..Len(q) : q[i].k \in {"img", "uploaded"} =>
  ((q[i].k = "uploaded") = UserUploadRead(q[i].r))
NoChannelStop == ~stopped /\ ~viol
Done == cap = N /\ (\A r \in ImgRows \cup TxtRows : RowDone(r)) /\ q = <<>> /\ open = 0
EventuallyDone == <>[]Done
AttemptedRowsCommit == \A r \in ImgRows : [](r <= cap /\ Key(r) \in excl => <>committed[r])
InQ(r) == \E i \in 1..Len(q) : q[i].k = "body" /\ q[i].r = r
PostedBodyLeaves == \A r \in TxtRows : [](bodyPosted[r] => <>~InQ(r))

A(k, h, call) == [k |-> k, h |-> h, call |-> call]
R(k, h) == A(k, h, 0)
RecOne == << R("o", 0), R("img", 1) >>
RecTwo == << R("o", 0), R("img", 1), R("img", 2), R("i", 0) >>
RecRepeat == << R("o", 0), R("img", 1), R("i", 0), R("o", 0), R("img", 1) >>
RecBodyImg == << R("o", 0), R("txt", 0), R("img", 1), R("i", 0) >>
RecUserUpload == << R("o", 0), R("u", 1), A("call", 0, 1), A("img", 1, 1),
                    A("call", 0, 2), A("img", 2, 2), R("p", 0), A("img", 1, 1),
                    R("u", 3), A("call", 0, 3), R("i", 0), A("img", 3, 3),
                    R("u", 4), A("call", 0, 4), R("s", 0), A("img", 4, 4) >>
====
