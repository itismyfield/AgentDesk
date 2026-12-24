------------------------ MODULE HookTranscriptRefresh ------------------------
EXTENDS Naturals
CONSTANTS Refresh, KeepTicket, RetryStop, RequireRegisteredPin, FailureHook, OwnTurnOnly
VARIABLES scenario, hook, binding, seq, cursor, checkpoint, proof, proofSeq,
          notice, outcome, posts, restarted, intent, diskKeys, ready
VARIABLES turn, failed, errorRow, sent, ends, result, errorPosts, footers, reopened
refreshVars == <<scenario, hook, binding, seq, cursor, checkpoint, proof, proofSeq,
                 notice, outcome, posts, restarted, intent, diskKeys, ready>>
failureVars == <<turn, failed, errorRow, sent, ends, result, errorPosts, footers, reopened>>
vars == <<refreshVars, failureVars>>

Old == [session |-> "A", path |-> "a", ino |-> 1, dev |-> 1]
Renumbered == [Old EXCEPT !.dev = 2]
Compacted == [session |-> "B", path |-> "b", ino |-> 2, dev |-> 2]
Candidate == IF scenario = "compact" THEN Compacted ELSE Renumbered
Ticket == IF scenario = "oldTicket" THEN Old ELSE Candidate
Live == IF scenario = "foreign" THEN Old ELSE Candidate
SameFile(a, b) == a.session = b.session /\ a.path = b.path /\ a.ino = b.ino
Start(source) == [source |-> source, through |-> 0, prefix |-> "empty"]
Saved == [source |-> Old, through |-> 17, prefix |-> "old-prefix"]

Unregistered == {"noRegisteredStat", "replacedRegisteredInode"}
FirstPinCases == Unregistered \cup {"foreignFirstRecord", "registeredFirstPin"}

Turns == {1, 2, 3}
\* Turns 1 and 2 share an execution and turn 3 follows a resume of the same transcript.
Execution(t) == IF t = 3 THEN 2 ELSE 1

Init == /\ scenario \in (FirstPinCases \cup {"renumber", "compact", "foreign", "oldTicket", "bootStop", "stopFailure"})
        /\ hook = "waiting" /\ binding = Old /\ seq = 1
        /\ cursor = Saved /\ checkpoint = 1
        /\ proof = Old /\ proofSeq = 1
        /\ notice = "pending" /\ outcome = 0
        /\ ready = (scenario # "bootStop")
        /\ posts = 0 /\ restarted = FALSE
        /\ intent = "absent" /\ diskKeys = {Old}
        /\ turn = 1 /\ failed = {} /\ errorRow = {} /\ sent = {} /\ ends = {}
        /\ result = [t \in Turns |-> "open"] /\ reopened = FALSE
        /\ errorPosts = [t \in Turns |-> 0] /\ footers = [t \in Turns |-> 0]

\* The pane name and incarnation have been checked before this durable log append.
Hook == /\ hook \in {"waiting", "retry"}
        /\ hook' = CASE scenario \in {"foreign", "foreignFirstRecord"} -> "rejected"
                       [] scenario \in Unregistered /\ RequireRegisteredPin -> "rejected"
                       [] ready -> "accepted"
                       [] RetryStop -> "retry"
                       [] OTHER -> "lost"
        /\ binding' = IF hook' = "accepted" /\ scenario \notin FirstPinCases
                           /\ (scenario = "compact" \/ Refresh)
                        THEN Candidate ELSE binding
        /\ seq' = IF binding' = binding THEN seq ELSE seq + 1
        /\ UNCHANGED <<scenario, cursor, checkpoint, proof, proofSeq,
                       notice, outcome, posts, restarted, intent, diskKeys, ready>>

Restore == /\ ~ready /\ ready' = TRUE
           /\ UNCHANGED <<scenario, hook, binding, seq, cursor, checkpoint, proof,
                          proofSeq, notice, outcome, posts, restarted, intent, diskKeys>>

Stage == /\ SameFile(cursor.source, binding)
         /\ cursor.source # binding /\ intent = "absent" /\ intent' = "staged"
         /\ UNCHANGED <<scenario, hook, binding, seq, cursor, checkpoint, proof, proofSeq,
                        notice, outcome, posts, restarted, diskKeys, ready>>
Commit == /\ intent = "staged" /\ intent' = "committed"
          /\ UNCHANGED <<scenario, hook, binding, seq, cursor, checkpoint, proof, proofSeq,
                         notice, outcome, posts, restarted, diskKeys, ready>>
InstallKey == /\ intent = "committed" /\ binding \notin diskKeys
              /\ diskKeys' = diskKeys \cup {binding}
              /\ UNCHANGED <<scenario, hook, binding, seq, cursor, checkpoint, proof, proofSeq,
                             notice, outcome, posts, restarted, intent, ready>>

\* A committed intent is rolled forward before the checkpoint moves.
Apply == /\ checkpoint < seq
         /\ scenario = "compact" \/ intent = "committed" \/ cursor.source = binding
         /\ cursor' = IF SameFile(cursor.source, binding)
                         THEN [cursor EXCEPT !.source = binding]
                         ELSE Start(binding)
         /\ checkpoint' = seq
         /\ intent' = "absent" /\ diskKeys' = {binding}
         /\ UNCHANGED <<scenario, hook, binding, seq, proof, proofSeq,
                        notice, outcome, posts, restarted, ready>>

Restart == /\ ~restarted
           /\ restarted' = TRUE /\ proof' = Old /\ proofSeq' = 0
           /\ cursor' = IF intent = "committed" THEN [cursor EXCEPT !.source = binding] ELSE cursor
           /\ intent' = "absent" /\ diskKeys' = {cursor'.source}
           /\ UNCHANGED <<scenario, hook, binding, seq, checkpoint,
                          notice, outcome, posts, ready>>

Capture == /\ cursor.source = Compacted /\ cursor.through = 0
           /\ cursor' = [cursor EXCEPT !.through = 9, !.prefix = "new-prefix"]
           /\ posts' = posts + 1
           /\ UNCHANGED <<scenario, hook, binding, seq, checkpoint, proof, proofSeq,
                          notice, outcome, restarted, intent, diskKeys, ready>>

Observe == /\ hook = "accepted" /\ cursor.source = Live /\ cursor.through > 0
           /\ intent # "committed"
           /\ proofSeq # checkpoint
           /\ proof' = cursor.source /\ proofSeq' = checkpoint
           /\ UNCHANGED <<scenario, hook, binding, seq, cursor, checkpoint,
                          notice, outcome, posts, restarted, intent, diskKeys, ready>>

Exact == /\ hook = "accepted" /\ proofSeq = seq /\ proof = binding /\ proof = Live
         /\ (Ticket = proof \/ (KeepTicket /\ SameFile(Ticket, proof) /\ checkpoint = seq))
Settle == /\ Exact /\ outcome = 0
          /\ outcome' = outcome + 1
          /\ UNCHANGED <<scenario, hook, binding, seq, cursor, checkpoint,
                         proof, proofSeq, notice, posts, restarted, intent, diskKeys, ready>>
SettleNotice == /\ Exact /\ notice = "pending" /\ notice' = "excluded"
                /\ UNCHANGED <<scenario, hook, binding, seq, cursor, checkpoint,
                               proof, proofSeq, outcome, posts, restarted, intent, diskKeys, ready>>
RefreshNext == Hook \/ Restore \/ Stage \/ Commit \/ InstallKey \/ Apply \/ Restart \/ Capture
               \/ Observe \/ Settle \/ SettleNotice

\* A failed turn writes one error row and no native closer. Its hook can overtake the row.
Fail == /\ scenario = "stopFailure" /\ result[turn] = "open" /\ turn \notin failed
        /\ failed' = failed \cup {turn} /\ sent' = sent \cup {turn}
        /\ UNCHANGED <<refreshVars, turn, errorRow, ends, result, errorPosts, footers, reopened>>
WriteError == /\ turn \in failed \ errorRow /\ errorRow' = errorRow \cup {turn}
              /\ errorPosts' = [errorPosts EXCEPT ![turn] = @ + 1]
              /\ UNCHANGED <<refreshVars, turn, failed, sent, ends, result, footers, reopened>>
\* A delivered hook stays in `sent`, so it can arrive again at any later point.
Receive(t) == /\ FailureHook /\ t \in sent /\ hook = "accepted"
              /\ IF OwnTurnOnly
                    THEN /\ t = turn /\ t \in errorRow
                         /\ Execution(t) = Execution(turn)
                    ELSE TRUE
              /\ result[turn] = "open" /\ ends' = ends \cup {turn}
              /\ UNCHANGED <<refreshVars, turn, failed, errorRow, sent, result, errorPosts,
                             footers, reopened>>
\* The writer applies a durable end only after it follows the refreshed source.
CloseFailed == /\ turn \in ends /\ result[turn] = "open"
               /\ cursor.source = binding /\ checkpoint = seq
               /\ result' = [result EXCEPT ![turn] = "failed"]
               /\ footers' = [footers EXCEPT ![turn] = @ + 1]
               /\ UNCHANGED <<refreshVars, turn, failed, errorRow, sent, ends, errorPosts, reopened>>
Complete == /\ scenario = "stopFailure" /\ result[turn] = "open" /\ turn \notin failed
            /\ result' = [result EXCEPT ![turn] = "completed"]
            /\ footers' = [footers EXCEPT ![turn] = @ + 1]
            /\ UNCHANGED <<refreshVars, turn, failed, errorRow, sent, ends, errorPosts, reopened>>
\* A prompt may also overtake the hook of a written error, which then closes nothing.
NextPrompt == /\ scenario = "stopFailure" /\ turn + 1 \in Turns
              /\ result[turn] # "open" \/ turn \in errorRow
              /\ turn' = turn + 1
              /\ UNCHANGED <<refreshVars, failed, errorRow, sent, ends, result, errorPosts,
                             footers, reopened>>
\* Reopening folds the transcript with its durable ends; delivered unit keys are kept.
Reopen == /\ scenario = "stopFailure" /\ ~reopened /\ reopened' = TRUE
          /\ result' = [t \in Turns |-> IF t \in ends /\ result[t] = "open"
                                          THEN "failed" ELSE result[t]]
          /\ footers' = [t \in Turns |-> IF result'[t] # result[t]
                                           THEN footers[t] + 1 ELSE footers[t]]
          /\ UNCHANGED <<refreshVars, turn, failed, errorRow, sent, ends, errorPosts>>
FailureNext == Fail \/ WriteError \/ (\E t \in Turns : Receive(t)) \/ CloseFailed
               \/ Complete \/ NextPrompt \/ Reopen

Next == (RefreshNext /\ UNCHANGED failureVars) \/ FailureNext
Spec == Init /\ [][Next]_vars
        /\ WF_refreshVars(Stage) /\ WF_refreshVars(Commit)
        /\ WF_refreshVars(Hook) /\ WF_refreshVars(Restore) /\ WF_refreshVars(Apply) /\ WF_refreshVars(Capture)
        /\ WF_refreshVars(Observe) /\ WF_refreshVars(Settle) /\ WF_refreshVars(SettleNotice)
        /\ WF_failureVars(WriteError) /\ WF_failureVars(\E t \in Turns : Receive(t))
        /\ WF_failureVars(CloseFailed)

NoPrefixReplay == IF scenario = "compact" THEN posts <= 1 ELSE posts = 0
OnePublishedKey == intent # "committed" => diskKeys = {cursor.source}
CursorFrontier == IF cursor.source = Compacted
                  THEN <<cursor.through, cursor.prefix>> \in {<<0, "empty">>, <<9, "new-prefix">>}
                  ELSE <<cursor.through, cursor.prefix>> = <<Saved.through, Saved.prefix>>
OwnNameOnly == scenario = "foreign" => binding = Old /\ cursor = Saved /\ outcome = 0

OneOutcome == outcome \in {0, 1}
OwnedHookSettles == (scenario \in {"renumber", "compact"} /\ hook = "accepted") ~> (outcome = 1 /\ notice = "excluded")
CompactSettles == (scenario = "compact" /\ hook = "accepted")
                  ~> (outcome = 1 /\ notice = "excluded" /\ posts = 1)
OldTicketSettles == (scenario = "oldTicket" /\ checkpoint = 2) ~> (outcome = 1)
BootStopApplied == (scenario = "bootStop" /\ ready) ~> (cursor.source = Renumbered /\ checkpoint = 2)
FirstPinIsVerified == scenario \in (Unregistered \cup {"foreignFirstRecord"}) => hook # "accepted"
FailureIsNotSuccess == \A t \in failed : result[t] # "completed"
OnlyOwnFailureCloses == \A t \in Turns : result[t] = "failed" => t \in errorRow
OnePostPerFailure == \A t \in Turns : errorPosts[t] <= 1 /\ footers[t] <= 1
FailureCloses == \A t \in Turns :
    (t \in errorRow) ~> ((result[t] = "failed" /\ errorPosts[t] = 1 /\ footers[t] = 1) \/ turn # t)
RegisteredPinAppears == (scenario = "registeredFirstPin") ~> (hook = "accepted")
=============================================================================
