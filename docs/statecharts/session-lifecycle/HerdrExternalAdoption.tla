---- MODULE HerdrExternalAdoption ----
\* One operator-owned pane, two Discord threads, one node that may restart.
EXTENDS Naturals
CONSTANTS ClaimLocks, ClosingFence, OwnershipCheck, RetiredCheck, ServerOwnsPane, MaxUnits
VARIABLES row, claim, registry, host, fence, input, pane, server, killed, relaunched,
          late, units, cursor, posts
vars == <<row, claim, registry, host, fence, input, pane, server, killed, relaunched,
          late, units, cursor, posts>>

Threads == {1, 2}
Bound(t) == row[t] = "Bound"
AnyBound == \E t \in Threads : Bound(t)
Proven == pane = "Live" /\ (ServerOwnsPane => server = "Same")

Init ==
    /\ row = [t \in Threads |-> "None"] /\ claim = [t \in Threads |-> "idle"]
    /\ registry = [t \in Threads |-> FALSE] /\ host = "Connected"
    /\ fence = [t \in Threads |-> "Open"] /\ input = [t \in Threads |-> "none"]
    /\ pane = "Live" /\ server = "Same" /\ killed = FALSE /\ relaunched = FALSE /\ late = FALSE
    /\ units = 0 /\ cursor = [t \in Threads |-> 0] /\ posts = [u \in 1..MaxUnits |-> 0]

Check(t) ==
    /\ row[t] = "None" /\ claim[t] = "idle" /\ Proven /\ ~AnyBound
    /\ (ClaimLocks => \A o \in Threads : claim[o] # "checked")
    /\ claim' = [claim EXCEPT ![t] = "checked"]
    /\ UNCHANGED <<row, registry, host, fence, input, pane, server, killed, relaunched, late, units, cursor, posts>>

Commit(t) ==
    /\ claim[t] = "checked"
    /\ claim' = [claim EXCEPT ![t] = "idle"] /\ row' = [row EXCEPT ![t] = "Bound"]
    /\ registry' = [registry EXCEPT ![t] = TRUE] /\ cursor' = [cursor EXCEPT ![t] = units]
    /\ UNCHANGED <<host, fence, input, pane, server, killed, relaunched, late, units, posts>>

Produce ==
    /\ pane = "Live" /\ units < MaxUnits /\ units' = units + 1
    /\ UNCHANGED <<row, claim, registry, host, fence, input, pane, server, killed, relaunched, late, cursor, posts>>

Post(t) ==
    /\ Bound(t) /\ registry[t] /\ cursor[t] < units
    /\ cursor' = [cursor EXCEPT ![t] = @ + 1] /\ posts' = [posts EXCEPT ![cursor[t] + 1] = @ + 1]
    /\ UNCHANGED <<row, claim, registry, host, fence, input, pane, server, killed, relaunched, late, units>>

Queue(t) ==
    /\ row[t] \in {"Bound", "Retired"} /\ input[t] = "none"
    /\ input' = [input EXCEPT ![t] = "queued"]
    /\ UNCHANGED <<row, claim, registry, host, fence, pane, server, killed, relaunched, late, units, cursor, posts>>

Admit(t) ==
    /\ input[t] = "queued" /\ Bound(t) /\ registry[t] /\ fence[t] = "Open"
    /\ host = "Connected" /\ Proven
    /\ input' = [input EXCEPT ![t] = "pinned"]
    /\ UNCHANGED <<row, claim, registry, host, fence, pane, server, killed, relaunched, late, units, cursor, posts>>

Write(t) ==
    /\ input[t] = "pinned" /\ pane = "Live"
    /\ input' = [input EXCEPT ![t] = "none"]
    /\ late' = (late \/ fence[t] = "Closed" \/ row[t] = "Retired")
    /\ UNCHANGED <<row, claim, registry, host, fence, pane, server, killed, relaunched, units, cursor, posts>>

Lost(t) ==
    /\ input[t] = "pinned" /\ pane = "Ended" /\ input' = [input EXCEPT ![t] = "none"]
    /\ UNCHANGED <<row, claim, registry, host, fence, pane, server, killed, relaunched, late, units, cursor, posts>>

RefuseRetired(t) ==
    /\ row[t] = "Retired" /\ input[t] = "queued" /\ input' = [input EXCEPT ![t] = "none"]
    /\ relaunched' = (relaunched \/ ~RetiredCheck)
    /\ UNCHANGED <<row, claim, registry, host, fence, pane, server, killed, late, units, cursor, posts>>

Disconnect ==
    /\ host = "Connected" /\ host' = "Hold"
    /\ UNCHANGED <<row, claim, registry, fence, input, pane, server, killed, relaunched, late, units, cursor, posts>>
Reconnect ==
    /\ host = "Hold" /\ host' = "Connected"
    /\ UNCHANGED <<row, claim, registry, fence, input, pane, server, killed, relaunched, late, units, cursor, posts>>

ReplaceServer ==
    /\ server = "Same" /\ AnyBound /\ server' = "Replaced"
    /\ pane' = IF ServerOwnsPane THEN "Ended" ELSE pane
    /\ UNCHANGED <<row, claim, registry, host, fence, input, killed, relaunched, late, units, cursor, posts>>
Exit ==
    /\ pane = "Live" /\ AnyBound /\ pane' = "Ended"
    /\ UNCHANGED <<row, claim, registry, host, fence, input, server, killed, relaunched, late, units, cursor, posts>>

Close(t) ==
    /\ Bound(t) /\ registry[t] /\ fence[t] = "Open"
    /\ (ClosingFence => input[t] # "pinned")
    /\ fence' = [fence EXCEPT ![t] = "Closed"]
    /\ UNCHANGED <<row, claim, registry, host, input, pane, server, killed, relaunched, late, units, cursor, posts>>
Reopen(t) ==
    /\ Bound(t) /\ fence[t] = "Closed" /\ cursor[t] < units
    /\ fence' = [fence EXCEPT ![t] = "Open"]
    /\ UNCHANGED <<row, claim, registry, host, input, pane, server, killed, relaunched, late, units, cursor, posts>>
Retire(t) ==
    /\ Bound(t) /\ fence[t] = "Closed" /\ cursor[t] = units
    /\ row' = [row EXCEPT ![t] = "Retired"] /\ registry' = [registry EXCEPT ![t] = FALSE]
    /\ UNCHANGED <<claim, host, fence, input, pane, server, killed, relaunched, late, units, cursor, posts>>

Restart ==
    /\ \E t \in Threads : registry[t]
    /\ registry' = [t \in Threads |-> FALSE] /\ claim' = [t \in Threads |-> "idle"]
    /\ fence' = [t \in Threads |-> "Open"] /\ host' = "Hold"
    /\ input' = [t \in Threads |-> IF input[t] = "pinned" THEN "none" ELSE input[t]]
    /\ UNCHANGED <<row, pane, server, killed, relaunched, late, units, cursor, posts>>
Restore(t) ==
    /\ Bound(t) /\ ~registry[t] /\ registry' = [registry EXCEPT ![t] = TRUE]
    /\ UNCHANGED <<row, claim, host, fence, input, pane, server, killed, relaunched, late, units, cursor, posts>>

Cleanup(t) ==
    /\ Bound(t) /\ pane = "Live" /\ ~OwnershipCheck /\ killed' = TRUE /\ pane' = "Ended"
    /\ UNCHANGED <<row, claim, registry, host, fence, input, server, relaunched, late, units, cursor, posts>>

Idle == UNCHANGED vars

Next ==
    \/ \E t \in Threads : Check(t) \/ Commit(t) \/ Post(t) \/ Queue(t) \/ Admit(t) \/ Write(t)
         \/ Lost(t) \/ RefuseRetired(t) \/ Close(t) \/ Reopen(t) \/ Retire(t) \/ Restore(t) \/ Cleanup(t)
    \/ Produce \/ Disconnect \/ Reconnect \/ ReplaceServer \/ Exit \/ Restart \/ Idle

Fair ==
    /\ WF_vars(Produce)
    /\ \A t \in Threads : WF_vars(Post(t)) /\ WF_vars(Restore(t)) /\ WF_vars(RefuseRetired(t))
         /\ WF_vars(Write(t)) /\ WF_vars(Lost(t)) /\ SF_vars(Close(t) /\ pane = "Ended") /\ SF_vars(Retire(t))
Spec == Init /\ [][Next]_vars /\ Fair

SingleBinding == ~(Bound(1) /\ Bound(2))
PostedAtMostOnce == \A u \in 1..MaxUnits : posts[u] <= 1
NeverTerminated == ~killed
NoWriteAfterClosing == ~late
NoRelaunch == ~relaunched
RetiredDrained == \A t \in Threads : row[t] = "Retired" => ~registry[t] /\ input[t] # "pinned"

RetiredInputSettles == \A t \in Threads : (row[t] = "Retired" /\ input[t] = "queued") ~> input[t] = "none"

BindInit ==
    /\ row = "Absent" /\ pane = "Live" /\ server = "Online"
    /\ claim = "original" /\ fence = "Open" /\ input = 0 /\ cursor = 0
    /\ host = "Idle" /\ registry = FALSE /\ units = 0 /\ posts = 0
    /\ killed = FALSE /\ relaunched = FALSE /\ late = FALSE

Register ==
    /\ row = "Absent" /\ server = "Online" /\ row' = "Registered"
    /\ UNCHANGED <<claim, registry, host, fence, input, pane, server, killed, relaunched, late, units, cursor, posts>>

ClearConversation ==
    /\ row = "Registered" /\ server = "Online" /\ pane = "Live"
    /\ pane' = "Changed" /\ fence' = "Requested"
    /\ UNCHANGED <<row, claim, registry, host, input, server, killed, relaunched, late, units, cursor, posts>>

Observe ==
    /\ row = "Registered" /\ fence = "Open" /\ pane' \in {"Live", "Gone", "OtherWriter", "Unknown", "Missing"}
    /\ UNCHANGED <<row, claim, registry, host, fence, input, server, killed, relaunched, late, units, cursor, posts>>

Enqueue ==
    /\ row # "Absent" /\ server = "Online" /\ input < MaxUnits /\ fence = "Open"
    /\ (RetiredCheck => row # "Released")
    /\ input' = input + 1 /\ late' = (late \/ row = "Released")
    /\ UNCHANGED <<row, claim, registry, host, fence, pane, server, killed, relaunched, units, cursor, posts>>

TryResume ==
    /\ row = "Registered" /\ server = "Online" /\ fence = "Open" /\ cursor < input
    /\ pane = "Gone" /\ row' \in {"Registered", "Managed"}
    /\ registry' = (row' = "Managed")
    /\ UNCHANGED <<claim, host, fence, input, pane, server, killed, relaunched, late, units, cursor, posts>>

Submit ==
    /\ row = "Managed" /\ server = "Online" /\ host = "Idle" /\ fence = "Open"
    /\ cursor < input /\ cursor' = cursor + 1 /\ host' = "Answering"
    /\ UNCHANGED <<row, claim, registry, fence, input, pane, server, killed, relaunched, late, units, posts>>

SettleAnswer ==
    /\ host = "Answering" /\ server = "Online"
    /\ host' = "Idle" /\ units' = units + 1 /\ posts' \in {posts, posts+1}
    /\ UNCHANGED <<row, claim, registry, fence, input, pane, server, killed, relaunched, late, cursor>>

RequestRelease ==
    /\ row \in {"Registered", "Managed"} /\ fence = "Open" /\ server = "Online"
    /\ fence' = "Requested"
    /\ UNCHANGED <<row, claim, registry, host, input, pane, server, killed, relaunched, late, units, cursor, posts>>

Reboot ==
    /\ server' = IF server = "Online" THEN "Offline" ELSE "Online"
    /\ UNCHANGED <<row, claim, registry, host, fence, input, pane, killed, relaunched, late, units, cursor, posts>>

Release ==
    /\ fence = "Requested" /\ server = "Online"
    /\ (ClosingFence => host = "Idle")
    /\ row' = "Released" /\ fence' = "Open"
    /\ UNCHANGED <<claim, registry, host, input, pane, server, killed, relaunched, late, units, cursor, posts>>

BindNext == Register \/ ClearConversation \/ Observe \/ Enqueue \/ TryResume \/ Submit \/ SettleAnswer
            \/ RequestRelease \/ Reboot \/ Release

BindSpec == BindInit /\ [][BindNext]_vars /\ SF_vars(SettleAnswer) /\ SF_vars(Release) /\ WF_vars(Reboot)
ReleasedQuiet == row = "Released" => units = cursor /\ host = "Idle"
NoOldThread == ~late
SameConversation == claim = "original" /\ (registry => pane = "Gone") /\ (cursor > 0 => registry)
FifoOnce == posts <= units /\ units <= cursor /\ cursor <= input /\ cursor - units <= 1
ReleaseSurvivesRestart == fence = "Requested" ~> row = "Released"
====
