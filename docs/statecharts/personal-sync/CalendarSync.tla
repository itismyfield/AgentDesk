---- MODULE CalendarSync ----
EXTENDS Naturals, FiniteSets
CONSTANT EarlyPublish
VARIABLES cached, token, stage, epoch, running, tickets, page, stale, lost, started
vars == <<cached, token, stage, epoch, running, tickets, page, stale, lost, started>>
Flights == 1..2
Init == /\ cached = 0 /\ token = 0 /\ stage = 0 /\ epoch = 0
        /\ running = 0 /\ tickets = {} /\ page = 0 /\ stale = FALSE
        /\ lost = 0 /\ started = FALSE
Demand == /\ running = 0 /\ epoch < 2
          /\ running' = epoch + 1 /\ epoch' = epoch + 1
          /\ tickets' = tickets \cup {epoch + 1}
          /\ stage' = cached + 1 /\ page' = 0 /\ started' = TRUE
          /\ UNCHANGED <<cached, token, stale, lost>>
Advance(f) == /\ f = running /\ f \in tickets /\ page = 0
              /\ page' = 1 /\ cached' = IF EarlyPublish THEN stage ELSE cached
              /\ UNCHANGED <<token, stage, epoch, running, tickets, stale, lost, started>>
Commit(f) == /\ f = running /\ f \in tickets /\ page = 1
             /\ cached' = stage /\ token' = stage /\ running' = 0 /\ stale' = FALSE
             /\ tickets' = tickets \ {f}
             /\ UNCHANGED <<epoch, stage, page, lost, started>>
InvalidToken(f) == /\ f = running /\ f \in tickets /\ token > 0 /\ ~stale
                   /\ lost' = cached /\ token' = 0 /\ stale' = TRUE /\ page' = 0
                   /\ UNCHANGED <<cached, stage, epoch, running, tickets, started>>
Expire(f) == /\ f = running /\ f \in tickets /\ running' = 0
             /\ UNCHANGED <<cached, token, stage, epoch, tickets, page, stale, lost, started>>
RejectLate(f) == /\ f \in tickets /\ f # running /\ tickets' = tickets \ {f}
                 /\ UNCHANGED <<cached, token, stage, epoch, running, page, stale, lost, started>>
Next == Demand \/ (\E f \in Flights : Advance(f) \/ Commit(f) \/ InvalidToken(f) \/ Expire(f) \/ RejectLate(f)) \/ UNCHANGED vars
SingleWriter == Cardinality({f \in tickets : f = running}) <= 1
AtomicPublication == IF stale THEN cached = lost /\ token = 0 ELSE token = cached
NoPoll == ~started => /\ epoch = 0 /\ tickets = {} /\ cached = 0
====
