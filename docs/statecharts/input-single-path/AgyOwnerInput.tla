---------------------------- MODULE AgyOwnerInput ----------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS Messages, Legacy, Budget, Crashes,
          AdoptOverBacklog, SettleBeforeSend, IgnoreJournal, ChargeWait, IgnoreJoined

VARIABLES arrived, v1, v2, owner, inflight, journal, joined, accepted, turn, charged, failed, parked, crashes

vars == <<arrived, v1, v2, owner, inflight, journal, joined, accepted, turn, charged, failed, parked, crashes>>

Items(q) == {q[i] : i \in 1..Len(q)}
Next1 == arrived + 1

Init ==
  /\ arrived = Legacy
  /\ v1 = [i \in 1..Legacy |-> i]
  /\ v2 = <<>>
  /\ owner = FALSE
  /\ inflight = 0
  /\ journal = {}
  /\ joined = {}
  /\ accepted = <<>>
  /\ turn = 0
  /\ charged = 0
  /\ failed = [m \in 1..Messages |-> 0]
  /\ parked = {}
  /\ crashes = 0

Accept(m) ==
  /\ journal' = journal \cup {m}
  /\ accepted' = Append(accepted, m)
  /\ turn' = IF turn = 0 THEN m ELSE turn
  /\ UNCHANGED joined

Arrive ==
  /\ arrived < Messages
  /\ arrived' = Next1
  /\ LET owned == owner \/ v1 = <<>> \/ AdoptOverBacklog IN
     IF owned
       THEN /\ owner' = TRUE
            /\ v2' = Append(v2, Next1)
            /\ UNCHANGED v1
       ELSE /\ v1' = Append(v1, Next1)
            /\ UNCHANGED <<owner, v2>>
  /\ UNCHANGED <<inflight, journal, joined, accepted, turn, charged, failed, parked, crashes>>

ArriveJoin ==
  /\ arrived < Messages
  /\ turn # 0
  /\ arrived' = Next1
  /\ joined' = joined \cup {Next1}
  /\ accepted' = Append(accepted, Next1)
  /\ UNCHANGED <<v1, v2, owner, inflight, journal, turn, charged, failed, parked, crashes>>

JoinedReenters ==
  /\ owner \/ v1 = <<>>
  /\ \E m \in joined \ (Items(v2) \cup parked) :
       /\ owner' = TRUE
       /\ v2' = Append(v2, m)
  /\ UNCHANGED <<arrived, v1, inflight, journal, joined, accepted, turn, charged, failed, parked, crashes>>

Done(m) ==
  \/ m \in journal /\ ~IgnoreJournal
  \/ m \in joined /\ ~IgnoreJoined

DrainV1 ==
  /\ v1 # <<>>
  /\ turn = 0
  /\ v1' = Tail(v1)
  /\ Accept(Head(v1))
  /\ UNCHANGED <<arrived, v2, owner, inflight, charged, failed, parked, crashes>>

Send ==
  /\ ~SettleBeforeSend
  /\ v2 # <<>>
  /\ ~Done(Head(v2))
  /\ turn = 0
  /\ Accept(Head(v2))
  /\ charged' = 0
  /\ UNCHANGED <<arrived, v1, v2, owner, inflight, failed, parked, crashes>>

Settle ==
  /\ v2 # <<>>
  /\ Head(v2) \in journal \/ Done(Head(v2))
  /\ v2' = Tail(v2)
  /\ charged' = 0
  /\ UNCHANGED <<arrived, v1, owner, inflight, journal, joined, accepted, turn, failed, parked, crashes>>

TakeFirst ==
  /\ SettleBeforeSend
  /\ inflight = 0
  /\ v2 # <<>>
  /\ ~Done(Head(v2))
  /\ inflight' = Head(v2)
  /\ v2' = Tail(v2)
  /\ charged' = 0
  /\ UNCHANGED <<arrived, v1, owner, journal, joined, accepted, turn, failed, parked, crashes>>

SendTaken ==
  /\ inflight # 0
  /\ Accept(inflight)
  /\ inflight' = 0
  /\ UNCHANGED <<arrived, v1, v2, owner, charged, failed, parked, crashes>>

Charge(m) ==
  IF charged + 1 < Budget
    THEN /\ charged' = charged + 1
         /\ UNCHANGED <<v2, parked>>
    ELSE /\ charged' = 0
         /\ v2' = Tail(v2)
         /\ parked' = parked \cup {m}

PrepareFails ==
  /\ v2 # <<>>
  /\ turn = 0
  /\ ~Done(Head(v2))
  /\ failed' = [failed EXCEPT ![Head(v2)] = @ + 1]
  /\ Charge(Head(v2))
  /\ UNCHANGED <<arrived, v1, owner, inflight, journal, joined, accepted, turn, crashes>>

WaitForPrevious ==
  /\ ChargeWait
  /\ v2 # <<>>
  /\ turn # 0
  /\ ~Done(Head(v2))
  /\ Charge(Head(v2))
  /\ UNCHANGED <<arrived, v1, owner, inflight, journal, joined, accepted, turn, failed, crashes>>

EndTurn ==
  /\ turn # 0
  /\ turn' = 0
  /\ UNCHANGED <<arrived, v1, v2, owner, inflight, journal, joined, accepted, charged, failed, parked, crashes>>

Crash ==
  /\ crashes < Crashes
  /\ crashes' = crashes + 1
  /\ turn' = 0
  /\ inflight' = 0
  /\ owner' = (owner /\ v2 # <<>>)
  /\ UNCHANGED <<arrived, v1, v2, journal, joined, accepted, charged, failed, parked>>

Next ==
  \/ Arrive \/ ArriveJoin \/ JoinedReenters \/ DrainV1 \/ Send \/ Settle \/ TakeFirst \/ SendTaken
  \/ PrepareFails \/ WaitForPrevious \/ EndTurn \/ Crash

Bounded == Len(accepted) <= Messages + 1

Spec ==
  /\ Init
  /\ [][Next]_vars
  /\ WF_vars(DrainV1) /\ WF_vars(Send) /\ WF_vars(Settle)
  /\ WF_vars(TakeFirst) /\ WF_vars(SendTaken) /\ WF_vars(EndTurn)

AcceptedOnce ==
  \A i, j \in 1..Len(accepted) : i # j => accepted[i] # accepted[j]
AcceptedInOrder ==
  \A i, j \in 1..Len(accepted) :
    (i < j /\ accepted[i] > accepted[j]) => accepted[i] \in joined
NothingLost ==
  \A m \in 1..arrived : m \in Items(v1) \cup Items(v2) \cup journal \cup joined \cup parked \cup {inflight}
LegacyDrainsBeforeOwner == owner => v1 = <<>>
OnlyFailuresSpendBudget == \A m \in parked : failed[m] >= Budget

EveryInputSettles ==
  \A m \in 1..Messages : (m <= arrived) ~> (m \in journal \cup joined \cup parked)
=============================================================================
