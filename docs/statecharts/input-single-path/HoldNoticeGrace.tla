---------------------------- MODULE HoldNoticeGrace ----------------------------
\* #9284: a refused person front owes its queue notice at once only while it waits for a person
\* (approval dialog, modal, draft); any other refusal owes it once the front is still queued after
\* the grace (10 s = G ticks). Two originals in arrival order; the drive retries the front.
EXTENDS Naturals, Sequences
CONSTANTS Fix
G == 2
Off == 99
Unarmed == 98
Sent == 97
Inputs == <<"a", "b">>
Causes == {"transient", "switch", "restart", "person", "silent"}
VARIABLES q, done, block, clock, notices, early, late, personWaits, seenQualifying
vars == <<q, done, block, clock, notices, early, late, personWaits, seenQualifying>>

Init == /\ q = Inputs /\ done = <<>> /\ block = "none" /\ clock = Off
        /\ notices = [i \in {"a", "b"} |-> 0] /\ early = FALSE /\ late = FALSE
        /\ personWaits = {} /\ seenQualifying = FALSE

Front == Head(q)

Claim(i) == notices' = IF notices[i] = 0 THEN [notices EXCEPT ![i] = 1] ELSE notices

\* The session's state changes under the queue: a refusal cause appears or clears.
Block(c) == /\ q # <<>> /\ block = "none" /\ block' = c
            /\ UNCHANGED <<q, done, clock, notices, early, late, personWaits, seenQualifying>>
Clear == /\ block # "none" /\ block' = "none"
         /\ UNCHANGED <<q, done, clock, notices, early, late, personWaits, seenQualifying>>

\* A drive pass refuses the blocked front: before #9284 every typed hold claims its notice at once.
Refuse == /\ q # <<>> /\ block # "none"
          /\ IF (Fix = "Before" /\ block # "silent") \/ block = "person"
                THEN /\ Claim(Front)
                     /\ early' = (early \/ (block # "person" /\ notices[Front] = 0))
                     /\ clock' = clock
                ELSE /\ UNCHANGED <<notices, early>>
                     /\ clock' = CASE clock = Off /\ block = "silent" -> Unarmed
                                      [] clock = Off -> 0
                                      [] clock = Unarmed /\ block # "silent"
                                           /\ Fix # "MutKeepUnarmed" -> 0
                                      [] OTHER -> clock
          /\ personWaits' = IF block = "person" THEN personWaits \cup {Front} ELSE personWaits
          /\ seenQualifying' = (seenQualifying \/ (block \in Causes \ {"silent", "person"}))
          /\ UNCHANGED <<q, done, block, late>>

Tick == /\ clock < G /\ clock' = clock + 1
        /\ UNCHANGED <<q, done, block, notices, early, late, personWaits, seenQualifying>>

\* The hold-bound clock at the grace: the claim succeeds only for a still-queued original.
Grace == /\ clock = G /\ clock' = Sent
         /\ IF Fix = "MutNoQueuedCheck" \/ q # <<>>
               THEN LET i == IF q # <<>> THEN Front ELSE done[Len(done)]
                    IN /\ Claim(i)
                       /\ late' = (late \/ q = <<>>)
               ELSE UNCHANGED <<notices, late>>
         /\ UNCHANGED <<q, done, block, early, personWaits, seenQualifying>>

\* An unblocked pass delivers the front; the front moving drops its hold-bound clock unless the
\* mutant keeps it past delivery.
Deliver == /\ q # <<>> /\ block = "none"
           /\ done' = Append(done, Front) /\ q' = Tail(q)
           /\ clock' = IF Fix = "MutNoQueuedCheck" THEN clock ELSE Off
           /\ seenQualifying' = FALSE
           /\ UNCHANGED <<block, notices, early, late, personWaits>>

Next == \/ \E c \in Causes : Block(c)
        \/ Clear \/ Refuse \/ Tick \/ Grace \/ Deliver

Spec == Init /\ [][Next]_vars /\ WF_vars(Refuse) /\ WF_vars(Tick) /\ WF_vars(Grace)
        /\ WF_vars(Deliver)

TypeOK == /\ block \in Causes \cup {"none"} /\ clock \in 0..G \cup {Off, Unarmed, Sent}
          /\ \A i \in {"a", "b"} : notices[i] \in 0..1

InOrder == \A k \in 1..Len(done) : done[k] = Inputs[k]

DeliveredOnce == Len(done) + Len(q) = Len(Inputs)

NoNoticeWithinGrace == ~early

NoNoticeAfterDelivery == ~late

PersonToldAtOnce == \A i \in personWaits : notices[i] = 1

Queued(i) == \E k \in 1..Len(q) : q[k] = i

\* A front whose grace ran out is told once, unless it is delivered first.
GraceTold == /\ [](seenQualifying => clock # Unarmed \/ Fix = "Before")
             /\ \A i \in {"a", "b"} :
                [](clock = G /\ q # <<>> /\ Head(q) = i => <>(notices[i] = 1 \/ ~Queued(i)))
=============================================================================
