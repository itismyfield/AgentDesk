---- MODULE HerdrHandoffNonce ----
\* Companion to HerdrHandoffLaunch: what decides whether the herdr start after a tmux handoff
\* is refused. HerdrHandoffLaunch abstracts that outcome as AlwaysFails.
\* Start: "alive" tmux still runs at the switch, "killed" it was closed by kill-tmux first,
\* "failedcreate" an earlier herdr create left its marker and a pane that may still run.
\* ResumeLogged: the last tmux resume of the same transcript appended a binding record.
\* Direct: a launch judgment may run while the old tmux still runs (no journal close first).
\* Transcript: the file at the recorded path when judged. "same" the recorded (dev, ino);
\* "renumbered" the recorded inode on a device a host reboot renumbered, first record its own;
\* "rewritten" another inode naming the same session; "foreign" the recorded inode renumbered
\* but its first record names another session.
\* IdPolicy: "before" compares (dev, ino) exactly; "tmuxonly" admits a proven renumbering only after
\* the old tmux execution ended; "fixed" also after the binding's own Herdr execution was retired.
\* Start "herdrretired": the binding was logged by Herdr execution h1, whose row is Retired;
\* "herdrother": h1 logged it and may still run while the Retired row names another nonce h0;
\* "herdrlive": h1 logged it and may still run; the row names h1 Bound or Pending.
\* Verified: whether that Herdr record is a verified pin; a resume's own start logs a stat.
\* PinPolicy: "before" refuses an unverified Herdr record; "fixed" pins the recorded file once the
\* row names its execution Retired and the file's first record proves it.
\* Again: after a delivery the host reboots once more, retiring h2 and renumbering the volume again.
\* Start "deadresume": as "killed", but each resume's provider exits before its SessionStart; the
\* failed execution h2 rewrites marker, host kind and row, and the turn is retried. The exit may or may
\* not be seen by the SessionStart wait (seen); the next install counts the Retired never-started row.
\* Mutant "DeadBefore" has neither the retired-successor end proof nor the fresh start after two such
\* exits; "NoSuccessor" and "NoFresh" each drop one; "WaitCount" counts only exits the wait saw.
EXTENDS Naturals, TLC
CONSTANTS Policy, Mutant, Ascii, Start, ResumeLogged, Direct, Transcript, IdPolicy, Again,
          Verified, PinPolicy
VARIABLES tmux, herdrPane, marker, hostKind, recorded, journal, msg, captured, rebooted, taken,
          rowState, rowNonce, rounds, verified, deaths, succ, seen, told, fresh
dead == <<deaths, succ, seen, told, fresh>>
vars == <<tmux, herdrPane, marker, hostKind, recorded, journal, msg, captured, rebooted, taken,
          rowState, rowNonce, rounds, verified, dead>>
Dies == Start = "deadresume"
HerdrStart == Start \in {"herdrretired", "herdrother", "herdrlive"}

\* t0: the tmux execution that logged the latest record; t1: the tmux resume that replaced it;
\* h1: a failed herdr create; h2: the new herdr execution.
Init == /\ tmux = IF Start = "alive" THEN "alive" ELSE "ended"
        /\ herdrPane = IF Start \in {"failedcreate", "herdrother", "herdrlive"} THEN "alive" ELSE "none"
        /\ marker = IF Start = "failedcreate" \/ HerdrStart THEN "h1" ELSE "t1"
        /\ hostKind = CASE Start = "legacyunmarked" -> "absent"
                        [] Start = "failedcreate" \/ HerdrStart -> "herdr"
                        [] OTHER -> "tmux"
        /\ recorded = IF HerdrStart THEN "h1" ELSE IF ResumeLogged THEN "t1" ELSE "t0"
        /\ journal = "none" /\ msg = "queued" /\ captured = FALSE /\ rebooted = FALSE
        /\ taken = "none"
        /\ rowState = CASE Start = "legacyunmarked" -> "legacy"
                        [] Start = "herdrlive" -> "live"
                        [] HerdrStart -> "retired"
                        [] OTHER -> "none"
        /\ rowNonce = IF Start \in {"herdrretired", "herdrlive"} THEN "h1" ELSE "h0"
        /\ rounds = 1
        /\ verified = (HerdrStart /\ Verified)
        /\ deaths = 0 /\ succ = FALSE /\ seen = FALSE /\ told = 0 /\ fresh = FALSE

Mismatch == marker # recorded
\* The old execution the marker names is a tmux one that is proven gone.
TmuxEnded == hostKind = "tmux" /\ tmux = "ended"
\* The Retired row names a later execution whose own launch resumed the recorded session.
SuccessorRetired == rowState = "retired" /\ succ /\ Mutant \notin {"DeadBefore", "NoSuccessor"}
Spent == rowState = "retired" /\ succ /\ (seen \/ Mutant # "WaitCount")
Stale == Spent /\ deaths >= 1 /\ Mutant \notin {"DeadBefore", "NoFresh"}
Refused ==
    CASE Policy = "before" -> Mismatch
      [] Mutant = "NoEndProof" -> Mismatch /\ hostKind # "tmux"
      [] Mutant = "NoHostCheck" -> Mismatch /\ tmux # "ended"
      [] OTHER -> Mismatch /\ ~TmuxEnded /\ ~SuccessorRetired
\* A Retired row is written only for the confirmed-ended execution of its owner and nonce.
HerdrRetired == /\ (rowState = "retired" \/ Mutant = "IdNoRetired")
                /\ (rowNonce = recorded \/ Mutant = "IdNoNonce")
LegacyEnded == rowState = "legacy" /\ hostKind = "absent" /\ tmux = "ended"
EndProof == \/ TmuxEnded
            \/ SuccessorRetired
            \/ IdPolicy \in {"fixed", "rebootlegacy"} /\ HerdrRetired
            \/ IdPolicy = "rebootlegacy" /\ LegacyEnded
\* A tmux record has no hook event, so the legacy branch takes it unverified. A Herdr record needs a
\* verified pin, or the recovery pin of its Retired execution's own file (first record proves it).
PinOk == \/ verified \/ recorded \in {"t0", "t1"}
         \/ /\ PinPolicy = "fixed"
            /\ (rowState = "retired" \/ Mutant = "RecNoRetired")
            /\ (rowNonce = recorded \/ Mutant = "RecNoNonce")
            /\ Transcript \in {"same", "renumbered"}
\* The transcript check after the nonce check: only the recorded file passes, under its new
\* device number once the execution that logged the binding is proven ended.
IdentityOk ==
    \/ Transcript = "same"
    \/ /\ IdPolicy \in {"tmuxonly", "fixed", "rebootlegacy"}
       /\ (Transcript = "renumbered" \/ (Mutant = "IdNoOwn" /\ Transcript = "foreign")
           \/ (Mutant = "IdNoInode" /\ Transcript = "rewritten"))
       /\ (EndProof \/ Mutant = "IdNoEnd")
OtherAlive == tmux = "alive" \/ herdrPane = "alive"
\* The pinned close accepts a non-ASCII name only when the name check is fixed.
CloseWorks == Ascii \/ Policy = "fixed"

\* The input owner begins a journal for a Legacy front and closes the live pane first.
\* A Retired row is not a Legacy front, so no journal begins for it.
Begin == /\ msg = "queued" /\ journal = "none" /\ Start # "failedcreate" /\ ~HerdrStart
         /\ journal' = IF tmux = "ended" THEN "ended" ELSE "begun"
         /\ UNCHANGED <<tmux, herdrPane, marker, hostKind, recorded, msg, captured, rebooted, taken, rowState, rowNonce, rounds, verified, dead>>
Close == /\ journal = "begun" /\ CloseWorks
         /\ tmux' = "ended" /\ journal' = "ended"
         /\ UNCHANGED <<herdrPane, marker, hostKind, recorded, msg, captured, rebooted, taken, rowState, rowNonce, rounds, verified, dead>>
\* Kill-tmux ends the pane and leaves every marker in place.
KillTmux == /\ tmux = "alive" /\ tmux' = "ended"
            /\ UNCHANGED <<herdrPane, marker, hostKind, recorded, journal, msg, captured, rebooted, taken, rowState, rowNonce, rounds, verified, dead>>
Ready == \/ journal = "ended"
         \/ (Start = "failedcreate" \/ HerdrStart) /\ journal = "none"
         \/ Direct /\ journal # "ended"
Launch == /\ msg \in {"queued", "rejected"} /\ Ready
          /\ IF Stale THEN
                    /\ captured' = (captured \/ OtherAlive)
                    /\ marker' = "h2" /\ hostKind' = "herdr" /\ recorded' = "h2"
                    /\ msg' = "delivered" /\ journal' = "none"
                    /\ herdrPane' = "alive" /\ rowState' = "bound" /\ rowNonce' = "h2"
                    /\ fresh' = TRUE /\ told' = 1 /\ verified' = FALSE
                    /\ UNCHANGED <<tmux, taken, deaths, succ, seen>>
               ELSE IF ~PinOk \/ Refused \/ ~IdentityOk THEN
                    /\ msg' = "rejected"
                    /\ UNCHANGED <<tmux, herdrPane, marker, hostKind, recorded, journal, captured, taken,
                                   rowState, rowNonce, verified, dead>>
               ELSE IF Dies THEN
                    /\ captured' = (captured \/ OtherAlive) /\ taken' = Transcript
                    /\ marker' = "h2" /\ hostKind' = "herdr" /\ rowState' = "retired" /\ rowNonce' = "h2"
                    /\ msg' = "queued" /\ succ' = TRUE /\ seen' \in BOOLEAN
                    /\ deaths' = IF Spent THEN 1 ELSE 0
                    /\ UNCHANGED <<tmux, herdrPane, recorded, journal, verified, told, fresh>>
               ELSE
                    /\ captured' = (captured \/ OtherAlive) /\ taken' = Transcript
                    /\ marker' = "h2" /\ hostKind' = "herdr" /\ recorded' = "h2"
                    /\ msg' = "delivered" /\ journal' = "none"
                    /\ herdrPane' = "alive" /\ rowState' = "bound" /\ rowNonce' = "h2"
                    \* The new execution's own resume start is a stat of the same file.
                    /\ verified' = FALSE
                    /\ UNCHANGED <<tmux, dead>>
          /\ UNCHANGED <<rebooted, rounds>>
\* A rejected input is resent by the user and judged again from the same markers.
Resend == /\ msg = "rejected" /\ msg' = "queued"
          /\ UNCHANGED <<tmux, herdrPane, marker, hostKind, recorded, journal, captured, rebooted, taken, rowState, rowNonce, rounds, verified, dead>>
\* Restart without file cleanup: markers, the binding log and the journal stay; only memory is rebuilt.
\* Boot orphan sweep and partial marker writes are not modeled.
\* The transcript, its first record and the binding record are files, so a restart judges them alike.
Boot == /\ ~rebooted /\ rebooted' = TRUE
        /\ UNCHANGED <<tmux, herdrPane, marker, hostKind, recorded, journal, msg, captured, taken, rowState, rowNonce, rounds, verified, dead>>
\* A restart's reconnect logs a verified source only for a live listed execution, whose Bound row
\* takes the bound path and never this judgment, so it is not modeled.

\* Another host reboot: h2 ends, recovery retires its row and the volume is renumbered again.
Reboot == /\ Again /\ msg = "delivered" /\ rounds = 1
          /\ herdrPane' = "none" /\ rowState' = "retired" /\ msg' = "queued" /\ rounds' = 2
          /\ UNCHANGED <<tmux, marker, hostKind, recorded, journal, captured, rebooted, taken, rowNonce, verified, dead>>

Next == Begin \/ Close \/ KillTmux \/ Launch \/ Resend \/ Boot \/ Reboot
Spec == Init /\ [][Next]_vars /\ WF_vars(Begin) /\ WF_vars(Close) /\ WF_vars(Launch)
        /\ WF_vars(Reboot)
TypeOK == /\ tmux \in {"alive", "ended"} /\ herdrPane \in {"none", "alive"}
          /\ marker \in {"t1", "h1", "h2"} /\ hostKind \in {"tmux", "herdr", "absent"}
          /\ recorded \in {"t0", "t1", "h1", "h2"} /\ journal \in {"none", "begun", "ended"}
          /\ msg \in {"queued", "rejected", "delivered"}
          /\ taken \in {"none", "same", "renumbered", "rewritten", "foreign"}
          /\ rowState \in {"none", "legacy", "retired", "bound", "live"} /\ rowNonce \in {"h0", "h1", "h2"}
          /\ rounds \in 1..2 /\ verified \in BOOLEAN
          /\ deaths \in 0..1 /\ succ \in BOOLEAN /\ seen \in BOOLEAN /\ told \in 0..1 /\ fresh \in BOOLEAN
\* Safety: no launch takes the binding while another execution still runs.
NoCapture == ~captured
\* Safety: a launch resumes only the recorded transcript file, never another session's or inode.
OwnTranscript == taken \in {"none", "same", "renumbered"}
\* Liveness: the first message after the switch reaches the new herdr session.
Delivered == <> (msg = "delivered")
\* Liveness: a resume whose provider keeps exiting ends in a started turn, fresh only once told.
ResumeOrFresh == <> (msg = "delivered" /\ (fresh => told = 1))
\* Liveness: after the second reboot the next message reaches a new herdr session as well.
DeliveredAgain == <> (rounds = 2 /\ msg = "delivered")
ResumeSameTranscript ==
    (LegacyEnded /\ Transcript \in {"same", "renumbered"} /\ msg = "queued")
        ~> (msg = "delivered" /\ taken = Transcript)
====
