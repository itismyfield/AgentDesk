---------------------------- MODULE ClaudeStop ----------------------------
\* One user stop on a Claude turn: what the stop read (turn identity, transcript tail, screen)
\* and whether it sent Escape. The turn itself only sets what those reads can return.
CONSTANT Policy
VARIABLES turn, tail, identity, screen, verdict, seenTail, seenIdentity, seenScreen, stop
vars == <<turn, tail, identity, screen, verdict, seenTail, seenIdentity, seenScreen>>

HistoryInit == /\ turn = "none" /\ tail = "idle" /\ identity = "read" /\ screen = "idle"
               /\ verdict = "none" /\ seenTail = "idle" /\ seenIdentity = "read" /\ seenScreen = "idle"

Init == HistoryInit /\ stop = "historical"

Seen == UNCHANGED <<verdict, seenTail, seenIdentity, seenScreen>>

\* A prompt is submitted: its user record is the tail and the pane shows no spinner yet. The
\* prompt's own text may carry the chrome's words ("words": an idle screen that only reads busy).
Submit == /\ turn = "none" /\ turn' = "submitted" /\ tail' = "user_submitted"
          /\ screen' \in {"idle", "words"} /\ UNCHANGED identity /\ Seen
\* Claude starts working; the pane shows a spinner, with or without the interrupt footer.
Start == /\ turn = "submitted" /\ turn' = "running" /\ screen' \in {"spinner", "footer"}
         /\ UNCHANGED <<tail, identity>> /\ Seen
\* An assistant record lands.
Reply == /\ turn = "running" /\ tail' = "streaming" /\ UNCHANGED <<turn, identity, screen>> /\ Seen
\* A tool returns at once while its work still runs: the tail is a user record again.
ToolReturns == /\ turn = "running" /\ tail = "streaming" /\ tail' = "user_submitted"
               /\ UNCHANGED <<turn, identity, screen>> /\ Seen
\* Claude appends session metadata: the tail no longer reads as an open or an ended turn.
Metadata == /\ turn \in {"running", "done"} /\ tail' = "unknown"
            /\ UNCHANGED <<turn, identity, screen>> /\ Seen
\* The turn outgrows the tail read, so its user record can no longer be named.
Outgrow == /\ turn = "running" /\ identity' = "unread" /\ UNCHANGED <<turn, tail, screen>> /\ Seen
\* The turn ends: a terminal record is the tail and the spinner is gone. The reply left on the
\* screen may quote the chrome's words.
Finish == /\ turn = "running" /\ turn' = "done" /\ tail' = "idle" /\ screen' \in {"idle", "words"}
          /\ UNCHANGED identity /\ Seen
\* The terminal record lands a moment before the pane repaints.
FinishLate == /\ turn = "running" /\ turn' = "done" /\ tail' = "idle"
              /\ UNCHANGED <<identity, screen>> /\ Seen

\* The stop's own reading takes only chrome rows; the general busy reading also took the words.
Live == screen \in {"spinner", "footer"}
Offered == screen = "footer"
WideLive == screen # "idle"
WideOffered == screen \in {"footer", "words"}
Open == tail \in {"user_submitted", "streaming"}
Sends ==
    CASE Policy = "before" -> identity = "read" /\ tail = "streaming" /\ WideLive
      [] Policy = "first_repair" -> \/ identity = "read" /\ Open /\ WideLive
                                    \/ identity = "unread" /\ tail # "idle" /\ WideOffered
      [] Policy = "fixed" -> \/ identity = "read" /\ Live
                             \/ identity = "unread" /\ Offered
      [] Policy = "no_screen_first" -> \/ identity = "read" /\ tail # "user_submitted" /\ Live
                                       \/ identity = "unread" /\ Offered
      [] Policy = "open_tail_only" -> \/ identity = "read" /\ Open /\ Live
                                      \/ identity = "unread" /\ Offered
      [] Policy = "wide_reader" -> \/ identity = "read" /\ WideLive
                                   \/ identity = "unread" /\ WideOffered
      [] Policy = "no_unread_footer" -> identity = "read" /\ Live
      [] Policy = "unread_ended" -> \/ identity = "read" /\ Live
                                    \/ identity = "unread" /\ tail # "idle" /\ Offered
      [] Policy = "blind" -> \/ identity = "read" /\ tail = "user_submitted"
                             \/ identity = "read" /\ Live
                             \/ identity = "unread" /\ Offered
      [] Policy = "unread_spinner" -> \/ identity = "read" /\ Live
                                      \/ identity = "unread" /\ Live

Stop == /\ verdict = "none"
        /\ verdict' = IF Sends THEN "sent" ELSE "refused"
        /\ seenTail' = tail /\ seenIdentity' = identity /\ seenScreen' = screen
        /\ UNCHANGED <<turn, tail, identity, screen>>

Next == /\ Submit \/ Start \/ Reply \/ ToolReturns \/ Metadata \/ Outgrow \/ Finish \/ FinishLate
           \/ Stop \/ UNCHANGED vars
        /\ UNCHANGED stop

Judged == verdict # "none"
SeenLive == seenScreen \in {"spinner", "footer"}
\* (1) A read turn whose screen is live gets the Escape, whatever its tail reads.
ActiveScreenStops == (Judged /\ seenIdentity = "read" /\ SeenLive) => verdict = "sent"
\* (2) No Escape reaches a pane that shows no live turn, whatever the transcript or its text says.
NoEscapeOnIdleScreen == verdict = "sent" => SeenLive
\* (3) An unread turn still stops on the screen's own interrupt footer.
UnreadFooterStops ==
    (Judged /\ seenIdentity = "unread" /\ seenScreen = "footer") => verdict = "sent"
\* (4) An unread turn needs the footer; a bare spinner is not enough without the identity fence.
UnreadNeedsFooter == (verdict = "sent" /\ seenIdentity = "unread") => seenScreen = "footer"

(* Foreground authorization, from Claude's current verified execution through the key write. *)
Samples == {
    <<"submitted", "empty">>, <<"generating", "wrapped">>, <<"generating", "unavailable">>,
    <<"tool", "wrapped">>, <<"tool", "footer">>, <<"background", "footer">>,
    <<"unknown", "footer">>, <<"idle", "footer">>, <<"generating", "draft">>,
    <<"tool", "modal">>, <<"tool", "unavailable">>,
    <<"completed_with_recent_progress", "footer">>, <<"foreground_agent", "wrapped">>,
    <<"background_agent", "footer">>, <<"open_long_tool", "wrapped">>
}

ForegroundInit ==
    /\ HistoryInit
    /\ \E host \in {"tmux", "herdr"}, sample \in Samples:
        stop = [host |-> host, phase |-> "initial", activity |-> sample[1],
                pane |-> sample[2], hidden |-> FALSE, sameExecution |-> TRUE, admitted |-> FALSE]

\* A failed screen read ("unavailable") may hide a draft or modal the stop cannot see.
ScreenVeto == stop.pane \in {"draft", "modal"}
ProtectedInput == ScreenVeto \/ stop.hidden
Unread == stop.pane = "unavailable"
\* Completion wins over a recent beat. An open matched call can outlast its hook lease.
LiveForeground ==
    stop.activity \in {"generating", "tool", "foreground_agent", "open_long_tool"}
Permit ==
    CASE Policy = "foreground" -> LiveForeground /\ ~Unread /\ ~ScreenVeto
      [] Policy = "foreground_blind_read" -> LiveForeground /\ ~ScreenVeto
      [] OTHER -> stop.pane = "footer"

BeginStop ==
    /\ stop.phase = "initial"
    /\ LET admitted == stop.host = "herdr" \/ Permit
       IN stop' = [stop EXCEPT !.phase = IF admitted THEN "checking" ELSE "refused",
                               !.admitted = admitted]
    /\ UNCHANGED vars

LoseForeground ==
    /\ stop.phase = "checking" /\ LiveForeground
    /\ \E activity \in {"background", "idle", "unknown", "completed_with_recent_progress"}:
       stop' = [stop EXCEPT !.activity = activity]
    /\ UNCHANGED vars

ShowProtectedInput ==
    /\ stop.phase = "checking" /\ ~ScreenVeto
    /\ \E pane \in {"draft", "modal"}: stop' = [stop EXCEPT !.pane = pane]
    /\ UNCHANGED vars

HideProtectedInput ==
    /\ stop.phase = "checking" /\ Unread /\ ~stop.hidden
    /\ stop' = [stop EXCEPT !.hidden = TRUE]
    /\ UNCHANGED vars

ReplaceExecution ==
    /\ stop.phase = "checking" /\ stop.sameExecution
    /\ stop' = [stop EXCEPT !.sameExecution = FALSE]
    /\ UNCHANGED vars

DecideEscape ==
    /\ stop.phase = "checking"
    /\ stop' = [stop EXCEPT !.phase =
        IF stop.sameExecution /\ Permit THEN "sent" ELSE "refused"]
    /\ UNCHANGED vars

StopDecided ==
    /\ stop.phase \in {"sent", "refused"}
    /\ UNCHANGED <<vars, stop>>

ForegroundNext ==
    BeginStop \/ LoseForeground \/ ShowProtectedInput \/ HideProtectedInput \/ ReplaceExecution
    \/ DecideEscape \/ StopDecided

ForegroundStops ==
    (stop.phase \in {"sent", "refused"} /\ stop.sameExecution /\ LiveForeground /\ ~Unread
     /\ ~ScreenVeto)
    => stop.phase = "sent"

EscapeNeedsForeground == stop.phase = "sent" => LiveForeground
EscapeRespectsInput == stop.phase = "sent" => ~ProtectedInput
EscapeStaysInExecution == stop.phase = "sent" => stop.sameExecution

StructuredInit ==
    /\ HistoryInit
    /\ \E sample \in Samples \cup {<<"generating", "empty">>, <<"tool", "empty">>}:
       \E identityState \in {"owned", "foreign", "unread"}:
          stop = [phase |-> "requested", activity |-> sample[1], pane |-> sample[2],
                  ownership |-> identityState]

StructuredLive == stop.activity \in {"generating", "tool", "foreground_agent", "open_long_tool"}
StructuredPermit == StructuredLive /\ stop.ownership = "owned"
StructuredGate == StructuredPermit /\
    (Policy # "structured_before" \/ stop.pane \notin {"unavailable", "draft", "modal"})
StructuredPin == /\ stop.phase = "requested"
                 /\ stop' = [stop EXCEPT !.phase = IF StructuredGate THEN "pinned" ELSE "refused"]
                 /\ UNCHANGED vars
StructuredLose == /\ stop.phase = "pinned"
                  /\ \E activity \in {"background", "idle", "unknown", "submitted", "completed_with_recent_progress"}:
                        stop' = [stop EXCEPT !.activity = activity]
                  /\ UNCHANGED vars
StructuredReplace == /\ stop.phase = "pinned" /\ stop.ownership = "owned"
                     /\ stop' = [stop EXCEPT !.ownership = "replaced"]
                     /\ UNCHANGED vars
StructuredWrite == /\ stop.phase = "pinned"
                   /\ stop' = [stop EXCEPT !.phase = IF Policy = "structured_no_recheck" \/ StructuredGate
                                                     THEN "sent" ELSE "refused"]
                   /\ UNCHANGED vars
StructuredDone == /\ stop.phase \in {"sent", "refused"}
                  /\ UNCHANGED <<vars, stop>>
StructuredNext == StructuredPin \/ StructuredLose \/ StructuredReplace \/ StructuredWrite \/ StructuredDone
StopReachesLiveTurn == (stop.phase \in {"sent", "refused"} /\ StructuredPermit) => stop.phase = "sent"
StructuredEscapeNeedsForeground == stop.phase = "sent" => StructuredLive
StructuredEscapeStaysInExecution == stop.phase = "sent" => stop.ownership = "owned"
=============================================================================
