----------------------- MODULE CatchUpCommandReplay -----------------------
EXTENDS Naturals
CONSTANT SharedReply
VARIABLES phase, item, queued, pending, injected, replyTo, ownReply, recorded, slots, offered, barrier, cursor
vars == <<phase, item, queued, pending, injected, replyTo, ownReply, recorded, slots, offered, barrier, cursor>>

BetweenScans == 0
Complete == 3
Held == 1
Typed == 2
Command == 3
Fresh == 4
HasReply == ownReply /\ replyTo = Command
Consumed == item = Command /\ (recorded \/ ((phase = 1 \/ SharedReply) /\ HasReply))
Known == item \in (queued \cup pending \cup injected)

Init == /\ phase = 1 /\ item = Held /\ queued = {Held} /\ pending = {}
        /\ injected = {} /\ recorded \in BOOLEAN /\ ownReply \in BOOLEAN
        /\ replyTo \in {0, Typed, Command} /\ slots = 0 /\ offered = {}
        /\ barrier = Fresh + 1 /\ cursor = 0

Step == /\ phase \in {1, 2} /\ item <= (IF phase = 1 THEN Command ELSE Fresh)
        /\ LET open == item \in (queued \cup pending)
               enqueue == ~Known /\ ~Consumed
               full == enqueue /\ slots = 0
           IN /\ phase' = IF full THEN (IF phase = 1 THEN BetweenScans ELSE Complete) ELSE phase
              /\ item' = IF full THEN item ELSE item + 1
              /\ barrier' = IF (open \/ full) /\ item < barrier THEN item ELSE barrier
              /\ cursor' = IF ~open /\ ~full /\ item < barrier /\
                               (phase = 1 \/ enqueue) THEN item ELSE cursor
              /\ offered' = IF enqueue /\ ~full THEN offered \cup {item} ELSE offered
              /\ queued' = IF enqueue /\ ~full THEN queued \cup {item} ELSE queued
              /\ slots' = IF enqueue /\ ~full THEN slots - 1 ELSE slots
        /\ UNCHANGED <<pending, injected, replyTo, ownReply, recorded>>

Handoff == /\ phase = BetweenScans /\ phase' = 2 /\ item' = Held
           /\ queued' = queued \ {Held} /\ pending' = {Held}
           /\ injected' \in {{}, {Typed}} /\ slots' = 1
           /\ UNCHANGED <<replyTo, ownReply, recorded, offered, barrier, cursor>>

Finish == /\ phase = 2 /\ item > Fresh /\ phase' = Complete
          /\ UNCHANGED <<item, queued, pending, injected, replyTo, ownReply, recorded, slots, offered, barrier, cursor>>
Next == Step \/ Handoff \/ Finish \/ (phase = Complete /\ UNCHANGED vars)
Spec == Init /\ [][Next]_vars

NoHandledReplay == (recorded \/ HasReply) => Command \notin offered
NoTypedReplay == Typed \in injected => Typed \notin offered
NoOpenCrossing == cursor < barrier
OneFreeSlot == (phase = Complete /\ Typed \in injected) =>
               offered = {IF recorded \/ HasReply THEN Fresh ELSE Command}
==========================================================================
