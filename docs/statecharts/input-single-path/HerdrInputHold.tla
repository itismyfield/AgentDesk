---- MODULE HerdrInputHold ----
\* #8201 projection: held inputs on one live Bound herdr execution (design rev 5).
\* Refines HerdrBusyInput's "uncertain" phase for the herdr execution-nonce input hold
\* (runtime/herdr_input_holds/<nonce>) and the readiness reservation the same input consumed.
\* Value ranges come from the entry-point table in docs/design/8201-herdr-input-hold.design.md.
\*
\* Write   : first_input.rs `write` -> `hold` before the paste; composer.rs `when_idle` ->
\*           readiness `reserve` (Entry.pending) before the send.
\* Outcome : host_input.rs InputRun. Scenario:
\*   "enterRefused"  Indeterminate{confirmed:1, Refused} or Cancelled{confirmed:1}: paste in,
\*                   Enter never sent (the 11-16 incident, PaneUnverified).
\*   "loadSpike"     enterRefused, then the first captures fail under load and recover.
\*   "enterSendFail" Indeterminate{confirmed:1, Send}: Enter may have reached the pane.
\*   "pasteSendFail" Indeterminate{confirmed:0, Send}: the paste may have reached the pane.
\*   "personLeaves" / "personStays": a person types into the emptied composer.
\*   "personEdits"   a person edits our pasted text (append, whitespace, any change).
\*   "stashOther"    a person C-s parks our text, submits B, the stash returns.
\*   "unreadable"    the composer never reads.
\*   "secondHold"    the first hold resolves, a later input on the same execution is held too
\*                   and never reads (two holds, one execution nonce).
\*   "personSubmits" after our exact read a person presses Enter on our text before our keys.
\*   "unreadAfterKeys" the pane reads our text, then never reads its composer after our keys.
\*   "expiryScreen" varies the composer text and live chrome at receipt expiry.
\*   "expiryRestart" crashes before a short batch or after a batch leaves a framed prefix.
\* Rev 4: a v2 hold starts as send_outcome=in_flight before the first key; the write records
\* the final outcome after InputRun. A crash in between leaves in_flight.
\* Rev 5: a readable empty composer with no proof either way (rule 7: in_flight or
\* enter_send_failed) releases as "unconfirmed" after this hold's notice row is secured.
\* Windows are time only; they do not know whether a transcript record is still coming.
\* S1 (review 5 P1-1): a hold's one notice row is written once, so its text always says the
\* hold continues, the original may or may not have gone, and to resend if no reply follows.
\* Readers: first-input resolve, evidence watch, and the pass after a busy receipt.
EXTENDS Naturals
CONSTANTS Policy,    \* "before" | "fixed" (design rev 5) | "transcript"
          Scenario,
          Ends,      \* the execution ends while the later input waits (row end/terminate)
          Restart,   \* one dcserver restart: hold records survive, process memory does not
          Identity,  \* "digest" (hold v2) | "legacy" (v1 file: a time only, written pre-deploy)
          EnqFail,   \* the first notice enqueue fails once
          CrashWindow, \* "inFlight" (before the outcome record) | "afterRecord" | "any"
                       \* | "inFlightTwice" (first crash in flight, a second one anywhere)
                       \* | "inFlightOrReboot" (also observe changed identity after delivery)
          Mutant     \* "None" or one removed rule of the design
                     \* ("HeldOnlyNotice": the text depends on why the row was first written;
                     \*  "NoResidueClear": transcript expiry releases over our exact text;
                     \*  "KeepOnUnreadAfterKeys": an unread read after our keys keeps the hold;
                     \*  "FreshBasis": the watch takes its basis when armed, not from the pass)
VARIABLE h
vars == <<h>>

EnterMay == Scenario = "enterSendFail"
PasteMay == Scenario = "pasteSendFail"
TranscriptFiles == {"same", "earlierBoot", "sameBoot", "otherInode", "unknownTime"}
Keys == {"E", "h1", "h2"}
\* Notice dedupe key: the hold identity (design) or the bare execution nonce (mutant).
Key(r) == IF Mutant = "NonceKey" THEN "E" ELSE IF r.holdId = 1 THEN "h1" ELSE "h2"

Legacy == Identity = "legacy"
\* The fields a recorded hold starts with; a v1 hold is only met after the deploy restart.
Recorded(landed, pasted) ==
          [holdId |-> 1,
           composer |-> IF landed = "pending" \/ ~pasted THEN "empty" ELSE "ours",
           rendered |-> landed = "pending" \/ ~pasted,
           landed |-> landed,
           transcriptFile |-> "same", frameMatches |-> TRUE,
           sendStep |-> "recorded",          \* held | pasted | entered | recorded (durable)
           writer |-> FALSE,                 \* the write that owns the hold runs (memory)
           busy |-> FALSE, otherBusy |-> FALSE, otherUser |-> FALSE, stash |-> FALSE,
           hold |-> TRUE,
           reserved |-> FALSE,
           lock |-> FALSE,
           unsentProof |-> FALSE,            \* durable, monotonic
           cleanup |-> "none",               \* none | clearing | cleared (durable)
           keysSent |-> FALSE,               \* clear keys sent in this process (memory)
           clearReceipt |-> FALSE,           \* receipt window since the clearing record
           readable |-> Scenario # "unreadable",
           blind |-> FALSE,
           screenCase |-> "plain",
           preparation |-> "none",
           clearReady |-> FALSE,             \* exact batch plan (memory)
           prefixRecorded |-> FALSE,         \* framed prefix digest (durable)
           person |-> "none",
           pasteSettled |-> FALSE, receiptSettled |-> FALSE,
           origSubmits |-> IF landed = "pending" THEN 1 ELSE 0,
           disposition |-> "unknown",
           nxt |-> "queued", refusals |-> 0,
           unclear |-> 0,                    \* durable
           intent |-> FALSE,                 \* durable notice intent
           noticeWhy |-> "none",             \* durable: held | unconfirmed (first intent)
           guided |-> [i \in {1, 2} |-> FALSE], \* the row's text carries the resend guidance
           enqueued |-> FALSE,               \* durable: this hold's outbox row is recorded
           enqFails |-> 0,
           rows |-> {},                      \* outbox rows by key (persistent dedupe)
           sentFor |-> [i \in {1, 2} |-> 0],
           trigger |-> TRUE, watch |-> FALSE,
           arming |-> FALSE,                 \* the pass ended, its watch is not armed yet
           missed |-> FALSE,                 \* evidence changed since the pass (memory)
           humanDeleted |-> FALSE, merged |-> FALSE, releasedOnResidue |-> FALSE,
           overtaken |-> FALSE,              \* ghost: the original landed after a later input
           ended |-> FALSE, up |-> TRUE, restarts |-> 0]
\* v2 hold persisted before the first key (src/services/claude/herdr_turn/first_input.rs:313).
Init == IF Legacy
        THEN \E pasted \in (IF PasteMay THEN {TRUE, FALSE} ELSE {TRUE}) :
                h = Recorded("no", pasted)
        ELSE \E screenCase \in
             (CASE Scenario = "expiryScreen" -> {"currentWork", "effort", "modal", "busyFooter"}
                [] Scenario = "expiryRestart" -> {"shortPrefix", "framedPrefix"}
                [] OTHER -> {"plain"}) :
             h = [Recorded("no", FALSE) EXCEPT !.sendStep = "held", !.writer = TRUE,
                       !.composer = "empty", !.rendered = TRUE, !.reserved = TRUE,
                       !.screenCase = screenCase]

Live == h.up /\ ~h.ended
Resolving == Policy \in {"fixed", "transcript"}
\* The write holds the composer lock from resolve through the outcome record (A16). Without
\* it (mutant NoWriteLock) the resolver cannot tell a live write from a dead one, so it
\* measures the windows from the hold record and may judge while the write still runs.
Writing(r) == r.writer /\ r.sendStep # "recorded" /\ Mutant # "NoWriteLock"
InFlight == h.sendStep # "recorded"
\* Enter may have gone: a recorded enter_send_failed, or an outcome never recorded.
EnterMayNow == EnterMay \/ InFlight
Busy(r) == r.busy \/ r.otherBusy
CleanupBlocked(r) == r.screenCase \in {"modal", "busyFooter"}
\* The existing classifier: an unrendered paste reads empty; a stash does not show on Empty.
Existing(r) == IF ~r.readable THEN "unread"
               ELSE IF r.composer = "ours" /\ ~r.rendered THEN "empty"
               ELSE r.composer
\* Resolver: readability gate first (capture, layout, stash, footer, modal); a readable text
\* goes on to the exact-body check; Empty is Composer::Empty with draft_sighting Settled.
Shown(r) == IF r.stash /\ r.readable THEN "unread" ELSE Existing(r)

NoSettleOn == Mutant = "ResendNoSettle"
PasteOK == h.pasteSettled \/ NoSettleOn \/ (Mutant = "SkipPasteSettle" /\ h.unsentProof)
ReceiptOK == h.receiptSettled \/ NoSettleOn

Wake(r) == [r EXCEPT !.trigger = @ \/ (r.watch /\ (Mutant # "EmptyOnlyWake"
                                                    \/ Shown(r) = "empty")),
                     !.missed = @ \/ r.arming]

\* ---------------- environment ----------------
\* Pane rendering is an environment event observed at src/services/claude/herdr_turn/hold_resolve.rs:133.
Render == /\ h.composer = "ours" /\ ~h.rendered
          /\ h' = Wake([h EXCEPT !.rendered = TRUE])
\* Both windows start at the write's own key (paste, Enter); once no write runs (recorded, or
\* the writer died in a restart) nothing more is sent and the windows run from the record.
\* PasteWindow and ReceiptWindow correspond to src/services/claude/herdr_turn/hold_resolve.rs:102.
PasteWindow == /\ ~h.pasteSettled /\ (h.composer # "ours" \/ h.rendered)
               /\ (~h.writer \/ h.sendStep # "held" \/ Mutant = "NoWriteLock")
               /\ h' = Wake([h EXCEPT !.pasteSettled = TRUE])
ReceiptWindow == /\ ~h.receiptSettled
                 /\ (~h.writer \/ h.sendStep \in {"entered", "recorded"} \/ Mutant = "NoWriteLock")
                 /\ h' = Wake([h EXCEPT !.receiptSettled = TRUE])
\* External transcript append observed at src/services/claude/herdr_turn/hold_resolve.rs:339.
TranscriptWrite == /\ h.landed = "pending"
                   /\ h' = Wake([h EXCEPT !.landed = "yes", !.busy = TRUE])
\* TurnEnd and OtherTurnEnd change the Busy read at src/services/claude/herdr_turn/hold_resolve.rs:141.
TurnEnd == /\ h.busy /\ h.landed = "yes"
           /\ h' = Wake([h EXCEPT !.busy = FALSE, !.reserved = FALSE])
\* LoadSpike and LoadEnds model capture failure and recovery at src/services/claude/herdr_turn/hold_resolve.rs:133.
LoadSpike == /\ Scenario \in {"loadSpike", "secondHold"} /\ h.holdId = 1
             /\ h.readable /\ h.unclear = 0 /\ h.hold
             /\ h' = [h EXCEPT !.readable = FALSE]
LoadEnds == /\ ~h.readable /\ Scenario # "unreadable" /\ ~h.blind
            /\ h' = Wake([h EXCEPT !.readable = TRUE])
\* PersonTypes, PersonEdits, PersonLeaves, PersonStashSubmit and StashReturns change observations
\* classified by src/services/claude_tui/busy_inject.rs:408 and src/services/claude/herdr_turn/hold_resolve.rs:155.
PersonTypes == /\ Scenario \in {"personLeaves", "personStays"} /\ h.person = "none"
               /\ h.composer = "empty"
               /\ h' = Wake([h EXCEPT !.composer = "person", !.person = "typing"])
PersonEdits == /\ Scenario = "personEdits" /\ h.person = "none"
               /\ h.composer = "ours" /\ h.rendered
               /\ h' = Wake([h EXCEPT !.composer = "edited", !.person = "typing"])
PersonLeaves == /\ Scenario \in {"personLeaves", "personEdits"} /\ h.person = "typing"
                /\ h' = Wake([h EXCEPT !.composer = "empty", !.person = "gone",
                                       !.otherUser = TRUE])
PersonStashSubmit == /\ Scenario = "stashOther" /\ h.person = "none" /\ ~Busy(h)
                     /\ h.composer = "ours" /\ h.rendered
                     /\ h' = Wake([h EXCEPT !.composer = "empty", !.stash = TRUE,
                                            !.otherUser = TRUE, !.otherBusy = TRUE,
                                            !.person = "used"])
StashReturns == /\ h.stash /\ h.composer = "empty"
                /\ h' = Wake([h EXCEPT !.composer = "ours", !.stash = FALSE])
OtherTurnEnd == /\ h.otherBusy
                /\ h' = Wake([h EXCEPT !.otherBusy = FALSE, !.reserved = FALSE])
\* After our exact read (clearing recorded) and before our keys, a person submits our text.
\* The re-read checks for this race at src/services/claude/herdr_turn/hold_resolve.rs:203.
PersonSubmitsOurs == /\ Scenario = "personSubmits" /\ h.person = "none"
                     /\ h.composer = "ours" /\ h.cleanup = "clearing" /\ ~h.keysSent
                     /\ h' = Wake([h EXCEPT !.composer = "empty", !.landed = "pending",
                                            !.origSubmits = @ + 1, !.person = "used",
                                            !.overtaken = @ \/ h.nxt = "submitted"])
\* Rule 5b: the receipt window measured from the first empty read after the clearing record
\* (our keys, or a person's Enter). Process memory; a restart measures again (only longer).
\* Time only: it may end before a late transcript record (rev 5, review 4 P2-1).
\* src/services/claude/herdr_turn/hold_resolve.rs:171
ClearReceiptWindow == /\ h.cleanup # "none" /\ ~h.clearReceipt /\ h.composer = "empty"
                      /\ h' = Wake([h EXCEPT !.clearReceipt = TRUE])
\* A later input on the same execution meets its own unclear Enter; it never reads.
\* src/services/claude/herdr_turn/first_input.rs:313,346
SecondUncertain == /\ Scenario = "secondHold" /\ h.holdId = 1 /\ ~h.hold /\ Live
                   /\ h.nxt = "submitted" /\ ~Busy(h)
                   /\ h' = [h EXCEPT !.holdId = 2, !.hold = TRUE, !.composer = "ours",
                                     !.rendered = TRUE, !.landed = "no", !.reserved = TRUE,
                                     !.unsentProof = TRUE, !.cleanup = "none",
                                     !.keysSent = FALSE, !.readable = FALSE, !.blind = TRUE,
                                     !.disposition = "unknown", !.nxt = "queued",
                                     !.unclear = 0, !.intent = FALSE, !.enqueued = FALSE,
                                     !.noticeWhy = "none",
                                     !.trigger = TRUE, !.watch = FALSE,
                                     !.arming = FALSE, !.missed = FALSE,
                                     !.sendStep = "recorded", !.writer = FALSE,
                                     !.clearReceipt = FALSE,
                                     !.pasteSettled = TRUE, !.receiptSettled = TRUE]

\* ---------------- the write that created the hold ----------------
\* PasteKey and EnterKey split the plan at src/services/claude/herdr_turn/first_input.rs:264.
PasteKey == /\ h.up /\ h.writer /\ h.sendStep = "held"
            /\ \E landedPaste \in (IF PasteMay THEN {TRUE, FALSE} ELSE {TRUE}) :
                 h' = [h EXCEPT !.sendStep = "pasted",
                                !.composer = IF landedPaste THEN "ours" ELSE "empty",
                                !.rendered = ~landedPaste]
EnterKey == /\ h.up /\ h.writer /\ h.sendStep = "pasted"
            /\ \E landed \in (IF EnterMay /\ h.composer = "ours"
                               THEN {"no", "pending"} ELSE {"no"}) :
                 h' = [h EXCEPT !.sendStep = "entered", !.landed = landed,
                                !.composer = IF landed = "pending" THEN "empty" ELSE @,
                                !.rendered = IF landed = "pending" THEN TRUE ELSE @,
                                !.origSubmits = IF landed = "pending" THEN 1 ELSE @,
                                !.overtaken = @ \/ (landed = "pending" /\ h.nxt = "submitted")]
\* The final send_outcome is written atomically; an unsent outcome carries its proof.
\* src/services/claude/herdr_turn/first_input.rs:489
RecordOutcome == /\ h.up /\ h.writer /\ h.sendStep = "entered"
                 /\ h' = Wake([h EXCEPT !.sendStep = "recorded", !.writer = FALSE,
                                        !.unsentProof = ~EnterMay])

\* ---------------- existing paths ----------------
\* src/services/claude/herdr_turn/first_input.rs:305
StartBefore == /\ Policy = "before" /\ Live /\ ~Busy(h) /\ ~Writing(h)
               /\ h.nxt \in {"queued", "refused"}
               /\ h.hold
               /\ h' = [h EXCEPT !.refusals = @ + 1,
                                 !.nxt = IF h.nxt = "refused" THEN "retained" ELSE "refused"]
\* The transcript policy reads the screen only for a draft it can see: an unread one is no veto.
NoDraftSeen == Existing(h) = "empty" \/ (Policy = "transcript" /\ Existing(h) = "unread")
\* src/services/claude/herdr_turn/composer.rs `when_idle`
Paste == /\ Live /\ ~Busy(h) /\ ~CleanupBlocked(h) /\ ~Writing(h) /\ h.nxt \in {"queued", "held"}
         /\ ~h.hold /\ ~h.reserved /\ ~h.lock /\ NoDraftSeen
         /\ h' = [h EXCEPT !.nxt = "submitted",
                           !.merged = @ \/ h.composer \in {"ours", "edited", "person"}]
\* src/services/claude_tui/host_input/busy/herdr.rs `prepare`
BusyInject == /\ Live /\ h.busy /\ h.nxt = "queued" /\ NoDraftSeen
              /\ h' = [h EXCEPT !.nxt = "submitted",
                                !.merged = @ \/ h.composer \in {"ours", "edited", "person"}]
\* The execution-end abstraction removes its hold through src/services/claude/herdr_turn.rs:525.
End == /\ Ends /\ h.up /\ ~h.ended /\ ~Busy(h)
       /\ h' = [h EXCEPT !.ended = TRUE, !.hold = FALSE]
\* A process loss between the durable write and outcome at src/services/claude/herdr_turn/first_input.rs:313,346.
Crash == /\ Restart /\ h.up
         /\ h.restarts < (IF CrashWindow = "inFlightTwice" THEN 2 ELSE 1)
         /\ CASE CrashWindow \in {"inFlight", "inFlightTwice", "inFlightOrReboot"}
                  /\ h.restarts = 0 ->
                    h.sendStep # "recorded"
               [] CrashWindow = "inFlightTwice" -> TRUE
               [] CrashWindow = "afterRecord" -> h.sendStep = "recorded"
               [] OTHER -> TRUE
         /\ (Scenario # "expiryRestart"
             \/ (h.screenCase = "shortPrefix" /\ h.clearReady)
             \/ (h.screenCase = "framedPrefix" /\ h.composer = "prefix"))
         /\ h' = [h EXCEPT !.up = FALSE, !.restarts = @ + 1]
PersonReplacesPrefix == /\ ~h.up /\ h.screenCase = "shortPrefix" /\ h.composer = "ours"
                        /\ h' = [h EXCEPT !.composer = "bracket"]
\* The write registers the held front's watch after its pass (first_input.rs). Its basis is the
\* evidence the pass decided on, so a change in between wakes it (design), or the evidence read
\* when armed, which loses that change (mutant FreshBasis).
\* src/services/claude/herdr_turn/first_input.rs:362 and src/services/claude/herdr_turn/hold_resolve.rs:409.
Arm == /\ h.up /\ h.arming
       /\ h' = [h EXCEPT !.arming = FALSE, !.watch = TRUE, !.missed = FALSE,
                         !.trigger = @ \/ (h.missed /\ Mutant # "FreshBasis")]
\* On restart the hold survives (src/services/claude/herdr_turn/hold_record.rs:102).
\* "earlierBoot" represents a changed device, equal inode and known pre-boot record at
\* src/services/claude_tui/source_verify/renumber.rs:21. Other identity observations use the same path.
Boot == /\ ~h.up
        /\ (h.screenCase # "shortPrefix" \/ h.composer = "bracket")
        /\ LET mayChange == CrashWindow = "inFlightOrReboot" /\ h.sendStep = "entered"
                            /\ h.landed = "yes"
           IN \E source \in (IF mayChange THEN TranscriptFiles ELSE {"same"}),
                 exact \in (IF mayChange THEN BOOLEAN ELSE {TRUE}) :
                h' = [h EXCEPT !.up = TRUE, !.reserved = FALSE, !.lock = FALSE,
                              !.watch = FALSE, !.arming = FALSE, !.missed = FALSE,
                              !.keysSent = FALSE, !.writer = FALSE, !.clearReceipt = FALSE,
                              !.clearReady = FALSE,
                              !.trigger = TRUE, !.transcriptFile = source, !.frameMatches = exact]

\* ---------------- design: resolve where the hold is read ----------------
UnclearLimit == 2
Keep(r) == [r EXCEPT !.nxt = IF Mutant = "OpaqueFailure"
                             THEN (IF r.nxt = "queued" THEN "refused"
                                   ELSE IF r.nxt = "refused" THEN "retained" ELSE r.nxt)
                             ELSE (IF r.nxt = "queued" THEN "held" ELSE r.nxt),
                     !.refusals = IF Mutant = "OpaqueFailure" /\ r.nxt \in {"queued", "refused"}
                                  THEN @ + 1 ELSE @,
                     !.trigger = FALSE, !.watch = FALSE, !.arming = TRUE, !.missed = FALSE]
\* Self-retry runs until this hold's outbox row is durable (design) or only until the intent
\* is recorded (mutant StopOnIntent).
Retry(r) == IF Mutant = "NoSelfRetry" THEN FALSE
            ELSE IF Mutant = "StopOnIntent" THEN ~r.intent
            ELSE ~r.enqueued
\* Undecidable: count durably; at the limit record the notice intent (RecordIntent).
Bump(r) == LET u == IF r.unclear < UnclearLimit THEN r.unclear + 1 ELSE r.unclear
               k == [Keep(r) EXCEPT !.unclear = u, !.intent = @ \/ u >= UnclearLimit,
                                    !.noticeWhy = IF @ = "none" /\ u >= UnclearLimit
                                                  THEN "held" ELSE @]
           IN {[k EXCEPT !.trigger = Retry(k)]}
\* The transcript policy cannot see an unread composer, so only a readable residue counts there.
Unhold(r) == [r EXCEPT !.hold = FALSE, !.lock = FALSE,
                       !.releasedOnResidue = @ \/
                           ((Policy # "transcript" \/ (r.readable /\ ~CleanupBlocked(r)))
                            /\ (r.stash \/ r.composer \in {"ours", "edited", "prefix"}))]
\* src/services/claude/herdr_turn/hold_resolve.rs:310,320,339.
DeliveredSeen == \/ /\ Identity = "digest" /\ Mutant # "IgnoreTranscript"
                    /\ h.transcriptFile \in {"same", "earlierBoot"}
                    /\ h.landed = "yes" /\ h.frameMatches
                 \/ Mutant = "TimeReceipt" /\ (h.landed = "yes" \/ h.otherUser)
UnsentOK == Identity = "digest" /\ (h.unsentProof \/ Mutant = "ResendNoSettle"
                                     \/ (Mutant = "InFlightAsRefused" /\ InFlight))
\* Rule 5b's wait: after a clearing record the receipt window must pass first.
ClearWaitOK == h.cleanup = "none" \/ h.clearReceipt \/ Mutant = "SkipClearReceipt"
Settle(disp) == [h EXCEPT !.lock = TRUE,
                          !.reserved = IF Mutant = "NoSettleReservation" THEN @ ELSE FALSE,
                          !.disposition = disp,
                          !.origSubmits = IF Mutant = "ResendNoSettle" THEN @ + 1 ELSE @]
\* The old rule 3 gate: any non-empty composer (draft_sighting != Settled) is held.
Gated == Shown(h) = "unread"
         \/ (Mutant = "SightingGate" /\ Shown(h) \in {"ours", "edited", "person"})
\* An unconfirmed release: this hold's notice row first (intent -> enqueue -> record), then
\* the release unit. A crash anywhere keeps the hold file and resumes after boot.
ReleaseUnconfirmed == IF h.enqueued THEN {Settle("unconfirmed")}
                      ELSE {[h EXCEPT !.intent = TRUE, !.trigger = TRUE,
                                      !.noticeWhy = IF @ = "none" THEN "unconfirmed" ELSE @]}
ExactOurs == Shown(h) = "ours" /\ Identity = "digest" /\ (~EnterMayNow \/ ReceiptOK)

\* Expiry records its notice, then clears exact readable text while the composer can take keys.
\* Framed prefixes survive a restart; a short prefix can be read back only within the batch loop.
\* src/services/claude/herdr_turn/hold_resolve.rs `judge`, `own_frame_gone`.
ReceiptChoices ==
  CASE DeliveredSeen -> {Unhold([h EXCEPT !.disposition = "delivered"])}
    \* The 15 s receipt window also covers the 2 s paste settle, so a paste has rendered by then.
    [] ~h.receiptSettled \/ ~PasteOK -> {Keep(h)}
    [] ~h.enqueued -> {[h EXCEPT !.intent = TRUE, !.trigger = TRUE,
                                 !.noticeWhy = "unconfirmed"]}
    [] CleanupBlocked(h) -> {Settle("undelivered")}
    [] ExactOurs /\ Scenario = "expiryRestart" ->
           IF ~h.clearReady THEN
                {[h EXCEPT !.clearReady = TRUE, !.prefixRecorded = TRUE]}
           ELSE {[h EXCEPT !.composer = "prefix",
                           !.keysSent = TRUE, !.clearReady = FALSE]}
    [] h.prefixRecorded /\ h.composer = "prefix" ->
           {[h EXCEPT !.composer = "empty", !.keysSent = TRUE]}
    \* Keys only after a read of our exact text; the next pass reads the composer again.
    [] ExactOurs /\ Mutant # "NoResidueClear" ->
           {[h EXCEPT !.composer = "empty", !.keysSent = TRUE,
                      !.readable = @ /\ Scenario # "unreadAfterKeys",
                      !.blind = @ \/ Scenario = "unreadAfterKeys"]}
    [] Shown(h) = "unread" /\ h.keysSent /\ Mutant = "KeepOnUnreadAfterKeys" -> {Keep(h)}
    [] OTHER -> {Settle("undelivered")}

Choices ==
  \* src/services/claude/herdr_turn/hold_resolve.rs:141,148,151
  CASE Busy(h) -> {Keep(h)}
    \* src/services/claude/herdr_turn/hold_resolve.rs:145,281 requires complete evidence before release.
    [] DeliveredSeen -> {Unhold([h EXCEPT !.disposition = "delivered"])}
    [] Gated /\ Mutant # "ReleaseOnUnread" -> Bump(h)
    [] ~PasteOK -> {Keep(h)}
    \* Rule 5 uses durable unsent proof at src/services/claude/herdr_turn/hold_resolve.rs:171.
    [] Shown(h) \in {"empty", "unread"} /\ h.cleanup = "clearing" /\ h.keysSent ->
           {[h EXCEPT !.cleanup = "cleared",
                      !.unsentProof = IF Mutant = "OverwriteProof" THEN TRUE ELSE @]}
    \* 5b label: "undelivered" only when the empty composer is ours to explain (send outcome,
    \* or our confirmed keys); a clearing-phase empty may be a person's Enter -> unconfirmed.
    [] Shown(h) \in {"empty", "unread"} /\ UnsentOK /\ ClearWaitOK ->
           IF h.cleanup = "clearing" /\ Mutant # "LateTranscriptAfterClearReceipt"
           THEN ReleaseUnconfirmed ELSE {Settle("undelivered")}
    [] Shown(h) = "empty" /\ UnsentOK -> {Keep(h)}
    \* src/services/claude/herdr_turn/hold_resolve.rs:258
    [] Shown(h) \in {"empty", "unread"} /\ Identity = "legacy" -> {Settle("unknown")}
    [] Shown(h) = "empty" /\ ~ReceiptOK -> {Keep(h)}
    \* Rule 7 secures this hold's notice row before release at src/services/claude/herdr_turn/hold_resolve.rs:250.
    [] Shown(h) = "empty" /\ Identity = "digest" /\ Mutant # "InFlightKeep" ->
           ReleaseUnconfirmed
    [] Shown(h) = "ours" /\ Mutant = "ReleaseOnResidue" -> {Unhold(h)}
    \* Rule 8 records clearing with proof before keys at src/services/claude/herdr_turn/hold_resolve.rs:195.
    [] ExactOurs /\ h.cleanup = "none" ->
           {[h EXCEPT !.cleanup = "clearing",
                      !.unsentProof = IF Mutant = "OverwriteProof" THEN FALSE ELSE TRUE]}
    [] ExactOurs /\ h.cleanup = "clearing" ->
           {[h EXCEPT !.composer = "empty", !.keysSent = TRUE]}
    [] Shown(h) = "edited" /\ Mutant = "ShapeDelete" ->
           {[h EXCEPT !.composer = "empty", !.unsentProof = TRUE, !.humanDeleted = TRUE]}
    \* src/services/claude/herdr_turn/hold_resolve.rs:219
    [] OTHER -> Bump(h)

\* The next pass needs the armed watch's wake (or a boot); the pass that armed it has ended.
\* src/services/claude/herdr_turn/first_input.rs:302 and src/services/claude/herdr_turn/hold_resolve.rs:427.
Resolve == /\ Resolving /\ Live /\ h.hold /\ h.trigger /\ ~h.lock /\ ~Writing(h) /\ ~h.arming
           /\ \E n \in (IF Policy = "transcript" THEN ReceiptChoices ELSE Choices) : h' = n
\* src/services/claude/herdr_turn/hold_resolve.rs:291
Unlink == /\ h.lock /\ h.up
          /\ h' = Unhold(h)
\* EnqueueNotice: part of a resolver pass; outbox dedupe by key; may fail once. The row's text
\* is fixed when written: one text for every hold (design), or one per first reason (mutant).
\* src/services/claude/herdr_turn/hold_resolve.rs:240
EnqueueNotice == /\ Resolving /\ Live /\ h.hold /\ h.trigger /\ h.intent
                 /\ Key(h) \notin h.rows
                 /\ \/ h' = [h EXCEPT !.rows = @ \cup {Key(h)}, !.sentFor[h.holdId] = @ + 1,
                                     !.guided[h.holdId] = Mutant # "HeldOnlyNotice"
                                                          \/ h.noticeWhy = "unconfirmed"]
                    \/ /\ EnqFail /\ h.enqFails = 0
                       /\ h' = LET f == [h EXCEPT !.enqFails = 1]
                              IN [f EXCEPT !.trigger = Retry(f)]
\* RecordEnqueued: the row for this hold's key exists (new or returned by dedupe). The next
\* resolver pass ends the self-retry; a pending evidence wake is kept.
\* src/services/claude/herdr_turn/hold_resolve.rs:244
RecordEnqueued == /\ Resolving /\ Live /\ h.hold /\ h.intent /\ ~h.enqueued
                  /\ Key(h) \in h.rows
                  /\ h' = [h EXCEPT !.enqueued = TRUE]

\* The watch can leave the hold untouched at src/services/claude/herdr_turn/hold_resolve.rs:416.
Stay == UNCHANGED vars

Next == Render \/ PasteWindow \/ ReceiptWindow \/ TranscriptWrite \/ TurnEnd
        \/ LoadSpike \/ LoadEnds \/ PersonTypes \/ PersonEdits \/ PersonLeaves
        \/ PersonStashSubmit \/ StashReturns \/ OtherTurnEnd \/ SecondUncertain
        \/ PersonSubmitsOurs \/ ClearReceiptWindow
        \/ PasteKey \/ EnterKey \/ RecordOutcome \/ EnqueueNotice \/ RecordEnqueued
        \/ StartBefore \/ Paste \/ BusyInject \/ End \/ Crash \/ Boot
        \/ Resolve \/ Unlink \/ Arm \/ PersonReplacesPrefix \/ Stay

Fairness == /\ WF_vars(Render) /\ WF_vars(PasteWindow) /\ WF_vars(ReceiptWindow)
            /\ WF_vars(TranscriptWrite) /\ WF_vars(TurnEnd) /\ WF_vars(LoadEnds)
            /\ WF_vars(PersonLeaves) /\ WF_vars(StashReturns) /\ WF_vars(OtherTurnEnd)
            /\ WF_vars(SecondUncertain) /\ WF_vars(ClearReceiptWindow)
            /\ WF_vars(PasteKey) /\ WF_vars(EnterKey) /\ WF_vars(RecordOutcome)
            /\ WF_vars(EnqueueNotice) /\ WF_vars(RecordEnqueued)
            /\ WF_vars(StartBefore) /\ WF_vars(Paste) /\ WF_vars(BusyInject)
            /\ WF_vars(End) /\ WF_vars(Boot) /\ WF_vars(Resolve) /\ WF_vars(Unlink)
            /\ WF_vars(Arm) /\ WF_vars(PersonReplacesPrefix)
            /\ (Scenario # "expiryRestart" \/ WF_vars(Crash))
Spec == Init /\ [][Next]_vars /\ Fairness

PreparationInit == \E source \in {"idle", "running"}, screen \in {"plain", "staleFooter"} :
    h = [Recorded("no", FALSE) EXCEPT !.preparation = source, !.screenCase = screen]

PreparationExpires(settleStale) ==
    /\ h.preparation = "idle" /\ h.hold
    /\ (settleStale \/ h.screenCase = "plain")
    /\ h' = [Unhold(h) EXCEPT !.nxt = "retained"]

PreparationProof == /\ h.preparation = "running"
                    /\ h' = [h EXCEPT !.preparation = "proven"]
PreparationWake == /\ h.preparation = "proven" /\ h.hold
                   /\ h' = [Unhold(h) EXCEPT !.nxt = "held"]
PreparationSubmit == /\ h.preparation = "proven" /\ h.nxt = "held" /\ ~h.hold
                     /\ h' = [h EXCEPT !.nxt = "submitted", !.origSubmits = @ + 1,
                                       !.merged = @ \/ h.composer # "empty"]

ExpiryScreenNext(settleStale) ==
    IF h.preparation = "none" THEN Next
    ELSE PreparationExpires(settleStale) \/ PreparationProof \/ PreparationWake \/ PreparationSubmit \/ Stay

ExpiryScreenInit == Init \/ PreparationInit
ExpiryScreenFairness(settleStale) ==
    /\ (h.preparation = "none" => Fairness)
    /\ WF_vars(PreparationExpires(settleStale)) /\ WF_vars(PreparationProof)
    /\ WF_vars(PreparationWake) /\ WF_vars(PreparationSubmit)

ExpiryScreenBeforeSpec == ExpiryScreenInit /\ [][ExpiryScreenNext(FALSE)]_vars
                          /\ ExpiryScreenFairness(FALSE)
ExpiryScreenSpec == ExpiryScreenInit /\ [][ExpiryScreenNext(TRUE)]_vars
                    /\ ExpiryScreenFairness(TRUE)

\* ---------------- rules ----------------
TypeOK == /\ h.composer \in {"empty", "ours", "edited", "person", "prefix", "bracket"}
          /\ h.landed \in {"no", "pending", "yes"}
          /\ h.preparation \in {"none", "idle", "running", "proven"}
          /\ h.transcriptFile \in TranscriptFiles /\ h.frameMatches \in BOOLEAN
          /\ h.nxt \in {"queued", "held", "refused", "retained", "submitted"}
          /\ h.cleanup \in {"none", "clearing", "cleared"}
          /\ h.sendStep \in {"held", "pasted", "entered", "recorded"}
          /\ h.rows \subseteq Keys /\ h.holdId \in {1, 2}
          /\ h.origSubmits \in 0..2 /\ h.unclear \in 0..UnclearLimit
OriginalAtMostOnce == h.origSubmits <= 1
PreparationKeysRequireProof == h.preparation # "none" /\ h.origSubmits # 0 => h.preparation = "proven"
RunningPreparationKeepsHold == h.preparation = "running" => h.hold
NoPasteOverResidue == ~h.merged
NoHumanTextDeleted == /\ ~h.humanDeleted
                      /\ (h.screenCase = "shortPrefix" /\ h.up /\ h.restarts # 0
                          => h.composer = "bracket")
NoReleaseOnResidue == ~h.releasedOnResidue
CleanupKeysStayInComposer == CleanupBlocked(h) => ~h.keysSent
IdleScreenLaterInputStarts == (h.screenCase \in {"currentWork", "effort"}) ~> (h.nxt = "submitted")
RestartedPrefixCleared == (h.screenCase = "framedPrefix" /\ h.restarts = 1)
                          ~> (~h.hold /\ h.nxt = "submitted")
ReceiptExpiryNoticed == (Policy = "transcript" /\ h.disposition = "undelivered")
                         => (h.receiptSettled /\ h.enqueued /\ h.sentFor[h.holdId] = 1)
UndeliveredIsTrue == h.disposition = "undelivered" => h.landed = "no"
\* An unconfirmed release carries this hold's notice row (exactly one with NoticeAtMostOnce).
UnconfirmedNoticed == h.disposition = "unconfirmed" => h.sentFor[h.holdId] >= 1
\* An unconfirmed release's row tells the user the original may not have gone and to resend.
UnconfirmedNoticeGuides == h.disposition = "unconfirmed" => h.guided[h.holdId]
\* A later input never goes in ahead of the original (the original never lands after it).
OriginalNotOvertaken == ~h.overtaken
DeliveredIsTrue == h.disposition = "delivered" =>
    /\ h.landed = "yes" /\ h.frameMatches /\ h.transcriptFile \in {"same", "earlierBoot"}
\* HoldEventuallyReleased supplies progress; exact earlier-boot evidence needs no keys or notice.
RebootReceiptRecognized == (h.transcriptFile = "earlierBoot" /\ h.landed = "yes" /\ h.frameMatches) =>
    /\ ~h.keysSent /\ ~h.intent /\ (h.hold \/ h.disposition = "delivered")
\* Safety: at most one notice row per hold.
NoticeAtMostOnce == \A i \in {1, 2} : h.sentFor[i] <= 1
\* Liveness: the hold is eventually released while the execution stays alive.
HoldEventuallyReleased == <>(~h.hold)
\* Liveness: every hold is released or gets its own notice row.
HoldReleasedOrNoticed == h.hold ~> (~h.hold \/ h.sentFor[h.holdId] >= 1)
\* Liveness: our exact text, once readable, is cleaned up (or the composer changes).
ReadableOursCleaned == (h.hold /\ h.up /\ h.readable /\ ~h.stash /\ h.rendered
                        /\ h.composer = "ours" /\ Identity = "digest")
                       ~> (h.composer # "ours" \/ ~h.hold \/ ~h.readable)
\* Liveness: the later input starts a turn instead of being retained.
LaterInputStarts == <>(h.nxt = "submitted")
=============================================================================
