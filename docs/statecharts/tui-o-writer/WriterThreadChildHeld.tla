---------------------- MODULE WriterThreadChildHeld ----------------------
EXTENDS Naturals
CONSTANTS Fix, Mut, Scenario
VARIABLES verified, authority, owner, closed, epoch, pin, pending, sending,
          live, boots, oldPosts, nextPosts, reading, badOwner
vars == <<verified, authority, owner, closed, epoch, pin, pending, sending,
          live, boots, oldPosts, nextPosts, reading, badOwner>>

Init ==
    /\ verified \in BOOLEAN /\ authority \in BOOLEAN
    /\ owner = "released" /\ epoch = 0 /\ pin = 2 /\ closed = FALSE
    /\ pending = (Scenario = "pending") /\ sending \in BOOLEAN
    /\ live \in BOOLEAN /\ boots = 1 /\ oldPosts = 0 /\ nextPosts = 0
    /\ reading = "idle" /\ badOwner = FALSE

Eligible == verified /\ authority

Normalize ==
    /\ Eligible /\ owner = "released" /\ Fix # "before" /\ Mut # "normalize"
    /\ owner' = "deferred"
    /\ UNCHANGED <<verified, authority, closed, epoch, pin, pending, sending,
                   live, boots, oldPosts, nextPosts, reading, badOwner>>

ObserveClosed ==
    /\ owner = "deferred" /\ ~closed /\ Mut # "boundary"
    /\ closed' = TRUE
    /\ UNCHANGED <<verified, authority, owner, epoch, pin, pending, sending,
                   live, boots, oldPosts, nextPosts, reading, badOwner>>

ResolvePending ==
    /\ pending /\ owner = "deferred" /\ Fix # "ch3" /\ Mut # "pending"
    /\ pending' = FALSE
    /\ UNCHANGED <<verified, authority, owner, closed, epoch, pin, sending,
                   live, boots, oldPosts, nextPosts, reading, badOwner>>

FinishSend ==
    /\ sending /\ sending' = FALSE
    /\ UNCHANGED <<verified, authority, owner, closed, epoch, pin, pending,
                   live, boots, oldPosts, nextPosts, reading, badOwner>>

Pin ==
    /\ owner = "deferred" /\ closed /\ pin # epoch
    /\ (Mut # "refresh" \/ epoch = 0)
    /\ pin' = epoch
    /\ UNCHANGED <<verified, authority, owner, closed, epoch, pending, sending,
                   live, boots, oldPosts, nextPosts, reading, badOwner>>

Rebind ==
    /\ owner = "deferred" /\ epoch = 0 /\ pin = epoch
    /\ epoch' = 1 /\ closed' = FALSE
    /\ UNCHANGED <<verified, authority, owner, pin, pending, sending,
                   live, boots, oldPosts, nextPosts, reading, badOwner>>

StartAtBoundary ==
    /\ owner = "deferred" /\ closed /\ ~pending /\ ~live
    /\ live' = TRUE /\ boots' = boots + 1
    /\ UNCHANGED <<verified, authority, owner, closed, epoch, pin, pending, sending,
                   oldPosts, nextPosts, reading, badOwner>>

BootAgain ==
    /\ Eligible /\ ~closed /\ boots < 3 /\ (Fix = "before" \/ Mut = "boot")
    /\ boots' = boots + 1
    /\ UNCHANGED <<verified, authority, owner, closed, epoch, pin, pending, sending,
                   live, oldPosts, nextPosts, reading, badOwner>>

BeginRead ==
    /\ Scenario = "owner" /\ owner = "deferred" /\ reading = "idle"
    /\ reading' = "active"
    /\ UNCHANGED <<verified, authority, owner, closed, epoch, pin, pending, sending,
                   live, boots, oldPosts, nextPosts, badOwner>>

FinishRead ==
    /\ reading = "active" /\ reading' = "done" /\ badOwner' = (owner # "deferred")
    /\ UNCHANGED <<verified, authority, owner, closed, epoch, pin, pending, sending,
                   live, boots, oldPosts, nextPosts>>

Activate ==
    /\ owner = "deferred" /\ live /\ ~pending /\ ~sending /\ closed /\ pin = epoch
    /\ (reading # "active" \/ Mut = "owner" \/ Fix = "ch3")
    /\ owner' = "o"
    /\ UNCHANGED <<verified, authority, closed, epoch, pin, pending, sending,
                   live, boots, oldPosts, nextPosts, reading, badOwner>>

NextBody ==
    /\ owner = "o" /\ nextPosts = 0 /\ nextPosts' = 1
    /\ UNCHANGED <<verified, authority, owner, closed, epoch, pin, pending, sending,
                   live, boots, oldPosts, reading, badOwner>>

Next == Normalize \/ ObserveClosed \/ ResolvePending \/ FinishSend \/ Pin \/ Rebind
        \/ StartAtBoundary \/ BootAgain \/ BeginRead \/ FinishRead \/ Activate \/ NextBody
Spec == Init /\ [][Next]_vars
        /\ WF_vars(Normalize) /\ WF_vars(ObserveClosed) /\ WF_vars(ResolvePending)
        /\ WF_vars(FinishSend) /\ WF_vars(Pin) /\ WF_vars(StartAtBoundary)
        /\ WF_vars(FinishRead) /\ WF_vars(Activate) /\ WF_vars(NextBody)

NoBootChurn == boots <= 2
OneOwner == oldPosts = 0 /\ nextPosts <= 1
VerifiedOnly == ~Eligible => owner = "released"
PinAndFence == owner = "o" => (closed /\ pin = epoch /\ ~pending /\ ~sending)
AtomicOwner == ~badOwner
CurrentRunAnswered == Eligible => <>(nextPosts = 1)
BoundaryProgress == Eligible => <>(owner = "o")
ReleasedResolves == Eligible => ((owner = "deferred") ~> (owner = "o"))
=============================================================================
