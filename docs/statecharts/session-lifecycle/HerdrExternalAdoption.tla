---- MODULE HerdrExternalAdoption ----
EXTENDS Naturals
CONSTANTS ClosingFence, RetiredCheck, MaxUnits
VARIABLES row, claim, registry, host, fence, input, pane, server,
          late, units, cursor, posts
vars == <<row, claim, registry, host, fence, input, pane, server,
          late, units, cursor, posts>>

BindInit ==
    /\ row = "Absent" /\ pane = "Live" /\ server = "Online"
    /\ claim = "original" /\ fence = "Open" /\ input = 0 /\ cursor = 0
    /\ host = "Idle" /\ registry = FALSE /\ units = 0 /\ posts = 0
    /\ late = FALSE

Register ==
    /\ row = "Absent" /\ server = "Online" /\ row' = "Registered"
    /\ UNCHANGED <<claim, registry, host, fence, input, pane, server, late, units, cursor, posts>>

ClearConversation ==
    /\ row = "Registered" /\ server = "Online" /\ pane = "Live"
    /\ pane' = "Changed" /\ fence' = "Requested"
    /\ UNCHANGED <<row, claim, registry, host, input, server, late, units, cursor, posts>>

Observe ==
    /\ row = "Registered" /\ fence = "Open" /\ pane' \in {"Live", "Gone", "OtherWriter", "Unknown", "Missing"}
    /\ UNCHANGED <<row, claim, registry, host, fence, input, server, late, units, cursor, posts>>

Enqueue ==
    /\ row # "Absent" /\ server = "Online" /\ input < MaxUnits /\ fence = "Open"
    /\ (RetiredCheck => row # "Released")
    /\ input' = input + 1 /\ late' = (late \/ row = "Released")
    /\ UNCHANGED <<row, claim, registry, host, fence, pane, server, units, cursor, posts>>

TryResume ==
    /\ row = "Registered" /\ server = "Online" /\ fence = "Open" /\ cursor < input
    /\ pane = "Gone" /\ row' \in {"Registered", "Managed"}
    /\ registry' = (row' = "Managed")
    /\ UNCHANGED <<claim, host, fence, input, pane, server, late, units, cursor, posts>>

Submit ==
    /\ row = "Managed" /\ server = "Online" /\ host = "Idle" /\ fence = "Open"
    /\ cursor < input /\ cursor' = cursor + 1 /\ host' = "Answering"
    /\ UNCHANGED <<row, claim, registry, fence, input, pane, server, late, units, posts>>

SettleAnswer ==
    /\ host = "Answering" /\ server = "Online"
    /\ host' = "Idle" /\ units' = units + 1 /\ posts' \in {posts, posts+1}
    /\ UNCHANGED <<row, claim, registry, fence, input, pane, server, late, cursor>>

RequestRelease ==
    /\ row \in {"Registered", "Managed"} /\ fence = "Open" /\ server = "Online"
    /\ fence' = "Requested"
    /\ UNCHANGED <<row, claim, registry, host, input, pane, server, late, units, cursor, posts>>

Reboot ==
    /\ server' = IF server = "Online" THEN "Offline" ELSE "Online"
    /\ UNCHANGED <<row, claim, registry, host, fence, input, pane, late, units, cursor, posts>>

Release ==
    /\ fence = "Requested" /\ server = "Online"
    /\ (ClosingFence => host = "Idle")
    /\ row' = "Released" /\ fence' = "Open"
    /\ UNCHANGED <<claim, registry, host, input, pane, server, late, units, cursor, posts>>

BindNext == Register \/ ClearConversation \/ Observe \/ Enqueue \/ TryResume \/ Submit \/ SettleAnswer
            \/ RequestRelease \/ Reboot \/ Release

BindSpec == BindInit /\ [][BindNext]_vars /\ SF_vars(SettleAnswer) /\ SF_vars(Release) /\ WF_vars(Reboot)
ReleasedQuiet == row = "Released" => units = cursor /\ host = "Idle"
NoOldThread == ~late
SameConversation == claim = "original" /\ (registry => pane = "Gone") /\ (cursor > 0 => registry)
FifoOnce == posts <= units /\ units <= cursor /\ cursor <= input /\ cursor - units <= 1
ReleaseSurvivesRestart == fence = "Requested" ~> row = "Released"
====
