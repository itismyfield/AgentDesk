--------------------------- MODULE WriterAdoption ---------------------------
EXTENDS Naturals
VARIABLES lateModal, lateBound, lateOutput, lateBoundFirst, lateJudge,
          lateCommits, lateSkips, lateEnd, lateKind, lateCheckedOutput,
          lateLife, lateSends, lateBadCommit, lateRestored,
          lateRevision, lateCheckedRevision, claudeRoot
lateFields == <<lateModal, lateBound, lateOutput, lateBoundFirst, lateJudge,
              lateCommits, lateSkips, lateEnd, lateKind, lateCheckedOutput,
              lateLife, lateSends, lateBadCommit, lateRestored,
              lateRevision, lateCheckedRevision>>
lateVars == <<lateFields, claudeRoot>>
CONSTANTS Fix, Mut
VARIABLE agy
VARIABLES sel, site, root, exec, bound, store, adopt, oStart, turn, waitMark,
          otherCustody, lp, op, rowCleared, dispatchSettled, attempts, restarts,
          recovered, rejected, commitWithOther, hturn, hp
vars == <<sel, site, root, exec, bound, store, adopt, oStart, turn, waitMark,
          otherCustody, lp, op, rowCleared, dispatchSettled, attempts, restarts,
          recovered, rejected, commitWithOther, hturn, hp>>

\* Code baseline 13f9acdd9a; the stage-1 adoption plan r2 with its r2.1 corrections.
\* One TUI-bound channel with one turn, plus one non-TUI (headless) channel in the same config.
\* Fix: "main" as written, "gateOnly" holds unadopted bodies without the warm takeover from the
\* Legacy delivery frontier, "stage1" is the whole stage (boot refusal, hold, frontier takeover).
\* Mut removes one stage-1 guard. Value ranges come from the entry table in report-p1-2.md.
\*   sel      tap.rs:61-67, channel_policy.rs:73-134 (explicit off, list excluding, late off,
\*            implicit default off when the default cannot apply)
\*   site     adoption.rs:384-390 (only the O home has candidates)
\*   root     adoption.rs:419-421 (no runtime root reads every channel as held)
\*   exec     channel_policy.rs:446-513, execution.rs:72-79, channel_gate.rs:461-471
\*   bound    late_adopt/codex.rs attempt (no new bind), codex_adoption/scan.rs with
\*            codex.rs:229-230 (bound rollout already has output), fresh source or rollout
\*   store    adoption.rs:414-439 (init, damaged or era-only, none)
\*   adopt    adoption.rs:16-28; Refused is the stage-1 refusal state
\*   custody  o_writer_host.rs:306-339, deferred.rs:89-92 (all kinds block alike)
\*   attempts inflight.rs:341-344, recovery_paths/shared.rs:156-171 (execution absent)

Booted == Fix = "main" \/ sel \in {"default", "defaultOff"}
Selected == sel \in {"default", "lateOff"}
Adoptable == site = "home" /\ sel = "default"

Seed(st) ==
    IF ~Selected \/ site = "foreign" THEN "None"
    ELSE IF ~root THEN (IF Fix = "main" THEN "Held" ELSE "Refused")
    ELSE IF exec = "unverifiedHeld" /\ Fix = "main" THEN "Held"
    ELSE IF st = "init" THEN "Committed"
    ELSE IF st = "damaged" THEN "Held"
    ELSE IF exec = "unverifiedHeld" THEN "Refused"
    ELSE IF sel = "lateOff" THEN "Pending"
    ELSE "Deferred"

\* What the shared gate (channel_gate.rs:433-494) answers for the TUI channel's body.
Answer ==
    IF Fix = "main"
    THEN IF ~Selected \/ site = "foreign" THEN "legacy"
         ELSE IF exec # "none" THEN "owned"
         ELSE IF adopt \in {"Committed", "Held"} THEN "owned"
         ELSE "legacy"
    ELSE IF sel = "defaultOff" \/ site = "foreign" THEN "held"
         ELSE IF exec # "none" /\ Mut = "unadoptedOwned" THEN "owned"
         ELSE IF adopt = "Committed" THEN "owned"
         ELSE IF adopt = "Held" /\ (store # "none" \/ Mut = "unadoptedOwned") THEN "owned"
         ELSE IF adopt = "Deferred" /\ Mut = "ownedForDeferred" THEN "owned"
         ELSE "held"

\* O store owns the turn's range unposted: committed from the frontier, or a store O holds.
Duty == store # "none" /\ lp = 0
        /\ (adopt = "Held" \/ (adopt = "Committed" /\ oStart = "F"))
Evidence == op >= 1 \/
    (IF Fix \in {"w02Before", "w02ReviewBefore", "w02After"}
     THEN agy.interruptionReceipt ELSE lp >= 1 \/ Duty)

OwnCustody == turn \in {"running", "held"}
Exempt == Mut = "exemptAllRows" \/ (Fix # "main" /\ waitMark /\ turn = "held")
Blocked == (otherCustody /\ Mut # "exemptAllRows") \/ (OwnCustody /\ ~Exempt)

QuietLateFields ==
    /\ lateModal = FALSE /\ lateBound = FALSE /\ lateOutput = FALSE
    /\ lateBoundFirst = FALSE /\ lateJudge = "waiting"
    /\ lateCommits = 0 /\ lateSkips = 0 /\ lateEnd = "waiting"
    /\ lateKind = "clean" /\ lateCheckedOutput = FALSE /\ lateLife = "live"
    /\ lateSends = 0 /\ lateBadCommit = FALSE /\ lateRestored = FALSE
    /\ lateRevision = 0 /\ lateCheckedRevision = 0
QuietLate == QuietLateFields /\ claudeRoot = 0
Init ==
    /\ QuietLate /\ agy = 0
    /\ sel \in {"default", "explicitOff", "listExcl", "lateOff", "defaultOff"}
    /\ site \in IF sel = "default" THEN {"home", "foreign"} ELSE {"home"}
    /\ root \in IF sel = "default" THEN BOOLEAN ELSE {TRUE}
    /\ exec \in IF sel = "default" THEN {"none", "permit", "unverifiedHeld"} ELSE {"none"}
    /\ bound \in {"none", "fresh", "withOutput"}
    /\ store \in IF sel = "default" /\ root THEN {"none", "init", "damaged"} ELSE {"none"}
    /\ adopt = Seed(store)
    /\ oStart = IF store = "init" THEN "F" ELSE "none"
    /\ rejected = (adopt = "Refused")
    /\ turn = "none" /\ waitMark = FALSE /\ otherCustody \in BOOLEAN
    /\ lp = 0 /\ op = 0 /\ rowCleared = FALSE /\ dispatchSettled = FALSE
    /\ attempts = 0 /\ restarts = 0 /\ recovered = FALSE /\ commitWithOther = FALSE
    /\ hturn = "none" /\ hp = 0

Fixed == UNCHANGED <<sel, site, root, exec, bound>>

\* Discord intake on the TUI channel opens a turn (intake_dispatch.rs:281-294).
Input == /\ Booted /\ turn = "none" /\ turn' = "running"
         /\ Fixed
         /\ UNCHANGED <<store, adopt, oStart, waitMark, otherCustody, lp, op, rowCleared,
                         dispatchSettled, attempts, restarts, recovered, rejected,
                         commitWithOther, hturn, hp>>

LegacyBodyCount(answer) == IF answer = "legacy" THEN lp + 1 ELSE lp

\* One gate answer at a body site: Legacy sends, O keeps the body, or the body is held.
Judge(next) ==
    CASE Answer = "legacy" ->
            /\ lp' = LegacyBodyCount(Answer)
            /\ rowCleared' = TRUE /\ turn' = "done" /\ waitMark' = FALSE
            /\ adopt' = IF adopt = "Pending" THEN "Released" ELSE adopt
      [] Answer = "owned" ->
            /\ rowCleared' = TRUE /\ turn' = "done" /\ waitMark' = FALSE
            /\ UNCHANGED <<lp, adopt>>
      [] OTHER ->
            /\ turn' = next /\ waitMark' = (Fix # "main")
            /\ UNCHANGED <<lp, rowCleared, adopt>>

\* Terminal delivery (terminal_outcome_delivery.rs:452); D07LiveSpec covers the live tick.
TerminalBody == /\ Booted /\ turn = "running" /\ Judge("held")
                /\ Fixed
                /\ UNCHANGED <<store, oStart, otherCustody, op, dispatchSettled, attempts,
                                restarts, recovered, rejected, commitWithOther, hturn, hp>>

\* Terminal delivery or the adoption wake judges a held row again.
ReEval == /\ Booted /\ turn = "held" /\ Answer # "held" /\ Judge("held")
          /\ Fixed
          /\ UNCHANGED <<store, oStart, otherCustody, op, dispatchSettled, attempts,
                          restarts, recovered, rejected, commitWithOther, hturn, hp>>

\* Restart recovery of a held row, once per boot (completion_delivery.rs:117-151), and W33
\* (health/recovery.rs:460): Legacy never re-sends a typed TUI row (#7651 D20).
Counts == Fix = "main" \/ Mut = "countWaiting"
WatchdogRecovery ==
    /\ Booted /\ turn = "held" /\ restarts >= 1 /\ ~recovered /\ recovered' = TRUE
    /\ IF Answer = "owned"
       THEN /\ Judge("held") /\ UNCHANGED attempts
       ELSE IF Counts
            THEN /\ attempts' = attempts + 1
                 /\ IF attempts + 1 >= 3
                    THEN /\ rowCleared' = TRUE /\ turn' = "done" /\ waitMark' = FALSE
                    ELSE UNCHANGED <<rowCleared, turn, waitMark>>
                 /\ UNCHANGED <<lp, adopt>>
            ELSE UNCHANGED <<attempts, lp, rowCleared, turn, waitMark, adopt>>
    /\ Fixed
    /\ UNCHANGED <<store, oStart, otherCustody, op, dispatchSettled, restarts, rejected,
                    commitWithOther, hturn, hp>>

W30 == Fix \in {"w30Before", "w30After"}
W30Init ==
    /\ QuietLate
    /\ sel \in {"default", "defaultOff", "lateOff"} /\ site = "home" /\ root = TRUE
    /\ exec \in {"ack", "unknown"} /\ bound = "withOutput"
    /\ adopt = CASE sel = "default" -> "Committed"
                  [] sel = "lateOff" -> "Pending" [] OTHER -> "None"
    /\ store = IF adopt = "Committed" THEN "init" ELSE "none"
    /\ oStart = IF adopt = "Committed" THEN "F" ELSE "none"
    /\ turn = "held" /\ waitMark = TRUE /\ otherCustody \in BOOLEAN
    /\ lp = 0 /\ op = 0 /\ rowCleared = FALSE /\ dispatchSettled = FALSE
    /\ attempts = 0 /\ restarts = 1 /\ recovered = FALSE /\ rejected = FALSE
    /\ commitWithOther = FALSE
    /\ hturn = "none" /\ hp = 0
    /\ agy = "unreserved"

\* A verified end reaches W30. Before the cut, transport success settles the row and can
\* publish a Legacy body. Afterward, the verified end admits clear and the marker has its own slot.
W30Recovery ==
    /\ ~recovered
    /\ IF Fix = "w30Before"
       THEN /\ exec = "ack"
            /\ lp' = IF adopt = "Committed" THEN 0 ELSE 1
            /\ rowCleared' = TRUE /\ recovered' = TRUE
       ELSE /\ UNCHANGED <<lp, rowCleared>> /\ recovered' = TRUE
    /\ IF agy = "unreserved" /\ (Fix = "w30After" \/ adopt = "Committed")
       THEN /\ agy' = "reserved" /\ attempts' = attempts + 1
       ELSE UNCHANGED <<agy, attempts>>
    /\ Fixed
    /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, otherCustody, op, dispatchSettled,
                    restarts, rejected, commitWithOther, hturn, hp>>

RecoveryBody == IF W30 THEN W30Recovery ELSE WatchdogRecovery

W30Clear ==
    /\ Fix = "w30After" /\ recovered /\ ~rowCleared /\ rowCleared' = TRUE
    /\ Fixed
    /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, otherCustody, lp, op, dispatchSettled,
                    attempts, restarts, recovered, rejected, commitWithOther, hturn, hp, agy>>

\* A durable reservation survives another trigger or boot, even if the transport ACK is lost.
W30Notice == /\ agy = "reserved" /\ agy' \in {"shown", "unknown"}
             /\ UNCHANGED vars
W30Reboot == /\ restarts = 1 /\ restarts' = 2
             /\ recovered' = (rowCleared /\ recovered)
             /\ Fixed
             /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, otherCustody, lp, op,
                             rowCleared, dispatchSettled, attempts, rejected,
                             commitWithOther, hturn, hp, agy>>
W30NextInput == /\ rowCleared /\ ~otherCustody /\ ~dispatchSettled
                /\ dispatchSettled' = TRUE
                /\ Fixed
                /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, otherCustody, lp, op,
                                rowCleared, attempts, restarts, recovered, rejected,
                                commitWithOther, hturn, hp, agy>>

\* The dispatch finalizer; stage 1 waits for evidence.
WatcherDispatch ==
    /\ Booted /\ turn \in {"held", "done"} /\ ~dispatchSettled
    /\ (Fix = "main" \/ Mut = "watcherNoGuard" \/ Evidence)
    /\ dispatchSettled' = TRUE
    /\ Fixed
    /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, otherCustody, lp, op, rowCleared,
                    attempts, restarts, recovered, rejected, commitWithOther, hturn, hp>>

Commit(start) ==
    /\ adopt' = "Committed" /\ store' = "init" /\ oStart' = start
    /\ commitWithOther' = (commitWithOther \/ otherCustody)
    /\ Fixed
    /\ UNCHANGED <<turn, waitMark, otherCustody, lp, op, rowCleared, dispatchSettled,
                    attempts, restarts, recovered, rejected, hturn, hp>>

\* A fresh source or rollout is taken before it has output (late_adopt.rs activate, late_adopt/codex.rs attempt and commit).
FreshAdopt == /\ Booted /\ adopt \in {"Deferred", "Pending"} /\ bound = "fresh" /\ ~Blocked
              /\ Commit("F")
\* Warm takeover from the Legacy delivery frontier (stage 1 P3a and P3b).
WarmAdoptF == /\ Fix = "stage1" /\ adopt = "Deferred" /\ bound # "fresh" /\ ~Blocked
              /\ Commit("F")
\* Stale handoff at the end of file (deferred.rs:26-29); not guaranteed to happen.
EofHandoff == /\ Fix # "stage1" /\ adopt = "Deferred" /\ bound = "withOutput" /\ ~Blocked
              /\ Commit(IF turn = "none" THEN "F" ELSE "EOF")

\* The writer refuses adoption (host.rs:659-678, first_init.rs:79-80, activation.rs:223-225).
Reject == /\ Booted /\ adopt \in {"Deferred", "Pending"}
          /\ adopt' = IF Fix = "main" THEN "Released"
                      ELSE IF Mut = "unadoptedOwned" THEN "Held" ELSE "Refused"
          /\ rejected' = TRUE
          /\ Fixed
          /\ UNCHANGED <<store, oStart, turn, waitMark, otherCustody, lp, op, rowCleared,
                          dispatchSettled, attempts, restarts, recovered, commitWithOther,
                          hturn, hp>>

\* The O writer posts the turn from the transcript when its range is O's.
OPost == /\ adopt = "Committed" /\ oStart = "F" /\ lp = 0 /\ op = 0
         /\ turn \in {"running", "held", "done"}
         /\ op' = 1
         /\ Fixed
         /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, otherCustody, lp, rowCleared,
                         dispatchSettled, attempts, restarts, recovered, rejected,
                         commitWithOther, hturn, hp>>

\* Another turn's row, pending start or open intake ends.
OtherTurnEnds == /\ otherCustody /\ otherCustody' = FALSE
                 /\ Fixed
                 /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, lp, op, rowCleared,
                                 dispatchSettled, attempts, restarts, recovered, rejected,
                                 commitWithOther, hturn, hp>>

\* A process restart seeds adoption from the store (channel_policy.rs:285-351).
\* A running or held turn waits for the boot recovery.
Restart == /\ Booted /\ restarts < 3 /\ turn \in {"running", "held"}
           /\ restarts' = restarts + 1 /\ recovered' = FALSE
           /\ adopt' = Seed(store)
           /\ rejected' = (rejected \/ Seed(store) = "Refused")
           /\ Fixed
           /\ UNCHANGED <<store, oStart, turn, waitMark, otherCustody, lp, op, rowCleared,
                           dispatchSettled, attempts, commitWithOther, hturn, hp>>

\* A headless or routine turn on the non-TUI channel (headless_delivery.rs:588-608).
HeadlessInput == /\ Booted /\ hturn = "none" /\ hturn' = "running"
                 /\ Fixed
                 /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, otherCustody, lp, op,
                                 rowCleared, dispatchSettled, attempts, restarts, recovered,
                                 rejected, commitWithOther, hp>>
HeadlessTerminal == /\ hturn = "running"
                    /\ IF Mut = "headlessCut"
                       THEN hturn' = "held" /\ UNCHANGED hp
                       ELSE hturn' = "done" /\ hp' = hp + 1
                    /\ Fixed
                    /\ UNCHANGED <<store, adopt, oStart, turn, waitMark, otherCustody, lp, op,
                                    rowCleared, dispatchSettled, attempts, restarts,
                                    recovered, rejected, commitWithOther>>

Rest == UNCHANGED vars
LegacyNext == Input \/ TerminalBody \/ ReEval \/ RecoveryBody \/ WatcherDispatch \/ FreshAdopt
        \/ WarmAdoptF \/ EofHandoff \/ Reject \/ OPost \/ OtherTurnEnds \/ Restart
        \/ HeadlessInput \/ HeadlessTerminal \/ Rest
Next == LegacyNext /\ UNCHANGED <<lateVars, agy>>

\* Writer, recovery and turn-end actions are fair. Input, Restart, Reject, the stale handoff
\* and the watcher finalizer are environment.
Spec == Init /\ [][Next]_<<vars, agy>>
        /\ WF_vars(TerminalBody) /\ WF_vars(ReEval) /\ WF_vars(RecoveryBody)
        /\ WF_vars(FreshAdopt) /\ WF_vars(WarmAdoptF) /\ WF_vars(OPost)
        /\ WF_vars(OtherTurnEnds) /\ WF_vars(HeadlessTerminal)

W30Next ==
    /\ (RecoveryBody \/ W30Clear \/ W30Notice \/ W30Reboot \/ W30NextInput
        \/ ((OPost \/ OtherTurnEnds \/ Rest) /\ UNCHANGED agy))
    /\ UNCHANGED lateVars
W30Spec == W30Init /\ [][W30Next]_<<vars, agy, lateVars>>
           /\ WF_recovered(RecoveryBody) /\ WF_rowCleared(W30Clear)
           /\ WF_dispatchSettled(W30NextInput)
           /\ WF_op(OPost) /\ WF_otherCustody(OtherTurnEnds)
W30NoticeAtMostOnce == attempts <= 1
W30NextInputRuns == <>dispatchSettled

FooterTuiBody == agy.binding = "tui" /\ agy.provider \in {"claude", "codex"} /\ agy.body

NoLegacyBodyOnTui ==
    /\ lp = 0
    /\ (Fix \in {"footerBefore", "footerAfter"} => (FooterTuiBody => agy.patch = "none"))
AnswerAtMostOnce == op + lp <= 1
UnadoptedNotOwned == store = "none" => Answer # "owned"
RowClearedHasEvidence == rowCleared => Evidence \/ (Fix = "w30After" /\ recovered)
NoEarlyDispatch == dispatchSettled => Evidence
HeldBodyNotSkipped == (turn = "held" /\ adopt = "Committed") => oStart = "F"
OtherCustodyBlocks == ~commitWithOther
HeadlessKept == hturn # "held" /\ (hturn = "done" => hp = 1)

\* W11 projection of TerminalBody for a current-identity cancellation. Host stop and anchor
\* cleanup precede the execution receipt; the already-durable queued input is separate.
W11Init == /\ Init /\ site = "home" /\ root /\ exec = "none" /\ bound = "fresh"
           /\ sel \in {"default", "listExcl"} /\ store \in {"none", "init"} /\ ~otherCustody

\* In this projection waitMark is durable queue custody, and attempts counts successor starts.
W11Unchanged == UNCHANGED <<sel, site, root, exec, bound, store, adopt, oStart,
                           otherCustody, op, rejected, commitWithOther, hturn, hp>>
W11Queue == /\ turn = "running" /\ ~waitMark /\ waitMark' = TRUE
            /\ W11Unchanged
            /\ UNCHANGED <<turn, lp, rowCleared, dispatchSettled, attempts, restarts, recovered>>
W11Stop == /\ turn = "running" /\ waitMark /\ turn' = "stopped"
           /\ W11Unchanged
           /\ UNCHANGED <<waitMark, lp, rowCleared, dispatchSettled, attempts, restarts, recovered>>
W11Body(replay) ==
    /\ turn = "stopped" /\ turn' = "anchorSettled"
    /\ lp' = LegacyBodyCount(IF replay THEN Answer ELSE "retired")
    /\ recovered' = (lp' > lp)
    /\ W11Unchanged /\ UNCHANGED <<waitMark, rowCleared, dispatchSettled, attempts, restarts>>
W11Receipt == /\ turn = "anchorSettled" /\ turn' = "done"
              /\ dispatchSettled' = TRUE /\ rowCleared' = TRUE
              /\ W11Unchanged /\ UNCHANGED <<waitMark, lp, attempts, restarts, recovered>>
W11Restart == /\ turn \in {"running", "stopped", "anchorSettled", "done"}
              /\ waitMark /\ restarts = 0 /\ restarts' = 1
              /\ W11Unchanged
              /\ UNCHANGED <<turn, waitMark, lp, rowCleared, dispatchSettled, attempts, recovered>>
W11Wake == /\ turn = "done" /\ waitMark /\ turn' = "next"
           /\ waitMark' = FALSE /\ attempts' = 1
           /\ W11Unchanged /\ UNCHANGED <<lp, rowCleared, dispatchSettled, restarts, recovered>>
W11Next(replay) ==
    /\ (Input \/ W11Queue \/ W11Stop \/ W11Body(replay) \/ W11Receipt \/ W11Restart
        \/ W11Wake \/ HeadlessInput \/ HeadlessTerminal \/ Rest)
    /\ UNCHANGED <<lateVars, agy>>
W11BeforeNext == W11Next(TRUE)
W11AfterNext == W11Next(FALSE)
W11Fair == WF_vars(W11Stop) /\ WF_vars(W11Receipt) /\ WF_vars(W11Wake)
           /\ WF_vars(HeadlessTerminal)
W11BeforeSpec == W11Init /\ [][W11BeforeNext]_<<vars, lateVars, agy>>
                 /\ W11Fair /\ WF_vars(W11Body(TRUE))
W11AfterSpec == W11Init /\ [][W11AfterNext]_<<vars, lateVars, agy>>
                /\ W11Fair /\ WF_vars(W11Body(FALSE))
W11DeliveryEvidence == recovered => lp = 1
W11Custody == (turn \in {"stopped", "anchorSettled", "done"} => waitMark)
              /\ (attempts = 1 => turn = "next" /\ ~waitMark /\ rowCleared /\ dispatchSettled)
W11NextInput == waitMark ~> (attempts = 1)
W11CancelSettles == (turn = "stopped") ~> (rowCleared /\ dispatchSettled)

HeldTurnAnswered == [](turn = "held" /\ Adoptable => <>(op = 1 \/ rejected))
AdoptionSettles == [](adopt = "Deferred" /\ Adoptable /\ turn # "none"
                      => <>(adopt = "Committed" \/ rejected))
RowEventuallySettled == [](op = 1 => <>rowCleared)

\* W01g projection. The confirmed TUI runtime is fixed; the fresh writer can still
\* be waiting at the Legacy frontier. W01g before the cut can release it and post.
\* After the cut the watcher can only promote a card or observe an existing send.
\* The other terminal observer can still expose held custody to the writer.
W01gInit == Init /\ Adoptable /\ root /\ exec = "none"
                 /\ store = "none" /\ bound = "fresh" /\ ~otherCustody
W01gPost == /\ Fix = "main" /\ Answer = "legacy" /\ TerminalBody
W01gHold == /\ Answer = "held" /\ TerminalBody
W01gObserve == /\ op = 1 /\ Answer = "owned" /\ TerminalBody
W01gNext == /\ (Input \/ W01gPost \/ W01gHold \/ W01gObserve \/ FreshAdopt \/ OPost \/ ReEval
                \/ WatcherDispatch \/ HeadlessInput \/ HeadlessTerminal)
            /\ UNCHANGED <<lateVars, agy>>
W01gSpec == W01gInit /\ [][W01gNext]_<<vars, lateVars, agy>>
             /\ WF_vars(W01gHold) /\ WF_vars(FreshAdopt) /\ WF_vars(OPost)
             /\ WF_vars(W01gObserve) /\ WF_vars(ReEval) /\ WF_vars(HeadlessTerminal)

\* D04: the long, full-body watcher fallback after a missing sink acknowledgement.
\* The old controller and direct sends have the same delivery effect here.
WatcherLongCapture ==
    /\ turn = "running" /\ turn' = "held"
    /\ UNCHANGED <<sel, site, root, exec, bound, store, adopt, oStart, waitMark,
                   otherCustody, lp, op, rowCleared, dispatchSettled, attempts,
                   restarts, recovered, rejected, commitWithOther, hturn, hp>>

WatcherLongBodyBefore ==
    /\ Mut = "watcherLongBefore" /\ turn = "held" /\ Answer = "legacy" /\ ~Evidence
    /\ Judge("held")
    /\ Fixed
    /\ UNCHANGED <<store, oStart, otherCustody, op, dispatchSettled, attempts,
                   restarts, recovered, rejected, commitWithOther, hturn, hp>>

WatcherLongProvedEnd ==
    /\ turn = "held" /\ op = 1
    /\ rowCleared' = TRUE /\ turn' = "done"
    /\ UNCHANGED <<sel, site, root, exec, bound, store, adopt, oStart, waitMark,
                   otherCustody, lp, op, dispatchSettled, attempts, restarts,
                   recovered, rejected, commitWithOther, hturn, hp>>

\* With the cut in effect, an unproved fallback stutters. The existing O path can settle.
WatcherLongNext ==
    /\ (Input \/ WatcherLongCapture \/ WatcherLongBodyBefore \/ OPost \/ WatcherLongProvedEnd \/ Rest)
    /\ UNCHANGED <<lateVars, agy>>
WatcherLongSpec == Init /\ [][WatcherLongNext]_<<vars, lateVars, agy>>

\* Cold-launch domain: codex-late-launch.report.md entry census. Native records and Discord
\* sends are distinct. lateBuffered changes prefix acceptance, not the argv/input protocol.
LegacyIdleExceptRow ==
    /\ sel = 0 /\ site = 0 /\ root = 0 /\ exec = 0 /\ bound = 0
    /\ store = 0 /\ adopt = 0 /\ oStart = 0 /\ turn = 0 /\ waitMark = 0
    /\ otherCustody = 0 /\ lp = 0 /\ op = 0
    /\ dispatchSettled = 0 /\ attempts = 0 /\ restarts = 0 /\ recovered = 0
    /\ rejected = 0 /\ commitWithOther = 0 /\ hturn = 0 /\ hp = 0
LegacyIdle == LegacyIdleExceptRow /\ rowCleared = 0
LateInit == /\ LegacyIdle /\ agy = 0
            /\ lateModal \in BOOLEAN
            /\ lateBound = FALSE /\ lateOutput = FALSE /\ lateBoundFirst = FALSE
            /\ lateJudge = "waiting" /\ lateCommits = 0 /\ lateSkips = 0
            /\ lateEnd = "waiting" /\ lateCheckedOutput = FALSE
            /\ lateKind \in {"clean", "announced", "identified", "unidentified",
                              "turnEnd", "secondInput", "otherTurn"}
            /\ lateLife = "live" /\ lateSends = 0
            /\ lateBadCommit = FALSE /\ lateRestored = FALSE
            /\ lateRevision = 0 /\ lateCheckedRevision = 0
            /\ claudeRoot = 0

LateValid == ~lateOutput \/ lateKind \in {"announced", "identified", "turnEnd"}
LateAccept == IF Fix = "lateBuffered"
              THEN LateValid \/ Mut = "identity"
              ELSE ~lateOutput
LateCurrent == lateLife = "live" \/ Mut = "incarnation"
LateQuiet == lateSends = 0 \/ Mut = "unfenced"
LateRecheck == ~(Mut = "recheck" \/ (Mut = "bufferedRecheck" /\ lateCheckedOutput))

LateBind == /\ UNCHANGED vars /\ ~lateModal /\ ~lateBound
            /\ (Fix # "lateBefore" \/ lateOutput)
            /\ lateBound' = TRUE /\ lateBoundFirst' = ~lateOutput
            /\ UNCHANGED <<lateModal, lateOutput, lateJudge, lateCommits, lateSkips,
                            lateEnd, lateKind, lateCheckedOutput, lateLife, lateSends,
                            lateBadCommit, lateRestored, lateRevision, lateCheckedRevision>>

LateNativeOutput ==
    /\ UNCHANGED vars /\ ~lateModal /\ ~lateOutput /\ lateKind # "clean"
    /\ (Fix \in {"lateBefore", "lateBuffered"} \/ lateBound)
    /\ (Fix # "lateFenced" \/ Mut = "unfenced" \/ lateJudge = "committed")
    /\ lateOutput' = TRUE
    /\ lateRevision' = 1
    /\ UNCHANGED <<lateModal, lateBound, lateBoundFirst, lateJudge, lateCommits,
                    lateSkips, lateEnd, lateKind, lateCheckedOutput, lateLife,
                    lateSends, lateBadCommit, lateRestored, lateCheckedRevision>>

\* A checked buffered prefix can grow once more, either safely or with an invalid record.
LateAppend ==
    /\ UNCHANGED vars /\ Fix = "lateBuffered" /\ lateJudge = "checked"
    /\ lateOutput /\ LateValid /\ lateRevision = 1
    /\ lateRevision' = 2
    /\ lateKind' \in {"announced", "identified", "turnEnd", "unidentified",
                      "secondInput", "otherTurn", "rewritten"}
    /\ UNCHANGED <<lateModal, lateBound, lateOutput, lateBoundFirst, lateJudge,
                    lateCommits, lateSkips, lateEnd, lateCheckedOutput, lateLife,
                    lateSends, lateBadCommit, lateRestored, lateCheckedRevision>>

\* Separate initial judge and final judgment: output can arrive during intake_fence.await.
LateJudge == /\ UNCHANGED vars /\ lateBound /\ lateJudge = "waiting" /\ LateCurrent
             /\ lateJudge' = IF LateAccept THEN "checked" ELSE "skipped"
             /\ lateCheckedOutput' = lateOutput
             /\ lateCheckedRevision' = lateRevision
             /\ lateSkips' = IF LateAccept THEN 0 ELSE 1
             /\ UNCHANGED <<lateModal, lateBound, lateOutput, lateBoundFirst,
                             lateCommits, lateEnd, lateKind, lateLife, lateSends,
                             lateBadCommit, lateRestored, lateRevision>>

LateCommit ==
    /\ UNCHANGED vars /\ lateJudge = "checked" /\ LateCurrent
    /\ IF (~LateAccept /\ LateRecheck) \/ ~LateQuiet
       THEN /\ lateJudge' = "skipped" /\ lateSkips' = 1
            /\ UNCHANGED <<lateCommits, lateBadCommit>>
       ELSE IF lateCheckedRevision # lateRevision /\ LateRecheck
            THEN /\ lateJudge' = "waiting"
                 /\ UNCHANGED <<lateSkips, lateCommits, lateBadCommit>>
            ELSE /\ lateJudge' = "committed" /\ lateCommits' = lateCommits + 1
                 /\ lateBadCommit' = (~LateValid \/ lateSends # 0 \/ lateLife # "live"
                                      \/ lateRevision # lateCheckedRevision)
                 /\ UNCHANGED lateSkips
    /\ UNCHANGED <<lateModal, lateBound, lateOutput, lateBoundFirst, lateEnd,
                    lateKind, lateCheckedOutput, lateLife, lateSends, lateRestored,
                    lateRevision, lateCheckedRevision>>

\* Lifecycle invalidation is environment, including before/inside/after the commit fence.
\* A restarted process restores a durable init; it must not recommit an unproved old attempt.
LateInvalidate ==
    /\ UNCHANGED vars /\ Fix = "lateBuffered" /\ lateLife = "live" /\ ~lateModal
    /\ lateLife' \in {"restarted", "cancelled", "terminated", "cleared", "stopped",
                      "rebound", "evicted"}
    /\ UNCHANGED <<lateModal, lateBound, lateOutput, lateBoundFirst, lateJudge,
                    lateCommits, lateSkips, lateEnd, lateKind, lateCheckedOutput,
                    lateSends, lateBadCommit, lateRestored, lateRevision, lateCheckedRevision>>
LateRestore ==
    /\ UNCHANGED vars /\ lateLife = "restarted" /\ ~lateRestored
    /\ lateRestored' = TRUE
    /\ lateCommits' = IF Mut = "restore" /\ lateCommits = 1 THEN 2 ELSE lateCommits
    /\ UNCHANGED <<lateModal, lateBound, lateOutput, lateBoundFirst, lateJudge,
                    lateSkips, lateEnd, lateKind, lateCheckedOutput, lateLife,
                    lateSends, lateBadCommit, lateRevision, lateCheckedRevision>>

LateConflictingSend ==
    /\ UNCHANGED vars /\ Fix = "lateBuffered" /\ ~lateModal /\ lateSends = 0
    /\ lateJudge # "committed"
    /\ Mut \in {"admissionHold", "unfenced"}
    /\ lateSends' = 1
    /\ UNCHANGED <<lateModal, lateBound, lateOutput, lateBoundFirst, lateJudge,
                    lateCommits, lateSkips, lateEnd, lateKind, lateCheckedOutput,
                    lateLife, lateBadCommit, lateRestored, lateRevision, lateCheckedRevision>>

LateStartupEnd ==
    /\ UNCHANGED vars /\ lateModal /\ lateEnd = "waiting"
    /\ lateEnd' = IF Fix = "lateBefore" \/ Mut = "timeout"
                   THEN "timeout" ELSE "reasonedFailure"
    /\ UNCHANGED <<lateModal, lateBound, lateOutput, lateBoundFirst,
                    lateJudge, lateCommits, lateSkips, lateKind, lateCheckedOutput,
                    lateLife, lateSends, lateBadCommit, lateRestored,
                    lateRevision, lateCheckedRevision>>

LateNext ==
    /\ UNCHANGED agy
    /\ UNCHANGED claudeRoot
    /\ (LateBind \/ LateNativeOutput \/ LateAppend \/ LateJudge \/ LateCommit
        \/ LateStartupEnd \/ LateInvalidate \/ LateRestore \/ LateConflictingSend)
LateSpec == LateInit /\ [][LateNext]_<<lateVars, agy>>
            /\ WF_lateVars(LateBind /\ UNCHANGED claudeRoot)
            /\ WF_lateVars(LateNativeOutput /\ UNCHANGED claudeRoot)
            /\ WF_lateVars(LateJudge /\ UNCHANGED claudeRoot)
            /\ WF_lateVars(LateCommit /\ UNCHANGED claudeRoot)
            /\ WF_lateVars(LateStartupEnd /\ UNCHANGED claudeRoot)
            /\ WF_lateVars(LateRestore /\ UNCHANGED claudeRoot)

LateBindingPrecedesOutput == lateOutput => lateBound
LateCommitAtMostOnce == lateCommits <= 1
LateBoundBeforeNeverSkipped == lateBoundFirst => lateSkips = 0
LateBoundBeforeCommits == [](lateBoundFirst => <>(lateCommits = 1))
LateModalExplained == [](lateModal => <>(lateEnd = "reasonedFailure"))
LateNoUnsafeCommit == ~lateBadCommit
LateEligibleCommits == []((lateBound /\ LateValid /\ lateLife = "live" /\ lateSends = 0)
                          => <>(lateCommits = 1 \/ ~LateValid \/ lateLife # "live"))
LateRestartRestores == [](lateLife = "restarted" => <>lateRestored)
ClaudeRootInit ==
    /\ LegacyIdle /\ agy = 0 /\ QuietLateFields
    /\ \E existing, hosted, busy, owned, history \in BOOLEAN :
         claudeRoot = [init |-> existing, ready |-> FALSE, hosted |-> hosted,
                       busy |-> busy, owned |-> owned, fenced |-> FALSE,
                       history |-> history, pinned |-> existing /\ history,
                       writes |-> IF existing THEN 1 ELSE 0, lost |-> FALSE,
                       restarted |-> FALSE, launched |-> FALSE, posts |-> 0]
ClaudeAcquire ==
    /\ ~claudeRoot.owned
    /\ claudeRoot' = [claudeRoot EXCEPT !.owned = TRUE]
ClaudeSettle ==
    /\ claudeRoot.busy
    /\ claudeRoot' = [claudeRoot EXCEPT !.busy = FALSE]
ClaudeFence ==
    /\ claudeRoot.owned /\ ~claudeRoot.busy /\ ~claudeRoot.init /\ ~claudeRoot.fenced
    /\ (Fix # "claudeFirstBefore" \/ claudeRoot.launched \/ claudeRoot.history)
    /\ claudeRoot' = [claudeRoot EXCEPT !.fenced = TRUE]
ClaudeLose ==
    /\ claudeRoot.owned /\ ~claudeRoot.lost
    /\ claudeRoot' = [claudeRoot EXCEPT !.owned = FALSE, !.lost = TRUE,
                        !.fenced = FALSE, !.ready = FALSE]
ClaudeInitWrite ==
    /\ claudeRoot.fenced
    /\ claudeRoot' = [claudeRoot EXCEPT !.init = TRUE, !.writes = @ + 1,
                        !.pinned = claudeRoot.history, !.fenced = FALSE]
ClaudeRecover ==
    /\ claudeRoot.owned /\ claudeRoot.init /\ ~claudeRoot.ready
    /\ claudeRoot' = [claudeRoot EXCEPT !.ready = TRUE]
ClaudeRestart ==
    /\ ~claudeRoot.restarted
    /\ claudeRoot' = [claudeRoot EXCEPT !.restarted = TRUE, !.ready = FALSE,
                        !.owned = FALSE, !.fenced = FALSE]
ClaudeLaunch ==
    /\ claudeRoot.hosted /\ claudeRoot.ready /\ ~claudeRoot.launched
    /\ claudeRoot' = [claudeRoot EXCEPT !.launched = TRUE]
ClaudePost ==
    /\ claudeRoot.ready /\ claudeRoot.launched /\ claudeRoot.posts = 0
    /\ claudeRoot' = [claudeRoot EXCEPT !.posts = @ + 1]
ClaudeProgress ==
    ClaudeAcquire \/ ClaudeSettle \/ ClaudeFence \/ ClaudeInitWrite \/ ClaudeRecover
    \/ ClaudeLaunch \/ ClaudePost
ClaudeRootSpec ==
    /\ ClaudeRootInit
    /\ [][(ClaudeProgress \/ ClaudeLose \/ ClaudeRestart) /\ UNCHANGED <<vars, agy, lateFields>>]_lateVars
    /\ WF_claudeRoot(ClaudeProgress)
ClaudeOwnership ==
    /\ (claudeRoot.fenced => claudeRoot.owned /\ ~claudeRoot.busy /\ ~claudeRoot.init)
    /\ (claudeRoot.ready => claudeRoot.owned /\ claudeRoot.init)
    /\ (claudeRoot.launched => claudeRoot.hosted /\ claudeRoot.init)
ClaudeFirstInit ==
    /\ claudeRoot.writes = (IF claudeRoot.init THEN 1 ELSE 0)
    /\ claudeRoot.pinned = (claudeRoot.history /\ claudeRoot.init)
    /\ claudeRoot.posts <= 1
    /\ (claudeRoot.posts > 0 => claudeRoot.launched)
ClaudeRootReady == []<>claudeRoot.ready
ClaudeFirstDelivered == claudeRoot.hosted => <>(claudeRoot.posts = 1)

\* Antigravity has a durable logical owner before a one-shot child can run.
\* One unit has one or three ordered pieces; counts stand for remote effects,
\* not POST attempts. Store/authority interruptions preserve durable debt.
AgyPagedHistory == Fix \in {"history", "historyLong"}
AgyPages == IF Fix \in {"short", "history"} THEN 1 ELSE IF Fix = "historyLong" THEN 2 ELSE 3
AgyCasePiece == AgyPages - 1
AgyTurnLimit == IF Fix = "two" THEN 2 ELSE 1
AgyZero == [i \in 1..AgyPages |-> 0]
AgyConfirmationStart == [batch |-> 0, matches |-> 0, verdict |-> "pending", lower |-> "unset"]
AgyHistoryCases == {"early", "late", "sameMs", "missing", "duplicate", "failed"}
AgyReceiptCases == {"early", "late", "sameMs"}
AgyNoPostOwner == [i \in 1..AgyPages |-> "none"]
AgyHttpOn == Fix = "httpOn"
AgyHttpFixture == Fix \in {"httpOn", "httpOff"}
AgyHttpOrigin == agy.ingress = "authenticatedHttp"
AgyHttpCustody == AgyHttpOn /\ AgyHttpOrigin /\ agy.http.valid /\ agy.http.writer
AgyOPath == agy.ingress = "discordForeground" \/ AgyHttpCustody
AgyHistoryFloor == Fix = "historyFloor" \/ AgyPagedHistory
AgyUnconfirmed == {"overflow", "unreadable", "missing", "conflict", "mismatch"}
AgyTurn(id, phase) ==
    [id |-> id, phase |-> phase, oldDebt |-> phase = "waiting" /\ Fix # "short",
     ingress |-> "discordForeground", accepted |-> FALSE,
     deltas |-> 0, terminal |-> "none", spool |-> FALSE,
     prepared |-> FALSE, discarded |-> FALSE, unresolved |-> FALSE,
     remote |-> AgyZero, postedBy |-> AgyNoPostOwner,
     offset |-> 0, frontier |-> 0, ends |-> 0, effects |-> 0, answers |-> 0,
     applied |-> 0, releases |-> 0, claims |-> 0, kicked |-> FALSE, receiptRejected |-> FALSE,
     authority |-> TRUE, dbOwner |-> "original", interrupted |-> FALSE, reconcile |-> FALSE,
     history |-> [source |-> "legacy", floor |-> "unset", bot |-> 0,
                  verdict |-> "unread", posts |-> 0, postsAtRestore |-> 0, receipt |-> "none",
                  uniques |-> 0],
     confirmation |-> AgyConfirmationStart, historyCase |-> "late",
     rejected |-> FALSE, retried |-> FALSE,
     legacy |-> 0, alarm |-> FALSE, stale |-> FALSE,
     http |-> [valid |-> FALSE, key |-> 0, busy |-> FALSE, writer |-> FALSE,
               disposition |-> "pending", restarted |-> FALSE,
               replayed |-> FALSE, turns |-> 0]]
AgyInit == /\ LegacyIdle /\ QuietLate
           /\ IF AgyHttpFixture
              THEN \E key \in 1..2, valid \in BOOLEAN, busy \in BOOLEAN, writer \in BOOLEAN :
                  agy = [AgyTurn(1, "ready") EXCEPT !.ingress = "authenticatedHttp",
                           !.http.key = key, !.http.valid = valid, !.http.busy = busy,
                           !.http.writer = writer]
              ELSE IF Fix = "headless"
              THEN \E ingress \in {"routine", "authenticatedHttp"} :
                  agy = [AgyTurn(1, "ready") EXCEPT !.ingress = ingress]
              ELSE IF AgyPagedHistory
              THEN \E evidence \in AgyHistoryCases :
                  agy = [AgyTurn(1, "waiting") EXCEPT !.history.source = "busy",
                                                     !.historyCase = evidence]
              ELSE IF AgyHistoryFloor
              THEN \E source \in {"busy", "empty", "unreadable"} :
                  agy = [AgyTurn(1, "waiting") EXCEPT !.history.source = source]
              ELSE agy = AgyTurn(1, "waiting")

AgyLegacyReceipt ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "waiting" /\ agy.oldDebt
    /\ agy' = [agy EXCEPT !.oldDebt = FALSE]
AgyAdopt ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "waiting" /\ (~agy.oldDebt \/ Mut = "borrow")
    /\ agy' = [agy EXCEPT !.phase = "ready"]
AgyReserve ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "ready"
    /\ agy.ingress = "discordForeground"
       \/ (AgyHttpCustody /\ agy.http.disposition \in {"claimed", "queued"}
            /\ (~agy.http.busy \/ agy.http.disposition = "queued"))
    /\ agy' = [agy EXCEPT !.phase = "reserved", !.accepted = TRUE, !.spool = TRUE]
AgySpawn ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "reserved"
    /\ agy' = [agy EXCEPT !.phase = "running",
                  !.http.turns = IF AgyHttpCustody THEN @ + 1 ELSE @]
AgyHttpClaim ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "ready" /\ AgyHttpCustody /\ agy.http.disposition = "pending"
    /\ agy' = [agy EXCEPT !.http.disposition = "claimed"]
AgyHttpQueue ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "ready" /\ AgyHttpCustody /\ agy.http.disposition = "claimed"
    /\ agy.http.busy
    /\ agy' = [agy EXCEPT !.http.disposition = "queued"]
AgyHttpRestart ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "ready" /\ AgyHttpCustody /\ ~agy.http.restarted
    /\ agy.http.disposition \in {"claimed", "queued"}
    /\ agy' = [agy EXCEPT !.http.restarted = TRUE,
         !.http.disposition = IF @ = "claimed" THEN "held" ELSE @,
         !.phase = IF agy.http.disposition = "claimed" THEN "held" ELSE @]
AgyHttpReplay ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgyHttpCustody /\ agy.http.disposition # "pending" /\ ~agy.http.replayed
    /\ (Mut # "httpDuplicate" \/ agy.http.turns = 1)
    /\ agy' = [agy EXCEPT !.http.replayed = TRUE,
         !.http.turns = IF Mut = "httpDuplicate" THEN @ + 1 ELSE @]
AgyHttpRefuse ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "ready" /\ AgyHttpOn /\ AgyHttpOrigin
    /\ ~agy.http.valid \/ ~agy.http.writer
    /\ Mut # "httpDrop" \/ agy.http.valid
    /\ agy' = [agy EXCEPT !.phase = "refused", !.http.disposition = "refused"]
AgyAppendDelta ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "running" /\ agy.deltas < AgyPages - 1
    /\ agy' = [agy EXCEPT !.deltas = @ + 1]
AgyObserveSuccess ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "running" /\ agy.deltas = AgyPages - 1 /\ Fix # "failed"
    /\ agy' = [agy EXCEPT !.phase = "childSucceeded"]
AgyAppendDone ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "childSucceeded" /\ agy.authority /\ Mut # "missingDone"
    /\ agy' = [agy EXCEPT !.phase = "sealed", !.terminal = "done"]
AgyObserveFailure ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase \in {"reserved", "running"}
    /\ agy' = [agy EXCEPT !.phase = IF agy.phase = "reserved" THEN "spawnFailed" ELSE "childLost"]
AgyChildFailed ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.authority
    /\ \/ agy.phase = "spawnFailed" /\ Mut # "missingSpawnFailure"
       \/ agy.phase = "childLost" /\ Mut # "missingLostChild"
    /\ agy' = [agy EXCEPT !.phase = "sealed", !.terminal = "failed"]
AgyDiscard ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ Fix = "clear" /\ agy.authority /\ ~agy.discarded
    /\ agy.phase \in {"reserved", "running", "childSucceeded", "sealed", "delivery"}
    /\ agy' = IF Mut = "missingDisposition"
              THEN [agy EXCEPT !.phase = "dropped"]
              ELSE [agy EXCEPT !.phase = "delivery", !.discarded = TRUE,
                               !.unresolved = agy.prepared, !.prepared = FALSE]
AgyReadSeal ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "sealed" /\ agy.spool /\ agy.authority
    /\ agy' = [agy EXCEPT !.phase = "delivery"]
AgyPrepare ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "delivery" /\ agy.terminal = "done" /\ agy.authority /\ ~agy.discarded
    /\ ~agy.prepared /\ agy.offset < AgyPages
    /\ agy' = [agy EXCEPT !.prepared = TRUE]
AgyHandOff ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgyHistoryFloor /\ agy.phase = "delivery" /\ agy.prepared /\ agy.authority /\ agy.offset = 0
    /\ agy.history.floor = "unset" /\ agy.history.source # "unreadable"
    /\ agy' = [agy EXCEPT
        !.history.floor = IF agy.history.source = "empty" THEN "empty" ELSE "latest",
        !.history.bot = 1]
AgyDbOwnerCurrent == agy.dbOwner = "original"
AgyPost ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "delivery" /\ agy.prepared /\ agy.authority /\ agy.offset < AgyPages
    /\ ~agy.reconcile
    /\ AgyDbOwnerCurrent
    /\ agy.remote[agy.offset + 1] = 0
    /\ (AgyHistoryFloor /\ agy.offset = 0) =>
        (agy.history.floor # "unset" \/ Mut = "postWithoutHistory")
    /\ agy' = [agy EXCEPT !.remote[agy.offset + 1] = 1,
        !.postedBy[agy.offset + 1] = agy.dbOwner,
        !.history.posts = IF agy.offset = 0 THEN @ + 1 ELSE @]
AgyReplaceDbOwner ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ Fix = "dbOwner" /\ AgyDbOwnerCurrent
    /\ agy.phase = "delivery" /\ agy.prepared
    /\ agy' = [agy EXCEPT !.dbOwner = "successor"]
AgyPostedPiece ==
    /\ agy.phase = "delivery" /\ agy.prepared /\ agy.authority /\ agy.offset < AgyPages
    /\ agy.remote[agy.offset + 1] > 0
AgyUnknownResponse ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgyPagedHistory /\ AgyPostedPiece /\ ~agy.reconcile
    /\ agy' = [agy EXCEPT !.reconcile = TRUE]
AgySearching == AgyPagedHistory /\ AgyPostedPiece /\ agy.reconcile
                /\ agy.confirmation.verdict = "pending"
\* Two steps abstract the pages examined by a single confirmation call.
\* The second step reaches the saved lower bound or observes a read failure.
AgyPieceCase == IF agy.offset = AgyCasePiece THEN agy.historyCase ELSE "late"
AgyLower ==
    IF agy.offset = 0
    THEN IF Mut = "strictFloor" THEN "afterFloor" ELSE "floorMillisecond"
    ELSE IF Mut = "strictReceipt" THEN "afterReceipt" ELSE "receiptMillisecond"
AgyHistoryPage ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgySearching /\ agy.confirmation.batch = 0
    /\ agy' = [agy EXCEPT !.confirmation.batch = 1,
                           !.confirmation.lower = AgyLower,
                           !.confirmation.matches = IF AgyPieceCase \in {"early", "duplicate", "failed"}
                                                     THEN 1 ELSE 0]
AgyHistoryBoundary ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgySearching /\ agy.confirmation.batch = 1 /\ AgyPieceCase # "failed"
    /\ LET sameMs == AgyPieceCase = "sameMs" /\
                     agy.confirmation.lower \in {"floorMillisecond", "receiptMillisecond"}
           matches == agy.confirmation.matches +
                      IF AgyPieceCase \in {"late", "duplicate"} \/ sameMs THEN 1 ELSE 0
       IN agy' = [agy EXCEPT !.confirmation.batch = 2, !.confirmation.matches = matches,
                              !.confirmation.verdict = IF matches = 1 THEN "unique" ELSE "held"]
AgyHistoryReadFailed ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgySearching /\ agy.confirmation.batch = 1 /\ AgyPieceCase = "failed"
    /\ agy' = [agy EXCEPT !.confirmation.verdict = "held"]
AgySavedHistory == agy.history.floor \in {"latest", "empty"} /\ agy.history.bot = 1
AgyCanReceipt ==
    /\ AgyPostedPiece
    /\ IF AgyPagedHistory
       THEN AgySavedHistory /\ agy.confirmation.verdict = "unique"
       ELSE ~AgyHistoryFloor \/ ~agy.reconcile \/ agy.offset # 0 \/
            (AgySavedHistory /\ agy.history.verdict = "exact")
AgyReceipt ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgyCanReceipt
    /\ agy' = [agy EXCEPT !.prepared = FALSE, !.reconcile = FALSE, !.offset = @ + 1,
                           !.frontier = IF agy.offset < @ THEN @ ELSE agy.offset + 1,
                           !.confirmation = IF AgyPagedHistory THEN AgyConfirmationStart ELSE @,
                           !.history.uniques = IF agy.confirmation.verdict = "unique" THEN @ + 1 ELSE @,
                           !.history.receipt = IF AgyPagedHistory /\ agy.offset = AgyCasePiece
                                               THEN agy.historyCase ELSE @]
AgyRejectReceipt ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgyCanReceipt /\ ~agy.receiptRejected
    /\ agy' = [agy EXCEPT !.authority = FALSE, !.reconcile = TRUE, !.receiptRejected = TRUE]
AgyNotifyFailure ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "delivery" /\ agy.authority /\ agy.terminal = "failed" /\ ~agy.alarm
    /\ agy' = [agy EXCEPT !.alarm = TRUE]
AgyCanFinish == agy.phase = "delivery" /\ ~agy.prepared
                /\ (agy.offset = AgyPages \/ agy.alarm \/ agy.discarded)
AgyLoseAuthority ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase \in {"reserved", "running", "childSucceeded", "spawnFailed", "childLost",
                      "sealed", "delivery", "finishing"}
    /\ Mut = "abandon" => agy.terminal = "done"
    /\ agy.authority /\ ~agy.interrupted
    /\ agy' = [agy EXCEPT !.authority = FALSE, !.interrupted = TRUE,
         !.reconcile = agy.prepared /\ (agy.remote[agy.offset + 1] > 0 \/
             (AgyHistoryFloor /\ agy.offset = 0 /\ agy.history.floor # "unset"))]
AgyRestore ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ ~agy.authority /\ Mut # "abandon"
    /\ LET first == ~AgyPagedHistory /\ agy.reconcile /\ agy.offset = 0 /\ agy.history.verdict = "unread"
           verdicts == IF AgyHistoryFloor /\ first
                       THEN IF agy.remote[1] = 0 THEN {"missing"} ELSE AgyUnconfirmed \cup {"exact"}
                       ELSE {"exact"}
       IN \E verdict \in verdicts :
           agy' = [agy EXCEPT !.authority = TRUE,
                               !.confirmation = IF agy.offset = 0 THEN AgyConfirmationStart ELSE @,
                               !.history.verdict = IF first THEN verdict ELSE @,
                               !.history.postsAtRestore = IF first THEN agy.history.posts ELSE @]
AgyRejectFinish ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ (AgyCanFinish \/ agy.phase = "finishing") /\ agy.authority /\ ~agy.rejected
    /\ agy' = [agy EXCEPT !.authority = FALSE, !.rejected = TRUE, !.interrupted = TRUE]
AgyFinish ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ AgyCanFinish /\ agy.authority
    /\ agy' = [agy EXCEPT !.phase = "finishing", !.ends = @ + 1,
                           !.answers = IF agy.terminal = "done" /\ ~agy.discarded THEN @ + 1 ELSE @]
\* Each step represents an idempotent projection with its own durable marker.
AgyApplyEnd ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "finishing" /\ agy.authority /\ agy.effects < 3
    /\ agy.applied = agy.effects
       \/ (Mut = "doubleRelease" /\ agy.effects = 1 /\ agy.rejected /\ agy.releases = 1)
    /\ agy' = [agy EXCEPT !.applied = agy.effects + 1,
                          !.releases = IF agy.effects = 1 THEN @ + 1 ELSE @,
                          !.kicked = @ \/ agy.effects = 2,
                          !.claims = IF agy.effects = 2 /\ agy.id < AgyTurnLimit THEN 1 ELSE @]
AgyAckEnd ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "finishing" /\ agy.authority /\ agy.applied = agy.effects + 1
    /\ agy' = [agy EXCEPT !.effects = @ + 1,
                           !.phase = IF agy.effects = 2 THEN "ended" ELSE @]
AgyArchive ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ (agy.phase = "ended" \/ (Mut = "purge" /\ agy.phase = "sealed"))
    /\ agy.spool /\ ~agy.unresolved
    /\ agy' = [agy EXCEPT !.spool = FALSE]
AgyNextInput ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "ended" /\ agy.claims = 1 /\ agy.id < AgyTurnLimit
    /\ agy' = AgyTurn(agy.id + 1, "ready")
AgyHeadlessAnswer ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.phase = "ready" /\ agy.ingress # "discordForeground"
    /\ ~AgyHttpOn
    /\ agy' = [agy EXCEPT !.phase = "headlessDone", !.legacy = @ + 1]
AgyLegacyRace ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ Mut = "dual" /\ agy.phase = "delivery" /\ agy.terminal = "done" /\ agy.legacy = 0
    /\ agy' = [agy EXCEPT !.legacy = 1]
AgyBlindRepost ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ Mut = "repost" /\ agy.phase = "delivery" /\ agy.prepared
    /\ agy.reconcile /\ agy.authority /\ agy.offset < AgyPages
    /\ agy.remote[agy.offset + 1] = 1
    /\ agy' = [agy EXCEPT !.remote[agy.offset + 1] = 2,
                         !.postedBy[agy.offset + 1] = agy.dbOwner,
                          !.history.posts = IF agy.offset = 0 THEN @ + 1 ELSE @]
AgyRepeatDone ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.terminal = "done" /\ agy.spool /\ ~agy.retried /\ agy.offset >= 2
    /\ agy' = [agy EXCEPT !.retried = TRUE,
                           !.offset = IF Mut = "rewind" THEN 0 ELSE @,
                           !.ends = IF Mut = "doubleEnd" /\ agy.phase = "ended" THEN @ + 1 ELSE @]
AgyStaleChild ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ Mut = "stale" /\ agy.id = 2 /\ agy.phase = "running" /\ ~agy.stale
    /\ agy' = [agy EXCEPT !.stale = TRUE]
AgyPrematurePost ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ Mut = "preview" /\ agy.phase = "running" /\ agy.deltas > 0
    /\ agy.remote[1] = 0
    /\ agy' = [agy EXCEPT !.remote[1] = 1, !.postedBy[1] = agy.dbOwner]
AgyRest == UNCHANGED <<agy, vars, lateVars>>
AgyNext ==
       \/ AgyLegacyReceipt \/ AgyAdopt \/ AgyReserve \/ AgySpawn \/ AgyAppendDelta
       \/ AgyObserveSuccess \/ AgyAppendDone \/ AgyObserveFailure \/ AgyChildFailed \/ AgyDiscard
       \/ AgyReadSeal \/ AgyPrepare \/ AgyHandOff \/ AgyPost \/ AgyReplaceDbOwner \/ AgyReceipt \/ AgyRejectReceipt
       \/ AgyUnknownResponse \/ AgyHistoryPage \/ AgyHistoryBoundary \/ AgyHistoryReadFailed
       \/ AgyNotifyFailure \/ AgyLoseAuthority \/ AgyRestore \/ AgyRejectFinish \/ AgyFinish
       \/ AgyApplyEnd \/ AgyAckEnd
       \/ AgyArchive \/ AgyNextInput \/ AgyHeadlessAnswer \/ AgyLegacyRace \/ AgyBlindRepost
       \/ AgyRepeatDone \/ AgyStaleChild \/ AgyPrematurePost \/ AgyRest
       \/ AgyHttpClaim \/ AgyHttpQueue \/ AgyHttpRestart \/ AgyHttpReplay \/ AgyHttpRefuse
AgySpec == AgyInit /\ [][AgyNext]_agy
    /\ WF_agy(AgyLegacyReceipt) /\ WF_agy(AgyAdopt) /\ WF_agy(AgyReserve) /\ WF_agy(AgySpawn)
    /\ WF_agy(AgyAppendDelta) /\ WF_agy(AgyObserveSuccess \/ AgyObserveFailure)
    /\ WF_agy(AgyAppendDone) /\ WF_agy(AgyReadSeal)
    /\ WF_agy(AgyPrepare) /\ WF_agy(AgyHandOff) /\ WF_agy(AgyPost) /\ WF_agy(AgyReceipt) /\ WF_agy(AgyRestore)
    /\ WF_agy(AgyUnknownResponse) /\ WF_agy(AgyHistoryPage)
    /\ WF_agy(AgyHistoryBoundary \/ AgyHistoryReadFailed)
    /\ WF_agy(AgyFinish) /\ WF_agy(AgyApplyEnd) /\ WF_agy(AgyAckEnd)
    /\ WF_agy(AgyArchive) /\ WF_agy(AgyNextInput)
    /\ WF_agy(AgyChildFailed) /\ WF_agy(AgyNotifyFailure) /\ WF_agy(AgyHeadlessAnswer)
    /\ WF_agy(AgyHttpClaim) /\ WF_agy(AgyHttpQueue) /\ WF_agy(AgyHttpRefuse) /\ WF_agy(AgyHttpReplay)

AgyOnlyDiscordAdmission == (agy.accepted \/ agy.spool) => agy.ingress = "discordForeground"
AgyHttpOnce == agy.http.turns <= 1
AgyHttpNoMissingEffects == (AgyHttpOn /\ ~agy.http.valid) =>
    ~agy.accepted /\ ~agy.spool /\ agy.legacy = 0 /\ agy.http.turns = 0
AgyHttpDisposition ==
    (AgyHttpOn /\ AgyHttpOrigin) ~>
        (IF AgyHttpCustody THEN agy.accepted \/ agy.phase = "held" ELSE agy.phase = "refused")
AgyHttpOffKept == (Fix = "httpOff") => <>(agy.phase = "headlessDone" /\ agy.legacy = 1)
AgyNoDuplicate ==
    AgyOPath => /\ agy.legacy = 0
                /\ \A i \in 1..AgyPages : agy.remote[i] <= 1
AgyHistoryReceiptIsUnique ==
    /\ agy.confirmation.verdict = "unique" => agy.confirmation.batch = 2 /\ agy.confirmation.matches = 1
    /\ agy.history.uniques = agy.offset
    /\ (agy.historyCase \notin AgyReceiptCases) => agy.offset <= AgyCasePiece
    /\ agy.history.receipt \in AgyReceiptCases \cup {"none"}
AgyHistoryAdvances ==
    \A i \in 0..(AgyPages - 1) :
        (agy.remote[i + 1] = 1 /\ agy.offset = i /\ agy.historyCase \in AgyReceiptCases)
        ~> (agy.offset > i)
PostRequiresOwner ==
    \A i \in 1..AgyPages : agy.remote[i] > 0 => agy.postedBy[i] = "original"
AgyFirstPostHasHistory ==
    /\ agy.history.source = "unreadable" => agy.history.posts = 0
    /\ agy.history.posts > 0 => agy.history.bot = 1 /\
           agy.history.floor = (IF agy.history.source = "empty" THEN "empty" ELSE "latest")
AgyNoRepostWhenUnconfirmed ==
    agy.history.verdict \in AgyUnconfirmed =>
        agy.history.posts = agy.history.postsAtRestore /\ agy.offset = 0
AgyFirstReceiptRecovers ==
    (agy.reconcile /\ agy.offset = 0 /\ agy.history.verdict = "exact") ~> (agy.offset > 0)
AgyNoSilentLoss ==
    /\ agy.accepted => agy.spool \/ agy.phase = "ended"
    /\ (AgyOPath /\ agy.phase # "waiting") => ~agy.oldDebt
    /\ agy.phase = "ended" => (agy.terminal = "done" \/ agy.alarm \/ agy.discarded)
AgyExactlyOneAnswer ==
    /\ agy.answers <= 1
    /\ (agy.phase = "ended" /\ agy.terminal = "done" /\ ~agy.discarded) =>
        /\ agy.answers = 1
        /\ \A i \in 1..AgyPages : agy.remote[i] = 1
AgyOffsetMonotone == agy.offset = agy.frontier
AgyNoPrematureBody == agy.terminal # "done" => agy.remote = AgyZero
AgyEndOnce ==
    /\ agy.ends <= 1
    /\ agy.applied > 0 => agy.ends = 1
    /\ agy.releases <= 1 /\ agy.claims <= 1
    /\ agy.kicked => agy.releases = 1
    /\ agy.phase = "ended" => agy.effects = 3 /\ agy.kicked
AgyInputIdentity == ~agy.stale
\* A later id witnesses End of the earlier one independently of spool retirement.
AgyAcceptedEnds ==
    \A id \in 1..AgyTurnLimit :
        []((agy.id = id /\ agy.accepted) =>
            <>(agy.id > id \/ (agy.id = id /\ agy.phase = "ended" /\ agy.ends = 1)))
AgySecondTurnEnds == <>(agy.id = 2 /\ agy.phase = "ended")
AgyFailedEnds == (Fix = "failed") => <>(agy.phase = "ended" /\ agy.alarm)
AgyHeadlessKept == (Fix = "headless") => <>(agy.phase = "headlessDone" /\ agy.legacy = 1)

\* One verified child and its prior Legacy obligation. Shadow is always record-only.
\* "cutover" exercises the future permission with the same lifecycle guards.
OwnerInit ==
    /\ LegacyIdle /\ QuietLate
    /\ \E selected \in BOOLEAN :
       agy = [selected |-> selected, verified |-> FALSE, prior |-> TRUE,
              boot |-> "starting", generation |-> 1, owners |-> {"legacy"},
              retired |-> FALSE, late |-> FALSE]

OwnerVerify ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.selected /\ ~agy.verified
    /\ agy' = [agy EXCEPT !.verified = TRUE]

OwnerLegacyReceipt ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.prior
    /\ agy' = [agy EXCEPT !.prior = FALSE]

OwnerBoot ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.verified /\ agy.boot = "starting"
    /\ agy' = [agy EXCEPT !.boot = "scanned"]

OwnerAdopt ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.boot = "scanned" /\ ~agy.prior /\ ~agy.retired
    /\ (Mut # "noOwner" \/ agy.generation = 1)
    /\ agy' = [agy EXCEPT !.boot = "ready",
        !.owners = IF Fix = "shadow" THEN {"legacy"}
                   ELSE IF Mut = "dualOwner" THEN {"legacy", "o"} ELSE {"o"}]

OwnerRestart ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.boot = "ready" /\ agy.generation = 1 /\ ~agy.retired
    /\ agy' = [agy EXCEPT !.boot = "starting", !.generation = 2,
                           !.owners = IF Fix = "shadow" THEN {"legacy"} ELSE {}]

OwnerRetire ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.boot = "ready" /\ ~agy.retired
    /\ agy' = [agy EXCEPT !.retired = TRUE, !.owners = {}]

OwnerLateBody ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.retired /\ Mut = "lateBody" /\ ~agy.late
    /\ agy' = [agy EXCEPT !.late = TRUE]

OwnerRest == UNCHANGED <<agy, vars, lateVars>>
OwnerNext == OwnerVerify \/ OwnerLegacyReceipt \/ OwnerBoot \/ OwnerAdopt
             \/ OwnerRestart \/ OwnerRetire \/ OwnerLateBody \/ OwnerRest

AgyOwnerSpec == OwnerInit /\ [][OwnerNext]_agy
    /\ WF_agy(OwnerVerify) /\ WF_agy(OwnerLegacyReceipt)
    /\ WF_agy(OwnerBoot) /\ WF_agy(OwnerAdopt)

AgyChildSingleOwner == ~({"legacy", "o"} \subseteq agy.owners)
AgyRetirementFenced == agy.retired => agy.owners = {} /\ ~agy.late
AgyShadowRecordOnly == Fix = "shadow" => "o" \notin agy.owners
AgyRestartResolvesOwner ==
    []((agy.generation = 2 /\ ~agy.retired) =>
       <> (agy.retired \/ (agy.boot = "ready" /\ agy.owners # {})))

\* A provider change takes effect at the next boot. The peer keeps its pane writer.
SwitchChannels == {"changed", "peer"}
SwitchBytes == {"first", "second"}

SwitchInit ==
    /\ LegacyIdle /\ QuietLate
    /\ \E provider \in {"agy", "claude"} :
        agy = [provider |-> provider, boot |-> "starting", reboots |-> 0,
               init |-> [ch \in SwitchChannels |-> "absent"], spool |-> "absent",
               pane |-> {}, writers |-> {}, shadow |-> {}, health |-> {}]

SwitchBoot ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.boot = "starting"
    /\ LET selected == IF agy.provider = "agy" THEN {"changed"} ELSE {}
           pane == SwitchChannels \ selected
           conflicts == {ch \in selected : agy.init[ch] # "absent"}
       IN agy' = [agy EXCEPT !.boot = "running", !.pane = pane,
                     !.writers = {ch \in pane : agy.init[ch] # "absent"},
                     !.shadow = selected \ conflicts, !.health = conflicts]

SwitchRecordSpool ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ "changed" \in agy.shadow /\ agy.spool = "absent"
    /\ \E bytes \in SwitchBytes : agy' = [agy EXCEPT !.spool = bytes]

SwitchCommit(ch) ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ ch \in agy.pane /\ agy.init[ch] = "absent"
    /\ \E bytes \in SwitchBytes :
        agy' = [agy EXCEPT !.init[ch] = bytes, !.writers = @ \cup {ch}]

SwitchReboot ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.boot = "running" /\ agy.reboots < 3
    /\ agy' = [agy EXCEPT !.provider = IF @ = "agy" THEN "claude" ELSE "agy",
                   !.boot = "starting", !.reboots = @ + 1,
                   !.pane = {}, !.writers = {}, !.shadow = {}, !.health = {}]

SwitchNext == SwitchBoot \/ SwitchRecordSpool \/ SwitchReboot
              \/ (\E ch \in SwitchChannels : SwitchCommit(ch))
              \/ UNCHANGED <<vars, lateVars, agy>>
SwitchSpec == SwitchInit /\ [][SwitchNext]_<<vars, lateVars, agy>> /\ WF_agy(SwitchBoot)

SwitchConflictHasNoWriter ==
    agy.boot = "running" /\ agy.provider = "agy" /\ agy.init["changed"] # "absent" =>
        /\ "changed" \notin (agy.pane \cup agy.writers \cup agy.shadow)
        /\ agy.health = {"changed"}
SwitchReadoptsInit ==
    agy.boot = "running" /\ agy.provider = "claude" /\ agy.init["changed"] # "absent" =>
        "changed" \in agy.writers /\ agy.health = {}
SwitchAgySpoolAllowsClaude ==
    agy.boot = "running" /\ agy.provider = "claude" /\ agy.spool # "absent" /\
    agy.init["changed"] = "absent" => "changed" \in agy.pane
SwitchPeerIndependent ==
    agy.boot = "running" =>
        /\ "peer" \in agy.pane /\ "peer" \notin agy.health
        /\ ("peer" \in agy.writers) <=> (agy.init["peer"] # "absent")
SwitchPreserve ==
    /\ \A ch \in SwitchChannels : agy.init[ch] # "absent" => agy.init'[ch] = agy.init[ch]
    /\ agy.spool # "absent" => agy.spool' = agy.spool
SwitchStoresPreservedAndBootCompletes ==
    /\ [][SwitchPreserve]_agy
    /\ (agy.boot = "starting") ~> (agy.boot = "running")

\* D02: an ordinary Codex idle scan and the O writer read the same source independently.
\* turn = 0 before observation, 1 after the first prompt, 2 after the follow-up prompt.
D02Init == LegacyIdle /\ QuietLate /\ agy = 0
D02Observe == /\ turn = 0 /\ turn' = 1 /\ UNCHANGED <<lp, op>>
D02LegacyBody == /\ Fix = "d02Before" /\ turn >= 1 /\ lp = 0
                 /\ lp' = 1 /\ UNCHANGED <<turn, op>>
D02OPost == /\ turn >= 1 /\ op = 0 /\ op' = 1 /\ UNCHANGED <<turn, lp>>
D02Followup == /\ turn = 1 /\ turn' = 2 /\ UNCHANGED <<lp, op>>
D02Next ==
    /\ (D02Observe \/ D02LegacyBody \/ D02OPost \/ D02Followup)
    /\ UNCHANGED <<sel, site, root, exec, bound, store, adopt, oStart, waitMark,
                   otherCustody, rowCleared, dispatchSettled, attempts, restarts,
                   recovered, rejected, commitWithOther, hturn, hp, lateVars, agy>>
D02Spec == D02Init /\ [][D02Next]_<<vars, lateVars, agy>>
           /\ WF_<<turn, lp, op>>(D02Observe) /\ WF_<<turn, lp, op>>(D02OPost)
           /\ WF_<<turn, lp, op>>(D02Followup)
D02OBodyOnce == [](op <= 1) /\ [](turn >= 1 => <>(op = 1))
D02FollowupProgress == <>(turn = 2)

\* W04 plans an edit against the registered target, including when a successor replaces it.
FooterInit ==
    /\ LegacyIdle /\ QuietLate
    /\ agy = [phase |-> "empty", provider |-> "none", binding |-> "unknown",
               body |-> FALSE, entry |-> "none", request |-> "none", patch |-> "none"]

FooterRegister ==
    /\ UNCHANGED <<vars, lateVars>> /\ agy.phase = "empty"
    /\ \E provider \in {"claude", "codex", "other"}, binding \in {"tui", "nonTui", "unknown"},
          body \in BOOLEAN :
        agy' = [agy EXCEPT !.phase = "registered", !.provider = provider,
                           !.binding = binding, !.body = body]

FooterRequest ==
    /\ UNCHANGED <<vars, lateVars>> /\ agy.phase = "registered"
    /\ \E entry \in {"watcher", "bridge"}, request \in {"refresh", "supersede", "replace"} :
        agy' = [agy EXCEPT !.phase = "requested", !.entry = entry, !.request = request]

FooterEdit ==
    /\ UNCHANGED <<vars, lateVars>> /\ agy.phase = "requested"
    /\ (Fix = "footerBefore" \/ ~FooterTuiBody)
    /\ agy' = [agy EXCEPT !.phase = "edited", !.patch = IF agy.body THEN "body" ELSE "status"]

FooterSkip ==
    /\ UNCHANGED <<vars, lateVars>> /\ agy.phase = "requested"
    /\ Fix = "footerAfter" /\ FooterTuiBody
    /\ agy' = [agy EXCEPT !.phase = "skipped"]

FooterDone == agy.phase \in {"edited", "skipped"} /\ UNCHANGED <<vars, lateVars, agy>>
FooterNext == FooterRegister \/ FooterRequest \/ FooterEdit \/ FooterSkip \/ FooterDone
FooterSpec == FooterInit /\ [][FooterNext]_agy /\ WF_agy(FooterEdit \/ FooterSkip)

FooterOtherEditsKept == ~FooterTuiBody => agy.phase # "skipped"
FooterRequestDisposition == (agy.phase = "requested") ~> (agy.phase \in {"edited", "skipped"})

\* W02: one verified, current Claude or Codex TUI frame and one queued input.
\* lp counts a Legacy preview as one publication even if it spans several messages.
W02Init ==
    /\ LegacyIdleExceptRow /\ QuietLate /\ rowCleared = FALSE
    /\ \E kind \in {"ClaudeTui", "CodexTui"}, owner \in {"unselected", "pending", "O"},
          anchored \in BOOLEAN :
       agy = [kind |-> kind, owner |-> owner, anchored |-> anchored, source |-> "current",
              tick |-> "observed", progress |-> FALSE, sent |-> 0,
              restarted |-> FALSE, interruptionReceipt |-> FALSE,
              queued |-> TRUE, dispatched |-> FALSE]

W02Fixed ==
    UNCHANGED <<sel, site, root, exec, bound, store, adopt, oStart, turn, waitMark,
                otherCustody, dispatchSettled, attempts, restarts, recovered, rejected,
                commitWithOther, hturn, hp, lateVars>>

W02Record ==
    /\ W02Fixed /\ agy.tick = "observed" /\ ~agy.restarted
    /\ agy' = [agy EXCEPT !.tick = "recorded", !.progress = TRUE]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02LoseSourceProof ==
    /\ W02Fixed /\ ~agy.restarted /\ agy.source = "current"
    /\ agy.tick \in {"observed", "recorded"}
    /\ \E reason \in {"rotated", "mixed", "bindingMoved", "bindingMissing", "readDenied"} :
        agy' = [agy EXCEPT !.source = reason]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02SkipBody ==
    /\ W02Fixed /\ agy.tick = "recorded" /\ ~agy.restarted
    /\ (agy.owner = "O" \/ Fix = "w02After"
        \/ (Fix = "w02ReviewBefore" /\ agy.source = "current"))
    /\ agy' = [agy EXCEPT !.tick = "skipped"]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02LegacyAllowed == agy.owner # "O" /\ ~agy.restarted
    /\ (Fix = "w02Before" \/ (Fix = "w02ReviewBefore" /\ agy.source # "current"))
W02LegacyOwner == IF agy.owner = "pending" THEN "released" ELSE agy.owner

W02Rollover ==
    /\ W02Fixed /\ W02LegacyAllowed /\ agy.tick = "recorded" /\ agy.anchored
    /\ agy' = [agy EXCEPT !.tick = "frozen", !.owner = W02LegacyOwner]
    /\ lp' = 1
    /\ UNCHANGED <<op, rowCleared>>

W02RolloverSeed ==
    /\ W02Fixed /\ agy.tick = "frozen" /\ ~agy.restarted
    /\ agy' = [agy EXCEPT !.tick = "newAnchor", !.sent = 1]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02FallbackEdit ==
    /\ W02Fixed /\ agy.tick = "frozen" /\ ~agy.restarted
    /\ agy' = [agy EXCEPT !.tick = "reEdited"]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02Frame ==
    /\ W02Fixed /\ W02LegacyAllowed /\ agy.tick \in {"recorded", "newAnchor", "reEdited"}
    /\ agy' = [agy EXCEPT !.tick = "previewed", !.anchored = TRUE, !.owner = W02LegacyOwner]
    /\ lp' = 1
    /\ UNCHANGED <<op, rowCleared>>

\* Terminal custody and the restart interruption receipt are boundaries of this slice.
W02Adopt ==
    /\ W02Fixed /\ agy.owner = "pending" /\ ~agy.restarted
    /\ agy' = [agy EXCEPT !.owner = "O"]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02OwnerAnswer ==
    /\ W02Fixed /\ agy.owner = "O" /\ ~agy.restarted /\ op = 0
    /\ agy.progress /\ agy.tick = "skipped"
    /\ op' = 1 /\ UNCHANGED <<agy, lp, rowCleared>>

W02Restart ==
    /\ W02Fixed /\ ~agy.restarted /\ ~rowCleared
    /\ agy' = [agy EXCEPT !.restarted = TRUE]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02InterruptionReceipt ==
    /\ W02Fixed /\ agy.restarted /\ op = 0 /\ ~agy.interruptionReceipt
    /\ agy' = [agy EXCEPT !.interruptionReceipt = TRUE]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02Clear ==
    /\ W02Fixed /\ ~rowCleared /\ (op = 1 \/ agy.interruptionReceipt)
    /\ rowCleared' = TRUE /\ UNCHANGED <<agy, lp, op>>

W02Dispatch ==
    /\ W02Fixed /\ rowCleared /\ agy.queued
    /\ agy' = [agy EXCEPT !.queued = FALSE, !.dispatched = TRUE]
    /\ UNCHANGED <<lp, op, rowCleared>>

W02Vars == <<agy, lp, op, rowCleared>>
W02Next ==
    \/ W02Record \/ W02LoseSourceProof \/ W02SkipBody
    \/ W02Rollover \/ W02RolloverSeed \/ W02FallbackEdit
    \/ W02Frame \/ W02Adopt \/ W02OwnerAnswer \/ W02Restart \/ W02InterruptionReceipt
    \/ W02Clear \/ W02Dispatch \/ UNCHANGED <<vars, lateVars, agy>>

W02Spec == W02Init /\ [][W02Next]_<<vars, lateVars, agy>>
    /\ WF_W02Vars(W02InterruptionReceipt) /\ WF_W02Vars(W02Clear) /\ WF_W02Vars(W02Dispatch)

W02SkippedKeepsProgress == agy.tick = "skipped" => agy.progress /\ agy.sent = 0
W02QueuedInputKept == agy.queued \/ agy.dispatched
W02RestartDispatches == agy.restarted ~> agy.dispatched

\* D03: one watcher terminal body with a placeholder, in the W01b/c arm.
\* Adoption is an external decision. After adoption the existing writer owns progress.
D03Tui == agy.kind \in {"Claude TUI", "Codex TUI"}
D03Init ==
    /\ LegacyIdle /\ QuietLate
    /\ \E kind \in {"Claude TUI", "Codex TUI", "agy", "legacy wrapper"} :
       \E owner \in (IF kind \in {"Claude TUI", "Codex TUI"} THEN {"pending", "O"} ELSE {"legacy"}) :
       agy = [kind |-> kind, owner |-> owner, watcher |-> "offered",
              edit |-> FALSE, fallback |-> FALSE, legacyReceipt |-> FALSE,
              postedByO |-> FALSE, oReceipt |-> FALSE, wokeQueue |-> FALSE]

D03Hold ==
    /\ D03Tui /\ agy.owner = "pending" /\ Fix = "d03After" /\ agy.watcher = "offered"
    /\ agy' = [agy EXCEPT !.watcher = "held"]
D03Edit ==
    /\ agy.watcher = "offered" /\ agy.owner # "O"
    /\ (~D03Tui \/ Fix = "d03Before")
    /\ agy' = [agy EXCEPT !.watcher = "editing", !.edit = TRUE]
D03EditSuccess ==
    /\ agy.watcher = "editing"
    /\ agy' = [agy EXCEPT !.watcher = "edited", !.legacyReceipt = TRUE]
D03EditFailure ==
    /\ agy.watcher = "editing"
    /\ agy' = [agy EXCEPT !.watcher = "edit failed"]
D03PostFallback ==
    /\ agy.watcher = "edit failed"
    /\ agy' = [agy EXCEPT !.watcher = "replaced", !.fallback = TRUE, !.legacyReceipt = TRUE]
D03Adopt ==
    /\ agy.owner = "pending" /\ agy.watcher \in {"offered", "held"}
    /\ agy' = [agy EXCEPT !.owner = "O"]
D03Delegate ==
    /\ agy.owner = "O" /\ agy.watcher \in {"offered", "held"}
    /\ agy' = [agy EXCEPT !.watcher = "delegated"]
D03OPost ==
    /\ agy.owner = "O" /\ ~agy.postedByO
    /\ agy' = [agy EXCEPT !.postedByO = TRUE]
D03OReceipt ==
    /\ agy.postedByO /\ ~agy.oReceipt
    /\ agy' = [agy EXCEPT !.oReceipt = TRUE]
D03Wake ==
    /\ agy.oReceipt /\ ~agy.wokeQueue
    /\ agy' = [agy EXCEPT !.wokeQueue = TRUE]
D03Next ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ (D03Hold \/ D03Edit \/ D03EditSuccess \/ D03EditFailure \/ D03PostFallback
        \/ D03Adopt \/ D03Delegate \/ D03OPost \/ D03OReceipt \/ D03Wake \/ UNCHANGED agy)
D03Spec == D03Init /\ [][D03Next]_agy
    /\ WF_agy(D03Hold \/ D03Edit) /\ WF_agy(D03EditSuccess \/ D03EditFailure)
    /\ WF_agy(D03PostFallback) /\ WF_agy(D03Delegate)
    /\ WF_agy(D03OPost) /\ WF_agy(D03OReceipt) /\ WF_agy(D03Wake)

D03NoTuiEdit == D03Tui => ~agy.edit
D03NoTuiFallback == D03Tui => ~agy.fallback
D03NoSyntheticReceipt ==
    /\ agy.legacyReceipt => agy.watcher \in {"edited", "replaced"}
    /\ agy.oReceipt => agy.postedByO
    /\ agy.wokeQueue => agy.oReceipt
D03OwnedEventuallyWakes == (agy.owner = "O") ~> (agy.oReceipt /\ agy.wokeQueue)
D03NonTuiEventuallyDelivers == (~D03Tui) ~> agy.legacyReceipt

\* D07 separates execution identity, the body peek, and bound status authority.
D07Pane == agy.execution \in {"claudeTui", "codexTui"}
D07Peek == CASE agy.adoption = "Committed" -> "owned"
             [] agy.adoption = "Held" -> "held"
             [] OTHER -> "legacy"
D07BodyAllowed == D07Peek = "legacy" /\ (Fix = "d07Before" \/ ~D07Pane)
D07StatusAllowed == agy.anchor /\
    IF D07Peek = "owned" THEN agy.footer
    ELSE D07Peek = "legacy" /\ D07Pane /\ Fix = "d07"

D07Init ==
    /\ LegacyIdle /\ QuietLate
    /\ \E execution \in {"claudeTui", "codexTui", "other"}, anchor, footer \in BOOLEAN :
        \E adoption \in IF execution = "other" THEN {"None"}
                        ELSE {"Pending", "Deferred", "Released", "Committed", "Held"} :
            agy = [execution |-> execution, adoption |-> adoption, anchor |-> anchor,
                   footer |-> footer, running |-> FALSE, openedAs |-> "none",
                   ticked |-> FALSE, writes |-> {}, confirmed |-> FALSE, posted |-> FALSE]

D07Start ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ ~agy.running
    /\ agy' = [agy EXCEPT !.running = TRUE, !.openedAs = agy.adoption]

D07Activation ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.adoption \in {"Pending", "Deferred"}
    /\ (~agy.running \/ agy.adoption = "Pending")
    /\ agy' = [agy EXCEPT !.adoption = IF agy.running THEN "Released" ELSE "Committed"]

D07Tick ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.running /\ ~agy.ticked
    /\ \E preview \in {{"preview"}, {"freeze", "rolloverAnchor", "preview"},
                       {"freeze", "restore", "preview"}, {"blockedReplacement", "preview"}} :
        LET body == IF D07BodyAllowed
                    THEN preview \cup (IF agy.anchor THEN {} ELSE {"anchor"})
                    ELSE {}
            status == IF D07StatusAllowed THEN {"status"} ELSE {}
        IN agy' = [agy EXCEPT !.ticked = TRUE, !.writes = body \cup status,
                             !.confirmed = "rolloverAnchor" \in body]

D07OPost ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.running /\ D07Peek = "owned" /\ ~agy.posted
    /\ agy' = [agy EXCEPT !.posted = TRUE]

D07Next == D07Start \/ D07Activation \/ D07Tick \/ D07OPost \/ UNCHANGED <<vars, lateVars, agy>>
D07LiveSpec == D07Init /\ [][D07Next]_<<vars, lateVars, agy>>
    /\ WF_agy(D07Start) /\ WF_agy(D07Tick) /\ WF_agy(D07OPost)

D07NoTuiBridgeWrites == D07Pane => agy.writes \subseteq {"status"} /\ ~agy.confirmed
D07StatusAtBoundAnchor ==
    (agy.ticked /\ D07Pane /\ agy.anchor /\ D07Peek = "legacy") => "status" \in agy.writes
D07CustodyKeepsOwner ==
    (agy.running /\ agy.adoption = "Committed") => agy.openedAs = "Committed"
D07OCanPost == (agy.running /\ D07Peek = "owned") ~> agy.posted
D07NonTuiStillStreams == ~D07Pane ~> ("preview" \in agy.writes)

\* D08 W10c/W10d under the existing store or fresh activation cohort premise.
\* After cutover, a terminal body without O custody leaves the row and dispatch pending.
D08CohortInit ==
    /\ Init /\ site = "home" /\ root /\ exec = "none"
    /\ sel \in {"default", "lateOff"}
    /\ (store = "init" \/ (store = "none" /\ bound = "fresh"))

D08FreshAdopt == turn = "none" /\ FreshAdopt

D08TerminalLong(retired) ==
    /\ Booted /\ turn = "running"
    /\ (Answer = "owned" \/ ~retired \/ Mut = "uncaptured")
    /\ IF Answer = "owned"
       THEN /\ rowCleared' = TRUE /\ turn' = "done" /\ waitMark' = FALSE
            /\ dispatchSettled' = TRUE /\ UNCHANGED <<lp, adopt>>
       ELSE /\ lp' = lp + 1 /\ rowCleared' = TRUE /\ turn' = "done"
            /\ waitMark' = FALSE /\ dispatchSettled' = TRUE
            /\ adopt' = IF adopt = "Pending" THEN "Released" ELSE adopt
    /\ Fixed
    /\ UNCHANGED <<store, oStart, otherCustody, op, attempts, restarts, recovered,
                    rejected, commitWithOther, hturn, hp>>

\* The idle relay recovers the retained row with one receipt (idle_captured_response.rs:40).
D08RetainedRecovery ==
    /\ Booted /\ turn = "running" /\ Answer # "owned" /\ attempts = 0 /\ Mut # "uncaptured"
    /\ attempts' = 1 /\ turn' = "done" /\ rowCleared' = TRUE
    /\ waitMark' = FALSE /\ dispatchSettled' = TRUE
    /\ adopt' = IF adopt = "Pending" THEN "Released" ELSE adopt
    /\ Fixed
    /\ UNCHANGED <<store, oStart, otherCustody, lp, op, restarts, recovered,
                    rejected, commitWithOther, hturn, hp>>

\* An idle channel whose settled range Legacy covers is adopted at EOF (adoption.rs:525, child_run.rs:197).
D08LateAdopt ==
    /\ Booted /\ turn = "done" /\ rowCleared /\ adopt = "Deferred" /\ bound = "fresh"
    /\ ~Blocked /\ Commit("EOF")

D08LongNext(retired) ==
    /\ (Input \/ D08TerminalLong(retired) \/ (retired /\ (D08RetainedRecovery \/ D08LateAdopt))
        \/ WatcherDispatch
        \/ D08FreshAdopt \/ EofHandoff \/ Reject \/ OPost \/ OtherTurnEnds \/ Restart
        \/ HeadlessInput \/ HeadlessTerminal \/ Rest)
    /\ UNCHANGED <<lateVars, agy>>
D08LongBeforeNext == D08LongNext(FALSE)
D08LongAfterNext == D08LongNext(TRUE)
D08LongFair(retired) ==
    /\ WF_vars(D08TerminalLong(retired))
    /\ WF_vars(D08FreshAdopt) /\ WF_vars(OPost) /\ WF_vars(OtherTurnEnds)
    /\ WF_vars(HeadlessTerminal)
D08LongBeforeSpec == D08CohortInit /\ [][D08LongBeforeNext]_<<vars, lateVars, agy>>
                     /\ D08LongFair(FALSE)
D08LongAfterSpec == D08CohortInit /\ [][D08LongAfterNext]_<<vars, lateVars, agy>>
                    /\ D08LongFair(TRUE) /\ WF_vars(D08RetainedRecovery) /\ WF_vars(D08LateAdopt)

D08NoQueueGuardStall == (turn = "done") => (rowCleared /\ ~waitMark)
D08QueueUnblocked == [](turn = "running" => <>(turn = "done" /\ rowCleared /\ ~waitMark))
D08DispatchSettled == [](turn = "running" => <>(dispatchSettled))
D08SettledHasReceipt == (rowCleared \/ dispatchSettled) => (Evidence \/ attempts = 1)
D08OwnedTurnSettles ==
    (turn = "running" /\ Answer = "owned") ~>
        (turn = "done" /\ rowCleared /\ ~waitMark /\ dispatchSettled)

\* After the card is confirmed, NotDelivered preserves the response at the sink's frontier.
\* waitMark records the negative acknowledgement. attempts counts W01g watcher posts.
W21Pending ==
    /\ turn = "running" /\ Answer # "owned" /\ ~waitMark /\ waitMark' = TRUE
    /\ Fixed
    /\ UNCHANGED <<store, adopt, oStart, turn, otherCustody, lp, op, rowCleared,
                    dispatchSettled, attempts, restarts, recovered, rejected, commitWithOther, hturn, hp>>

\* W01g can send the outstanding response while Legacy retains custody.
\* This projection assumes the watcher runs and its transport is available.
W21WatcherResponse ==
    /\ turn = "running" /\ waitMark /\ Answer = "legacy"
    /\ attempts' = 1 /\ turn' = "done" /\ rowCleared' = TRUE
    /\ dispatchSettled' = TRUE /\ waitMark' = FALSE
    /\ adopt' = IF adopt = "Pending" THEN "Released" ELSE adopt
    /\ Fixed
    /\ UNCHANGED <<store, oStart, otherCustody, lp, op, restarts, recovered,
                    rejected, commitWithOther, hturn, hp>>

W21AfterNext ==
    /\ (Input \/ D08TerminalLong(TRUE) \/ W21Pending \/ W21WatcherResponse
        \/ D08FreshAdopt \/ Reject \/ OPost \/ OtherTurnEnds \/ Restart
        \/ HeadlessInput \/ HeadlessTerminal \/ Rest)
    /\ UNCHANGED <<lateVars, agy>>
W21BeforeSpec == D08LongBeforeSpec
W21AfterSpec == D08CohortInit /\ [][W21AfterNext]_<<vars, lateVars, agy>>
    /\ D08LongFair(TRUE) /\ WF_vars(W21Pending) /\ WF_vars(W21WatcherResponse)

W21AnswerAtMostOnce == lp + op + attempts <= 1
W21SettlementHasEvidence == (rowCleared \/ dispatchSettled) => (Duty \/ op = 1 \/ attempts = 1)
W21PendingRetainsResponse == waitMark => (~rowCleared /\ ~dispatchSettled /\ lp = 0)
W21DeferredResponseSettles ==
    (adopt = "Deferred" /\ turn = "running") ~> (adopt = "Committed" \/ attempts = 1)
W21TaskAnswered == (turn = "running") ~> (op = 1 \/ attempts = 1)
W21OwnedTaskAnswered == (turn = "running" /\ Answer = "owned") ~> (op = 1)

W20Pending == adopt \in {"Pending", "Deferred"} /\ W21Pending

W20ReleasedLegacyAnswer ==
    /\ turn = "running" /\ adopt = "Released" /\ ~waitMark
    /\ D08TerminalLong(FALSE)

W20Retained == waitMark /\ D08RetainedRecovery

W20HeldNext(pin) ==
    /\ (Input \/ D08TerminalLong(TRUE) \/ D08FreshAdopt \/ Reject \/ OPost \/ OtherTurnEnds
        \/ Restart \/ HeadlessInput \/ HeadlessTerminal \/ Rest \/ D08LateAdopt
        \/ W20Pending \/ W20ReleasedLegacyAnswer \/ (pin /\ W20Retained))
    /\ UNCHANGED <<lateVars, agy>>

W20Fair ==
    /\ D08LongFair(TRUE) /\ WF_vars(W20Pending) /\ WF_vars(W20ReleasedLegacyAnswer)
    /\ WF_vars(D08LateAdopt)

W20HeadSpec == D08CohortInit /\ adopt = "Pending"
               /\ [][W20HeldNext(FALSE)]_<<vars, lateVars, agy>> /\ W20Fair
W20AfterSpec == D08CohortInit /\ [][W20HeldNext(TRUE)]_<<vars, lateVars, agy>>
                /\ W20Fair /\ WF_vars(W20Retained)
W20AnswerAtMostOnce == lp + op + attempts <= 1
W20LegacyBodyOnlyReleased == lp >= 1 => adopt = "Released"
W20ReleasedAnswered == (adopt = "Released" /\ waitMark) ~> (attempts = 1)
W20DeferredAnswered == (adopt = "Deferred" /\ waitMark) ~> (attempts = 1)
W20AnswerEventuallyPosted == (turn = "running") ~> (lp + op + attempts = 1)

LateFrontierInit ==
    /\ LegacyIdle /\ QuietLate
    /\ agy = [adoption |-> "Deferred", eof |-> 2, closed |-> FALSE,
              revision |-> 0, pinned |-> 2, fenced |-> FALSE,
              next |-> 0, oPosts |-> {}]

LateFrontierUnchanged == UNCHANGED <<vars, lateVars>>

LateFrontierClose ==
    /\ LateFrontierUnchanged /\ ~agy.closed
    /\ agy' = [agy EXCEPT !.closed = TRUE]

LateFrontierPin ==
    /\ LateFrontierUnchanged /\ agy.adoption = "Deferred" /\ agy.closed /\ agy.pinned # agy.revision
    /\ agy' = [agy EXCEPT !.pinned = agy.revision]

LateFrontierRebind ==
    /\ LateFrontierUnchanged /\ agy.adoption = "Deferred" /\ agy.revision = 0
    /\ agy' = [agy EXCEPT !.revision = 1]

LateFrontierFence ==
    /\ LateFrontierUnchanged /\ ~agy.fenced
    /\ agy' = [agy EXCEPT !.fenced = TRUE]

LateFrontierAdopt ==
    /\ LateFrontierUnchanged /\ agy.adoption = "Deferred"
    /\ agy.closed /\ (agy.pinned = agy.revision \/ (Mut = "stalePin" /\ agy.pinned < 2)) /\ agy.fenced
    /\ Fix # "lateFrontierWait"
    /\ agy' = [agy EXCEPT !.adoption = "Committed", !.next = agy.eof]

LateFrontierOPost ==
    /\ LateFrontierUnchanged
    /\ agy.adoption = "Committed" /\ agy.next = agy.eof
    /\ agy' = [agy EXCEPT !.oPosts = @ \cup {agy.next}, !.next = @ + 1]

LateFrontierNext ==
    LateFrontierClose \/ LateFrontierPin \/ LateFrontierRebind \/ LateFrontierFence
    \/ LateFrontierAdopt \/ LateFrontierOPost \/ UNCHANGED <<vars, lateVars, agy>>
LateFrontierSpec == LateFrontierInit /\ [][LateFrontierNext]_<<vars, lateVars, agy>>
    /\ WF_agy(LateFrontierClose) /\ WF_agy(LateFrontierPin)
    /\ WF_agy(LateFrontierFence) /\ WF_agy(LateFrontierAdopt)
    /\ WF_agy(LateFrontierOPost)

LateFrontierNoRepost == agy.oPosts \subseteq {agy.eof}
LateFrontierExactPin == agy.adoption = "Committed" => (agy.closed /\ agy.pinned = agy.revision /\ agy.fenced)
LateFrontierAdopts == (agy.adoption = "Deferred") ~> (agy.adoption = "Committed")
LateFrontierPostsNext == (agy.adoption = "Committed") ~> (agy.eof \in agy.oPosts)

ChildDeliveryInit ==
    /\ LegacyIdle /\ QuietLate
    /\ \E actual \in {"saved", "current"} :
        agy = [state |-> "Halted", saved |-> "saved", actual |-> actual,
               savedExists |-> (actual = "saved"), verified |-> "none",
               fenceReady |-> FALSE, adopted |-> "none", posted |-> "none"]

ChildDeliveryVerify ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.verified = "none"
    /\ agy' = [agy EXCEPT !.verified = agy.actual]

ChildDeliveryFenceReady ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ ~agy.fenceReady
    /\ agy' = [agy EXCEPT !.fenceReady = TRUE]

ChildDeliveryRelease ==
    LET source == IF Fix = "observedChildSource" THEN agy.verified ELSE agy.saved IN
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.state = "Halted" /\ agy.fenceReady
    /\ source # "none" /\ source = agy.verified
    /\ (source # agy.saved \/ agy.savedExists)
    /\ agy' = [agy EXCEPT !.state = "Owned", !.adopted = source]

ChildDeliveryPost ==
    /\ UNCHANGED <<vars, lateVars>>
    /\ agy.state = "Owned" /\ agy.posted = "none"
    /\ agy' = [agy EXCEPT !.posted = agy.adopted]

ChildDeliveryNext ==
    ChildDeliveryVerify \/ ChildDeliveryFenceReady \/ ChildDeliveryRelease \/ ChildDeliveryPost
    \/ UNCHANGED <<vars, lateVars, agy>>

ChildDeliverySpec == ChildDeliveryInit /\ [][ChildDeliveryNext]_<<vars, lateVars, agy>>
    /\ WF_agy(ChildDeliveryVerify) /\ WF_agy(ChildDeliveryFenceReady)
    /\ WF_agy(ChildDeliveryRelease) /\ WF_agy(ChildDeliveryPost)

ChildDeliveryVerifiedSource ==
    /\ (agy.state = "Owned" => agy.fenceReady /\ agy.adopted = agy.verified)
    /\ (agy.posted # "none" => agy.posted = agy.actual)

ChildDeliveryHeldEventuallyReleased == (agy.state = "Halted") ~> (agy.state = "Owned")
ChildDeliveryEventuallyAnswered == <>(agy.posted = agy.actual)

AllOInit ==
    /\ LegacyIdle /\ QuietLate
    /\ \E provider \in {"claude", "codex"}, log \in {"empty", "source"} :
        agy = [adoption |-> "Deferred", provider |-> provider, log |-> log,
               settled |-> FALSE, pinned |-> FALSE, startedAtEof |-> FALSE]

AllOUnchanged == UNCHANGED <<vars, lateVars>>

AllORead ==
    /\ AllOUnchanged /\ agy.adoption = "Deferred" /\ agy.log = "source" /\ ~agy.settled
    /\ agy' = [agy EXCEPT !.settled = TRUE]

AllOPin ==
    /\ AllOUnchanged /\ agy.adoption = "Deferred" /\ agy.settled /\ ~agy.pinned
    /\ agy' = [agy EXCEPT !.pinned = TRUE]

AllOAdopt ==
    /\ AllOUnchanged /\ agy.adoption = "Deferred"
    /\ Fix # "allOBefore"
    /\ (agy.log = "empty" \/ agy.pinned)
    /\ agy' = [agy EXCEPT !.adoption = "Committed", !.startedAtEof = agy.log = "source"]

AllONext == AllORead \/ AllOPin \/ AllOAdopt \/ UNCHANGED <<vars, lateVars, agy>>

AllOSpec == AllOInit /\ [][AllONext]_<<vars, lateVars, agy>>
    /\ WF_agy(AllORead) /\ WF_agy(AllOPin) /\ WF_agy(AllOAdopt)

AllOExactStart ==
    agy.adoption = "Committed" => (agy.log = "empty" \/ (agy.pinned /\ agy.startedAtEof))
EventuallyOwned == <>(agy.adoption = "Committed")
====
