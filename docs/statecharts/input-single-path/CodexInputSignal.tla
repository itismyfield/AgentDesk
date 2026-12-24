------------------------- MODULE CodexInputSignal -------------------------
\* #8081: when AgentDesk types into a Codex pane on Herdr. The window title, the PermissionRequest
\* hook and the conversation record (rollout) decide; the screen is not read before or after a key.
\* Code lines, measured times and the meaning of every value: codex-input-signal.report.md.
EXTENDS Naturals
CONSTANTS
    Mode,      \* "after" is the code; each other mode changes one rule, see Modes
    Fresh,     \* the first input launches the session
    Starts,    \* FALSE: a sign-in, folder trust or update window keeps Codex from its composer
    Readable,  \* FALSE: the old screen parser does not know this Codex's status line
    Records,   \* FALSE: Codex drops a typed input, so its rollout never shows it
    Asks,      \* approval windows opened by a command of a turn that runs in the pane
    Restarts   \* dcserver restarts: the hold file survives, the reader and the hook evidence do not
VARIABLE r

\* "before"      the pane must read as an empty composer; a follow-up's hold ends with its keys
\* "unchecked"   no approval check: a follow-up without a queue owner before this change
\* "title-only"  an approval is read from the window title alone
\* "shell-title" the launch script leaves the title that the shell wrote
\* "local-write" the hold ends when the keys are written
\* "no-settle"   after a restart nothing ends the hold of an input that Codex dropped
Modes == {"after", "before", "unchecked", "title-only", "shell-title", "local-write", "no-settle"}
Ids == 1..2

Init == r = [mode |-> Mode, readable |-> Readable,  \* constants, kept for the chart labels
             pane |-> IF Fresh THEN "launching" ELSE "composer",
             title |-> IF ~Fresh THEN "codex" ELSE IF Mode = "shell-title" THEN "shell" ELSE "none",
             ask |-> "none", hook |-> FALSE, asks |-> Asks, restarts |-> Restarts,
             q |-> [i \in Ids |-> "queued"], rec |-> [i \in Ids |-> FALSE],
             reader |-> [i \in Ids |-> "none"], hold |-> 0,
             badStart |-> FALSE, badAsk |-> FALSE, badNext |-> FALSE]

\* ---- what each judgment reads ----
First(i) == r.q[i] = "queued" /\ \A j \in 1..(i - 1) : r.q[j] # "queued"
\* The channel runs one turn: the next input waits for the earlier read to end, or steers the
\* earlier turn once the rollout shows it.
TurnFree(i) == \A j \in 1..(i - 1) : r.reader[j] # "reads" \/ r.rec[j]
\* No input of this launch was typed yet, so its start is what the input waits for.
Cold(i) == Fresh /\ \A j \in 1..(i - 1) : r.q[j] = "refused"
EmptyComposer == Readable /\ r.pane = "composer" /\ r.ask = "none"
Approval == r.ask = "titled" \/ (Mode # "title-only" /\ r.hook)
MayType(i) ==
    CASE Mode = "before" -> EmptyComposer
      [] Mode # "before" /\ Cold(i) -> r.title # "none" /\ r.ask # "titled"
      [] Mode = "unchecked" /\ ~Cold(i) -> TRUE
      [] OTHER -> ~Approval

\* ---- Codex and the person at the pane ----
\* Codex writes its first own title when its composer takes keys.
Boot ==
    /\ Starts /\ r.pane = "launching"
    /\ r' = [r EXCEPT !.pane = "composer", !.title = "codex"]
\* The hook comes with the approval window; the title says so 0.83 s later.
AskOpens ==
    /\ r.asks > 0 /\ r.pane = "composer" /\ r.ask = "none"
    /\ ~Fresh \/ \E i \in Ids : r.q[i] = "typed"
    /\ r' = [r EXCEPT !.asks = @ - 1, !.ask = "open", !.hook = TRUE]
AskTitled ==
    /\ r.ask = "open"
    /\ r' = [r EXCEPT !.ask = "titled"]
AskAnswered ==
    /\ r.ask # "none"
    /\ r' = [r EXCEPT !.ask = "none"]
Record ==
    \E i \in Ids :
        /\ Records /\ r.q[i] = "typed" /\ ~r.rec[i]
        /\ r' = [r EXCEPT !.rec[i] = TRUE]

\* ---- AgentDesk ----
\* The hook counts for 2 s, longer than the title needs.
HookExpires ==
    /\ r.hook /\ r.ask # "open"
    /\ r' = [r EXCEPT !.hook = FALSE]
\* The judgment and the paste with its Enter are one step.
Type ==
    \E i \in Ids :
        /\ First(i) /\ TurnFree(i) /\ r.hold = 0 /\ MayType(i)
        /\ r' = [r EXCEPT !.q[i] = "typed", !.reader[i] = "reads",
                          !.hold = IF Mode = "local-write" \/ (Mode = "before" /\ ~Cold(i))
                                   THEN 0 ELSE i,
                          !.badStart = @ \/ r.pane # "composer",
                          !.badAsk = @ \/ r.ask # "none",
                          !.badNext = @ \/ \E j \in 1..(i - 1) :
                              r.q[j] = "typed" /\ ~r.rec[j]
                              /\ r.reader[j] \notin {"ended", "settled"}]
\* The running reader meets the text in the rollout.
ReaderSees ==
    /\ r.hold # 0 /\ r.reader[r.hold] = "reads" /\ r.rec[r.hold]
    /\ r' = [r EXCEPT !.hold = 0]
\* The turn ends. An input that Codex dropped has no turn: a person's /stop or the end of the
\* provider ends its read.
ReadEnds ==
    \E i \in Ids :
        /\ r.reader[i] = "reads" /\ (r.rec[i] \/ ~Records)
        /\ r' = [r EXCEPT !.reader[i] = "ended", !.hold = IF @ = i THEN 0 ELSE @]
\* A restart takes longer than the 0.83 s between the hook and the title.
Restart ==
    /\ r.restarts > 0
    /\ r' = [r EXCEPT !.restarts = @ - 1, !.hook = FALSE,
                      !.ask = IF @ = "open" THEN "titled" ELSE @,
                      !.reader = [i \in Ids |-> IF r.reader[i] = "reads" THEN "none"
                                                ELSE r.reader[i]]]
\* With no reader left, the next input looks for the held text in the rollout.
NextFinds ==
    /\ r.hold # 0 /\ r.reader[r.hold] = "none" /\ r.rec[r.hold] /\ \E i \in Ids : First(i)
    /\ r' = [r EXCEPT !.hold = 0]
\* The next input waits until the held text is 15 s old and still not in the rollout, posts one
\* notice that the held input was not delivered, and ends the hold. Time is not modelled: this
\* happens only where the record can never come.
NextSettles ==
    /\ Mode # "no-settle" /\ ~Records
    /\ r.hold # 0 /\ r.reader[r.hold] = "none" /\ \E i \in Ids : First(i)
    /\ r' = [r EXCEPT !.hold = 0, !.reader[r.hold] = "settled"]
\* An input is refused with a reason. Time is not modelled: a wait ends this way only where what it
\* waits for can never come.
Refuse ==
    \E i \in Ids :
        /\ First(i) /\ TurnFree(i)
        /\ \/ Cold(i) /\ ~Starts /\ ~MayType(i)
           \/ Mode = "before" /\ ~Readable
           \/ Mode = "no-settle" /\ r.hold # 0 /\ r.reader[r.hold] = "none" /\ ~Records
        /\ r' = [r EXCEPT !.q[i] = "refused"]
Wait == UNCHANGED r

Next == Boot \/ AskOpens \/ AskTitled \/ AskAnswered \/ Record \/ HookExpires \/ Type
        \/ ReaderSees \/ ReadEnds \/ Restart \/ NextFinds \/ NextSettles
        \/ Refuse \/ Wait
Spec == Init /\ [][Next]_r
        /\ WF_r(Boot) /\ WF_r(AskTitled) /\ WF_r(AskAnswered) /\ WF_r(Record) /\ WF_r(HookExpires)
        /\ WF_r(Type) /\ WF_r(ReaderSees) /\ WF_r(ReadEnds) /\ WF_r(NextFinds)
        /\ WF_r(NextSettles) /\ WF_r(Refuse)

\* ---- rules ----
InputTypeOK ==
    /\ Mode \in Modes
    /\ r.pane \in {"launching", "composer"} /\ r.title \in {"none", "shell", "codex"}
    /\ r.ask \in {"none", "open", "titled"} /\ r.hook \in BOOLEAN /\ r.hold \in 0..2
    /\ \A i \in Ids : r.q[i] \in {"queued", "typed", "refused"}
                      /\ r.reader[i] \in {"none", "reads", "ended", "settled"}
\* No key reaches the shell or a window that stands before the composer.
NoKeyBeforeStart == ~r.badStart
\* No key reaches an open approval window: there an Enter runs the pending command.
NoKeyIntoApproval == ~r.badAsk
\* No input is typed while an earlier one is neither in the rollout nor given up: by its reader's
\* end, or after a restart with a notice.
NextWaitsForRecord == ~r.badNext
\* Every input is typed or refused with a reason.
EveryInputAnswered == \A i \in Ids : <>(r.q[i] # "queued")
\* A Codex that reaches its composer gets every input.
ComposerGetsInput == Starts => \A i \in Ids : <>(r.q[i] = "typed")
=============================================================================
