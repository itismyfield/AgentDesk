-------------------- MODULE NativeInputTerminal --------------------
EXTENDS NativeInputPreparation
CONSTANTS Scenario, ControlKind
VARIABLE terminal
TerminalVars == <<vars, terminal>>
StableBase == <<phase, role, pin, prepared, anyKey, original, source, restored, admitted, review>>
StableDuringKeyBind == <<phase, role, pin, prepared, original, restored, admitted, review, result>>
KeyBindRace == Scenario = "AnyKeyBindRace"
Stored == Scenario \in {"StoredInterrupt", "StoredBarrierMismatch", "StoredStampRace", "StoredBarrierRace"}
Interrupt == Scenario = "Interrupt" \/ Stored
Classifier == Scenario \in {"Classifier", "ClassifierForeign", "ClassifierPartial", "ClassifierMention"}
StampRaced == Scenario \in {"StampRace", "StoredStampRace"}
Partial == Scenario \in {"Partial", "ClassifierPartial"}
Raw == ~Interrupt /\ ~Classifier
ScopeOK == terminal.scope = "Exact"
ClassifierInputs ==
    CASE Scenario = "Classifier" -> {"Human", "OwnTask"} \X {"Exact"} \X BOOLEAN
      [] Scenario = "ClassifierForeign" ->
          ({"ForeignTask", "NestedTask", "UnwitnessedTask"} \X {"Exact"} \X BOOLEAN)
          \cup ({"OwnTask"} \X {"ForeignUuid", "ForeignSource", "ForeignSession", "ForeignNonce",
                               "ForeignEpisode", "ForeignGeneration", "ForeignRange", "ForeignMembership"} \X {TRUE})
      [] Classifier -> {"Human", "OwnTask"} \X {"Exact"} \X {TRUE}
      [] OTHER -> {<<"None", IF Scenario \in {"ForeignNonce", "ForeignSource", "ForeignKey"}
                                  THEN Scenario ELSE "Exact", TRUE>>}
ClassifierOwn == terminal.opener \in {"Human", "OwnTask"} /\ ScopeOK /\ terminal.whole /\ terminal.strict
BeforeInterrupt == Mode \in {"BeforeInterrupt", "NoPrecedence"}
BeforeRaw == Mode = "BeforeRaw"
\* The result CAS compares the barrier stored now, never the one the candidate observed.
BarrierOK == IF Mode = "NoStoredBarrierRecheck" THEN terminal.proofBarrierMatch
             ELSE terminal.barrierRowMatches
OverridePermitted == Interrupt /\ terminal.proofReady /\ terminal.strict /\ ScopeOK
                     /\ terminal.proofScope = "Exact" /\ Mode # "NoStoredOverride"
                     /\ (BarrierOK \/ Mode = "BareStoredOverride")
BoundaryPolicy == Scenario = "StoredBarrierMismatch"
                  \/ (Scenario = "StoredBarrierRace" /\ ~terminal.barrierRowMatches)
EffectiveBarrier == terminal.barrier /\ ~OverridePermitted
NativeMode == terminal.proofKind \in {"Interrupt", "Raw", "Classifier"}
TerminalInit == /\ phase = "Unknown" /\ role = "Primary" /\ pin = "Primary"
                /\ prepared = TRUE /\ anyKey = ~KeyBindRace /\ original = TRUE
                /\ result = "None" /\ source = IF KeyBindRace THEN "PreSource" ELSE "Bound"
                /\ restored = TRUE
                /\ admitted = FALSE /\ review = [terminalRefinement |-> TRUE]
                /\ terminal \in {[
                     opener |-> input[1], scope |-> input[2], nativeTicket |-> input[3],
                     ended |-> ~Classifier /\ Scenario # "Unconfirmed", whole |-> ~Partial,
                     strict |-> Scenario \notin {"Mention", "ClassifierMention"} /\ ~Partial,
                     classified |-> FALSE, probed |-> FALSE,
                     barrier |-> Stored,
                     barrierRowMatches |-> Scenario # "StoredBarrierMismatch",
                     proofBarrierMatch |-> FALSE,
                     proofKind |-> "None", proofReady |-> FALSE, proofScope |-> "None",
                     version |-> 0, proofVersion |-> 0, commitVersion |-> 0,
                     captureCursor |-> 1, terminalEnd |-> 2,
                     committedKind |-> "None", committedScope |-> "None",
                     committedAuthority |-> FALSE, durable |-> FALSE, commits |-> 0,
                     classifierNoticeReady |-> FALSE, classifierNotices |-> 0, classifierReplayed |-> FALSE,
                     classifierView |-> "Waiting", classifierReceipt |-> 0,
                     queueEligible |-> FALSE, nextInputs |-> 0, admittedInput |-> "None",
                     row |-> TRUE, deleted |-> FALSE, deleteAuthority |-> FALSE,
                     deleteDurable |-> FALSE, crashed |-> FALSE, booted |-> TRUE,
                     changed |-> FALSE,
                     readable |-> Scenario \notin {"RetryIO", "PermanentUnread"},
                     keyStage |-> IF KeyBindRace THEN "Sent" ELSE "Inactive",
                     keyReadSource |-> "None"] : input \in ClassifierInputs}

ReadAnyKeyTicket == /\ KeyBindRace /\ Mode = "BeforeAtomicAnyKey"
                    /\ terminal.keyStage = "Sent"
                    /\ terminal' = [terminal EXCEPT !.keyStage = "Read", !.keyReadSource = source]
                    /\ UNCHANGED <<anyKey, source, StableDuringKeyBind>>
BindAnyKeySource == /\ KeyBindRace /\ source = "PreSource"
                    /\ (Mode # "BeforeAtomicAnyKey" \/ terminal.keyStage = "Read")
                    /\ source' = "Bound"
                    /\ UNCHANGED <<terminal, anyKey, StableDuringKeyBind>>
RecordSentKey == /\ KeyBindRace
                 /\ IF Mode = "BeforeAtomicAnyKey"
                       THEN terminal.keyStage = "Read" /\ source = "Bound"
                       ELSE terminal.keyStage = "Sent"
                 /\ anyKey' = (Mode # "BeforeAtomicAnyKey" \/ terminal.keyReadSource = source)
                 /\ terminal' = [terminal EXCEPT !.keyStage = "Finished"]
                 /\ UNCHANGED <<source, StableDuringKeyBind>>

\* A strict interrupt closes its run and is never a Prompt/receipt candidate.
InterruptTerminalRow == /\ Interrupt /\ terminal.booted /\ ~terminal.classified
                        /\ result = "None"
                        /\ terminal' = [terminal EXCEPT !.classified = TRUE,
                             !.barrier = BeforeInterrupt \/ @,
                             !.proofKind = IF BeforeInterrupt THEN "None" ELSE "Interrupt",
                             !.proofReady = ~BeforeInterrupt,
                             !.proofScope = terminal.scope,
                             !.proofBarrierMatch = terminal.barrierRowMatches,
                             !.proofVersion = terminal.version]
                        /\ UNCHANGED result

ClassifierTerminalRow == /\ Classifier /\ terminal.booted /\ terminal.readable
                         /\ ~terminal.classified /\ result = "None"
                         /\ LET notice == ClassifierOwn /\ (Mode # "BeforeClassifier" \/ terminal.opener = "Human")
                                accepted == notice /\ Mode # "BeforeClassifier" /\ terminal.nativeTicket
                            IN terminal' = [terminal EXCEPT !.classified = TRUE, !.classifierNoticeReady = notice,
                                 !.proofKind = IF accepted THEN "Classifier" ELSE "None",
                                 !.proofReady = accepted, !.proofScope = terminal.scope,
                                 !.proofVersion = terminal.version]
                         /\ UNCHANGED result

PublishClassifierNotice == /\ terminal.classifierNoticeReady /\ terminal.classifierNotices = 0
                           /\ terminal' = [terminal EXCEPT !.classifierNotices = @ + 1]
                           /\ UNCHANGED result

ReplayClassifier == /\ terminal.classifierNotices = 1 /\ ~terminal.classifierReplayed
                    /\ terminal' = [terminal EXCEPT !.classifierReplayed = TRUE]
                    /\ UNCHANGED result

CloseClassifierView == /\ terminal.committedKind = "Classifier" /\ terminal.durable
                       /\ terminal.classifierView = "Waiting"
                       /\ terminal' = [terminal EXCEPT !.classifierView = result]
                       /\ UNCHANGED result

RecordClassifierReceipt == /\ terminal.classifierView = "Cancelled" /\ terminal.classifierReceipt = 0
                           /\ terminal' = [terminal EXCEPT !.classifierReceipt = @ + 1]
                           /\ UNCHANGED result

ClassifierQueueEligible == /\ terminal.committedKind = "Classifier" /\ terminal.durable
                           /\ terminal.classifierReceipt = 1 /\ ~terminal.row /\ ~terminal.queueEligible
                           /\ terminal' = [terminal EXCEPT !.queueEligible = TRUE]
                           /\ UNCHANGED result

AdmitNextInput == /\ Classifier /\ terminal.queueEligible /\ terminal.nextInputs = 0
                  /\ terminal' = [terminal EXCEPT !.nextInputs = @ + 1, !.admittedInput = "B"]
                  /\ UNCHANGED result

\* This is a terminal-only overlay; complete capture cursor 1 never becomes raw EOF 2.
RawEOFCloser == /\ Raw /\ terminal.booted /\ terminal.readable /\ ~terminal.probed
                /\ result = "None"
                /\ LET exact == ScopeOK \/ Mode = "NoLineage"
                       eof == terminal.ended \/ Mode = "NoEndGuard"
                       parsed == (terminal.whole /\ terminal.strict) \/ Mode = "AllowPartial"
                       accepted == ~BeforeRaw /\ exact /\ eof /\ parsed
                   IN terminal' = [terminal EXCEPT !.probed = TRUE,
                        !.proofKind = IF accepted THEN "Raw" ELSE "None",
                        !.proofReady = accepted,
                        !.proofScope = terminal.scope,
                        !.proofVersion = terminal.version,
                        !.captureCursor = IF accepted /\ Mode = "AdvanceCapture" THEN 2 ELSE @]
                /\ UNCHANGED result

MetadataRace == /\ StampRaced /\ terminal.proofReady /\ ~terminal.changed
                /\ result = "None"
                /\ terminal' = [terminal EXCEPT !.version = 1, !.changed = TRUE]
                /\ UNCHANGED result
\* The stored barrier stops being the one the supersession candidate matched.
BarrierRace == /\ Scenario = "StoredBarrierRace" /\ terminal.proofReady /\ ~terminal.changed
               /\ result = "None"
               /\ terminal' = [terminal EXCEPT !.barrierRowMatches = FALSE, !.changed = TRUE]
               /\ UNCHANGED result
Reobserve == /\ terminal.booted /\ terminal.proofReady
             /\ terminal.proofVersion # terminal.version /\ Mode # "NoStampRecheck"
             /\ result = "None"
             /\ terminal' = [terminal EXCEPT !.proofReady = FALSE, !.probed = FALSE,
                  !.classified = FALSE, !.proofKind = "None"]
             /\ UNCHANGED result

NativeTerminalCommit == /\ terminal.booted /\ terminal.proofReady /\ ~EffectiveBarrier
                        /\ result = "None"
                        /\ ((~StampRaced /\ Scenario # "StoredBarrierRace") \/ terminal.changed)
                        /\ (Scenario # "BootBefore" \/ terminal.crashed)
                        /\ (terminal.proofVersion = terminal.version \/ Mode = "NoStampRecheck")
                        /\ result' = IF terminal.proofKind \in {"Interrupt", "Classifier"} THEN "Cancelled" ELSE "Executed"
                        /\ terminal' = [terminal EXCEPT !.commits = @ + 1,
                             !.committedKind = terminal.proofKind,
                             !.committedScope = terminal.proofScope,
                             !.committedAuthority = terminal.whole /\ terminal.strict /\ ScopeOK
                                /\ (terminal.proofKind \in {"Interrupt", "Classifier"} \/ terminal.ended)
                                /\ (~terminal.barrier \/ terminal.barrierRowMatches),
                             !.commitVersion = terminal.version]

\* Existing scoped operator controls may win the result CAS; the overlay adds no such right.
ExistingControl == /\ ControlKind # "None" /\ ScopeOK /\ terminal.booted
                   /\ result = "None" /\ (terminal.classified \/ terminal.probed)
                   /\ result' = ControlKind
                   /\ terminal' = [terminal EXCEPT !.commits = @ + 1,
                        !.committedKind = "Control", !.committedScope = "Exact",
                        !.committedAuthority = TRUE, !.commitVersion = terminal.version]

\* An invalid tail is no native close: the existing E/no-terminal notice policy owns this branch.
ExistingEndNotice == /\ (Scenario \in {"Partial", "Mention"} \/ BoundaryPolicy)
                     /\ (terminal.probed \/ terminal.classified) /\ terminal.ended /\ ScopeOK
                     /\ terminal.booted /\ terminal.readable /\ result = "None"
                     /\ (~terminal.proofReady \/ BoundaryPolicy)
                     /\ result' = IF BoundaryPolicy THEN "ExistingBoundaryAck" ELSE "ExistingEndNotice"
                     /\ terminal' = [terminal EXCEPT !.commits = @ + 1,
                          !.committedKind = "ExistingEndNotice", !.committedScope = "Exact",
                          !.committedAuthority = TRUE, !.commitVersion = terminal.version]
FlushTerminalResult == /\ result # "None" /\ ~terminal.durable /\ terminal.booted
                       /\ terminal' = [terminal EXCEPT !.durable = TRUE]
                       /\ UNCHANGED result
CleanupTerminalRow == /\ result # "None" /\ terminal.row /\ terminal.booted /\ terminal.readable
                      /\ (terminal.durable \/ Mode = "NoDurableOrdering")
                      /\ (terminal.committedKind # "Classifier" \/ terminal.classifierReceipt = 1)
                      /\ (Scenario \notin {"BootAfter", "SavedMissing", "PermanentSavedUnread"} \/ terminal.crashed)
                      /\ terminal' = [terminal EXCEPT !.row = FALSE, !.deleted = TRUE,
                           !.deleteAuthority = terminal.committedAuthority,
                           !.deleteDurable = terminal.durable]
                      /\ UNCHANGED result

CrashAtBoundary == /\ ~terminal.crashed /\ terminal.booted
                   /\ ((Scenario = "BootBefore" /\ terminal.proofReady /\ result = "None")
                       \/ (Scenario \in {"BootAfter", "SavedMissing", "PermanentSavedUnread"} /\ terminal.durable /\ terminal.row))
                   /\ terminal' = [terminal EXCEPT !.crashed = TRUE, !.booted = FALSE,
                        !.proofReady = FALSE, !.proofKind = "None", !.probed = FALSE,
                        !.classified = FALSE,
                        !.readable = IF Scenario \in {"SavedMissing", "PermanentSavedUnread"} THEN FALSE ELSE @]
                   /\ UNCHANGED result
BootRetry == /\ terminal.crashed /\ ~terminal.booted /\ Mode # "NoBootRetry"
             /\ terminal' = [terminal EXCEPT !.booted = TRUE]
             /\ UNCHANGED result
RepairRead == /\ Scenario \in {"RetryIO", "SavedMissing"} /\ ~terminal.readable
              /\ terminal' = [terminal EXCEPT !.readable = TRUE]
              /\ UNCHANGED result

TerminalWork == /\ ~KeyBindRace
                /\ (InterruptTerminalRow \/ RawEOFCloser \/ MetadataRace \/ BarrierRace \/ Reobserve
                   \/ ClassifierTerminalRow \/ PublishClassifierNotice \/ ReplayClassifier
                   \/ CloseClassifierView \/ RecordClassifierReceipt \/ ClassifierQueueEligible \/ AdmitNextInput
                   \/ NativeTerminalCommit \/ ExistingControl \/ ExistingEndNotice
                   \/ FlushTerminalResult \/ CleanupTerminalRow \/ CrashAtBoundary \/ BootRetry \/ RepairRead)
                /\ UNCHANGED StableBase
TerminalNext == TerminalWork \/ ReadAnyKeyTicket \/ BindAnyKeySource \/ RecordSentKey
TerminalSpec == TerminalInit /\ [][TerminalNext]_TerminalVars
                /\ IF KeyBindRace
                      THEN /\ WF_TerminalVars(ReadAnyKeyTicket)
                           /\ WF_TerminalVars(BindAnyKeySource)
                           /\ WF_TerminalVars(RecordSentKey)
                      ELSE
                           /\ WF_TerminalVars(InterruptTerminalRow /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(ClassifierTerminalRow /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(PublishClassifierNotice /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(ReplayClassifier /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(CloseClassifierView /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(RecordClassifierReceipt /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(ClassifierQueueEligible /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(AdmitNextInput /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(RawEOFCloser /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(MetadataRace /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(BarrierRace /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(Reobserve /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(NativeTerminalCommit /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(ExistingControl /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(ExistingEndNotice /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(FlushTerminalResult /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(CleanupTerminalRow /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(CrashAtBoundary /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(BootRetry /\ UNCHANGED StableBase)
                           /\ WF_TerminalVars(RepairRead /\ UNCHANGED StableBase)

NoTerminalEvidenceFreeDelete == terminal.deleted => terminal.deleteAuthority
NoPartialTerminalRead == (terminal.proofReady /\ NativeMode) => terminal.whole /\ terminal.strict
NoForeignTerminalBarrier == ~(Interrupt /\ terminal.strict /\ terminal.classified
                              /\ terminal.barrierRowMatches /\ EffectiveBarrier)
NoForeignBarrierBypass == terminal.committedKind \in {"Interrupt", "Raw", "Classifier"}
                         => ~terminal.barrier \/ terminal.barrierRowMatches
NoForeignTerminalProof == terminal.proofReady => terminal.proofScope = "Exact"
NoStaleTerminalCommit == terminal.committedKind \in {"Interrupt", "Raw", "Classifier"}
                        => terminal.commitVersion = terminal.proofVersion
NoCaptureGuardWidening == terminal.captureCursor = 1
NoCleanupBeforeDurable == terminal.deleted => terminal.deleteDurable
AtMostOneTerminalResult == terminal.commits <= 1
ClassifierUnchanged == /\ result = "None" /\ terminal.row /\ original
                       /\ terminal.classifierView = "Waiting" /\ terminal.classifierReceipt = 0
                       /\ ~terminal.queueEligible /\ terminal.nextInputs = 0 /\ terminal.admittedInput = "None"
ClassifierIsolation == Classifier /\ Scenario # "Classifier"
                       => ClassifierUnchanged /\ ~terminal.proofReady
                          /\ ~terminal.classifierNoticeReady /\ terminal.classifierNotices = 0
ClassifierNoInventedOwner == Classifier /\ ~terminal.nativeTicket => ClassifierUnchanged /\ ~terminal.proofReady
ClassifierNoticeOnce == terminal.classifierNotices <= 1 /\ terminal.nextInputs <= 1
ClassifierSettlementOrder ==
    /\ (terminal.classifierView # "Waiting" => terminal.durable /\ result = "Cancelled"
                                              /\ terminal.classifierView = "Cancelled")
    /\ (terminal.classifierReceipt = 1 => terminal.classifierView = "Cancelled")
    /\ terminal.classifierReceipt <= 1
    /\ (terminal.queueEligible => terminal.durable /\ terminal.classifierReceipt = 1 /\ ~terminal.row)
    /\ (terminal.nextInputs = 1 => terminal.queueEligible /\ terminal.admittedInput = "B" /\ original)
ClassifierFinished == /\ result = "Cancelled" /\ terminal.classifierView = "Cancelled"
                      /\ terminal.classifierReceipt = 1 /\ ~terminal.row
                      /\ terminal.classifierNotices = 1 /\ terminal.classifierReplayed
                      /\ terminal.queueEligible /\ terminal.nextInputs = 1 /\ terminal.admittedInput = "B"
ClassifierProgress == Scenario = "Classifier" /\ terminal.nativeTicket /\ terminal.opener = "OwnTask"
                      => <>ClassifierFinished
ClassifierHumanProgress == Scenario = "Classifier" /\ terminal.nativeTicket /\ terminal.opener = "Human"
                           => <>ClassifierFinished
ClassifierNoticeWithoutNativeOwner == Scenario = "Classifier" /\ ~terminal.nativeTicket
                                      => <>(terminal.classifierNotices = 1 /\ terminal.classifierReplayed)
SentKeyEventuallyDurable == KeyBindRace => <>anyKey
ClosedExecutionEventuallySettles == (terminal.ended /\ ScopeOK)
                                   ~> ~terminal.row
=============================================================================
