-------------------- MODULE NativeInputPreparation --------------------
EXTENDS Naturals, Sequences
CONSTANT Mode
VARIABLES phase, role, pin, prepared, anyKey, original, result, source, restored, admitted, review
BaseVars == <<phase, role, pin, prepared, anyKey, original, result, source, restored, admitted>>
vars == <<BaseVars, review>>
CreatedBinding == Mode \in {"CreatedBindingFixed", "CreatedBindingOldOnly", "CreatedBindingReplaced"}
Init == /\ phase = "Intent" /\ role \in {"Primary", "Follower"}
        /\ pin = "None" /\ prepared = FALSE /\ anyKey = FALSE /\ original = TRUE
        /\ result = "None" /\ source = (IF CreatedBinding THEN "OldBound" ELSE "PreSource")
        /\ restored = FALSE /\ admitted = FALSE
        /\ review \in [pc:{0}, kind:{"Taken","Attached"}, member:{"None"}, firstProof:{0}, proofs:{{}}, fifo:{TRUE}, taken:{FALSE}, pending:{TRUE}, receipts:{IF Mode \in {"StampBefore","StampFixed"} THEN {} ELSE {"two"}}, version:{0}, readVersion:{0}, stored:{"None"}, prefixStep : {0}, prefixReads : {0}, seed : {"Absent"}, prefixHash : {Mode \notin {"PrefixHashBefore", "PrefixHashFixed", "SupplyPrefixBefore", "SupplyPrefixFixed"}}, prefixFifo : {Mode \notin {"PrefixFifoBefore", "PrefixFifoFixed"}}, prefixLease : {1}, clearStep : {0}, clearOwner : (IF Mode \in {"ClearOwnerBefore", "ClearOwnerFixed"} THEN {FALSE, TRUE} ELSE {Mode \in {"ClearRouteBefore", "ClearRouteFixed"}}), clearDenied : {Mode \notin {"ClearRouteBefore", "ClearRouteFixed"}}, clearReadOnly : {Mode \in {"ClearReadOnlyBefore", "ClearReadOnlyFixed", "ClearRouteBefore", "ClearRouteFixed"}}, clearLease : {1}, clearRows : {1}, clearSignal : {FALSE}, clearIntents : {0}, clearHead : {FALSE}, unwindIdentity : (IF Mode \in {"ActivationForeignBefore", "ActivationForeignFixed"} THEN {"own", "other_message", "old_generation", "other_actor", "rebound"} ELSE {"own"}), available : {TRUE, FALSE}, producerOn : {FALSE}, bridgeOn : {FALSE}, hostOn : {FALSE}, ticketExecution : {"N1", "N2"}, nativeBinding : {0}, supplyTicket : {Mode \notin {"SupplyTicketBefore", "SupplyTicketFixed"}}, supplySource : {Mode \notin {"SupplySourceBefore", "SupplySourceFixed"}}, supplyKey : {Mode \notin {"SupplyKeyBefore", "SupplyKeyFixed"}}, supplyStamp : {Mode \notin {"SupplyStampBefore", "SupplyStampFixed"}}, bStep : {0}, bBatch : {FALSE}, bCompact : {FALSE}, bBatchResult : {"None"}, bCommits : {0}, bOwn : {Mode \in {"BarrierSelfBefore", "BarrierSelfFixed"}}, bOwnFirst : {Mode = "BarrierOwnFirstFixed"}, bAmbiguous : {FALSE}, hCaptured : {FALSE}, hClosed : {FALSE}, hReceipt : {FALSE}, hDurable : {FALSE}, hBarrier : {FALSE}, hUnrelated : {FALSE}, hVersion : {0}, hObserved : {0}, hRead : {FALSE}, hCommitVersion : {0}, hResultVersion : {0}, hWrites : {0}, hResults : {0}, hInjected : {0}, hNext : {0}, hRestarted : {FALSE}, hFlush : {Mode \notin {"HostedDurabilityBefore", "HostedDurabilityFixed", "HostedPendingBefore", "HostedPendingFixed", "HostedBarrierBefore", "HostedBarrierFixed"}}, hValid : (IF Mode \in {"HostedGuardBefore", "HostedGuardFixed"} THEN {"Good", "BadSource", "BadNonce", "BadUuid", "BadRange", "BadMembership", "BadHash", "Meta", "NoKey"} ELSE {"Good"}), hOtherOwner : {Mode \in {"HostedCollisionBefore", "HostedCollisionFixed"}}, hRace : (IF Mode \in {"HostedControlBefore", "HostedControlFixed"} THEN {"Cancel", "Terminate", "Clear", "Stop", "Release"} ELSE {"None"}), hControl : {FALSE}, hq : {[pc |-> 0, stage |-> [i \in {"A","B"} |-> IF i = "A" THEN "Waiting" ELSE "Absent"],
          fifo |-> <<"A">>, seen |-> [i \in {"A","B"} |-> FALSE],
          actual |-> [i \in {"A","B"} |-> "None"], member |-> [i \in {"A","B"} |-> FALSE],
          visible |-> [i \in {"A","B"} |-> FALSE], durable |-> [i \in {"A","B"} |-> FALSE],
          writes |-> [i \in {"A","B"} |-> 0], closed |-> [i \in {"A","B"} |-> FALSE],
          outcome |-> [i \in {"A","B"} |-> "None"], results |-> [i \in {"A","B"} |-> 0],
          cleanup |-> [i \in {"A","B"} |-> FALSE], heads |-> [i \in {"A","B"} |-> 0],
          injections |-> [i \in {"A","B"} |-> IF i = "A" THEN (IF Mode \in {"HostedQueueCurrentBareBefore","HostedQueueCurrentBareFixed"} THEN 0 ELSE 1) ELSE 0],
          lastActual |-> "None", lastTaken |-> "None", wrongDequeue |-> FALSE,
          flush |-> Mode \notin {"HostedQueueDurableBefore","HostedQueueDurableFixed"}, reads |-> 1]}]
Prepare == /\ phase = "Intent"
           /\ (~CreatedBinding \/ source \in {"CurrentBound", "Superseded"})
           /\ phase' = "Prepared" /\ prepared' = TRUE
           /\ pin' = IF role = "Primary" \/ Mode = "BorrowBusy" THEN "Primary" ELSE "None"
           /\ UNCHANGED <<role, anyKey, original, result, source, restored, admitted, review>>
AnyKey == /\ (phase = "Prepared" \/ (Mode = "KeyBeforePrepare" /\ phase = "Intent"))
          /\ (~CreatedBinding \/ source = "CurrentPinned")
          /\ phase' = "Unknown" /\ anyKey' = TRUE
          /\ UNCHANGED <<role, pin, prepared, original, result, source, restored, admitted, review>>
NotSent == /\ phase \in {"Intent", "Prepared"} /\ ~anyKey
           /\ (~CreatedBinding \/ Mode = "CreatedBindingOldOnly" \/ source = "Superseded")
           /\ phase' = "NotSent" /\ original' = (Mode # "DropNotSent")
           /\ UNCHANGED <<role, pin, prepared, anyKey, result, source, restored, admitted, review>>
RuntimeReady == /\ IF CreatedBinding
                      THEN /\ Mode # "CreatedBindingOldOnly" /\ source = "OldBound"
                           /\ source' = "CurrentBound"
                      ELSE /\ source = "PreSource" /\ source' = "Bound"
                /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, restored, admitted, review>>
PinRuntime == /\ CreatedBinding /\ prepared /\ source = "CurrentBound"
              /\ source' = "CurrentPinned"
              /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, restored, admitted, review>>
ReplaceRuntime == /\ Mode = "CreatedBindingReplaced" /\ ~anyKey
                  /\ source \in {"CurrentBound", "CurrentPinned"} /\ source' = "Superseded"
                  /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, restored, admitted, review>>
Restart == /\ phase \in {"Prepared", "Unknown", "NotSent"} /\ ~restored
           /\ restored' = TRUE
           /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, source, admitted, review>>
Done == /\ phase \in {"Unknown", "NotSent"} /\ source = "Bound" /\ restored
        /\ UNCHANGED vars
AcceptRow(row) == Mode = "ReceiptBefore" \/ row \in review.receipts
JoinPending == Mode # "OpenBefore" /\ review.pending /\ review.kind \in {"Taken","Attached"}
ReceiptOne == /\ Mode \in {"ReceiptBefore","ReceiptFixed"} /\ review.pc = 0
              /\ review' = [review EXCEPT !.pc = 1, !.member = IF AcceptRow("one") THEN "one" ELSE review.member]
              /\ UNCHANGED BaseVars
ReceiptCloseOne == /\ Mode \in {"ReceiptBefore","ReceiptFixed"} /\ review.pc = 1
                   /\ review' = [review EXCEPT !.pc = 2, !.firstProof = IF review.member = "one" THEN 1 ELSE 0,
                        !.proofs = IF review.member = "one" THEN {"one"} ELSE {}]
                   /\ UNCHANGED BaseVars
ReceiptTwo == /\ Mode \in {"ReceiptBefore","ReceiptFixed"} /\ review.pc = 2
              /\ review' = [review EXCEPT !.pc = 3,
                   !.member = IF review.member = "None" /\ AcceptRow("two") THEN "two" ELSE review.member,
                   !.proofs = IF review.member = "None" /\ AcceptRow("two") THEN {"two"} ELSE {}]
              /\ UNCHANGED BaseVars
PopAll == /\ Mode \in {"PopAllBefore","PopAllFixed"} /\ review.pc = 0
          /\ review' = [review EXCEPT !.pc = 1, !.fifo = IF Mode # "PopAllBefore" THEN FALSE ELSE review.fifo]
          /\ UNCHANGED BaseVars
SecondDequeue == /\ Mode \in {"PopAllBefore","PopAllFixed"} /\ review.pc = 1
                 /\ review' = [review EXCEPT !.pc = 2, !.taken = (IF review.fifo THEN "one" ELSE "two") = "two"]
                 /\ UNCHANGED BaseVars
SecondClose == /\ Mode \in {"PopAllBefore","PopAllFixed"} /\ review.pc = 2
               /\ review' = [review EXCEPT !.pc = 3, !.proofs = IF review.taken THEN {"two"} ELSE {}]
               /\ UNCHANGED BaseVars
PendingOpen == /\ Mode \in {"OpenBefore","OpenFixed"} /\ review.pc = 0
               /\ review' = [review EXCEPT !.pc = 1, !.member = IF JoinPending /\ AcceptRow("two") THEN "two" ELSE review.member]
               /\ UNCHANGED BaseVars
PendingClose == /\ Mode \in {"OpenBefore","OpenFixed"} /\ review.pc = 1
                /\ review' = [review EXCEPT !.pc = 2, !.proofs = IF review.member = "two" THEN {"two"} ELSE {}]
                /\ UNCHANGED BaseVars
NativeTypedAdmission == /\ ~admitted
                        /\ (Mode = "UntypedAdmission" \/ (prepared /\ anyKey /\ source = "Bound"))
                        /\ admitted' = TRUE
                        /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, source, restored, review>>
StampRead == /\ Mode \in {"StampBefore","StampFixed"} /\ review.pc = 0
             /\ review' = [review EXCEPT !.pc = 1, !.readVersion = review.version, !.member = "one"]
             /\ UNCHANGED BaseVars
StampReceipt == /\ Mode \in {"StampBefore","StampFixed"} /\ review.pc = 1
                /\ review' = [review EXCEPT !.pc = 2, !.version = 1, !.receipts = {"two"}]
                /\ UNCHANGED BaseVars
StampCommit == /\ Mode \in {"StampBefore","StampFixed"} /\ review.pc = 2
               /\ review' = [review EXCEPT !.pc = 3,
                    !.stored = IF Mode = "StampBefore" \/ review.readVersion = review.version THEN review.member ELSE review.stored]
               /\ UNCHANGED BaseVars
StampRetry == /\ Mode \in {"StampBefore","StampFixed"} /\ review.pc = 3 /\ review.stored = "None"
              /\ review' = [review EXCEPT !.pc = 4, !.readVersion = review.version, !.member = "two"]
              /\ UNCHANGED BaseVars
StampOwn == /\ Mode \in {"StampBefore","StampFixed"} /\ review.pc = 4
            /\ review.member \in review.receipts /\ review.readVersion = review.version
            /\ review' = [review EXCEPT !.pc = 5, !.stored = review.member]
            /\ UNCHANGED BaseVars
Next == StampRead \/ StampReceipt \/ StampCommit \/ StampRetry \/ StampOwn \/ NativeTypedAdmission \/ Prepare \/ AnyKey \/ NotSent \/ RuntimeReady \/ Restart \/ Done
        \/ ReceiptOne \/ ReceiptCloseOne \/ ReceiptTwo \/ PopAll \/ SecondDequeue \/ SecondClose \/ PendingOpen \/ PendingClose
        \/ PinRuntime \/ ReplaceRuntime
Spec == Init /\ [][Next]_vars /\ WF_vars(Prepare) /\ WF_vars(AnyKey)
        /\ WF_vars(StampRead) /\ WF_vars(StampReceipt) /\ WF_vars(StampCommit) /\ WF_vars(StampRetry) /\ WF_vars(StampOwn)
        /\ WF_vars(NotSent) /\ WF_vars(RuntimeReady) /\ WF_vars(Restart)
        /\ WF_vars(ReceiptOne) /\ WF_vars(ReceiptCloseOne) /\ WF_vars(ReceiptTwo)
        /\ WF_vars(PopAll) /\ WF_vars(SecondDequeue) /\ WF_vars(SecondClose)
        /\ WF_vars(PendingOpen) /\ WF_vars(PendingClose) /\ WF_vars(NativeTypedAdmission)
        /\ WF_vars(PinRuntime) /\ WF_vars(ReplaceRuntime)
CreatedKeyRequiresCurrentPin == CreatedBinding /\ anyKey => source = "CurrentPinned"
FirstInputEventuallyKeyed == <>anyKey
InvalidBindingEventuallyHeld == (source = "Superseded" \/ Mode = "CreatedBindingOldOnly") ~> (phase = "NotSent" /\ ~anyKey)
NoKeyBeforePrepare == anyKey => prepared
FollowerNoAuthority == role = "Follower" => pin = "None"
NoSilentLoss == original
NoNativeSettlement == result = "None"
PrimaryPinPreserved == (role = "Primary" /\ prepared) => pin = "Primary"
PreparationEventuallyLeavesIntent == <>(phase # "Intent")
SourceEventuallyBound == <>(source = "Bound")
NoForeignReceiptProof == review.firstProof = 0 /\ review.proofs \subseteq {"two"}
PopAllNoDebt == (Mode \in {"PopAllBefore","PopAllFixed"} /\ review.pc > 0) => ~review.fifo
EvidenceEventuallyOwn == (Mode \in {"ReceiptBefore","ReceiptFixed","PopAllBefore","PopAllFixed","OpenBefore","OpenFixed"}) => <>(review.proofs = {"two"})

NoUntypedAdmission == admitted => (prepared /\ anyKey /\ source = "Bound" /\ (role = "Primary" => pin = "Primary"))
TypedAdmissionEventuallyAvailable == (phase = "Unknown" /\ source = "Bound") ~> admitted
FreshRegistrationResult == review.stored = "None" \/ review.readVersion = review.version
ReceiptEventuallyCommits == <>(review.stored = "two")

\* The reopen pass owns the seed; a pre-key caller closes its unstarted scope on return.
PrefixHashPass == /\ review.prefixStep = 0
                  /\ review' = [review EXCEPT !.prefixStep = 1, !.prefixReads = 1,
                       !.seed = IF Mode = "PrefixGapBefore" THEN "Absent"
                          ELSE IF (review.prefixHash /\ review.prefixFifo) \/ Mode \in {"PrefixHashBefore", "PrefixFifoBefore"}
                               THEN "Ready" ELSE "Unavailable"]
                  /\ UNCHANGED BaseVars
PrefixTicketChange == /\ review.prefixStep = 1
                      /\ review' = [review EXCEPT !.prefixStep = 2,
                           !.prefixReads = IF Mode = "PrefixReadBefore" THEN 2 ELSE review.prefixReads]
                      /\ UNCHANGED BaseVars
PrefixScopeClose == /\ review.prefixStep = 2 /\ review.seed # "Absent"
                    /\ review' = [review EXCEPT !.prefixStep = 3, !.prefixLease = 0]
                    /\ UNCHANGED BaseVars
PrefixNext == PrefixHashPass \/ PrefixTicketChange \/ PrefixScopeClose
PrefixSpec == Init /\ [][PrefixNext]_vars /\ WF_vars(PrefixHashPass)
              /\ WF_vars(PrefixTicketChange) /\ WF_vars(PrefixScopeClose)
PrefixAuthenticated == review.seed = "Ready" => review.prefixHash /\ review.prefixFifo
PrefixNoReread == review.prefixReads <= 1
PrefixNoFabrication == result = "None" /\ original
PrefixSeedEventuallyAvailable == <>(review.seed # "Absent")
PrefixLeaseEventuallyFree == <>(review.prefixLease = 0)


\* Clear first refuses unsupported snapshots, then native admission, then delegates to V2.
ClearAttempt == /\ review.clearStep = 0
                /\ LET bypass == Mode = "ClearOwnerBefore" /\ review.clearOwner
                       readonlyBypass == Mode = "ClearReadOnlyBefore"
                       clears == bypass \/ readonlyBypass
                   IN review' = [review EXCEPT !.clearStep = 1,
                        !.clearLease = IF clears THEN 0 ELSE @,
                        !.clearRows = IF clears THEN 0 ELSE @,
                        !.clearSignal = clears,
                        !.clearIntents = IF readonlyBypass \/ (Mode = "ClearRouteBefore" /\ review.clearOwner /\ ~review.clearDenied) THEN 1 ELSE @]
                /\ UNCHANGED BaseVars
ClearRepair == /\ review.clearStep = 1
               /\ review' = [review EXCEPT !.clearStep = 2,
                    !.clearDenied = FALSE, !.clearReadOnly = FALSE]
               /\ UNCHANGED BaseVars
ClearDelegate == /\ review.clearStep = 2 /\ ~review.clearDenied /\ ~review.clearReadOnly
                 /\ review' = [review EXCEPT !.clearStep = 3, !.clearOwner = TRUE,
                      !.clearLease = 0, !.clearRows = 0, !.clearSignal = TRUE, !.clearHead = TRUE]
                 /\ UNCHANGED BaseVars
ClearSpec == Init /\ [][ClearAttempt \/ ClearRepair \/ ClearDelegate]_vars
             /\ WF_vars(ClearAttempt) /\ WF_vars(ClearRepair) /\ WF_vars(ClearDelegate)
ClearRefusalKeepsOwnership == review.clearStep = 1 =>
    review.clearLease = 1 /\ review.clearRows = 1 /\ ~review.clearSignal
ClearReadOnlyKeepsIntent == (review.clearStep = 1 /\ review.clearReadOnly) => review.clearIntents = 0
ClearEventuallyProgresses == <>(review.clearLease = 0 /\ review.clearRows = 0 /\ review.clearHead)

\* Registration followed by a Watcher Start may re-arm a generic deadline.
BackstopRegister == /\ review.pc = 0
                    /\ prepared' = TRUE /\ phase' = "Prepared"
                    /\ review' = [review EXCEPT !.pc = 1]
                    /\ UNCHANGED <<role, pin, anyKey, original, result, source, restored, admitted>>
BackstopKey == /\ review.pc = 1 /\ anyKey' = TRUE /\ phase' = "Unknown"
               /\ review' = [review EXCEPT !.pc = 2]
               /\ UNCHANGED <<role, pin, prepared, original, result, source, restored, admitted>>
BackstopWatcher == /\ review.pc = 2 /\ review' = [review EXCEPT !.pc = 3]
                   /\ UNCHANGED BaseVars
BackstopFinalize == /\ review.pc = 3
                    /\ review' = [review EXCEPT !.pc = 4,
                         !.stored = IF Mode = "BackstopBefore" THEN "Cancelled" ELSE @,
                         !.clearLease = IF Mode = "BackstopBefore" THEN 0 ELSE @,
                         !.clearRows = IF Mode = "BackstopBefore" THEN 0 ELSE @]
                    /\ UNCHANGED BaseVars
BackstopSpec == Init /\ [][BackstopRegister \/ BackstopKey \/ BackstopWatcher \/ BackstopFinalize]_vars
                /\ WF_vars(BackstopRegister) /\ WF_vars(BackstopKey) /\ WF_vars(BackstopWatcher) /\ WF_vars(BackstopFinalize)
NativeBackstopKeepsInput == review.stored = "None" /\ review.clearLease = 1 /\ review.clearRows = 1
BackstopWasAttempted == <>(review.pc = 4)

SupplyCaptured == /\ review.pc = 0
                  /\ prepared' = TRUE /\ phase' = "Unknown"
                  /\ anyKey' = review.supplyKey
                  /\ source' = IF review.supplySource THEN "Bound" ELSE "PreSource"
                  /\ pin' = IF role = "Primary" THEN "Primary" ELSE "None"
                  /\ review' = [review EXCEPT !.pc = 1, !.prefixReads = 1, !.seed = IF review.prefixHash /\ review.prefixFifo THEN "Ready" ELSE "Unavailable"]
                  /\ UNCHANGED <<role, original, result, restored, admitted>>
SupplyRegistration == /\ review.pc = 1
                      /\ review' = [review EXCEPT !.pc = 2, !.version = 1,
                           !.readVersion = IF review.supplyStamp THEN 1 ELSE 0, !.receipts = {"two"}]
                      /\ UNCHANGED BaseVars
OOffer == /\ review.pc = 2 /\ Mode \notin {"SupplyQueueBefore", "SupplyWithdrawBefore"}
          /\ (review.seed = "Ready" \/ Mode = "SupplyPrefixBefore")
          /\ review' = [review EXCEPT !.pc = 3]
          /\ UNCHANGED BaseVars
SupplyValid == prepared /\ anyKey /\ source = "Bound" /\ review.supplyTicket /\ review.readVersion = review.version
               /\ review.seed = "Ready" /\ review.prefixHash /\ review.prefixFifo
SupplyBypass == Mode \in {"SupplyTicketBefore", "SupplySourceBefore", "SupplyKeyBefore", "SupplyStampBefore", "SupplyPrefixBefore"}
NativePreparedAdmit == /\ review.pc = 3 /\ (SupplyValid \/ SupplyBypass)
                       /\ admitted' = TRUE /\ review' = [review EXCEPT !.pc = 4]
                       /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, source, restored>>
SupplyRejected == /\ ((review.pc = 3 /\ ~SupplyValid /\ ~SupplyBypass)
                       \/ (review.pc = 2 /\ review.seed # "Ready" /\ Mode # "SupplyPrefixBefore"))
                   /\ review' = [review EXCEPT !.pc = 11]
                   /\ UNCHANGED BaseVars
SupplyResult == /\ review.pc = 4 /\ admitted
                /\ result' = IF Mode = "SupplyWithdrawFixed" THEN "WithdrawnNotExecuted" ELSE "Executed"
                /\ review' = [review EXCEPT !.pc = 5, !.firstProof = 1, !.proofs = {"two"}]
                /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored, admitted>>
SupplyActorCAS == /\ review.pc = 5 /\ result # "None"
                  /\ review' = [review EXCEPT !.pc = 6, !.clearLease = IF role = "Primary" THEN 0 ELSE @]
                  /\ UNCHANGED BaseVars
SupplyRowCAS == /\ review.pc = 6 /\ (role = "Follower" \/ review.clearLease = 0)
                /\ review' = [review EXCEPT !.pc = 7, !.clearRows = IF role = "Primary" THEN 0 ELSE @]
                /\ UNCHANGED BaseVars
SupplyWake == /\ review.pc = 7 /\ (role = "Follower" \/ review.clearRows = 0)
              /\ review' = [review EXCEPT !.pc = 8, !.clearHead = IF role = "Primary" THEN TRUE ELSE @]
              /\ UNCHANGED BaseVars
ForeignTypedRun == /\ review.pc >= 8 /\ review.pc < 11
                   /\ review' = [review EXCEPT !.pc = @ + 1,
                        !.firstProof = IF Mode = "ForeignTypedRunsBefore" THEN 2 ELSE @,
                        !.proofs = IF Mode = "ForeignTypedRunsBefore" THEN {"two", "foreign"} ELSE @]
                   /\ UNCHANGED BaseVars
SupplySpec == Init /\ [][SupplyCaptured \/ SupplyRegistration \/ OOffer \/ NativePreparedAdmit \/ SupplyRejected
              \/ SupplyResult \/ SupplyActorCAS \/ SupplyRowCAS \/ SupplyWake \/ ForeignTypedRun]_vars
              /\ WF_vars(SupplyCaptured) /\ WF_vars(SupplyRegistration) /\ WF_vars(OOffer)
              /\ WF_vars(NativePreparedAdmit) /\ WF_vars(SupplyRejected) /\ WF_vars(SupplyResult)
              /\ WF_vars(SupplyActorCAS) /\ WF_vars(SupplyRowCAS) /\ WF_vars(SupplyWake) /\ WF_vars(ForeignTypedRun)
SupplyFollowerNoParent == role = "Follower" => review.clearLease = 1 /\ review.clearRows = 1 /\ ~review.clearHead
SupplyTyped == admitted => SupplyValid
SupplyOrder == /\ (review.clearLease = 0 => result # "None")
               /\ (review.clearRows = 0 => review.clearLease = 0)
               /\ (review.clearHead => review.clearRows = 0)
SupplyResultEventually == <>(result # "None")
SupplyLeaseEventuallyFree == role = "Primary" => <>(review.clearLease = 0)
SupplyHeadEventuallyInjected == role = "Primary" => <>review.clearHead
SupplyRejectedEventually == <>(review.pc = 11)
NoForeignResponse == review.firstProof <= 1 /\ review.proofs \subseteq {"two"}
\* Restored custody accepts an authentic result without minting a current live actor.
SupplyBootCapture == /\ review.pc = 0 /\ restored' = TRUE
                     /\ result' = IF Mode \in {"SupplySavedBefore", "SupplySavedFixed"} THEN "Executed" ELSE "None"
                     /\ review' = [review EXCEPT !.pc = 1, !.clearLease = 0,
                          !.firstProof = IF Mode \in {"SupplySavedBefore", "SupplySavedFixed"} THEN 1 ELSE 0,
                          !.prefixReads = 1]
                     /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, admitted>>
SupplyBootOffer == /\ review.pc = 1
                   /\ admitted' = (Mode = "SupplyBootBefore")
                   /\ review' = [review EXCEPT !.pc = 2]
                   /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, source, restored>>
SupplyBootResult == /\ review.pc = 2 /\ result' = "Executed"
                    /\ review' = [review EXCEPT !.pc = 3,
                         !.firstProof = IF result = "None" \/ Mode = "SupplySavedBefore" THEN @ + 1 ELSE @]
                    /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored, admitted>>
SupplyBootRow == /\ review.pc = 3 /\ result # "None"
                 /\ review' = [review EXCEPT !.pc = 4, !.clearRows = 0]
                 /\ UNCHANGED BaseVars
SupplyBootWake == /\ review.pc = 4 /\ review.clearRows = 0
                  /\ review' = [review EXCEPT !.pc = 5, !.clearHead = TRUE]
                  /\ UNCHANGED BaseVars
SupplyBootSpec == Init /\ [][SupplyBootCapture \/ SupplyBootOffer \/ SupplyBootResult \/ SupplyBootRow \/ SupplyBootWake]_vars
                  /\ WF_vars(SupplyBootCapture) /\ WF_vars(SupplyBootOffer) /\ WF_vars(SupplyBootResult)
                  /\ WF_vars(SupplyBootRow) /\ WF_vars(SupplyBootWake)
SupplyBootNoRemint == ~admitted
SupplySavedExactlyOnce == review.firstProof <= 1
SupplyBootEventuallyFree == <>(review.clearRows = 0 /\ review.clearHead)

\* Native supply chooses a binding per ticket; notice attachment keeps its first binding.
ResumeSelect == /\ review.pc = 0
                /\ review' = [review EXCEPT !.pc = 1, !.nativeBinding =
                     IF Mode = "ResumeFirstBefore" THEN 1
                     ELSE IF Mode = "ResumeLatestBefore" THEN 2
                     ELSE IF review.ticketExecution = "N1" THEN 1 ELSE 2]
                /\ restored' = TRUE
                /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, source, admitted>>
ResumeAdmit == /\ review.pc = 1
               /\ review.nativeBinding = (IF review.ticketExecution = "N1" THEN 1 ELSE 2)
               /\ result' = "Executed" /\ admitted' = TRUE
               /\ review' = [review EXCEPT !.pc = 2, !.clearLease = 0, !.clearRows = 0, !.clearHead = TRUE]
               /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored>>
ResumeSpec == Init /\ [][ResumeSelect \/ ResumeAdmit]_vars
              /\ WF_vars(ResumeSelect) /\ WF_vars(ResumeAdmit)
ResumeTicketBinding == admitted => review.nativeBinding = (IF review.ticketExecution = "N1" THEN 1 ELSE 2)
ResumeOutcomeEventually == <>(result = "Executed")
ResumeLeaseFree == <>(review.clearLease = 0)

\* Activation is shared; a proven pre-key refusal returns only its own lease.
ActivationEnable == /\ review.pc = 0
                    /\ review' = [review EXCEPT !.pc = 1,
                         !.producerOn = Mode # "ActivationOffBefore",
                         !.hostOn = Mode # "ActivationOffBefore",
                         !.bridgeOn = Mode \notin {"ActivationOffBefore", "ActivationSplitBefore"}]
                    /\ UNCHANGED BaseVars
ActivationPrepare == /\ review.pc = 1 /\ prepared' = (review.unwindIdentity = "own")
                     /\ review' = [review EXCEPT !.pc = 2, !.available = @ /\ review.unwindIdentity = "own"]
                     /\ UNCHANGED <<phase, role, pin, anyKey, original, result, source, restored, admitted>>
ActivationNotSent == /\ review.pc = 2 /\ ~review.available /\ ~anyKey
                     /\ phase' = "NotSent"
                     /\ review' = [review EXCEPT !.pc = 5,
                          !.clearLease = IF role = "Primary" /\ Mode # "ActivationUnwindBefore" /\ (review.unwindIdentity = "own" \/ Mode = "ActivationForeignBefore") THEN 0 ELSE @]
                     /\ UNCHANGED <<role, pin, prepared, anyKey, original, result, source, restored, admitted>>
ActivationKey == /\ review.pc = 2 /\ review.available
                 /\ review.producerOn /\ review.hostOn /\ review.bridgeOn
                 /\ anyKey' = TRUE /\ phase' = "Unknown"
                 /\ review' = [review EXCEPT !.pc = 3]
                 /\ UNCHANGED <<role, pin, prepared, original, result, source, restored, admitted>>
ActivationResult == /\ review.pc = 3 /\ anyKey /\ result' = "Executed"
                    /\ review' = [review EXCEPT !.pc = 5,
                         !.clearLease = IF role = "Primary" THEN 0 ELSE @,
                         !.clearRows = IF role = "Primary" THEN 0 ELSE @,
                         !.clearHead = role = "Primary"]
                    /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored, admitted>>
ActivationSpec == Init /\ [][ActivationEnable \/ ActivationPrepare \/ ActivationNotSent \/ ActivationKey \/ ActivationResult]_vars
                  /\ WF_vars(ActivationEnable) /\ WF_vars(ActivationPrepare) /\ WF_vars(ActivationNotSent)
                  /\ WF_vars(ActivationKey) /\ WF_vars(ActivationResult)
ActivationShared == review.pc > 0 => review.producerOn = review.hostOn /\ review.hostOn = review.bridgeOn
ActivationNoFabrication == ~anyKey => result = "None" /\ original
ActivationLeaseFree == (role = "Primary" /\ review.unwindIdentity = "own") => <>(review.clearLease = 0)
ActivationFinishes == <>(review.pc = 5)
ActivationNoForeignUnwind == review.unwindIdentity # "own" => review.clearLease = 1

\* Native-only barriers preserve the common O tracker's prompt semantics.
BUser == /\ review.bStep = 0 /\ anyKey' = TRUE
         /\ review' = [review EXCEPT !.bStep = 1]
         /\ UNCHANGED <<phase, role, pin, prepared, original, result, source, restored, admitted>>
BEndTurn == /\ review.bStep = 1 /\ review' = [review EXCEPT !.bStep = 2]
            /\ UNCHANGED BaseVars
BStopOnly == /\ review.bStep = 2 /\ review' = [review EXCEPT !.bStep = 3]
             /\ UNCHANGED BaseVars
BOwnStrict == /\ review.bStep = 3 /\ review.bOwnFirst
              /\ result' = "Executed"
              /\ review' = [review EXCEPT !.bStep = 6, !.bBatchResult = "Executed", !.bCommits = 1]
              /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored, admitted>>
BPrompt == /\ ((review.bStep = 3 /\ ~review.bOwnFirst) \/ (review.bStep = 6 /\ review.bOwnFirst))
           /\ LET foreign == ~review.bOwn /\ ~review.bOwnFirst
                  aliases == Mode = "BarrierIdentityBefore"
                  blocks == (foreign /\ ~aliases) \/ Mode = "BarrierSelfBefore"
              IN review' = [review EXCEPT !.bStep = 4,
                   !.bBatch = blocks /\ Mode # "BarrierForeignBefore",
                   !.bCompact = blocks /\ Mode \notin {"BarrierForeignBefore", "BarrierOneSideBefore"}]
           /\ UNCHANGED BaseVars
BCloser == /\ review.bStep = 4
           /\ LET resets == Mode = "BarrierLateOwnBefore"
                  batch == review.bBatch /\ ~resets
                  compact == review.bCompact /\ ~resets
                  creates == result = "None" /\ ~compact
              IN /\ result' = IF creates THEN "Executed" ELSE result
                 /\ review' = [review EXCEPT !.bStep = 5,
                      !.bBatch = batch, !.bCompact = compact,
                      !.bBatchResult = IF @ = "None" /\ ~batch THEN "Executed" ELSE @,
                      !.bCommits = IF creates THEN @ + 1 ELSE @]
           /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored, admitted>>
BDone == /\ review.bStep = 5 /\ UNCHANGED vars
BarrierSpec == Init /\ [][BUser \/ BEndTurn \/ BStopOnly \/ BOwnStrict \/ BPrompt \/ BCloser \/ BDone]_vars
               /\ WF_vars(BUser) /\ WF_vars(BEndTurn) /\ WF_vars(BStopOnly)
               /\ WF_vars(BOwnStrict) /\ WF_vars(BPrompt) /\ WF_vars(BCloser)
BarrierNoForeignExecuted == (~review.bOwn /\ ~review.bOwnFirst) => result = "None"
BarrierFoldEquivalent == review.bBatch = review.bCompact /\ review.bBatchResult = result
BarrierSingleResult == review.bCommits <= 1
BarrierOwnEventuallySettles == review.bOwn => <>(result = "Executed")
BarrierDecisionEventually == <>(review.bStep = 5)
BarrierOwnFirstPreserved == (review.bOwnFirst /\ review.bStep \in {4,5,6}) => result = "Executed"


\* Classification uncertainty blocks a durable marker; receipt change reevaluates cached facts.
BATakeOwn == /\ review.bStep = 0
              /\ review' = [review EXCEPT !.bStep = 1]
              /\ UNCHANGED BaseVars
BAUnresolvedFollower == /\ review.bStep = 1
                        /\ review' = [review EXCEPT !.bStep = 2, !.bAmbiguous = TRUE]
                        /\ UNCHANGED BaseVars
BAStrict == /\ review.bStep = 2
             /\ review' = [review EXCEPT !.bStep = 3]
             /\ UNCHANGED BaseVars
BAForeign == /\ review.bStep = 3
              /\ LET marker == Mode = "BarrierAmbiguousBefore" \/ ~review.bAmbiguous
                 IN review' = [review EXCEPT !.bStep = 4, !.bBatch = marker, !.bCompact = marker]
              /\ UNCHANGED BaseVars
BAReceipt == /\ review.bStep = 4
              /\ review' = [review EXCEPT !.bStep = 5, !.bAmbiguous = FALSE,
                   !.bBatchResult = IF review.bBatch THEN "None" ELSE "Executed"]
              /\ result' = (IF review.bCompact THEN "None" ELSE "Executed")
              /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored, admitted>>
BADone == /\ review.bStep = 5 /\ UNCHANGED vars
BarrierAmbiguousSpec == Init /\ [][BATakeOwn \/ BAUnresolvedFollower \/ BAStrict \/ BAForeign \/ BAReceipt \/ BADone]_vars
                        /\ WF_vars(BATakeOwn) /\ WF_vars(BAUnresolvedFollower) /\ WF_vars(BAStrict)
                        /\ WF_vars(BAForeign) /\ WF_vars(BAReceipt)
BarrierAmbiguousNoMarker == review.bAmbiguous => (~review.bBatch /\ ~review.bCompact)
BarrierReceiptEventuallySettles == <>(result = "Executed")


\* Metadata admission and receipt admission have independent safety gates.
HostedPrepare == /\ review.pc = 0
                 /\ phase' = "Prepared" /\ prepared' = TRUE
                 /\ pin' = IF role = "Primary" THEN "Primary" ELSE "None"
                 /\ review' = [review EXCEPT !.pc = 1]
                 /\ UNCHANGED <<role, anyKey, original, result, source, restored, admitted>>
HostedStamp == /\ review.pc = 1 /\ review.available
               /\ review' = [review EXCEPT !.pc = 2,
                    !.nativeBinding = IF Mode = "HostedBefore" THEN 0
                       ELSE IF review.ticketExecution = "N1" THEN 1 ELSE 2]
               /\ UNCHANGED BaseVars
HostedRefuse == /\ review.pc = 1 /\ ~review.available
                /\ phase' = "NotSent"
                /\ review' = [review EXCEPT !.pc = 7, !.clearLease = 0, !.clearRows = 0]
                /\ UNCHANGED <<role, pin, prepared, anyKey, original, result, source, restored, admitted>>
HostedKey == /\ review.pc = 2 /\ anyKey' = TRUE /\ phase' = "Unknown"
             /\ review' = [review EXCEPT !.pc = 3, !.hInjected = @ + 1]
             /\ UNCHANGED <<role, pin, prepared, original, result, source, restored, admitted>>
HostedCapture == /\ review.pc = 3
                 /\ review.nativeBinding = (IF review.ticketExecution = "N1" THEN 1 ELSE 2)
                 /\ (Mode \notin {"HostedBootReceiptBefore", "HostedBootReceiptFixed"} \/ restored)
                 /\ source' = "Bound"
                 /\ review' = [review EXCEPT !.pc = 4, !.hCaptured = TRUE,
                      !.prefixReads = @ + 1]
                 /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, restored, admitted>>
HostedRead == /\ review.pc \in {4,5,6} /\ ~review.hRead
              /\ review' = [review EXCEPT !.hRead = TRUE, !.hObserved = review.hVersion]
              /\ UNCHANGED BaseVars
HostedReceipt == /\ review.pc \in {4,5,6} /\ review.hCaptured /\ review.hRead
                 /\ ~review.hReceipt
                 /\ Mode \notin {"HostedReceiptBefore", "HostedBootReceiptBefore"}
                 /\ ~(Mode = "HostedRestartBefore" /\ restored)
                 /\ (review.hValid = "Good" \/ Mode = "HostedGuardBefore")
                 /\ (~review.hOtherOwner \/ Mode = "HostedCollisionBefore")
                 /\ review.hObserved = review.hVersion
                 /\ review' = [review EXCEPT !.hReceipt = TRUE, !.hVersion = @ + 1,
                      !.hWrites = @ + 1]
                 /\ UNCHANGED BaseVars
HostedReceiptAck == /\ review.hReceipt /\ ~review.hDurable /\ review.hFlush
                    /\ review' = [review EXCEPT !.hDurable = TRUE]
                    /\ UNCHANGED BaseVars
HostedBarrier == /\ review.pc = 5 /\ review.hReceipt /\ ~review.hBarrier
                 /\ Mode \in {"HostedBarrierBefore", "HostedBarrierFixed"}
                 /\ (review.hDurable \/ Mode = "HostedBarrierBefore")
                 /\ review' = [review EXCEPT !.hBarrier = TRUE]
                 /\ UNCHANGED BaseVars
HostedUnrelated == /\ review.pc = 6 /\ ~review.hUnrelated
                   /\ Mode \in {"HostedSavedBefore", "HostedSavedFixed"}
                   /\ review' = [review EXCEPT !.hUnrelated = TRUE, !.hFlush = FALSE]
                   /\ UNCHANGED BaseVars
HostedReobserve == /\ review.pc \in {4,5,6} /\ review.hRead
                   /\ review.hObserved # review.hVersion
                   /\ Mode # "HostedStampBefore"
                   /\ review' = [review EXCEPT !.hObserved = review.hVersion,
                        !.prefixReads = IF Mode = "HostedReadBefore" THEN @ + 1 ELSE @]
                   /\ UNCHANGED BaseVars
HostedClose == /\ review.pc = 4 /\ review.hCaptured
               /\ review' = [review EXCEPT !.pc = 5, !.hClosed = TRUE]
               /\ UNCHANGED BaseVars
HostedResult == /\ review.pc = 5 /\ review.hClosed
                /\ (result = "None" \/ (Mode = "HostedControlBefore" /\ review.hControl /\ result = "Control"))
                /\ (review.hReceipt \/ Mode = "HostedBypassBefore")
                /\ (review.hDurable \/ Mode \in {"HostedDurabilityBefore", "HostedPendingBefore", "HostedBypassBefore"})
                /\ (review.hObserved = review.hVersion \/ Mode = "HostedStampBefore")
                /\ (Mode \notin {"HostedRestartBefore", "HostedRestartFixed"} \/ restored)
                /\ result' = "Executed"
                /\ review' = [review EXCEPT !.hResults = @ + 1,
                     !.hCommitVersion = review.hObserved, !.hResultVersion = review.hVersion,
                     !.clearLease = 0, !.clearRows = 0]
                /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored, admitted>>
HostedControl == /\ review.pc \in {4,5} /\ review.hRace # "None"
                 /\ result = "None" /\ ~review.hControl
                 /\ result' = "Control"
                 /\ review' = [review EXCEPT !.hControl = TRUE, !.hResults = @ + 1,
                      !.clearLease = 0, !.clearRows = 0]
                 /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, source, restored, admitted>>
HostedRestart == /\ ~restored /\ result = "None"
                 /\ ((Mode \in {"HostedBootReceiptBefore", "HostedBootReceiptFixed"} /\ review.pc = 3)
                    \/ (Mode \in {"HostedRestartBefore", "HostedRestartFixed"}
                        /\ review.pc = 5 /\ review.hReceipt))
                 /\ restored' = TRUE /\ source' = "PreSource"
                 /\ review' = [review EXCEPT !.pc = 3, !.hCaptured = FALSE,
                      !.hClosed = FALSE, !.hRead = FALSE, !.hObserved = 0,
                      !.hRestarted = TRUE, !.clearLease = 0,
                      !.hReceipt = IF Mode = "HostedRestartBefore" THEN FALSE ELSE @]
                 /\ UNCHANGED <<phase, role, pin, prepared, anyKey, original, result, admitted>>
HostedFlush == /\ ~review.hFlush /\ review.pc \in {4,5}
               /\ review' = [review EXCEPT !.hFlush = TRUE]
               /\ UNCHANGED BaseVars
HostedAdvance == /\ review.pc = 5 /\ result # "None"
                 /\ review' = [review EXCEPT !.pc = 6]
                 /\ UNCHANGED BaseVars
HostedNextHead == /\ review.pc = 6
                  /\ (Mode # "HostedSavedBefore" \/ review.hFlush)
                  /\ review' = [review EXCEPT !.pc = 7, !.hNext = @ + 1]
                  /\ UNCHANGED BaseVars
HostedNext == HostedPrepare \/ HostedStamp \/ HostedRefuse \/ HostedKey \/ HostedCapture
              \/ HostedRead \/ HostedReceipt \/ HostedReceiptAck \/ HostedBarrier \/ HostedUnrelated \/ HostedReobserve \/ HostedClose \/ HostedResult
              \/ HostedControl \/ HostedRestart \/ HostedFlush \/ HostedAdvance \/ HostedNextHead
HostedSpec == Init /\ role = "Primary" /\ [][HostedNext]_vars
              /\ WF_vars(HostedPrepare) /\ WF_vars(HostedStamp) /\ WF_vars(HostedRefuse)
              /\ WF_vars(HostedKey) /\ WF_vars(HostedCapture) /\ WF_vars(HostedRead)
              /\ WF_vars(HostedReceipt) /\ WF_vars(HostedReceiptAck) /\ WF_vars(HostedBarrier) /\ WF_vars(HostedUnrelated) /\ WF_vars(HostedReobserve) /\ WF_vars(HostedClose)
              /\ WF_vars(HostedResult) /\ WF_vars(HostedControl) /\ WF_vars(HostedRestart)
              /\ WF_vars(HostedFlush) /\ WF_vars(HostedAdvance) /\ WF_vars(HostedNextHead)
HostedIdentityBeforeKey == anyKey => review.nativeBinding = (IF review.ticketExecution = "N1" THEN 1 ELSE 2)
HostedOnlyCloserCompletes == result = "Executed" => source = "Bound" /\ anyKey /\ review.hClosed
HostedEventuallyUnblocks == <>(review.clearLease = 0 /\ review.clearRows = 0)
HostedReceiptRequired == result = "Executed" => review.hReceipt
HostedReceiptAuthentic == review.hReceipt => (review.hCaptured \/ review.hRestarted) /\ review.hValid = "Good"
HostedReceiptDurable == (result = "Executed" \/ review.hBarrier) => review.hDurable
HostedReceiptFresh == result = "Executed" => review.hCommitVersion = review.hResultVersion
HostedReceiptRowUnique == review.hReceipt => ~review.hOtherOwner
HostedNoReplay == review.hInjected <= 1 /\ review.hNext <= 1
HostedResultOnce == review.hResults <= 1 /\ review.hWrites <= 1
HostedNoAddedReads == review.prefixReads <= (IF review.hRestarted THEN 2 ELSE 1)
HostedControlPreserved == review.hControl => result = "Control"
HostedReceiptSurvivesBoot == (review.hRestarted /\ review.hWrites > 0) => review.hReceipt
\* A durable receipt remains authentic while the restarted owner reauthenticates its prefix.
HostedReceiptSourceRetained == review.hReceipt => source = "Bound" \/ review.hRestarted
HostedIdleEventuallySettles ==
    (review.available /\ review.hValid = "Good" /\ ~review.hOtherOwner /\ phase = "Unknown")
      ~> (result # "None" /\ review.clearLease = 0 /\ review.clearRows = 0 /\ review.hNext = 1)


\* A/B are full tickets; actual/lastActual are proof-only physical ownership observations.
\* Guards use the captured remove kind, the complete FIFO and member stages, never actual.
HQ == review.hq
HQBare == Mode \in {"HostedQueueCurrentBareBefore","HostedQueueCurrentBareFixed"}
HQCurrent == HQBare \/ Mode \in {"HostedQueueCurrentBefore","HostedQueueCurrentFixed", "HostedQueueDurableBefore","HostedQueueDurableFixed"}
HQLegacy == Mode \in {"HostedQueueLegacyBefore","HostedQueueLegacyFixed", "HostedQueueLegacyForeignBefore","HostedQueueLegacyForeignFixed"}
HQNormal == HQBare \/ Mode \in {"HostedQueueCurrentBefore","HostedQueueCurrentFixed", "HostedQueuePopAllBefore","HostedQueuePopAllFixed", "HostedQueueLegacyBefore","HostedQueueLegacyFixed", "HostedQueueDurableBefore","HostedQueueDurableFixed"}
HQRetainWrong == Mode \in {"HostedQueueCurrentBefore","HostedQueueCurrentBareBefore","HostedQueuePopAllBefore"}
HQDropWrong == Mode \in {"HostedQueueLegacyBefore","HostedQueueLegacyForeignBefore"}
HQMembershipOff == Mode \in {"HostedQueueWaitingBefore","HostedQueueRemovedBefore"}
HQRemove == /\ HQ.pc = 0
            /\ review' = [review EXCEPT !.hq.pc = 1,
                 !.hq.stage["A"] = IF HQCurrent THEN "Attached" ELSE "Removed",
                 !.hq.fifo = IF HQRetainWrong \/ (HQLegacy /\ ~HQDropWrong) THEN <<"A">> ELSE <<>>]
            /\ UNCHANGED BaseVars
HQCommand == /\ HQ.pc = 1
             /\ review' = [review EXCEPT !.hq.pc = 2,
                  !.hq.seen["A"] = HQCurrent /\ ~HQBare, !.hq.member["A"] = HQCurrent /\ ~HQBare,
                  !.hq.actual["A"] = IF HQCurrent /\ ~HQBare THEN "A" ELSE "None",
                  !.hq.fifo = IF HQCurrent /\ ~HQBare THEN SelectSeq(@, LAMBDA i: i # "A") ELSE @]
             /\ UNCHANGED BaseVars
HQCloserA == /\ HQ.pc = 2
             /\ review' = [review EXCEPT !.hq.pc = 3, !.hq.closed["A"] = HQCurrent]
             /\ UNCHANGED BaseVars
HQReceipt(i) == /\ HQ.seen[i] /\ ~HQ.visible[i]
                /\ (HQ.member[i] \/ HQMembershipOff)
                /\ review' = [review EXCEPT !.hq.visible[i] = TRUE, !.hq.writes[i] = @ + 1]
                /\ UNCHANGED BaseVars
HQDurable(i) == /\ HQ.visible[i] /\ ~HQ.durable[i] /\ HQ.flush
                /\ review' = [review EXCEPT !.hq.durable[i] = TRUE]
                /\ UNCHANGED BaseVars
HQRepair == /\ ~HQ.flush
            /\ review' = [review EXCEPT !.hq.flush = TRUE]
            /\ UNCHANGED BaseVars
HQResult(i) == /\ HQ.outcome[i] = "None"
               /\ (IF HQ.stage[i] = "Removed" THEN i = "A" ELSE
                    HQ.closed[i] /\ HQ.member[i] /\ HQ.visible[i]
                      /\ (HQ.durable[i] \/ Mode = "HostedQueueDurableBefore"))
               /\ review' = [review EXCEPT !.hq.results[i] = @ + 1,
                    !.hq.outcome[i] = IF HQ.stage[i] = "Removed" THEN "Withdrawn" ELSE "Executed"]
               /\ UNCHANGED BaseVars
HQCleanup(i) == /\ HQ.outcome[i] # "None" /\ ~HQ.cleanup[i]
                /\ review' = [review EXCEPT !.hq.cleanup[i] = TRUE]
                /\ UNCHANGED BaseVars
HQHead(i) == /\ HQ.cleanup[i] /\ HQ.heads[i] = 0
             /\ review' = [review EXCEPT !.hq.heads[i] = @ + 1]
             /\ UNCHANGED BaseVars
HQEnqueueB == /\ HQ.pc = 3 /\ (HQBare \/ HQ.heads["A"] = 1)
              /\ review' = [review EXCEPT !.hq.pc = 4, !.hq.stage["B"] = "Waiting",
                   !.hq.fifo = Append(@,"B"), !.hq.injections["B"] = @ + 1]
              /\ UNCHANGED BaseVars
\* Bare dequeue has no ticket field. Selection below uses only the preserved FIFO.
HQLateDequeue == /\ HQ.pc = 4
                 /\ LET taken == IF Len(HQ.fifo) > 0 THEN Head(HQ.fifo) ELSE "None"
                    IN review' = [review EXCEPT !.hq.pc = 5,
                         !.hq.fifo = IF HQLegacy /\ Len(@) > 0 THEN Tail(@) ELSE @,
                         !.hq.stage = IF HQLegacy /\ taken # "None" /\ @[taken] = "Waiting"
                                      THEN [@ EXCEPT ![taken] = "Taken"] ELSE @,
                         !.hq.lastActual = IF HQLegacy THEN "A" ELSE "None",
                         !.hq.lastTaken = IF HQLegacy THEN taken ELSE "None",
                         !.hq.wrongDequeue = @ \/ (HQLegacy /\ taken # "A")]
                 /\ UNCHANGED BaseVars
HQDequeueB == /\ HQ.pc = 5
              /\ LET taken == IF Len(HQ.fifo) > 0 THEN Head(HQ.fifo) ELSE "None"
                 IN review' = [review EXCEPT !.hq.pc = 6,
                      !.hq.fifo = IF HQNormal /\ Len(@) > 0 THEN Tail(@) ELSE @,
                      !.hq.stage = IF HQNormal /\ taken # "None" /\ @[taken] = "Waiting"
                                   THEN [@ EXCEPT ![taken] = "Taken"] ELSE @,
                      !.hq.lastActual = IF HQNormal THEN "B" ELSE HQ.lastActual,
                      !.hq.lastTaken = IF HQNormal THEN taken ELSE HQ.lastTaken,
                      !.hq.wrongDequeue = @ \/ (HQNormal /\ taken # "B")]
              /\ UNCHANGED BaseVars
HQUser == /\ HQ.pc = 6
          /\ LET i == IF Mode \in {"HostedQueueRemovedBefore","HostedQueueRemovedFixed"} THEN "A" ELSE "B"
             IN review' = [review EXCEPT !.hq.pc = 7, !.hq.seen[i] = TRUE,
                  !.hq.actual[i] = IF HQNormal THEN i ELSE "None",
                  !.hq.member[i] = HQ.stage[i] = "Taken"]
          /\ UNCHANGED BaseVars
HQCloserB == /\ HQ.pc = 7
             /\ review' = [review EXCEPT !.hq.pc = 8, !.hq.closed["B"] = HQNormal]
             /\ UNCHANGED BaseVars
HQNext == HQRemove \/ HQCommand \/ HQCloserA \/ HQEnqueueB \/ HQLateDequeue \/ HQDequeueB \/ HQUser \/ HQCloserB \/ HQRepair
          \/ (\E i \in {"A","B"}: HQReceipt(i) \/ HQDurable(i) \/ HQResult(i) \/ HQCleanup(i) \/ HQHead(i))
HostedQueueSpec == Init /\ role = "Primary" /\ review.available /\ review.ticketExecution = "N1"
                   /\ [][HQNext]_vars
                   /\ WF_vars(HQRemove) /\ WF_vars(HQCommand) /\ WF_vars(HQCloserA) /\ WF_vars(HQEnqueueB)
                   /\ WF_vars(HQLateDequeue) /\ WF_vars(HQDequeueB) /\ WF_vars(HQUser) /\ WF_vars(HQCloserB) /\ WF_vars(HQRepair)
                   /\ (\A i \in {"A","B"}: WF_vars(HQReceipt(i)) /\ WF_vars(HQDurable(i)) /\ WF_vars(HQResult(i)) /\ WF_vars(HQCleanup(i)) /\ WF_vars(HQHead(i)))
HostedQueueExactDequeue == ~HQ.wrongDequeue
HostedQueueAuthentic == \A i \in {"A","B"}: HQ.visible[i] => HQ.member[i] /\ HQ.actual[i] = i
HostedQueueDurable == \A i \in {"A","B"}: HQ.outcome[i] = "Executed" => HQ.durable[i]
HostedQueueOnce == \A i \in {"A","B"}: HQ.writes[i] <= 1 /\ HQ.results[i] <= 1 /\ HQ.heads[i] <= 1 /\ HQ.injections[i] <= 1
HostedQueueNoAddedReads == HQ.reads = 1
HostedQueueAProgress == (HQ.injections["A"] > 0) ~> (HQ.cleanup["A"] /\ HQ.heads["A"] = 1)
HostedQueueBProgress == (HQNormal /\ HQ.stage["B"] # "Absent") ~> (HQ.cleanup["B"] /\ HQ.heads["B"] = 1)

====
