--------------------------- MODULE TerminalSwitch ---------------------------
EXTENDS Naturals, Sequences

\* One channel moves once from its session host ("Old") to another session core ("New").
\* A daemon may restart once in the middle, and two calls to a host may go wrong.
CONSTANT Mode

Hosts == {"Old", "New"}
Inputs == <<1, 2>>
Mut(name) == Mode = name
\* Boot looked at placed rows only and any host judged a launch: the state before the fix.
Before == Mut("Before")

VARIABLES live, row, made, turn, conv, cut, saved, moving, gate, boot, asked, noted,
          queue, arrived, done, bound, faults, refuses

vars == <<live, row, made, turn, conv, cut, saved, moving, gate, boot, asked, noted,
          queue, arrived, done, bound, faults, refuses>>

\* live      sessions that run, by host
\* row       the channel's sessions row; an unplaced launch names its host by its spawn marker
\* made      the create call of the row's launch: "No", "Unheard" (its reply was lost) or "Heard"
\* turn      a turn of this daemon works on the row and has not settled it yet
\* conv      whether the row's launch holds the conversation the move started with; "Gone" once cleared
\* cut       the conversation was cleared, or its session ended with no move to carry it
\* moving    the host an unsaved move goes to, with the conversation it carries
\* noted     the move's durable note, written before the old session is ended: "Talk" names the
\*           conversation to carry too, "Host" the new host alone
\* refuses   the new core refuses every create

Init == /\ live = [h \in Hosts |-> IF h = "Old" THEN 1 ELSE 0]
        /\ row = [state |-> "Bound", host |-> "Old", placed |-> TRUE, prompted |-> TRUE]
        /\ made = "Heard" /\ turn = FALSE /\ conv = "Kept" /\ cut = FALSE
        /\ saved = "Old" /\ moving = "None" /\ gate = FALSE
        /\ boot = "First" /\ asked = "Idle" /\ noted = "None"
        /\ queue = <<>> /\ arrived = 0 /\ done = <<>> /\ bound = {"Old"}
        /\ faults = 2 /\ refuses \in BOOLEAN

Up == boot # "Down"
Target == IF moving # "None" THEN moving ELSE saved
Waiting == queue # <<>>
\* The command and each turn exclude one another.
Free == Up /\ ~gate /\ ~turn

Arrive ==
    /\ Up /\ arrived < Len(Inputs)
    /\ arrived' = arrived + 1
    /\ IF Mut("MutBypassGate") /\ gate /\ live[row.host] > 0
          THEN done' = Append(done, arrived') /\ UNCHANGED queue
          ELSE queue' = Append(queue, arrived') /\ UNCHANGED done
    /\ UNCHANGED <<live, row, made, turn, conv, cut, saved, moving, gate, boot, asked, noted,
                   bound, faults, refuses>>

\* ---- the command ----

Command ==
    /\ Free /\ asked = "Idle" /\ moving = "None" /\ saved = "Old" /\ row.state # "Pending"
    /\ asked' = "Switch" /\ gate' = TRUE /\ noted' = "Talk"
    /\ saved' = IF Mut("MutSaveAtCommand") THEN "New" ELSE saved
    /\ UNCHANGED <<live, row, made, turn, conv, cut, moving, boot, queue, arrived, done,
                   bound, faults, refuses>>

\* The old session did not answer or was not proven to be over: nothing changes.
KeepOld ==
    /\ Up /\ gate /\ row.state = "Bound" /\ live[row.host] > 0
    /\ gate' = FALSE /\ noted' = "None"
    /\ UNCHANGED <<live, row, made, turn, conv, cut, saved, moving, boot, asked, queue,
                   arrived, done, bound, faults, refuses>>

RequestClear ==
    /\ Up /\ gate /\ asked = "Switch" /\ row.host = "Old"
    /\ asked' = "Clear"
    /\ UNCHANGED <<live, row, made, turn, conv, cut, saved, moving, gate, boot, noted,
                   queue, arrived, done, bound, faults, refuses>>

EndOld ==
    /\ Up /\ gate /\ row.state = "Bound" /\ live[row.host] > 0
    /\ live' = [live EXCEPT ![row.host] = 0]
    /\ UNCHANGED <<row, made, turn, conv, cut, saved, moving, gate, boot, asked, noted, queue,
                   arrived, done, bound, faults, refuses>>

RetireOld ==
    /\ Up /\ gate /\ row.state = "Bound"
    /\ live[row.host] = 0 \/ Mut("MutCreateBeforeEnd")
    /\ row' = [row EXCEPT !.state = "Retired"]
    /\ UNCHANGED <<live, made, turn, conv, cut, saved, moving, gate, boot, asked, noted, queue,
                   arrived, done, bound, faults, refuses>>

BeginMove ==
    /\ Up /\ gate /\ row.state = "Retired"
    /\ moving' = "New" /\ gate' = FALSE
    /\ row' = [row EXCEPT !.placed = FALSE]
    /\ UNCHANGED <<live, made, turn, conv, cut, saved, boot, asked, noted, queue, arrived, done,
                   bound, faults, refuses>>

\* A clear before the first launch on the new host keeps the move and drops what it carries.
\* After a launch that took no prompt, the hand-on itself looks for a clear.
Clear ==
    /\ Free /\ moving = "New" /\ row.state = "Retired" /\ row.prompted
    /\ noted' = IF Mut("MutClearKeepsTalk") THEN noted ELSE "Host"
    /\ conv' = "Gone" /\ cut' = TRUE /\ asked' = "Switch"
    /\ UNCHANGED <<live, row, made, turn, saved, moving, gate, boot, queue, arrived, done,
                   bound, faults, refuses>>

\* ---- a launch ----

\* Codex resumes for a move, whose predecessor logged its source, and after a launch that took
\* no prompt, which hands its own start on. Every other launch opens a new conversation.
Resumes ==
    LET carried == moving # "None" /\ noted = "Talk"
    IN IF Mut("MutNoHandOn") THEN carried /\ row.prompted ELSE carried \/ ~row.prompted

Reserve ==
    /\ ~(asked = "Clear" /\ moving = "New" /\ row.prompted)
    /\ Free /\ Waiting /\ row.state = "Retired"
    /\ row' = [state |-> "Pending", host |-> Target, placed |-> FALSE, prompted |-> FALSE]
    /\ made' = "No" /\ turn' = TRUE
    /\ conv' = IF Resumes THEN conv ELSE "New"
    /\ UNCHANGED <<live, cut, saved, moving, gate, boot, asked, noted, queue, arrived, done,
                   bound, faults, refuses>>

\* A launch that ended without a session drops the move it was made for.
Drop == IF Mut("MutKeepMove") THEN UNCHANGED <<moving, noted>>
                             ELSE moving' = "None" /\ noted' = "None"

Creating == Up /\ row.state = "Pending" /\ ~row.placed /\ turn /\ made = "No"
Refusing == refuses /\ row.host = "New"

CreateHeard ==
    /\ Creating /\ ~Refusing
    /\ live' = [live EXCEPT ![row.host] = @ + 1]
    /\ row' = [row EXCEPT !.placed = TRUE] /\ made' = "Heard"
    /\ UNCHANGED <<turn, conv, cut, saved, moving, gate, boot, asked, noted, queue, arrived,
                   done, bound, faults, refuses>>

\* The reply is lost; the host may have made the session or not. The turn ends here.
CreateUnheard ==
    /\ Creating /\ ~Refusing /\ faults > 0
    /\ \E born \in 0..1 : live' = [live EXCEPT ![row.host] = @ + born]
    /\ made' = "Unheard" /\ turn' = FALSE /\ faults' = faults - 1
    /\ UNCHANGED <<row, conv, cut, saved, moving, gate, boot, asked, noted, queue, arrived,
                   done, bound, refuses>>

CreateRefused ==
    /\ Creating /\ (Refusing \/ faults > 0)
    /\ row' = [row EXCEPT !.state = "Retired"] /\ turn' = FALSE /\ Drop
    /\ faults' = IF Refusing THEN faults ELSE faults - 1
    /\ UNCHANGED <<live, made, conv, cut, saved, gate, boot, asked, queue, arrived, done,
                   bound, refuses>>

\* The next turn asks the host for the launch's key, ends the session it finds and launches anew.
Recover ==
    /\ Free /\ Waiting /\ row.state = "Pending" /\ ~row.placed
    /\ Target = row.host \/ Before
    /\ live' = [live EXCEPT ![Target] = IF Mut("MutNoKeyLookup") THEN @ ELSE 0]
    /\ row' = [row EXCEPT !.state = "Retired"]
    /\ UNCHANGED <<made, turn, conv, cut, saved, moving, gate, boot, asked, noted, queue,
                   arrived, done, bound, faults, refuses>>

\* ---- the first input and later ones ----

Seated == Up /\ ~gate /\ Waiting /\ row.placed /\ live[row.host] > 0 /\ Target = row.host

Took == done' = Append(done, Head(queue)) /\ queue' = Tail(queue)

FirstInput ==
    /\ Seated /\ row.state = "Pending"
    /\ row' = [row EXCEPT !.state = "Bound", !.prompted = TRUE]
    /\ bound' = bound \cup {row.host} /\ turn' = TRUE /\ Took
    /\ UNCHANGED <<live, made, conv, cut, saved, moving, gate, boot, asked, noted, arrived, faults,
                   refuses>>

\* The session's program never took the input: the session is closed and the input stays.
FirstInputLost ==
    /\ Seated /\ row.state = "Pending" /\ faults > 0
    /\ live' = [live EXCEPT ![row.host] = 0]
    /\ row' = [row EXCEPT !.state = "Retired"]
    /\ turn' = FALSE /\ Drop /\ faults' = faults - 1
    /\ UNCHANGED <<made, conv, cut, saved, gate, boot, asked, queue, arrived, done, bound,
                   refuses>>

Deliver ==
    /\ Seated /\ ~turn /\ row.state = "Bound" /\ Took /\ turn' = TRUE
    /\ UNCHANGED <<live, row, made, conv, cut, saved, moving, gate, boot, asked, noted, arrived,
                   bound, faults, refuses>>

\* The end of a turn on a bound session saves the move that led there.
Settle ==
    /\ Up /\ turn /\ row.state = "Bound" /\ turn' = FALSE
    /\ IF moving = row.host THEN saved' = row.host /\ moving' = "None" /\ noted' = "None"
       ELSE UNCHANGED <<saved, moving, noted>>
    /\ UNCHANGED <<live, row, made, conv, cut, gate, boot, asked, queue, arrived, done,
                   bound, faults, refuses>>

\* The next turn finds that its session is over.
RetireDead ==
    /\ Free /\ Waiting /\ row.state # "Retired" /\ row.placed /\ live[row.host] = 0
    /\ row' = [row EXCEPT !.state = "Retired"]
    /\ cut' = (cut \/ (row.prompted /\ moving = "None"))
    /\ UNCHANGED <<live, made, turn, conv, saved, moving, gate, boot, asked, noted, queue,
                   arrived, done, bound, faults, refuses>>

\* ---- the daemon ----

\* The queue, the row, the saved choice and the move's note last; the gate and the move do not.
Crash ==
    /\ boot = "First"
    /\ boot' = "Down" /\ gate' = FALSE /\ moving' = "None" /\ turn' = FALSE
    /\ UNCHANGED <<live, row, made, conv, cut, saved, asked, noted, queue, arrived, done, bound,
                   faults, refuses>>

\* A note whose channel still has a session or a launch on the old host is given up.
Stayed == row.state # "Retired" /\ row.host = "Old"
Restores == /\ noted # "None" /\ ~Stayed /\ ~Mut("MutNoRestore")
            /\ row.state = "Pending" => row.placed \/ ~(Mut("MutRestorePlacedOnly") \/ Before)

Restart ==
    /\ boot = "Down" /\ boot' = "Second"
    /\ moving' = IF Restores THEN "New" ELSE "None"
    /\ noted' = IF Stayed THEN "None" ELSE noted
    /\ UNCHANGED <<live, row, made, turn, conv, cut, saved, gate, asked, queue, arrived,
                   done, bound, faults, refuses>>

Next == \/ Arrive \/ Command \/ RequestClear \/ KeepOld \/ EndOld \/ RetireOld \/ BeginMove \/ Clear
        \/ Reserve \/ CreateHeard \/ CreateUnheard \/ CreateRefused \/ Recover
        \/ FirstInput \/ FirstInputLost \/ Deliver \/ Settle \/ RetireDead
        \/ Crash \/ Restart

\* Callers finish what they began; nothing makes a user type, a command run or a call go wrong.
Fair == /\ WF_vars(asked = "Clear" /\ Clear)
        /\ WF_vars(RetireOld) /\ WF_vars(BeginMove) /\ WF_vars(KeepOld \/ EndOld)
        /\ WF_vars(Reserve) /\ WF_vars(CreateHeard) /\ WF_vars(CreateRefused /\ Refusing)
        /\ WF_vars(Recover) /\ WF_vars(FirstInput) /\ WF_vars(Deliver) /\ WF_vars(Settle)
        /\ WF_vars(RetireDead) /\ WF_vars(Restart)

Spec == Init /\ [][Next]_vars /\ Fair

\* ---- rules ----

NoDualLiveHost == live["Old"] + live["New"] <= 1
CreateIndeterminateRecovered == row.state = "Retired" => live["Old"] + live["New"] = 0
SessionIdPreserved == conv = "New" => cut
ClearedStaysGone == conv = "Gone" => row.state = "Retired"
PreferenceMatchesCommittedBind == saved = "New" => "New" \in bound
FifoAcrossSwitch == done = SubSeq(Inputs, 1, Len(done))

InputsDelivered == [](queue # <<>> => <>(queue = <<>>))
MoveSettles == []((moving # "None" /\ Waiting) => <>(moving = "None"))
EventualRecovery == []((row.state # "Bound" /\ Waiting) => <>(row.state = "Bound"))
=============================================================================
