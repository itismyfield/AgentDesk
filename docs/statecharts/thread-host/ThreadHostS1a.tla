---------------------------- MODULE ThreadHostS1a ----------------------------
(* #8118 S1a: a thread's host is judged as two facts, the parent's policy and the
   execution this process judged. Written against 94f32aeacf plus the S1a change.

   Mode "Before" is main, "Rev3" is design revision 3 taken literally (every
   synchronous reader, the absence read included, reads a process cache that is
   empty after a restart), "After" is the S1a code.

   Entries come only from the design's entry table (design-hh-3 5.1, delta 4):
     OwnBootAbsent   own boot Herdr channel, row Missing or Retired, input after restart
     HerdrThread     Bound Herdr thread under a Herdr parent (journal and busy input)
     Unresolved      thread whose parent the boot view holds unresolved
     LeftChannel     channel no boot policy routes to Herdr                         *)
EXTENDS Naturals

CONSTANTS Mode, Entries

VARIABLES entry, row, turn, judged, journal, start, seen, at, restarts

vars == <<entry, row, turn, judged, journal, start, seen, at, restarts>>

Rows(e) == CASE e = "OwnBootAbsent" -> {"Missing", "Retired"}
             [] e \in {"HerdrThread", "HerdrNonceMismatch"} -> {"Bound"}
             [] OTHER               -> {"Missing", "Legacy"}

\* thread_host.rs parent_policy: boot exact, else the resolved parent's boot entry.
Policy == CASE entry = "OwnBootAbsent" -> "HerdrOwn"
            [] entry \in {"HerdrThread", "HerdrNonceMismatch"} -> "HerdrViaParent"
            [] entry = "Unresolved" -> "Unknown"
            [] OTHER -> "Unconfigured"

Thread == entry \in {"HerdrThread", "HerdrNonceMismatch"}

Init == /\ entry \in Entries
        /\ row \in Rows(entry)
        /\ turn = "None" /\ judged = "None"
        /\ journal = IF entry = "OwnBootAbsent" THEN "None" ELSE "Held"
        /\ start = IF entry = "OwnBootAbsent" THEN "Waiting" ELSE "None"
        /\ seen = "None" /\ at = "None" /\ restarts = 0

\* turn_host.rs for_turn -> resolve (:196-215 is_live_thread_endpoint): a thread is Herdr
\* only on a Bound row at its parent's endpoint. After records the answer (record_judged).
Judge == /\ Thread /\ Mode # "Reattach"
         /\ turn' = IF row = "Bound" THEN "Herdr" ELSE "Unconfigured"
         /\ judged' = IF Mode = "Before" THEN judged ELSE turn'
         /\ UNCHANGED <<entry, row, journal, start, seen, at, restarts>>

\* Process restart: the judged map is process memory (thread_host.rs JUDGED).
Restart == /\ (Thread \/ Mode = "Reattach") /\ restarts = 0
           /\ (turn # "None" \/ Mode = "Reattach")
           /\ turn' = "None" /\ judged' = "None" /\ restarts' = 1
           /\ UNCHANGED <<entry, row, journal, start, seen, at>>

\* What a synchronous reader of the current execution answers.
\* Before: session_hosts::herdr_endpoint(channel), the channel's own boot entry only.
\* After:  thread_host.rs current_execution_cached.
Cached == IF judged = "None" THEN "Unknown" ELSE judged
Reads == CASE Mode = "Before" -> IF entry = "OwnBootAbsent" THEN "Herdr" ELSE "Unconfigured"
           [] Mode = "Rev3"   -> Cached
           [] OTHER -> CASE Policy = "HerdrOwn" -> "Herdr"
                         [] Policy = "Unconfigured"     -> "Unconfigured"
                         [] Policy = "Unknown"  -> "Unknown"
                         [] OTHER               -> Cached

\* Owner busy input and delivery readers: busy_inject.rs:105 (#45), inject.rs:312 (#15),
\* inject/herdr.rs:48 (#13), herdr_bound.rs:18 (#11).
BusyInput == /\ (Thread \/ Mode = "Reattach") /\ seen = "None"
             /\ seen' = Reads
             /\ at' = IF Mode = "Reattach" /\ restarts = 3 THEN "attached" ELSE turn
             /\ UNCHANGED <<entry, row, turn, judged, journal, start, restarts>>

\* claude_handoff.rs:63-73 and recover :527: a journal on a channel that left Herdr is dropped.
\* Before: left = no own boot entry (:292). After: left = policy Unconfigured (thread_host.rs left_herdr).
Left == IF Mode = "Before" THEN entry # "OwnBootAbsent" ELSE Policy = "Unconfigured"
JournalCheck == /\ journal = "Held"
                /\ journal' = IF Left THEN "Dropped" ELSE "Kept"
                /\ UNCHANGED <<entry, row, turn, judged, start, seen, at, restarts>>

\* owner_input.rs:790-810 -> owner_input_start_wait.rs:40-65 -> unbound.rs:305-330.
\* Before/After read the boot entry: Missing -> HerdrFirstCreate, own Retired -> HerdrRetired,
\* presence Idle (live.rs:1042) and the start runs. Rev3 reads the empty cache: host_unresolved,
\* presence Unknown (live.rs:1044-1055), Wait::Watch observes again and nothing changes.
StartAbsent == /\ start = "Waiting" /\ Mode # "Rev3"
               /\ start' = "Started"
               /\ UNCHANGED <<entry, row, turn, judged, journal, seen, at, restarts>>
StartWatchAgain == /\ start = "Waiting" /\ Mode = "Rev3"
                   /\ UNCHANGED vars

VerifyBootParent ==
    /\ Mode = "Reattach" /\ restarts = 1 /\ Policy = "HerdrViaParent"
    /\ restarts' = 2
    /\ UNCHANGED <<entry, row, turn, judged, journal, start, seen, at>>

PublishExactThread ==
    /\ Mode = "Reattach" /\ restarts = 2 /\ entry = "HerdrThread" /\ row = "Bound"
    /\ restarts' = 3 /\ judged' = "Herdr" /\ seen' = "None" /\ at' = "None"
    /\ UNCHANGED <<entry, row, turn, journal, start>>

Next == Judge \/ Restart \/ BusyInput \/ JournalCheck \/ StartAbsent \/ StartWatchAgain
        \/ VerifyBootParent \/ PublishExactThread

Spec == Init /\ [][Next]_vars /\ WF_vars(Next)

\* A journal is dropped only on a channel whose policy is unconfigured; unknown is no departure.
JournalKept == journal = "Dropped" => Policy = "Unconfigured"
\* A reader answers what the turn host judged at the moment it read (`at`).
ConsumersAgree == (seen # "None" /\ at # "None") => seen = at
\* With nothing judged, a Bound Herdr thread is never read as unconfigured.
NoUnknownAsUnconfigured == (seen # "None" /\ at = "None" /\ row = "Bound") => seen # "Unconfigured"
\* Known gap, closed with the activation slice: after a restart a Bound Herdr thread reads
\* Unknown until its next turn judgement; boot restore does not seed the record.
BoundThreadSeenAfterRestart == (seen # "None" /\ row = "Bound") => seen = "Herdr"
\* An own boot Herdr channel with no execution starts its next input.
BootStartResolves == (start = "Waiting") ~> (start = "Started")

ReattachSpec == Spec /\ WF_vars(Restart) /\ WF_vars(VerifyBootParent)
                /\ WF_vars(PublishExactThread) /\ WF_vars(BusyInput)
NoForeignThreadPublication ==
    judged = "Herdr" => entry = "HerdrThread" /\ restarts = 3
AttachedThreadReadable == at = "attached" => seen = "Herdr" /\ turn = "None"
ExactThreadEventuallyPublished ==
    (entry = "HerdrThread" /\ restarts = 1) ~> (at = "attached" /\ seen = "Herdr")
=============================================================================
