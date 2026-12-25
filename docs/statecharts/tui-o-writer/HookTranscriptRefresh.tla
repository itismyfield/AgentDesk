------------------------ MODULE HookTranscriptRefresh ------------------------
EXTENDS Naturals
CONSTANTS Refresh, KeepTicket, RetryStop, RequireRegisteredPin,
          FailureHook, OwnTurnOnly, KeepEarlyHook, CloseOnRow, FailedOutcome, FailureFrees,
          AttributeRow, ProofPerTurn
VARIABLES scenario, hook, binding, seq, cursor, checkpoint, proof, proofSeq,
          notice, outcome, posts, restarted, intent, diskKeys, ready
VARIABLES turn, failed, errorRow, arrived, ends, reopened
VARIABLES captured, late, native, closer, closedAt, settled, errorPosts, footers
refreshVars == <<scenario, hook, binding, seq, cursor, checkpoint, proof, proofSeq,
                 notice, outcome, posts, restarted, intent, diskKeys, ready>>
hookVars == <<turn, failed, errorRow, arrived, ends, reopened>>
captureVars == <<captured, late, native, closer, closedAt>>
postVars == <<errorPosts, footers>>
failureVars == <<hookVars, captureVars, settled, postVars>>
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

Turns == {1, 2}

Init == /\ scenario \in (FirstPinCases \cup {"renumber", "compact", "foreign", "oldTicket", "bootStop", "stopFailure"})
        /\ hook = "waiting" /\ binding = Old /\ seq = 1
        /\ cursor = Saved /\ checkpoint = 1
        /\ proof = Old /\ proofSeq = 1
        /\ notice = IF scenario = "stopFailure" THEN "excluded" ELSE "pending"
        /\ outcome = IF scenario = "stopFailure" THEN 1 ELSE 0
        /\ ready = (scenario # "bootStop")
        /\ posts = 0 /\ restarted = FALSE
        /\ intent = "absent" /\ diskKeys = {Old}
        /\ turn = 1 /\ failed = {} /\ errorRow = {} /\ arrived = {} /\ ends = {}
        /\ reopened = FALSE /\ closedAt = [t \in Turns |-> 0] /\ captured = {} /\ late = {} /\ closer = {}
        /\ native = [t \in Turns |-> "open"] /\ settled = [t \in Turns |-> "none"]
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

Observe == /\ hook = "accepted" /\ scenario # "stopFailure" /\ cursor.source = Live /\ cursor.through > 0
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

Fail == /\ scenario = "stopFailure" /\ native[turn] = "open" /\ turn \notin failed
        /\ failed' = failed \cup {turn}
        /\ UNCHANGED <<refreshVars, turn, errorRow, arrived, ends, reopened,
                       captureVars, settled, postVars>>
WriteError == /\ turn \in failed \ errorRow /\ errorRow' = errorRow \cup {turn}
              /\ UNCHANGED <<refreshVars, turn, failed, arrived, ends, reopened,
                             captureVars, settled, postVars>>
ReceiveNamed(t, named) ==
              /\ FailureHook /\ t \in failed /\ hook = "accepted"
              /\ arrived' = IF t = turn /\ named THEN arrived \cup {t} ELSE arrived
              /\ ends' = IF /\ native[turn] = "open"
                            /\ OwnTurnOnly => (t = turn /\ named)
                            /\ KeepEarlyHook \/ turn \in errorRow
                            /\ KeepEarlyHook \/ t \notin arrived
                           THEN ends \cup {turn} ELSE ends
              /\ late' = IF ~CloseOnRow /\ ends' # ends /\ turn \in captured THEN late \cup {turn} ELSE late
              /\ UNCHANGED <<refreshVars, turn, failed, errorRow, reopened,
                             captured, native, closer, closedAt, settled, postVars>>
Receive(t) == \E named \in BOOLEAN : ReceiveNamed(t, named)
\* A prompt may also overtake the hook of a written error.
NextPrompt == /\ scenario = "stopFailure" /\ turn + 1 \in Turns
              /\ native[turn] # "open" \/ turn \in errorRow \/ turn \in ends
              /\ turn' = turn + 1
              /\ UNCHANGED <<refreshVars, failed, errorRow, arrived, ends, reopened,
                             captureVars, settled, postVars>>

CaptureError(t) == /\ t \in errorRow \ captured /\ \A u \in errorRow \ captured : t <= u
                   /\ cursor.source = binding /\ checkpoint = seq
                   /\ captured' = captured \cup {t}
                   /\ errorPosts' = [errorPosts EXCEPT ![t] = @ + 1]
                   /\ UNCHANGED <<refreshVars, hookVars, late, native, closer, closedAt, settled, footers>>
Newest(rows) == CHOOSE t \in rows : \A u \in rows : u <= t
ClosingRow(t) == IF AttributeRow THEN t ELSE Newest(captured)
\* The installed end may be read any time after the row, also after rows of the next turn.
CloseFailed(t) == /\ t \in ends \cap captured /\ native[t] = "open"
                  /\ CloseOnRow \/ t \in late
                  /\ native' = [native EXCEPT ![t] = "failed"]
                  /\ closedAt' = [closedAt EXCEPT ![t] = ClosingRow(t)]
                  /\ UNCHANGED <<refreshVars, hookVars, captured, late, closer, settled, postVars>>
\* The next prompt row ends a failed turn on the turn's own error row, without its hook.
Supersede(t) == /\ AttributeRow /\ t \in captured /\ t < turn /\ native[t] = "open"
                /\ native' = [native EXCEPT ![t] = "failed"]
                /\ closedAt' = [closedAt EXCEPT ![t] = t]
                /\ UNCHANGED <<refreshVars, hookVars, captured, late, closer, settled, postVars>>
NativeCloser == /\ scenario = "stopFailure" /\ native[turn] = "open"
                /\ turn \in failed => turn \in captured
                /\ closer' = closer \cup {turn}
                /\ native' = [native EXCEPT ![turn] = IF turn \in failed THEN "failed" ELSE "completed"]
                /\ closedAt' = [closedAt EXCEPT ![turn] = turn]
                /\ UNCHANGED <<refreshVars, hookVars, captured, late, settled, postVars>>
Reopen == /\ scenario = "stopFailure" /\ ~reopened /\ reopened' = TRUE
          /\ native' = [t \in Turns |-> IF t \in ends \cap captured THEN "failed" ELSE native[t]]
          /\ closedAt' = [t \in Turns |-> IF t \in ends \cap captured /\ native[t] = "open"
                                          THEN t ELSE closedAt[t]]
          /\ UNCHANGED <<refreshVars, turn, failed, errorRow, arrived, ends,
                         captured, late, closer, settled, postVars>>

SettleInput(t) == /\ settled[t] = "none" /\ native[t] # "open"
                  /\ settled' = [settled EXCEPT ![t] =
                                   IF FailedOutcome THEN native[t] ELSE "completed"]
                  /\ UNCHANGED <<refreshVars, hookVars, captureVars, postVars>>
PostFooter(t) == /\ footers[t] = 0 /\ t \in (ends \cap captured) \cup closer
                 /\ footers' = [footers EXCEPT ![t] = @ + 1]
                 /\ UNCHANGED <<refreshVars, hookVars, captureVars, settled, errorPosts>>
FailureNext == Fail \/ WriteError \/ NextPrompt \/ NativeCloser \/ Reopen
               \/ \E t \in Turns : \/ Receive(t) \/ CaptureError(t) \/ CloseFailed(t) \/ Supersede(t)
                                   \/ SettleInput(t) \/ PostFooter(t)

Next == (RefreshNext /\ UNCHANGED failureVars) \/ FailureNext
Spec == Init /\ [][Next]_vars
        /\ WF_refreshVars(Stage) /\ WF_refreshVars(Commit)
        /\ WF_refreshVars(Hook) /\ WF_refreshVars(Restore) /\ WF_refreshVars(Apply) /\ WF_refreshVars(Capture)
        /\ WF_refreshVars(Observe) /\ WF_refreshVars(Settle) /\ WF_refreshVars(SettleNotice)
        /\ WF_failureVars(WriteError)
        /\ \A t \in Turns : /\ WF_failureVars(Receive(t)) /\ WF_failureVars(CaptureError(t))
                            /\ WF_failureVars(CloseFailed(t)) /\ WF_failureVars(Supersede(t))
                            /\ WF_failureVars(SettleInput(t))
                            /\ WF_failureVars(PostFooter(t))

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
FailureIsNotSuccess == \A t \in failed : native[t] # "completed" /\ settled[t] # "completed"
OnlyOwnFailureCloses == \A t \in Turns :
    native[t] = "failed" => t \in captured /\ (t \in arrived \cup closer \/ t < turn)
ClosesOnOwnRow == \A t \in Turns : closedAt[t] \in {0, t}
OnePostPerFailure == \A t \in Turns : errorPosts[t] <= 1 /\ footers[t] <= 1
SettledFailed(t) == native[t] = "failed" /\ settled[t] = "failed" /\ errorPosts[t] = 1
FailureCloses == \A t \in Turns :
    (t \in errorRow) ~> (SettledFailed(t) /\ (footers[t] = 1 \/ (t \notin arrived /\ turn # t)))
\* Read from the durable end and the rows, so a restart or a late submit hook changes nothing.
Ready == \/ turn \in closer
         \/ /\ FailureFrees /\ turn \in errorRow
            /\ IF ProofPerTurn THEN turn \in ends ELSE ends # {}
OwnFailureFrees == Ready => turn \in ends \cup closer
FailureFreesInput == \A t \in Turns : (t \in arrived /\ turn = t) ~> (Ready \/ turn # t)
RegisteredPinAppears == (scenario = "registeredFirstPin") ~> (hook = "accepted")
=============================================================================
