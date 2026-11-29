---- MODULE HerdrSession ----
\* One Discord channel's Claude execution on a Herdr pane (HostKind::Herdr), across one dcserver
\* crash. AgentDesk main e8d94425a04867279ced4ec967e9d93df0d7ec0a.
\* `rec` is the channel's hosted_execution record (Postgres); pane ids are not derived from the
\* channel, so a pane nobody recorded cannot be found again. Each action cites its code.
EXTENDS Naturals

CONSTANTS HandoffPolicy, HandoffCases
VARIABLE handoff

VARIABLES
    srv,      \* "up" | "down"
    rec,      \* "legacy" | "pending" (no pane) | "placed" (pane, no evidence) | "evidenced" | "bound" | "retired"
    pane,     \* the recorded pane: "none" | "agent" (provider runs) | "shell" (provider exited) | "closed"
    fresh,    \* a pane this launch created and holds only in memory
    stray,    \* panes that may run an agent and that no record names
    launch,   \* in-memory launch: "idle" | "creating" | "placing" | "evidence"
    input,    \* "idle" | "pinned": the input gate judged the pane; the send follows
    landed,   \* "none" | "agent" | "shell": where the prompt of the step just taken landed
    closing,  \* operator closed the pane; the row is not retired yet
    crashes, lost, exits

sessionVars == <<srv, rec, pane, fresh, stray, launch, input, landed, closing, crashes, lost, exits>>
vars == <<sessionVars, handoff>>

SessionInit ==
    /\ srv = "up" /\ rec = "legacy" /\ pane = "none" /\ fresh = FALSE /\ stray = 0
    /\ launch = "idle" /\ input = "idle" /\ landed = "none" /\ closing = FALSE
    /\ crashes = 0 /\ lost = 0 /\ exits = 0

\* Durable Pending first, by CAS over a Legacy or Retired row only; a Pending, Bound or unreadable
\* row refuses the launch as Occupied (herdr_launch.rs:379-426, hosted_execution.rs:455-475).
\* A retired predecessor's pane is no longer named by the row.
StartLaunch ==
    /\ srv = "up" /\ launch = "idle" /\ input = "idle" /\ ~closing
    /\ rec \in {"legacy", "retired"}
    /\ rec' = "pending" /\ launch' = "creating" /\ pane' = "none"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, fresh, stray, input, closing, crashes, lost, exits>>

\* The create reply names the new pane (herdr_launch.rs:459-462).
CreateOk ==
    /\ launch = "creating"
    /\ fresh' = TRUE /\ launch' = "placing"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, rec, pane, stray, input, closing, crashes, lost, exits>>

\* The server may have acted with no usable reply: Pending stays, nothing is resent, adopted or
\* killed (herdr_launch.rs:190-194, 471-472).
CreateLost ==
    /\ launch = "creating" /\ lost < 1
    /\ stray' \in {stray, stray + 1} /\ launch' = "idle" /\ lost' = lost + 1
    /\ landed' = "none"
    /\ UNCHANGED <<srv, rec, pane, fresh, input, closing, crashes, exits>>

\* The request never left: no pane, and the launch retires its own Pending (herdr_launch.rs:467-469, 519-544).
CreateNotSent ==
    /\ launch = "creating"
    /\ rec' = "retired" /\ launch' = "idle"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, pane, fresh, stray, input, closing, crashes, lost, exits>>

\* Re-read the row, then record the pane on this nonce's Pending (herdr_launch.rs:484-496).
RecordPane ==
    /\ launch = "placing"
    /\ rec' = "placed" /\ pane' = "agent" /\ fresh' = FALSE /\ launch' = "evidence"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, stray, input, closing, crashes, lost, exits>>

\* The re-read or the CAS fails: the launch ends Indeterminate and the pane is not recorded
\* (herdr_launch.rs:485-496).
RecordPaneFails ==
    /\ launch = "placing" /\ lost < 1
    /\ fresh' = FALSE /\ stray' = stray + 1 /\ launch' = "idle" /\ lost' = lost + 1
    /\ landed' = "none"
    /\ UNCHANGED <<srv, rec, pane, input, closing, crashes, exits>>

\* Probe the pane's root shell and provider and store them as expected (herdr_launch.rs:504-516, 592-610).
RecordEvidence ==
    /\ launch = "evidence" /\ pane = "agent"
    /\ rec' = "evidenced" /\ launch' = "idle"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, pane, fresh, stray, input, closing, crashes, lost, exits>>

\* The probe finds no provider evidence: the launch still returns Launched with the gap, and the
\* row keeps its pane without evidence (herdr_launch.rs:511-516, 592-610).
EvidenceGap ==
    /\ launch = "evidence" /\ pane # "agent"
    /\ launch' = "idle"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, rec, pane, fresh, stray, input, closing, crashes, lost, exits>>

\* A later launch on a Pending that has a pane but no evidence only probes again; it never
\* creates a pane (herdr_launch.rs:349-378, claude/herdr_turn/never_attached.rs:11-27).
ProbeAgain ==
    /\ srv = "up" /\ launch = "idle" /\ rec = "placed" /\ pane = "agent"
    /\ rec' = "evidenced"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, pane, fresh, stray, launch, input, closing, crashes, lost, exits>>

\* The first attach binds the execution (claude/herdr_turn.rs:792 bind_pg; hosted_execution.rs:429-437).
Bind ==
    /\ srv = "up" /\ launch = "idle" /\ rec = "evidenced" /\ pane = "agent"
    /\ rec' = "bound"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, pane, fresh, stray, launch, input, closing, crashes, lost, exits>>

\* The input gate checks the exact execution: root shell and provider process
\* (claude/herdr_turn.rs:578-582 gate; session_host/herdr_gate.rs:411-431, 827-837, 901-937).
Pin ==
    /\ srv = "up" /\ launch = "idle" /\ input = "idle" /\ ~closing
    /\ rec = "bound" /\ pane = "agent"
    /\ input' = "pinned"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, rec, pane, fresh, stray, launch, closing, crashes, lost, exits>>

\* The send uses the pinned judgment and checks only the pane id and the server witness
\* (herdr_gate.rs:538-571, 940-960). A closed pane takes nothing.
Send ==
    /\ input = "pinned"
    /\ landed' = IF pane \in {"agent", "shell"} THEN pane ELSE "none"
    /\ input' = "idle"
    /\ UNCHANGED <<srv, rec, pane, fresh, stray, launch, closing, crashes, lost, exits>>

\* Claude exits; the pane stays open at its root shell (the command was typed into a shell,
\* herdr_launch.rs:303-316).
ProviderExits ==
    /\ pane = "agent" /\ exits < 1
    /\ pane' = "shell" /\ exits' = exits + 1
    /\ landed' = "none"
    /\ UNCHANGED <<srv, rec, fresh, stray, launch, input, closing, crashes, lost>>

\* A missing pane proves end. A remaining shell needs recorded execution evidence
\* (session_host/herdr_gate.rs:973-995, herdr_launch/retire.rs:98-124).
RowEnd ==
    /\ srv = "up" /\ launch = "idle" /\ input = "idle" /\ ~closing
    /\ ((rec \in {"evidenced", "bound"} /\ pane = "shell")
        \/ (rec \in {"placed", "evidenced", "bound"} /\ pane = "closed"))
    /\ rec' = "retired"
    /\ landed' = "none"
    /\ UNCHANGED <<srv, pane, fresh, stray, launch, input, closing,
                   crashes, lost, exits>>

\* Operator terminate: one fresh judgment and one close; then the row is retired
\* (termination_audit/host_terminate.rs:116-133, herdr_gate.rs:451-491, herdr_terminate.rs:183-197).
OperatorClose ==
    /\ srv = "up" /\ launch = "idle" /\ input = "idle" /\ ~closing
    /\ rec = "bound" /\ pane \in {"agent", "shell"}
    /\ pane' = "closed" /\ closing' = TRUE
    /\ landed' = "none"
    /\ UNCHANGED <<srv, rec, fresh, stray, launch, input, crashes, lost, exits>>

OperatorRetire ==
    /\ closing
    /\ rec' = "retired" /\ closing' = FALSE
    /\ landed' = "none"
    /\ UNCHANGED <<srv, pane, fresh, stray, launch, input, crashes, lost, exits>>

\* dcserver dies: the launch, a pinned judgment and the pane id it held in memory are lost.
\* A create in flight may still have made a pane. Herdr panes and the row survive.
Crash ==
    /\ srv = "up" /\ crashes < 1
    /\ srv' = "down" /\ crashes' = crashes + 1
    /\ launch' = "idle" /\ input' = "idle" /\ closing' = FALSE /\ fresh' = FALSE
    /\ stray' \in IF fresh THEN {stray + 1}
                  ELSE IF launch = "creating" THEN {stray, stray + 1} ELSE {stray}
    /\ landed' = "none"
    /\ UNCHANGED <<rec, pane, lost, exits>>

\* Restart reconcile only reads: it compares the stored record with the exact pane and never
\* writes, adopts, relaunches or closes (recovery_engine/host_reconcile.rs:1-2, 94-99).
Boot ==
    /\ srv = "down"
    /\ srv' = "up"
    /\ landed' = "none"
    /\ UNCHANGED <<rec, pane, fresh, stray, launch, input, closing, crashes, lost, exits>>

SessionNextWith(Ending) ==
    \/ StartLaunch \/ CreateOk \/ CreateLost \/ CreateNotSent
    \/ RecordPane \/ RecordPaneFails
    \/ RecordEvidence \/ EvidenceGap \/ ProbeAgain \/ Bind \/ Pin \/ Send
    \/ ProviderExits \/ Ending \/ OperatorClose \/ OperatorRetire \/ Crash \/ Boot
SessionNext == SessionNextWith(RowEnd)


\* Rules the reader agreed to.
\* A prompt reaches only the recorded provider, never the shell left in its pane.
PromptOnlyToAgent == landed \in {"none", "agent"}
\* Every pane that may run an agent for the channel is the one the row names, or one a running
\* launch is about to record.
NoOrphanPane == stray = 0
\* The channel never has two agent panes.
NoDuplicatePane == (IF pane = "agent" THEN 1 ELSE 0) + (IF fresh THEN 1 ELSE 0) + stray <= 1
\* Once no launch or terminate is running, the row never names a closed pane, and never sits
\* Pending without a pane.
RowMatchesPane ==
    (srv = "up" /\ launch = "idle" /\ ~closing) =>
        /\ rec # "pending"
        /\ (rec \in {"placed", "evidenced", "bound"} => pane # "closed")

\* Codex direct-TUI handoff, design contract on main 289f41b1. Identity abstracts the
\* server generation, pane, provider/owner, process birth and launch nonce tuple.
HInitial(c) ==
    [case |-> c, origin |-> IF c \in {"hint", "marker_changed"} THEN "start" ELSE "person",
     busy |-> c = "queue", step |-> "admit", identity |-> "old", pin |-> "none",
     legacy |-> IF c \in {"hint", "person", "marker_changed"} THEN "absent"
                ELSE IF c = "unknown" THEN "unknown"
                ELSE IF c = "shell" THEN "shell" ELSE "live",
     hint |-> TRUE, marker |-> "old", snapshot |-> "old",
     queue |-> "queued", raw |-> "queue", attempt |-> "none", result |-> "none",
     literal |-> 0, enter |-> 0, draft |-> "empty", edited |-> FALSE,
     wrong |-> FALSE, wrongDraft |-> FALSE, literalDraft |-> FALSE, busyWrite |-> FALSE, afterCancel |-> FALSE,
     swapped |-> FALSE, superseded |-> FALSE, ended |-> FALSE,
     failures |-> 0, wakes |-> 0, creates |-> 0, effects |-> 0,
     notified |-> FALSE, foreignCleanup |-> FALSE]

HInit == \E c \in HandoffCases : handoff = HInitial(c)
HCurrent == handoff.identity = handoff.pin /\ ~handoff.superseded
HWriteReady == HCurrent /\ handoff.legacy = "live" /\ ~handoff.busy
HLiteralReady == HWriteReady /\ handoff.draft = "empty"
HEnterReady == HWriteReady /\ handoff.draft = "/exit"

\* owner_input.rs:859-864: only non-person kept starts consult start_waits.
HAdmission ==
    /\ srv = "up" /\ handoff.step = "admit"
    /\ handoff' = [handoff EXCEPT
        !.step = IF HandoffPolicy = "r1" /\ handoff.hint /\ handoff.origin = "start"
                 THEN "stuck"
                 ELSE IF handoff.legacy = "absent" THEN "clean" ELSE "observe",
        !.pin = handoff.identity,
        !.ended = handoff.legacy = "absent"]

\* Two Opaque failures leave raw custody retained, but lose automatic resumption.
\* queued_head/v2/start_failure.rs:81; this is not a claim that the bytes disappear.
HObserve ==
    /\ srv = "up" /\ handoff.step = "observe"
    /\ handoff' = IF handoff.case \in {"unsupported", "unknown", "shell"}
       THEN [handoff EXCEPT !.step = "notice", !.queue = "refused", !.raw = "retained"]
       ELSE IF handoff.busy
       THEN IF HandoffPolicy = "r1"
            THEN [handoff EXCEPT !.failures = @ + 1,
                  !.step = IF handoff.failures = 1 THEN "wait" ELSE "observe",
                  !.queue = IF handoff.failures = 1 THEN "manual_retry" ELSE "queued",
                  !.raw = IF handoff.failures = 1 THEN "retained" ELSE "queue"]
            ELSE [handoff EXCEPT !.step = "wait", !.queue = "waiting"]
       ELSE [handoff EXCEPT !.step = "literal", !.attempt = "literal_intent"]

\* Proposed compare-and-write port: check and physical write are one abstract step.
\* Implementation must prove that fence; LegacyTmuxGate supplies no such authority.
HLiteral ==
    /\ srv = "up" /\ handoff.step = "literal"
    /\ HandoffPolicy = "r1" \/ HLiteralReady
    /\ handoff' = [handoff EXCEPT !.literal = @ + 1, !.draft = IF @ = "empty" THEN "/exit" ELSE "human/exit",
         !.wrong = @ \/ ~HCurrent \/ handoff.legacy # "live",
         !.literalDraft = @ \/ handoff.draft # "empty", !.busyWrite = @ \/ handoff.busy, !.afterCancel = @ \/ handoff.superseded,
         !.attempt = "literal_written", !.step = "arm_enter"]

HArmEnter ==
    /\ srv = "up" /\ handoff.step = "arm_enter"
    /\ HandoffPolicy = "r1" \/ HEnterReady
    /\ handoff' = [handoff EXCEPT !.attempt = "enter_intent", !.step = "enter"]

HEnter ==
    /\ srv = "up" /\ handoff.step = "enter"
    /\ HandoffPolicy = "r1" \/ HEnterReady
    /\ handoff' = [handoff EXCEPT !.enter = @ + 1,
         !.wrong = @ \/ ~HCurrent \/ handoff.legacy # "live",
         !.busyWrite = @ \/ handoff.busy, !.wrongDraft = @ \/ handoff.draft # "/exit",
         !.afterCancel = @ \/ handoff.superseded, !.attempt = "entered",
         !.result = "unconfirmed", !.step = "wait", !.queue = "waiting"]

\* A same-name replacement can occur before either write or before successor creation.
HReplace ==
    /\ srv = "up" /\ handoff.case = "target" /\ ~handoff.swapped
    /\ handoff.step \in {"literal", "arm_enter", "enter", "clean", "wake", "create"}
    /\ handoff' = [handoff EXCEPT !.identity = "other", !.legacy = "live", !.swapped = TRUE]

HDraftChanges ==
    /\ srv = "up" /\ handoff.case = "target" /\ ~handoff.edited
    /\ handoff.step \in {"literal", "arm_enter", "enter"}
    /\ handoff' = [handoff EXCEPT !.draft = "human", !.edited = TRUE]

HBusyAppears ==
    /\ srv = "up" /\ handoff.case = "target" /\ ~handoff.edited /\ ~handoff.busy
    /\ handoff.step \in {"literal", "arm_enter", "enter"}
    /\ handoff' = [handoff EXCEPT !.busy = TRUE, !.edited = TRUE]

HMarkerChanges ==
    /\ srv = "up" /\ handoff.case = "marker_changed" /\ handoff.step = "clean"
    /\ handoff.marker = "old"
    /\ handoff' = [handoff EXCEPT !.marker = "other"]

HCancel ==
    /\ srv = "up" /\ handoff.case = "cancel" /\ ~handoff.superseded
    /\ handoff.step \in {"observe", "literal", "arm_enter", "enter", "wait", "clean", "wake", "create"}
    /\ handoff' = [handoff EXCEPT !.superseded = TRUE]

HHalt ==
    /\ srv = "up" /\ HandoffPolicy = "r2"
    /\ handoff.step \notin {"done", "notice", "recover", "created", "placing", "evidence", "binding", "deliver"}
    /\ handoff.superseded
       \/ (handoff.step = "literal" /\ ~HLiteralReady)
       \/ (handoff.step \in {"arm_enter", "enter"} /\ ~HEnterReady)
       \/ (handoff.step \in {"clean", "wake", "create"} /\ ~HCurrent)
       \/ (handoff.step = "clean" /\ handoff.marker # handoff.snapshot)
    /\ handoff' = [handoff EXCEPT !.step = "notice", !.queue = "refused", !.raw = "retained",
         !.result = IF handoff.literal > 0 THEN "unclear" ELSE "untouched"]

\* Environment assumption for progress: this exact old execution eventually ends.
\* In restart-after-intent/no-write cases this requires an external end, not a replay.
HLegacyEnds ==
    /\ srv = "up" /\ handoff.step = "wait" /\ handoff.legacy = "live"
    /\ handoff.identity = handoff.pin /\ ~handoff.superseded
    /\ handoff' = [handoff EXCEPT !.legacy = "absent"]

HBusyClears ==
    /\ srv = "up" /\ handoff.case = "queue" /\ handoff.step = "wait" /\ handoff.busy
    /\ handoff' = [handoff EXCEPT !.busy = FALSE]
HReadyAgain ==
    /\ srv = "up" /\ handoff.step = "wait" /\ handoff.queue = "waiting"
    /\ handoff.attempt = "none" /\ HWriteReady
    /\ handoff' = [handoff EXCEPT !.step = "observe"]

HConfirmEnded ==
    /\ srv = "up" /\ handoff.step = "wait" /\ handoff.legacy = "absent"
    /\ handoff.queue = "waiting" /\ HCurrent
    /\ handoff' = [handoff EXCEPT !.ended = TRUE, !.step = "clean"]

\* Absent here means session Missing plus no process registry hit, not a dead pane.
\* Marker equality abstracts canonical+legacy file identity/bytes and owner witnesses.
HCleanHint ==
    /\ srv = "up" /\ handoff.step = "clean" /\ HCurrent
    /\ handoff.legacy = "absent" /\ handoff.marker = handoff.snapshot
    /\ handoff' = [handoff EXCEPT
         !.hint = IF HandoffPolicy = "r2" THEN FALSE ELSE @,
         !.foreignCleanup = @ \/ (HandoffPolicy = "r2" /\ (handoff.marker # handoff.snapshot \/ ~HCurrent)),
         !.step = IF HandoffPolicy = "r2" THEN "wake" ELSE "create"]

\* One durable logical wake token; recovery may redeliver its idempotent notification.
HWake ==
    /\ srv = "up" /\ handoff.step = "wake" /\ HCurrent
    /\ handoff' = [handoff EXCEPT !.wakes = 1, !.queue = "queued", !.step = "create"]

HNotice ==
    /\ srv = "up" /\ handoff.step = "notice"
    /\ handoff' = [handoff EXCEPT !.notified = TRUE, !.step = "done"]

\* Reuse the existing durable Pending/create/record/bind actions after handoff only.
HCreate ==
    /\ handoff.step = "create" /\ handoff.ended /\ HCurrent
    /\ handoff.legacy = "absent" /\ (~handoff.hint \/ HandoffPolicy = "r1")
    /\ StartLaunch
    /\ handoff' = [handoff EXCEPT !.creates = @ + 1, !.hint = FALSE, !.step = "created"]
HCreated == handoff.step = "created" /\ CreateOk /\ handoff' = [handoff EXCEPT !.step = "placing"]
HPlaced == handoff.step = "placing" /\ RecordPane /\ handoff' = [handoff EXCEPT !.step = "evidence"]
HEvidenced == handoff.step = "evidence" /\ RecordEvidence /\ handoff' = [handoff EXCEPT !.step = "binding"]
HBound == handoff.step = "binding" /\ Bind /\ handoff' = [handoff EXCEPT !.step = "deliver"]
HDeliver ==
    /\ srv = "up" /\ handoff.step = "deliver" /\ rec = "bound" /\ pane = "agent"
    /\ handoff' = [handoff EXCEPT !.effects = @ + 1, !.queue = "delivered", !.raw = "delivered", !.step = "done"]

HCrash ==
    /\ handoff.case = "restart" /\ rec = "legacy"
    /\ handoff.step \in {"literal", "arm_enter", "enter", "wait", "clean", "wake", "create"}
    /\ Crash
    /\ handoff' = [handoff EXCEPT !.step = "recover", !.queue = "waiting"]
HBoot ==
    /\ handoff.step = "recover" /\ Boot
    /\ handoff' = [handoff EXCEPT
         !.step = IF handoff.ended THEN "clean" ELSE IF handoff.attempt = "none" THEN "admit" ELSE "wait"]

HSteps == HAdmission \/ HObserve \/ HLiteral \/ HArmEnter \/ HEnter \/ HReplace
       \/ HDraftChanges \/ HBusyAppears \/ HMarkerChanges \/ HCancel \/ HHalt \/ HLegacyEnds
       \/ HBusyClears \/ HReadyAgain \/ HConfirmEnded \/ HCleanHint \/ HWake \/ HNotice \/ HDeliver
HandoffNext == (HSteps /\ UNCHANGED sessionVars)
       \/ HCreate \/ HCreated \/ HPlaced \/ HEvidenced \/ HBound \/ HCrash \/ HBoot
Init == SessionInit /\ HInit
Next == IF HandoffPolicy = "off" THEN SessionNext /\ UNCHANGED handoff ELSE HandoffNext
Spec == Init /\ [][Next]_vars
HandoffSpec == Init /\ [][HandoffNext]_vars
       /\ WF_vars(HandoffNext) /\ WF_vars(HLegacyEnds /\ UNCHANGED sessionVars)

NoWrongExecutionExit == ~handoff.wrong
NoUnexpectedEnter == ~handoff.wrongDraft
NoLiteralIntoDraft == ~handoff.literalDraft
NoBusyExit == ~handoff.busyWrite
NoExitReplay == handoff.literal <= 1 /\ handoff.enter <= 1
NoAfterCancel == ~handoff.afterCancel
NoForeignHintCleanup == ~handoff.foreignCleanup
NoDuplicateExecution ==
    (IF handoff.legacy = "live" THEN 1 ELSE 0)
    + (IF pane = "agent" THEN 1 ELSE 0) + (IF fresh THEN 1 ELSE 0) + stray <= 1
NoPrematureSuccessor == handoff.creates > 0 => handoff.ended /\ handoff.legacy = "absent"
NoDuplicateOriginal == handoff.creates <= 1 /\ handoff.effects <= 1 /\ handoff.wakes <= 1
NoSilentLoss ==
    /\ handoff.raw \in {"queue", "retained", "delivered"}
    /\ (handoff.raw = "delivered" => handoff.effects = 1)
    /\ (handoff.queue = "refused" => handoff.raw = "retained")
    /\ (handoff.step = "done" => handoff.queue = "delivered" \/ (handoff.queue = "refused" /\ handoff.notified))
HandoffProgress == <> (handoff.queue = "delivered" \/ (handoff.queue = "refused" /\ handoff.notified))


\* Marker-only cleanup uses the existing handoff variable, independently of the
\* deferred exit/journal specification. Lookup kind is evidence, not a Boolean.
AInitial(c) ==
    [case |-> c, phase |-> IF c \in {"outbox_only", "boot_transient", "boot_permanent"} THEN "boot" ELSE "observe",
     lookup |-> IF c = "missing" THEN "Missing" ELSE IF c = "retired" THEN "Retired" ELSE "Legacy",
     owner |-> c # "owner_unknown", probe |-> c # "probe_error",
     canonical |-> c # "outbox_only", alias |-> c # "outbox_only",
     snapshot |-> TRUE, front |-> TRUE, epoch |-> TRUE, fence |-> FALSE,
     intent |-> c \in {"boot_transient", "boot_permanent"}, committed |-> c = "outbox_only",
     outbox |-> c = "outbox_only", acknowledged |-> FALSE,
     up |-> c \notin {"outbox_only", "boot_transient", "boot_permanent"}, disturbed |-> FALSE, faulted |-> FALSE,
     controller |-> c \notin {"outbox_only", "boot_transient", "boot_permanent"}, failures |-> 0, resume |-> "recover",
     failAt |-> IF c \in {"partial", "unlink_permanent"} THEN "unlink_alias"
               ELSE IF c \in {"commit_transient", "commit_permanent"} THEN "commit"
               ELSE IF c = "intent_transient" THEN "intent"
               ELSE IF c \in {"boot_transient", "boot_permanent"} THEN "recover" ELSE "none",
     failLeft |-> IF c \in {"unlink_permanent", "commit_permanent", "boot_permanent"} THEN 3
                 ELSE IF c \in {"partial", "commit_transient", "intent_transient", "boot_transient"} THEN 1 ELSE 0,
     restarted |-> FALSE, contested |-> FALSE, proof |-> FALSE,
     raw |-> IF c = "outbox_only" THEN "settled" ELSE "queued",
     notified |-> FALSE, deletes |-> 0, unsafeDeletes |-> 0, wakes |-> 0,
     grants |-> 0, creates |-> 0, prompts |-> 0]
AInit == \E c \in HandoffCases : handoff = AInitial(c)
AOwned == handoff.owner /\ handoff.probe /\ handoff.snapshot
AFront == handoff.front /\ handoff.epoch
AValid == AOwned /\ AFront /\ handoff.lookup \in {"Missing", "Legacy"}
AHoldsInput == handoff.raw = "queued" \/ handoff.intent \/ handoff.outbox

AObserve ==
    /\ handoff.up /\ handoff.phase = "observe"
    /\ handoff' = [handoff EXCEPT
         !.phase = IF AValid THEN "intent" ELSE "notice",
         !.fence = AValid]
\* The queue intent is committed before the first unlink. Unlink is idempotent
\* only for this intent's recorded paths and exact unchanged witnesses.
AIoReady == handoff.phase # handoff.failAt \/ handoff.failLeft = 0
AIntent ==
    /\ handoff.phase = "intent" /\ handoff.up /\ handoff.fence /\ AIoReady
    /\ handoff' = [handoff EXCEPT !.intent = TRUE, !.fence = FALSE, !.phase = "recheck"]
ARecheck ==
    /\ handoff.up /\ handoff.phase = "recheck" /\ handoff.intent
    /\ handoff' = [handoff EXCEPT !.fence = AValid,
         !.phase = IF AValid THEN "unlink_canonical" ELSE "notice"]
AUnlinkCanonical ==
    /\ handoff.up /\ handoff.phase = "unlink_canonical" /\ handoff.fence /\ AValid
    /\ handoff' = [handoff EXCEPT !.canonical = FALSE,
         !.deletes = @ + (IF handoff.canonical THEN 1 ELSE 0),
         !.unsafeDeletes = @ + (IF AValid /\ handoff.fence THEN 0 ELSE 1), !.phase = "unlink_alias"]
AUnlinkAlias ==
    /\ handoff.up /\ handoff.phase = "unlink_alias" /\ handoff.fence /\ AValid /\ AIoReady
    /\ handoff' = [handoff EXCEPT !.alias = FALSE,
         !.deletes = @ + (IF handoff.alias THEN 1 ELSE 0),
         !.unsafeDeletes = @ + (IF AValid /\ handoff.fence THEN 0 ELSE 1), !.phase = "commit"]
\* A failing step retains its existing callback future. Losing that controller
\* is the mutant; no future wake or fresh input is assumed for a continuation.
APartialUnlink ==
    /\ handoff.up /\ handoff.controller /\ handoff.phase = handoff.failAt /\ handoff.failLeft > 0
    /\ handoff' = [handoff EXCEPT !.faulted = TRUE, !.fence = FALSE,
         !.failLeft = IF HandoffPolicy = "a-no-retry-budget" THEN @ ELSE @ - 1,
         !.failures = IF @ < 3 THEN @ + 1 ELSE @,
         !.resume = IF handoff.phase = "intent" THEN "observe" ELSE "recover",
         !.controller = HandoffPolicy # "a-no-retry-controller",
         !.phase = IF handoff.failures = 2 /\ HandoffPolicy # "a-no-retry-budget"
                   THEN "notice" ELSE "retry_wait"]
ARetryContinue ==
    /\ handoff.up /\ handoff.controller /\ handoff.phase = "retry_wait"
    /\ (handoff.failures < 3 \/ HandoffPolicy = "a-no-retry-budget")
    /\ handoff' = [handoff EXCEPT !.phase = handoff.resume]
ACommit ==
    /\ handoff.up /\ handoff.phase = "commit" /\ AValid /\ AIoReady
    /\ ~handoff.canonical /\ ~handoff.alias
    /\ handoff' = [handoff EXCEPT !.committed = TRUE, !.fence = FALSE, !.phase = "outbox"]
\* Receipt commit and outbox creation are separate recoverable steps. The receipt
\* itself keeps boot discovery live until the outbox is durably acknowledged.
AOutbox ==
    /\ handoff.up /\ handoff.phase = "outbox" /\ handoff.committed
    /\ handoff' = [handoff EXCEPT !.outbox = TRUE, !.phase = "wake"]
AWake ==
    /\ handoff.up /\ handoff.outbox /\ handoff.phase = "wake"
    /\ handoff' = [handoff EXCEPT !.wakes = @ + 1, !.phase = "admit"]
\* Read-only admission re-probes absence and compares the exact Legacy row,
\* owner, paths, front and epoch; clearing a hint alone never grants authority.
AAdmission ==
    /\ handoff.up /\ handoff.phase = "admit"
    /\ handoff' = IF handoff.raw = "settled"
       THEN [handoff EXCEPT !.phase = "ack"]
       ELSE IF ~AValid
       THEN [handoff EXCEPT !.phase = "notice"]
       ELSE IF HandoffPolicy = "a-before" /\ handoff.lookup = "Legacy"
       THEN [handoff EXCEPT !.phase = "wait"]
       ELSE [handoff EXCEPT !.proof = TRUE, !.fence = TRUE, !.phase = "grant"]
AGrant ==
    /\ handoff.up /\ handoff.phase = "grant" /\ handoff.proof /\ handoff.fence
    /\ (IF HandoffPolicy = "a-no-front-check" THEN AOwned ELSE AValid)
    /\ ~handoff.canonical /\ ~handoff.alias /\ handoff.committed
    /\ handoff' = [handoff EXCEPT !.grants = @ + 1, !.phase = "create"]
ACreate ==
    /\ handoff.up /\ handoff.phase = "create"
    /\ handoff' = [handoff EXCEPT !.creates = @ + 1, !.fence = FALSE, !.phase = "prompt"]
APrompt ==
    /\ handoff.up /\ handoff.phase = "prompt"
    /\ handoff' = [handoff EXCEPT !.prompts = @ + 1, !.raw = "delivered", !.phase = "ack"]
AAck ==
    /\ handoff.up /\ handoff.phase = "ack"
    /\ handoff' = [handoff EXCEPT !.acknowledged = TRUE, !.outbox = FALSE,
         !.intent = FALSE, !.controller = FALSE, !.phase = "done"]
ARedeliver ==
    /\ handoff.up /\ handoff.case = "redelivery" /\ handoff.wakes = 1
    /\ handoff.phase \in {"admit", "grant", "create", "prompt", "ack", "done"}
    /\ handoff' = [handoff EXCEPT !.wakes = 2]
ACrash ==
    /\ handoff.up /\ handoff.case = "crash" /\ ~handoff.restarted
    /\ handoff.phase \in {"commit", "outbox", "wake", "admit"}
    /\ handoff' = [handoff EXCEPT !.up = FALSE, !.restarted = TRUE,
         !.fence = FALSE, !.proof = FALSE, !.controller = FALSE, !.phase = "boot"]
ABoot ==
    /\ ~handoff.up /\ handoff.phase = "boot"
    /\ (IF HandoffPolicy = "a-no-outbox-discovery" THEN handoff.raw = "queued" ELSE AHoldsInput)
    /\ handoff' = [handoff EXCEPT !.up = TRUE,
         !.controller = TRUE, !.phase = IF handoff.committed THEN "outbox" ELSE "recover"]
ARecover ==
    /\ handoff.up /\ handoff.phase = "recover" /\ handoff.intent /\ handoff.controller /\ AIoReady
    /\ handoff' = [handoff EXCEPT !.fence = AValid,
         !.phase = IF AValid THEN "unlink_canonical" ELSE "notice"]
\* Queue-front and owner-epoch changes invalidate the receipt's consumer. A
\* changed file before the mutation fence is acquired invalidates its snapshot.
AChange ==
    /\ handoff.up /\ ~handoff.disturbed
    /\ ((handoff.case \in {"front", "epoch"} /\ handoff.phase \in {"commit", "outbox", "wake", "admit", "grant"})
        \/ (handoff.case = "file_replaced" /\ handoff.phase \in {"observe", "recheck"})
        \/ (handoff.case \in {"post_cleanup_replace", "row_changed"} /\ handoff.phase \in {"wake", "admit"}))
    /\ handoff' = [handoff EXCEPT !.disturbed = TRUE,
         !.front = IF handoff.case = "front" THEN FALSE ELSE @,
         !.epoch = IF handoff.case = "epoch" THEN FALSE ELSE @,
         !.snapshot = IF handoff.case \in {"file_replaced", "post_cleanup_replace"} THEN FALSE ELSE @,
         !.lookup = IF handoff.case = "row_changed" THEN "Retired" ELSE @]
AFenceContender ==
    /\ handoff.up /\ handoff.case = "fence" /\ handoff.fence /\ ~handoff.contested
    /\ handoff' = [handoff EXCEPT !.contested = TRUE]
AStale ==
    /\ handoff.up /\ ~AValid
    /\ handoff.phase \in {"unlink_canonical", "unlink_alias", "commit", "outbox", "wake", "grant"}
    /\ handoff' = [handoff EXCEPT !.fence = FALSE, !.phase = "notice"]
ANotice ==
    /\ handoff.up /\ handoff.phase = "notice"
    /\ handoff' = [handoff EXCEPT !.raw = "retained", !.notified = TRUE,
         !.outbox = FALSE, !.intent = FALSE, !.acknowledged = TRUE, !.controller = FALSE, !.phase = "done"]
ASteps == AObserve \/ AIntent \/ ARecheck \/ AUnlinkCanonical \/ AUnlinkAlias \/ APartialUnlink
       \/ ACommit \/ AOutbox \/ AWake \/ AAdmission \/ AGrant \/ ACreate \/ APrompt
       \/ AAck \/ ARedeliver \/ ACrash \/ ABoot \/ ARecover \/ AChange
       \/ AFenceContender \/ AStale \/ ANotice \/ ARetryContinue
AHintNext == ASteps /\ UNCHANGED sessionVars
AHintSpec == SessionInit /\ AInit /\ [][AHintNext]_vars /\ WF_vars(AHintNext)
ANoForeignMutation ==
    /\ handoff.unsafeDeletes = 0
    /\ ((~handoff.owner \/ ~handoff.probe) => handoff.deletes = 0)
ANoDuplicateEffects == handoff.grants <= 1 /\ handoff.creates <= 1 /\ handoff.prompts <= 1
ANoUnprovedGrant == handoff.grants > 0 => handoff.proof /\ handoff.committed
ANoStaleGrant == handoff.grants > 0 => AValid
ANoSilentLoss ==
    /\ handoff.raw \in {"queued", "retained", "delivered", "settled"}
    /\ (handoff.raw = "delivered" => handoff.prompts = 1)
    /\ (handoff.raw = "retained" => handoff.notified)
    /\ (handoff.phase = "done" => handoff.raw # "queued")
ANoEarlyUnlink == handoff.deletes > 0 => handoff.intent \/ handoff.acknowledged
ARetryBounded == handoff.failures <= 3
AProgress == <> (handoff.phase = "done")

\* A bounded projection of the proposed registration transaction; original Init/Next stay unchanged.
Naming == INSTANCE SessionNaming WITH n <- handoff
NamingInit ==
    /\ SessionInit
    /\ Naming!Init("herdr")
NamingNext == Naming!NextWithRestart /\ UNCHANGED sessionVars
NamingWithoutPromotion == Naming!Next("no-promotion") /\ UNCHANGED sessionVars
NamingWithoutAbsenceGuard == Naming!Next("no-absence") /\ UNCHANGED sessionVars
NamingWithoutNonceCAS == Naming!Next("no-nonce-cas") /\ UNCHANGED sessionVars
NamingDuplicateKill == Naming!Next("double-kill") /\ UNCHANGED sessionVars
NamingWithoutPromotionNonceGuard == Naming!Next("no-promotion-nonce") /\ UNCHANGED sessionVars
PromotionNonceWasCurrent == Naming!PromotionNonceWasCurrent
PrimaryTailIsCurrentPhysical == Naming!PrimaryTailIsCurrentPhysical
PrimaryNamesCurrentLogical == Naming!PrimaryNamesCurrentLogical
HostTargetMatchesCurrent == Naming!HostTargetMatchesCurrent
LiveOldNotPromoted == Naming!LiveOldNotPromoted
OldAliasRetained == Naming!OldAliasRetained
PrimaryNotAlias == Naming!PrimaryNotAlias
NoDuplicateKill == Naming!NoDuplicateKill
LateOldHookRejected == Naming!LateOldHookRejected

NamingSpec == NamingInit /\ [][NamingNext]_vars /\ WF_vars(NamingNext)
CanonicalPrimaryEventuallyCurrent == Naming!CanonicalPrimaryEventuallyCurrent
RollbackHasNoPartialPromotion == Naming!RollbackHasNoPartialPromotion
RegistrationRefusalDoesNotKill == Naming!RegistrationRefusalDoesNotKill
SameNameReplacementPreserved == Naming!SameNameReplacementPreserved
RestartKeepsDurableIdentity == Naming!RestartKeepsDurableIdentity

\* Raw session-key input on the registered row: stop, cleanup, resume and reconcile entry points.
NamingRawAlias == Naming!RawNext("fixed") /\ UNCHANGED sessionVars
NamingRawAliasParsed == Naming!RawNext("parse-alias") /\ UNCHANGED sessionVars
NamingRawAliasProviderDefault == Naming!RawNext("provider-default") /\ UNCHANGED sessionVars
NamingRawAliasUnnormalized == Naming!RawNext("no-normalize") /\ UNCHANGED sessionVars
NamingRawAliasGcByAlias == Naming!RawNext("gc-alias") /\ UNCHANGED sessionVars
RawAliasSpec == NamingInit /\ [][NamingRawAlias]_vars /\ WF_vars(NamingRawAlias)
RawStopEndsCurrent == Naming!RawStopEndsCurrent
RawMissNeedsRace == Naming!RawMissNeedsRace
RawAliasReachesRow == Naming!RawAliasReachesRow
RawProviderFromRecord == Naming!RawProviderFromRecord
GcKeepsLive == Naming!GcKeepsLive
RawSettles == Naming!RawSettles

R3OldRowEnd ==
    /\ srv = "up" /\ launch = "idle" /\ input = "idle" /\ ~closing
    /\ rec \in {"placed", "evidenced", "bound"}
    /\ pane \in {"shell", "closed"}
    /\ rec' = "retired" /\ landed' = "none"
    /\ UNCHANGED <<srv, pane, fresh, stray, launch, input, closing,
                   crashes, lost, exits>>

R3SelectedRowEnd ==
    IF HandoffPolicy = "r3-row-old" THEN R3OldRowEnd ELSE RowEnd

R3RowInit ==
    /\ SessionInit
    /\ handoff = [pc |-> "install", age |-> 0, gap |-> FALSE, sealed |-> FALSE]

R3SessionNext ==
    /\ SessionNextWith(R3SelectedRowEnd)
    /\ (\/ /\ handoff.pc = "install" /\ StartLaunch
           /\ handoff' = [handoff EXCEPT !.pc = "create"]
        \/ /\ handoff.pc = "create" /\ CreateOk
           /\ handoff' = [handoff EXCEPT !.pc = "record"]
        \/ /\ handoff.pc = "record" /\ RecordPane
           /\ handoff' = [handoff EXCEPT !.pc = "probe"]
        \/ /\ handoff.pc = "exit" /\ ProviderExits
           /\ handoff' = [handoff EXCEPT !.pc = "settle"]
        \/ /\ handoff.pc = "settle" /\ R3SelectedRowEnd
           /\ handoff' = [handoff EXCEPT !.pc = "done"])

R3EvidenceFailure ==
    /\ handoff.pc = "probe" /\ launch = "evidence" /\ pane = "agent"
    /\ launch' = "idle" /\ landed' = "none"
    /\ handoff' = [handoff EXCEPT !.pc = "exit", !.gap = TRUE]
    /\ UNCHANGED <<srv, rec, pane, fresh, stray, input, closing,
                   crashes, lost, exits>>

R3QuietTick ==
    /\ handoff.pc = "settle" /\ handoff.age < 2
    /\ handoff' = [handoff EXCEPT !.age = @ + 1]
    /\ UNCHANGED sessionVars

R3SealLegacy ==
    /\ HandoffPolicy = "r3-row-design"
    /\ handoff.pc = "settle" /\ handoff.age = 2
    /\ rec = "placed" /\ pane = "shell"
    /\ pane' = "closed"
    /\ handoff' = [handoff EXCEPT !.sealed = TRUE]
    /\ UNCHANGED <<srv, rec, fresh, stray, launch, input, landed, closing,
                   crashes, lost, exits>>

R3RowNext ==
    R3SessionNext \/ R3EvidenceFailure \/ R3QuietTick \/ R3SealLegacy

R3RowSpec ==
    /\ R3RowInit /\ [][R3RowNext]_vars
    /\ WF_vars(R3SessionNext)
    /\ WF_vars(R3EvidenceFailure)
    /\ WF_vars(R3QuietTick)
    /\ WF_vars(R3SealLegacy)

R3RowTypes ==
    /\ handoff.pc \in {"install", "create", "record", "probe", "exit", "settle", "done"}
    /\ handoff.age \in 0..2
    /\ rec \in {"legacy", "pending", "placed", "retired"}
    /\ pane \in {"none", "agent", "shell", "closed"}
R3NoFabricatedEvidence == rec \notin {"evidenced", "bound"}
R3NoFirstKey == input = "idle" /\ landed = "none"
R3DesignedRetireSealed ==
    (HandoffPolicy = "r3-row-design" /\ rec = "retired") => handoff.sealed
R3GapReached == <>handoff.gap
R3RecPendingExits ==
    (rec \in {"pending", "placed", "evidenced"})
        ~> (rec \notin {"pending", "placed", "evidenced"})

R3 == handoff
R3After == HandoffPolicy # "r3-current"
R3Mut(x) == HandoffPolicy = x
R3D == HandoffPolicy # "r3-A"
R3Min(a,b) == IF a < b THEN a ELSE b
R3Legacy ==
 {"legacy-shell","legacy-missing","legacy-own","unplaced-own",
  "legacy-live","unreadable","orphan","conflict","root-replaced"}
R3ClaimedCases ==
 {"live-no-start","live-off","clear-on","clear-off","stop-claim","command-restart"}
R3Untimed ==
 {"resume-two","resume-restart","resume-hard","environment-fails",
  "hard-fresh-fails","cancel-between","codex-bind"}
R3Codex == R3.kind \in {"codex-gap","codex-bind"}
R3Fault ==
 (R3.resumed /\ R3.kind \in
  {"resume-two","resume-restart","resume-hard","environment-fails",
   "hard-fresh-fails","cancel-between"})
 \/ (~R3.resumed /\ R3.kind \in {"environment-fails","hard-fresh-fails"})
 \/ (R3.attempts = 1 /\
     R3.kind \in {"claude-gap","codex-gap","unconfirmed","cas-race"})
R3Hard == R3.kind \in {"resume-hard","hard-fresh-fails"}
R3ExpectedExit ==
 R3.resumed /\ R3.kind \in {"resume-two","resume-restart","resume-hard",
                           "environment-fails","hard-fresh-fails","cancel-between"}
R3NoHook ==
 R3.kind \in {"live-no-start","live-off","legacy-live","unreadable","conflict","clear-off"}
R3Pending == rec \in {"pending","placed","evidenced"}
R3Own ==
 R3.exact /\ R3.nonce = R3.current /\ R3.readable
 /\ (~R3.serverChanged \/ R3.startup \/ R3Mut("r3-no-startup-witness"))
R3CanClose ==
 R3After /\ R3D /\ R3.enabled /\ R3.permit = "claimed"
 /\ R3Own /\ ~R3.hook /\ R3.effect = "none" /\ R3.age = 3
 /\ (pane = "agent" \/ R3.execReady) /\ R3.kind \notin R3Untimed

R3Initial(k) ==
 [kind |-> k,
  phase |-> IF k \in R3Legacy \cup R3ClaimedCases THEN "wait" ELSE "install",
  nonce |-> 1, current |-> 1,
  attempts |-> IF k \in R3Legacy \cup R3ClaimedCases THEN 1 ELSE 0,
  execs |-> IF k \in R3ClaimedCases THEN 1 ELSE 0,
  resumeExecs |-> IF k \in R3ClaimedCases THEN 1 ELSE 0, repairs |-> 0,
  permit |-> IF k \in R3ClaimedCases THEN "claimed" ELSE "none",
  receipt |-> k \in R3ClaimedCases, proof |-> 0, ended |-> FALSE,
  exact |-> k # "conflict", readable |-> k # "unreadable",
  startup |-> k # "unreadable", serverChanged |-> FALSE,
  enabled |-> k \notin {"live-off","clear-off"},
  age |-> 0, reprobed |-> FALSE, gap |-> FALSE,
  resumed |-> TRUE, freshUsed |-> FALSE,
  strikes |-> 0, counted |-> {}, spacing |-> TRUE,
  candidate |-> FALSE, excluded |-> FALSE, hard |-> FALSE,
  hook |-> FALSE, source |-> FALSE, effect |-> "none", writes |-> 0,
  original |-> 1, submitted |-> 0, outcome |-> "queued", control |-> "none",
  finalIntent |-> FALSE, finalPosts |-> 0, noticeIntent |-> {},
  fallbackIntent |-> FALSE, fallbackPosts |-> 0,
  noticePosts |-> [n \in 1..4 |-> 0], notPublished |-> FALSE,
  execReady |-> FALSE, lateWaiting |-> FALSE, lateNonce |-> 1, sealed |-> {},
  naturalExit |-> FALSE, envReady |-> FALSE, rebooted |-> FALSE,
  cancelledOnce |-> FALSE, rootGone |-> FALSE, replaced |-> k = "root-replaced",
  orphan |-> k = "orphan", changed |-> FALSE, closeKind |-> "none",
  closeStrikes |-> 0, closeExcluded |-> FALSE,
  badExec |-> FALSE, badClose |-> FALSE, badRetire |-> FALSE,
  badSpacing |-> FALSE, badBudget |-> FALSE, badReset |-> FALSE, badWitness |-> FALSE]

R3Init ==
 /\ \E k \in HandoffCases :
     /\ handoff = R3Initial(k)
     /\ rec = IF k = "root-replaced" THEN "bound"
              ELSE IF k \in R3ClaimedCases THEN "evidenced"
              ELSE IF k = "unplaced-own" THEN "pending"
              ELSE IF k \in R3Legacy THEN "placed" ELSE "legacy"
     /\ pane = IF k = "legacy-shell" THEN "shell"
               ELSE IF k = "legacy-missing" THEN "closed"
               ELSE IF k \in R3ClaimedCases \cup
                 {"legacy-own","unplaced-own","legacy-live","orphan","conflict","root-replaced"}
                    THEN "agent" ELSE "none"
 /\ srv = "up" /\ fresh = FALSE /\ stray = 0 /\ launch = "idle"
 /\ input = "idle" /\ landed = "none" /\ closing = FALSE
 /\ crashes = 0 /\ lost = 0 /\ exits = 0

R3Step(r,p,s,i,d,h) ==
 /\ rec' = r /\ pane' = p /\ srv' = s /\ input' = i /\ landed' = d
 /\ handoff' = h
 /\ launch' = CASE h.phase = "create" -> "creating"
               [] h.phase = "record" -> "placing"
               [] h.phase = "arm" -> "evidence"
               [] OTHER -> "idle"
 /\ crashes' = IF srv = "up" /\ s = "down" THEN crashes + 1 ELSE crashes
 /\ exits' = IF pane = "agent" /\ p = "shell" THEN R3Min(exits + 1,4) ELSE exits
 /\ UNCHANGED <<fresh,stray,closing,lost>>

R3Install ==
 /\ srv = "up" /\ rec \in {"legacy","retired"} /\ R3.phase = "install"
 /\ R3.outcome = "queued" /\ (~R3After \/ (R3.attempts < 4 /\ R3.execs < 3))
 /\ (R3.strikes = 0 \/ R3.spacing \/ R3Mut("r3-no-spacing"))
 /\ LET f == R3After /\
          (R3.hard \/ ((R3.candidate \/ R3.resumeExecs = 2)
                       /\ ~R3Mut("r3-steal-fresh")))
        n == R3Min(R3.attempts + 1,4)
    IN R3Step("pending","none",srv,"idle","none",
       [R3 EXCEPT !.phase = "create", !.nonce = n, !.current = n,
        !.attempts = n, !.resumed = ~f, !.freshUsed = @ \/ f,
        !.permit = "none", !.receipt = FALSE, !.proof = 0, !.ended = FALSE,
        !.age = 0, !.reprobed = FALSE, !.gap = FALSE, !.hook = FALSE, !.source = FALSE,
        !.naturalExit = FALSE, !.effect = "none", !.execReady = FALSE,
        !.closeKind = "none", !.notPublished = FALSE,
        !.badSpacing = @ \/ (R3.strikes > 0 /\ ~R3.spacing)])

R3Create ==
 /\ srv = "up" /\ R3.phase = "create"
 /\ R3Step(rec,"shell",srv,input,"none",[R3 EXCEPT !.phase = "record"])
R3Record ==
 /\ srv = "up" /\ R3.phase = "record"
 /\ R3Step("placed",pane,srv,input,"none",
      [R3 EXCEPT !.receipt = R3After, !.phase = "arm"])
R3Arm ==
 /\ srv = "up" /\ R3.phase = "arm" /\ R3.control = "none"
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT !.phase = "wait", !.permit = "armed",
       !.lateWaiting = @ \/ (R3.attempts = 1 /\
                         R3.kind \in {"claim-race","cancel-wins","slow-wrapper"})])

R3Claim ==
 /\ R3.permit = "armed" /\ ~R3.lateWaiting /\ R3.control = "none"
 /\ (~R3After \/ R3.execs < 3)
 /\ R3.kind \notin {"clear-before","stop-before"}
 /\ ~(R3.kind = "cancel-between" /\ R3.attempts = 2 /\ ~R3.cancelledOnce)
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT !.permit = "claimed", !.execReady = TRUE,
       !.execs = R3Min(@ + 1,3),
       !.resumeExecs = IF R3.resumed THEN R3Min(@ + 1,2) ELSE @])

R3LateHelper ==
 /\ R3.lateWaiting
 /\ (R3.kind # "slow-wrapper" \/ R3.age >= 1)
 /\ (R3.kind \notin {"claim-race","cancel-wins"} \/ R3.age >= 2)
 /\ LET sealed == R3.lateNonce \in R3.sealed
        wins == (~sealed /\ R3.permit = "armed" /\ R3.control = "none"
                  /\ R3.current = R3.lateNonce)
                \/ R3Mut("r3-ignore-seal")
    IN R3Step(rec,IF wins /\ sealed THEN "agent" ELSE pane,srv,input,"none",
       [R3 EXCEPT !.lateWaiting = FALSE,
        !.permit = IF wins THEN "claimed" ELSE @,
        !.execReady = wins /\ ~sealed,
        !.execs = IF wins THEN R3Min(@ + 1,3) ELSE @,
        !.resumeExecs = IF wins /\ R3.resumed THEN R3Min(@ + 1,2) ELSE @,
        !.badExec = @ \/ (wins /\ sealed)])

R3Exec ==
 /\ R3.execReady /\ R3.permit = "claimed"
 /\ R3.nonce = R3.current /\ R3.nonce \notin R3.sealed /\ ~R3.ended
 /\ R3Step(rec,"agent",srv,input,"none",[R3 EXCEPT !.execReady = FALSE])

R3Gap ==
 /\ R3.phase = "wait" /\ ~R3.gap /\ pane = "agent"
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.gap = TRUE])
R3Exit ==
 /\ pane = "agent" /\ R3Fault /\ R3.gap /\ ~R3.hook /\ R3Own
 /\ (~R3ExpectedExit \/ rec = "evidenced")
 /\ R3Step(rec,"shell",srv,input,"none",[R3 EXCEPT !.naturalExit = TRUE])
R3Promote ==
 /\ srv = "up" /\ rec \in {"pending","placed"} /\ pane = "agent" /\ R3Own
 /\ (~R3Fault \/ R3ExpectedExit) /\ ~R3.orphan
 /\ (R3.kind # "env-probe-gap" \/ (R3After /\ ~R3Mut("r3-no-promotion")))
 /\ R3Step("evidenced",pane,srv,input,"none",R3)
R3Hook ==
 /\ pane = "agent" /\ R3Own /\ ~R3.hook /\ ~R3Fault /\ ~R3.orphan
 /\ R3Pending
 /\ (~R3NoHook \/ R3.envReady)
 /\ (~R3Codex \/ R3.effect = "sent")
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.hook = TRUE])
R3FirstKey ==
 /\ srv = "up" /\ rec \in {"evidenced","bound"} /\ pane = "agent" /\ R3Own
 /\ (R3.hook \/ R3Codex) /\ R3.effect = "none" /\ R3.outcome = "queued"
 /\ R3.control = "none"
 /\ R3.kind \notin {"clear-on","clear-off","stop-claim","command-restart"}
 /\ R3Step(rec,pane,srv,"idle","agent",
      [R3 EXCEPT !.effect = "sent", !.writes = @ + 1,
       !.submitted = R3.original, !.outcome = "delivered"])

R3BindNotPublished ==
 /\ R3.kind = "codex-bind" /\ R3.effect = "sent" /\ R3.source
 /\ rec = "evidenced" /\ ~R3.notPublished
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.notPublished = TRUE])
R3Source ==
 /\ srv = "up" /\ R3Pending /\ pane = "agent" /\ ~R3.ended
 /\ R3Own /\ ~R3.orphan /\ R3.hook /\ ~R3.source
 /\ (R3.resumed \/ R3.effect = "sent")
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.source = TRUE])
R3Bind ==
 /\ srv = "up" /\ rec = "evidenced" /\ pane = "agent" /\ R3Own
 /\ R3.source
 /\ (R3.kind # "codex-bind"
     \/ (R3.notPublished /\ R3After /\ ~R3Mut("r3-no-bind-repair")))
 /\ R3Step("bound",pane,srv,input,"none",
      [R3 EXCEPT !.phase = "done", !.strikes = IF R3.resumed THEN 0 ELSE @,
       !.excluded = @ \/ (~R3.resumed /\ R3.candidate),
       !.fallbackIntent = @ \/ ~R3.resumed,
       !.candidate = FALSE])

R3Tick ==
 /\ R3.phase \in {"wait","install"} /\ R3.age < 3
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.age = @ + 1])
R3SpacingElapsed ==
 /\ ~R3.spacing
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.spacing = TRUE])
R3Reprobe ==
 /\ srv = "up" /\ R3.age >= 1 /\ ~R3.reprobed /\ R3.phase = "wait"
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.reprobed = TRUE])

R3Cancel ==
 /\ R3After /\ R3.permit = "armed" /\ R3Own
 /\ ((R3.age >= 2 /\ R3.reprobed /\
       ((R3.kind \notin R3Untimed
         /\ R3.kind \notin {"clear-on","clear-off","stop-claim"})
        \/ (R3.kind = "cancel-between" /\ R3.attempts = 2)))
     \/ R3.control # "none"
     \/ R3Mut("r3-cancel-early"))
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT !.permit = "cancelled", !.sealed = @ \cup {R3.nonce},
       !.cancelledOnce = TRUE,
       !.badClose = @ \/ (R3.control = "none" /\ R3.age < 2)])

R3LiveClose ==
 /\ srv = "up" /\ R3Pending /\ R3CanClose
 /\ R3Step(rec,"closed",srv,input,"none",
      [R3 EXCEPT !.closeKind = "live", !.ended = TRUE, !.proof = R3.nonce,
       !.permit = "ended", !.execReady = FALSE,
       !.closeStrikes = R3.strikes, !.closeExcluded = R3.excluded,
       !.outcome = IF @ = "queued" THEN "notified" ELSE @,
       !.finalIntent = @ \/ R3.outcome = "queued",
       !.noticeIntent = @ \cup {R3.nonce}])

R3CurrentClose ==
 /\ ~R3After /\ rec = "evidenced" /\ pane = "agent" /\ ~R3.hook
 /\ ~R3Codex /\ R3.enabled /\ R3.age >= 1
 /\ R3Step("retired","closed",srv,input,"none",
      [R3 EXCEPT !.phase = "install", !.badClose = TRUE])

R3LegacyDispose ==
 /\ srv = "up" /\ R3Pending /\ pane = "shell" /\ R3Own
 /\ R3.permit = "none" /\ R3.age >= 2 /\ R3.reprobed /\ R3After
 /\ R3Step(rec,"closed",srv,input,"none",
      [R3 EXCEPT !.closeKind = "residue",
       !.badWitness = @ \/ (R3.serverChanged /\ ~R3.startup)])
R3ProveEnd ==
 /\ srv = "up" /\ rec \in {"pending","placed","evidenced","bound"}
 /\ R3Own /\ R3.proof = 0
 /\ (pane = "closed" \/ R3.permit = "cancelled"
     \/ (R3.naturalExit /\
         ((R3After /\ R3.receipt /\ R3.permit = "claimed") \/ rec = "evidenced")))
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT !.ended = TRUE, !.proof = R3.nonce,
       !.permit = IF @ = "claimed" THEN "ended" ELSE @])

R3Settle ==
 /\ srv = "up" /\ R3.ended /\ R3.proof # 0
 /\ (R3.proof = R3.current \/ R3Mut("r3-no-cas"))
 /\ rec # "retired"
 /\ LET strike == R3After /\ R3.resumed
                   /\ (R3.naturalExit
                       \/ (R3Mut("r3-count-cancel") /\ R3.permit = "cancelled"))
                   /\ ~R3.hook /\ R3.control = "none"
                   /\ R3.nonce \notin R3.counted
        f == IF strike THEN R3Min(R3.strikes + 1,2) ELSE R3.strikes
        hard == R3.hard \/ (strike /\ R3Hard)
        freshFail == ~R3.resumed /\ R3.naturalExit
        repair == R3.permit = "cancelled"
        next == R3.outcome = "queued" /\ ~freshFail /\
                (~R3After \/ (R3.attempts < 4 /\ R3.execs < 3
                             /\ (~repair \/ R3.repairs < 1)))
    IN R3Step("retired",pane,srv,input,"none",
       [R3 EXCEPT !.phase = IF next THEN "install" ELSE "done",
        !.strikes = IF freshFail /\ ~hard THEN 0 ELSE f,
        !.counted = IF strike THEN @ \cup {R3.nonce} ELSE @,
        !.spacing = IF strike THEN FALSE ELSE @, !.hard = hard,
        !.repairs = IF repair THEN R3Min(@ + 1,1) ELSE @,
        !.candidate = IF freshFail THEN FALSE ELSE @ \/ f = 2,
        !.excluded = @ \/ hard \/ (R3Mut("r3-exclude-early") /\ f = 2),
        !.outcome = IF ~next /\ @ = "queued" THEN "notified" ELSE @,
        !.finalIntent = @ \/ (~next /\ R3.outcome = "queued"),
        !.badRetire = @ \/ R3.proof # R3.current])

R3Control ==
 /\ R3.kind \in {"clear-on","clear-off","stop-claim","clear-before","stop-before"}
 /\ R3.control = "none"
 /\ (IF R3.kind \in {"clear-before","stop-before"}
       THEN R3.permit = "armed"
       ELSE R3.permit = "claimed" /\ pane = "agent")
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT
       !.control = IF R3.kind \in {"stop-claim","stop-before"} THEN "stop" ELSE "clear",
       !.outcome = IF @ = "queued" THEN "cancelled" ELSE @])
R3ExplicitClear ==
 /\ R3.control \in {"clear","restart"} /\ R3.enabled /\ R3Own
 /\ R3.permit = "claimed" /\ pane = "agent"
 /\ R3Step(rec,"closed",srv,input,"none",
      [R3 EXCEPT !.closeKind = R3.control, !.permit = "ended", !.execReady = FALSE])
R3CommandRestart ==
 /\ R3.kind = "command-restart" /\ R3.control = "none" /\ R3Own
 /\ R3.permit = "claimed" /\ pane = "agent"
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT !.control = "restart",
       !.outcome = IF @ = "queued" THEN "cancelled" ELSE @])

R3Crash ==
 /\ R3.kind = "resume-restart" /\ R3.strikes = 1 /\ ~R3.rebooted /\ srv = "up"
 /\ R3Step(rec,pane,"down",input,"none",[R3 EXCEPT !.rebooted = TRUE])
R3Boot ==
 /\ srv = "down"
 /\ R3Step(rec,pane,"up",input,"none",
      [R3 EXCEPT !.strikes = IF R3Mut("r3-reset-restart") THEN 0 ELSE @,
       !.badBudget = @ \/ R3Mut("r3-reset-restart")])

R3Environment ==
 /\ R3.kind \in {"live-no-start","live-off","legacy-live","unreadable",
                 "conflict","orphan","clear-off"} /\ ~R3.envReady
 /\ R3Pending /\ R3.phase = "wait"
 \* An observation of the old orphan disappearing is scoped to that occupant.
 /\ (R3.kind # "orphan" \/ R3.orphan)
 /\ (R3.kind \notin {"live-no-start","live-off","clear-off"}
      \/ (pane = "agent" /\ R3.permit = "claimed"))
 /\ (R3.kind # "clear-off" \/ R3.control = "clear")
 /\ R3Step(rec,IF R3.kind = "unreadable" THEN "shell"
              ELSE IF R3.kind \in {"clear-off","orphan"} THEN "closed"
              ELSE pane,srv,input,"none",
      [R3 EXCEPT !.envReady = TRUE, !.readable = TRUE,
       !.startup = R3.kind # "unreadable", !.serverChanged = R3.kind = "unreadable",
       !.exact = TRUE, !.orphan = FALSE])
R3StartupProof ==
 /\ srv = "up" /\ R3.serverChanged /\ R3.readable /\ ~R3.startup
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.startup = TRUE])
R3OrphanClose ==
 /\ R3.kind = "orphan" /\ R3.orphan /\ R3.enabled /\ R3Own
 /\ R3Step(rec,"closed",srv,input,"none",[R3 EXCEPT !.orphan = FALSE])
R3OldRootGone ==
 /\ R3.kind = "root-replaced" /\ ~R3.rootGone /\ R3After
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT !.rootGone = TRUE, !.ended = TRUE, !.proof = R3.nonce])
R3Replace ==
 /\ R3.kind = "cas-race" /\ R3.proof # 0 /\ ~R3.changed
 /\ R3Step("bound","agent",srv,input,"none",
      [R3 EXCEPT !.current = 4, !.changed = TRUE])

R3Expire ==
 /\ srv = "up" /\ R3After /\ R3.outcome = "queued" /\ R3.age >= 2
 /\ R3.kind \notin R3Untimed
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT !.outcome = "notified", !.finalIntent = TRUE,
       !.noticeIntent = @ \cup {R3.nonce}])
R3Post ==
 /\ srv = "up"
 /\ (R3.finalIntent \/ R3.fallbackIntent
     \/ \E n \in R3.noticeIntent : R3.noticePosts[n] = 0)
 /\ R3Step(rec,pane,srv,input,"none",
      [R3 EXCEPT !.finalPosts = @ + (IF R3.finalIntent THEN 1 ELSE 0),
       !.finalIntent = FALSE,
       !.fallbackPosts = @ + (IF R3.fallbackIntent THEN 1 ELSE 0),
       !.fallbackIntent = FALSE,
       !.noticePosts = [n \in 1..4 |->
          IF n \in R3.noticeIntent THEN 1 ELSE R3.noticePosts[n]]])

R3BadDisabledClose ==
 /\ R3Mut("r3-close-disabled") /\ ~R3.enabled /\ pane = "agent"
 /\ R3Step(rec,"closed",srv,input,"none",
      [R3 EXCEPT !.closeKind = "live", !.badClose = TRUE])
R3BadUnprovedClose ==
 /\ R3Mut("r3-unproved-close") /\ R3Pending /\ ~R3Own
 /\ R3Step(rec,"closed",srv,input,"none",[R3 EXCEPT !.badClose = TRUE])
R3BadReplacementClose ==
 /\ R3Mut("r3-close-replacement") /\ R3.replaced /\ R3.rootGone
 /\ R3Step(rec,"closed",srv,input,"none",[R3 EXCEPT !.replaced = FALSE])
R3BadHookReset ==
 /\ R3Mut("r3-hook-reset") /\ R3.hook /\ R3.strikes > 0
 /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.strikes = 0, !.badReset = TRUE])
R3BadRepeatNotice ==
 /\ R3Mut("r3-repeat-notice")
 /\ \E n \in 1..4 :
      /\ R3.noticePosts[n] = 1
      /\ R3Step(rec,pane,srv,input,"none",[R3 EXCEPT !.noticePosts[n] = 2])

R3Next ==
 R3Install \/ R3Create \/ R3Record \/ R3Arm \/ R3Claim \/ R3LateHelper \/ R3Exec
 \/ R3Gap \/ R3Exit \/ R3Promote \/ R3Hook \/ R3FirstKey \/ R3BindNotPublished
 \/ R3Source \/ R3Bind
 \/ R3Tick \/ R3SpacingElapsed \/ R3Reprobe \/ R3Cancel \/ R3LiveClose \/ R3CurrentClose
 \/ R3LegacyDispose \/ R3ProveEnd \/ R3Settle \/ R3Control \/ R3ExplicitClear
 \/ R3CommandRestart \/ R3Crash \/ R3Boot \/ R3Environment \/ R3StartupProof
 \/ R3OrphanClose \/ R3OldRootGone \/ R3Replace \/ R3Expire \/ R3Post
 \/ R3BadDisabledClose \/ R3BadUnprovedClose \/ R3BadReplacementClose
 \/ R3BadHookReset \/ R3BadRepeatNotice

R3Spec ==
 R3Init /\ [][R3Next]_vars
 /\ WF_vars(R3Install) /\ WF_vars(R3Create) /\ WF_vars(R3Record) /\ WF_vars(R3Arm)
 /\ WF_vars(R3Claim) /\ WF_vars(R3LateHelper) /\ WF_vars(R3Exec) /\ WF_vars(R3Gap)
 /\ WF_vars(R3Exit) /\ WF_vars(R3Promote) /\ WF_vars(R3Hook) /\ WF_vars(R3FirstKey)
 /\ WF_vars(R3BindNotPublished) /\ WF_vars(R3Source) /\ WF_vars(R3Bind) /\ WF_vars(R3Tick)
 /\ WF_vars(R3SpacingElapsed) /\ WF_vars(R3Reprobe) /\ WF_vars(R3Cancel)
 /\ WF_vars(R3LiveClose) /\ WF_vars(R3CurrentClose) /\ WF_vars(R3LegacyDispose)
 /\ WF_vars(R3ProveEnd) /\ WF_vars(R3Settle) /\ WF_vars(R3Control)
 /\ WF_vars(R3ExplicitClear) /\ WF_vars(R3CommandRestart) /\ WF_vars(R3Boot)
 /\ WF_vars(R3OrphanClose) /\ WF_vars(R3OldRootGone) /\ WF_vars(R3StartupProof)
 /\ WF_vars(R3Expire) /\ WF_vars(R3Post)
R3ConditionalSpec == R3Spec /\ WF_vars(R3Environment)

R3NoExecAfterSeal == ~R3.badExec
R3TerminalFencesExec ==
 (R3.ended /\ R3.proof = R3.current /\ ~R3.replaced)
 => ~(R3.execReady \/ (pane = "agent" /\ R3.permit \in {"claimed","ended"}))
R3NoWrongRetire == ~R3.badRetire
R3DisabledNeverClosesExecuted ==
 ~(~R3.enabled /\ R3.closeKind \in {"live","clear","restart"})
R3NoEarlyClose == ~R3.badClose
R3OneOriginal == R3.writes <= 1 /\ R3.submitted \in {0,R3.original}
R3NoticeOnce ==
 R3.finalPosts <= 1 /\ R3.fallbackPosts <= 1
 /\ \A n \in 1..4 : R3.noticePosts[n] <= 1
R3Spacing == ~R3.badSpacing
R3BudgetDurable == ~R3.badBudget
R3ResetOnlyAtAttach == ~R3.badReset
R3NoUnadmittedMutation == ~R3.badWitness
R3LiveKeepsTarget ==
 R3.closeKind = "live"
 => (R3.excluded = R3.closeExcluded /\ R3.strikes = R3.closeStrikes)
R3EnvironmentalFailureReversible ==
 (R3.kind = "environment-fails" /\ R3.phase = "done")
 => (~R3.excluded /\ ~R3.candidate /\ R3.strikes = 0)
R3HardFailureStaysExcluded ==
 (R3.kind = "hard-fresh-fails" /\ R3.phase = "done") => R3.excluded
R3ThirdSlotFresh ==
 (R3After /\ R3.execs = 3 /\ R3.phase # "install") => ~R3.resumed
R3ReplacementKept == R3.kind = "root-replaced" => R3.replaced
R3NoCancelStrike == R3.sealed \cap R3.counted = {}

R3Safety ==
 R3NoExecAfterSeal /\ R3TerminalFencesExec /\ R3NoWrongRetire
 /\ R3DisabledNeverClosesExecuted /\ R3NoEarlyClose /\ R3OneOriginal
 /\ R3NoticeOnce /\ R3Spacing /\ R3BudgetDurable /\ R3ResetOnlyAtAttach
 /\ R3LiveKeepsTarget /\ R3EnvironmentalFailureReversible
 /\ R3ThirdSlotFresh /\ R3ReplacementKept /\ R3NoUnadmittedMutation
 /\ R3NoCancelStrike

R3OriginalResolves ==
 (R3.outcome = "queued") ~>
 (R3.outcome \in {"delivered","cancelled"}
  \/ (R3.outcome = "notified" /\ R3.finalPosts = 1))
R3PendingExits == R3Pending ~> ~R3Pending
R3FreshDelivered ==
 <> (R3.freshUsed /\ R3.outcome = "delivered" /\ R3.fallbackPosts = 1)
R3CodexBound == <> (rec = "bound" /\ R3.writes = 1)
R3StoppedNotStruck == R3.control # "none" => R3.strikes = 0
R3EvidenceResolves ==
 (rec \in {"pending","placed"}) ~> (rec \in {"evidenced","bound","retired"})
R3ClearRetired == R3.control = "clear" ~> rec = "retired"
R3RestartRetired == R3.control = "restart" ~> rec = "retired"
R3RootSettles ==
 R3.kind = "root-replaced" => <> (rec = "retired" \/ R3.attempts > 1)

R3TypeOK ==
 /\ rec \in {"legacy","pending","placed","evidenced","bound","retired"}
 /\ pane \in {"none","agent","shell","closed"} /\ srv \in {"up","down"}
 /\ R3.phase \in {"install","create","record","arm","wait","done"}
 /\ R3.permit \in {"none","armed","claimed","cancelled","ended"}
 /\ R3.nonce \in 1..4 /\ R3.current \in 1..4 /\ R3.proof \in 0..4
 /\ R3.attempts \in 0..4 /\ R3.execs \in 0..3 /\ R3.resumeExecs \in 0..2
 /\ R3.repairs \in 0..1 /\ R3.strikes \in 0..2 /\ R3.age \in 0..3
 /\ R3.closeStrikes \in 0..2 /\ R3.closeExcluded \in BOOLEAN
 /\ R3.counted \subseteq 1..4 /\ R3.sealed \subseteq 1..4
 /\ R3.noticeIntent \subseteq 1..4 /\ R3.noticePosts \in [1..4 -> 0..2]
 /\ R3.outcome \in {"queued","delivered","notified","cancelled"}
 /\ R3.control \in {"none","clear","stop","restart"}
 /\ R3.effect \in {"none","sent"} /\ R3.writes \in 0..1
 /\ R3.finalPosts \in 0..1 /\ R3.fallbackPosts \in 0..1
====
