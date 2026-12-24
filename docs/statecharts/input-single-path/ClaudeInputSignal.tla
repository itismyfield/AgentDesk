------------------------- MODULE ClaudeInputSignal -------------------------
\* #8081: when AgentDesk types into a Claude Code pane on Herdr. The SessionStart hook and the
\* conversation record (transcript) decide; the screen is not read before or after a key.
\* Code lines, measured times and the meaning of every value: claude-input-signal.report.md.
EXTENDS Naturals, FiniteSets
CONSTANTS
    Mode,      \* "after" is the code; each other mode changes one rule, see Modes
    Fresh,     \* the first input launches the session
    Starts,    \* FALSE: a folder trust or first-run window keeps Claude from its composer
    Windows,   \* permission and question windows; a background task may open one while no turn runs
    Answers,   \* FALSE: nobody answers those windows at the pane
    Unclear,   \* how many Enters into an idle composer lose their reply
    Refusals,  \* how often the outbox refuses a notice
    Restarts   \* dcserver restarts: the hold file, the outbox and the transcript survive
VARIABLE r

\* "before"         an input waits while a permission or question window is open
\* "no-start"       the first input does not wait for the SessionStart hook
\* "clock"          a held input is told as not delivered on time alone, without the transcript
\* "empty-first"    keys that delete a line are sent before the text
\* "silent"         a hold ends as not delivered without a notice
\* "prompt-only"    a text that Claude took as a question's answer is not found in the transcript
\* "retype"         after a restart an input whose keys went is queued again
\* "no-lock"        a held input is told while its own writer still types
\* "no-retry"       nobody looks at a held input again after a refused try
\* "keep-ready"     the readiness that a lost input reserved is not given back
\* "one-key"        the notices of all held inputs share one outbox key
\* "new-key"        a notice repeated after a restart gets a new outbox key
Modes == {"after", "before", "no-start", "clock", "empty-first", "silent", "prompt-only",
          "retype", "no-lock", "no-retry", "keep-ready", "one-key", "new-key"}
Ids == 1..2

Init == r = [mode |-> Mode,  \* constant, kept for the chart labels
             pane |-> IF Fresh THEN "launching" ELSE "composer", turn |-> ~Fresh,
             win |-> "none", windows |-> Windows,
             q |-> [i \in Ids |-> "queued"], at |-> [i \in Ids |-> "none"],
             rec |-> [i \in Ids |-> FALSE],
             hold |-> 0, step |-> "none",
             rows |-> [i \in Ids |-> {}], noted |-> FALSE,  \* notices: in the outbox, in the hold
             reserved |-> FALSE, asleep |-> FALSE,          \* process memory
             unclear |-> Unclear, refusals |-> Refusals, restarts |-> Restarts,
             badStart |-> FALSE, badKey |-> FALSE, badTwice |-> FALSE]

\* ---- what each judgment reads ----
First(i) == r.q[i] = "queued" /\ \A j \in 1..(i - 1) : r.q[j] # "queued"
\* No input of this launch was typed yet, so its start is what the input waits for.
Cold(i) == Fresh /\ \A j \in 1..(i - 1) : r.q[j] = "refused"
\* SessionStart comes at the moment the composer takes keys, so one value stands for both.
Started == r.pane = "composer"
MayType(i) == /\ (Cold(i) /\ Mode # "no-start") => Started
              /\ Mode = "before" => r.win = "none"
Taken(i) == r.at[i] \in {"prompt", "answer"}
Found(i) == r.rec[i] /\ (Mode = "prompt-only" => r.at[i] = "prompt")

\* ---- Claude and the person at the pane ----
Boot ==
    /\ Starts /\ r.pane = "launching"
    /\ r' = [r EXCEPT !.pane = "composer"]
WindowOpens ==
    /\ Started /\ r.win = "none" /\ r.windows > 0
    /\ \E w \in {"permission"} \cup (IF r.turn THEN {"question"} ELSE {}) : r' = [r EXCEPT !.win = w, !.windows = @ - 1]
WindowAnswered ==
    /\ Answers /\ r.win # "none"
    /\ r' = [r EXCEPT !.win = "none"]
Record ==
    \E i \in Ids :
        /\ Taken(i) /\ ~r.rec[i]
        /\ r' = [r EXCEPT !.rec[i] = TRUE, !.asleep = FALSE]
\* A turn also works off the inputs that Claude queued while it ran.
TurnEnds ==
    /\ r.turn /\ r.win = "none" /\ \A i \in Ids : Taken(i) => r.rec[i]
    /\ r' = [r EXCEPT !.turn = FALSE]

\* ---- AgentDesk ----
Typed(i) == [r EXCEPT !.q[i] = "typed",
                      !.badStart = @ \/ ~Started,
                      !.badKey = @ \/ (Mode = "empty-first" /\ r.win = "permission"),
                      !.badTwice = @ \/ r.at[i] # "none"]
\* Into a running turn: paste and Enter at once. Claude queues the text, also under a permission
\* window; a question window may take it as the answer instead.
TypeBusy ==
    \E i \in Ids :
        /\ First(i) /\ r.turn /\ r.step = "none" /\ MayType(i)
        /\ \/ r' = [Typed(i) EXCEPT !.at[i] = "prompt"]
           \/ /\ r.win = "question"
              /\ r' = [Typed(i) EXCEPT !.at[i] = "answer", !.win = "none"]
\* Into an idle composer: the hold file is written, then the text is pasted. Keys sent before the
\* composer is there reach a window or the shell and are lost.
Paste ==
    \E i \in Ids :
        /\ First(i) /\ ~r.turn /\ r.step = "none" /\ r.hold = 0 /\ ~r.reserved /\ MayType(i)
        /\ r' = [Typed(i) EXCEPT !.at[i] = IF Started THEN "composer" ELSE "lost",
                                 !.hold = i, !.step = "pasted"]
\* Text that an earlier input left in the composer goes in together with the next input.
Submitted == IF r.at[r.hold] = "composer"
             THEN [r EXCEPT !.turn = TRUE,
                            !.at = [i \in Ids |-> IF i = r.hold THEN "prompt"
                                                 ELSE IF @[i] = "composer" THEN "joined" ELSE @[i]]]
             ELSE r
Enter ==
    /\ r.step = "pasted"
    /\ r' = [Submitted EXCEPT !.step = "entered"]
\* The Enter's reply is lost: Claude may or may not have the text. The hold stays, and with it the
\* readiness that the input reserved.
EnterUnclear ==
    /\ r.step = "pasted" /\ r.unclear > 0
    /\ \E next \in {Submitted, r} :
          r' = [next EXCEPT !.step = "none", !.unclear = @ - 1, !.reserved = TRUE]
\* A confirmed Enter ends the hold.
Outcome ==
    /\ r.step = "entered"
    /\ r' = [r EXCEPT !.step = "none", !.hold = 0, !.noted = FALSE]
\* The writer dies between any two of its steps.
Restart ==
    /\ r.restarts > 0
    /\ r' = [r EXCEPT !.restarts = @ - 1, !.step = "none", !.reserved = FALSE, !.asleep = FALSE,
                      !.q = [i \in Ids |-> IF Mode = "retype" /\ r.q[i] = "typed" THEN "queued"
                                           ELSE r.q[i]]]
Settle ==
    \E i \in Ids :
        /\ r.q[i] = "typed" /\ Found(i) /\ (r.hold = i => r.step = "none")
        /\ r' = IF r.hold = i THEN [r EXCEPT !.q[i] = "done", !.hold = 0, !.reserved = FALSE]
                ELSE [r EXCEPT !.q[i] = "done"]
\* The hold is judged under the composer lock that its writer holds. A refused try is repeated.
Judging == r.hold # 0 /\ ~r.asleep /\ (r.step = "none" \/ Mode = "no-lock")
Refused == [r EXCEPT !.refusals = @ - 1, !.asleep = Mode = "no-retry"]
\* One outbox row per hold: the row's key is the hold, so a repeated try finds the row.
Key == IF Mode = "new-key" THEN r.restarts ELSE 0
RowOf(i) == IF Mode = "one-key" /\ \E j \in Ids : r.rows[j] # {} THEN r.rows[i]
            ELSE r.rows[i] \cup {Key}
\* The notice says that the held input was not delivered. Time is not modelled: this happens only
\* where the record can never come.
Tell ==
    /\ Judging /\ ~r.noted /\ r.q[r.hold] \in {"typed", "told"} /\ Mode # "silent"
    /\ ~Taken(r.hold) \/ (Mode = "clock" /\ ~r.rec[r.hold])
    /\ \/ r' = [r EXCEPT !.q[r.hold] = "told", !.rows[r.hold] = RowOf(r.hold)]
       \/ r.refusals > 0 /\ r' = Refused
\* The hold file records that its row exists.
Note ==
    /\ Judging /\ ~r.noted /\ r.q[r.hold] = "told"
    /\ r' = [r EXCEPT !.noted = TRUE]
\* The next input ends the hold. No key deletes the text that may be left in the composer: under a
\* permission window such a key turns the following Enter into an approval.
Release ==
    /\ Judging /\ r.step = "none" /\ \E i \in Ids : First(i)
    /\ r.noted \/ (Mode = "silent" /\ ~Taken(r.hold))
    /\ r' = [r EXCEPT !.hold = 0, !.noted = FALSE, !.reserved = @ /\ Mode = "keep-ready"]
\* No SessionStart: this try ends with nothing typed and a reason that names the folder. The
\* queue's later tries and time are not modelled: the start can never come here.
Refuse ==
    \E i \in Ids :
        /\ First(i) /\ Cold(i) /\ ~Starts /\ ~MayType(i)
        /\ r' = [r EXCEPT !.q[i] = "refused"]
Wait == UNCHANGED r

Next == Boot \/ WindowOpens \/ WindowAnswered \/ Record \/ TurnEnds \/ TypeBusy \/ Paste \/ Enter
        \/ EnterUnclear \/ Outcome \/ Restart \/ Settle \/ Tell \/ Note \/ Release \/ Refuse \/ Wait
Spec == Init /\ [][Next]_r
        /\ WF_r(Boot) /\ WF_r(WindowAnswered) /\ WF_r(Record) /\ WF_r(TurnEnds) /\ WF_r(TypeBusy)
        /\ WF_r(Paste) /\ WF_r(Enter) /\ WF_r(Outcome) /\ WF_r(Settle) /\ WF_r(Tell)
        /\ WF_r(Note) /\ WF_r(Release) /\ WF_r(Refuse)

\* ---- rules ----
InputTypeOK ==
    /\ Mode \in Modes
    /\ r.pane \in {"launching", "composer"} /\ r.turn \in BOOLEAN
    /\ r.win \in {"none", "permission", "question"} /\ r.hold \in 0..2
    /\ r.step \in {"none", "pasted", "entered"} /\ (r.step # "none" => r.hold # 0)
    /\ (r.noted \/ r.asleep => r.hold # 0) /\ (Mode # "keep-ready" /\ r.reserved => r.hold # 0)
    /\ \A i \in Ids : /\ r.q[i] \in {"queued", "typed", "done", "told", "refused"}
                      /\ r.at[i] \in {"none", "composer", "prompt", "answer", "joined", "lost"}
\* No key reaches the shell or a window that stands before the composer.
NoKeyBeforeStart == ~r.badStart
\* No key of an input approves what a permission window asks.
NoKeyApproves == ~r.badKey
\* An input is typed once, also across a restart.
TypedOnce == ~r.badTwice
\* An input that Claude took by itself is never reported as not delivered.
TakenIsNotTold == \A i \in Ids : r.q[i] = "told" => ~Taken(i)
\* An input that is lost, left in the composer after its hold, or joined to the next was reported.
LostIsTold == \A i \in Ids :
    (r.at[i] \in {"lost", "joined"} \/ (r.at[i] = "composer" /\ r.hold # i)) => r.q[i] = "told"
\* A reported input has one notice of its own, also when a restart repeats the try.
ToldOnce == \A i \in Ids : r.q[i] = "told" => Cardinality(r.rows[i]) = 1
\* Every input is found in the transcript, reported as not delivered, or refused with a reason.
EveryInputEnds == \A i \in Ids : <>(r.q[i] \in {"done", "told", "refused"})
\* A Claude that reaches its composer gets every input, even if nobody answers its window.
ComposerGetsInput == Starts => \A i \in Ids : <>(r.q[i] = "typed")
=============================================================================
