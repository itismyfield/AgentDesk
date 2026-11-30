-------------------- MODULE NativeNoKeyCustody --------------------
\* An unkeyed native turn records its no-key witness under the history lock, drops the mailbox
\* control custody and unwinds its cancel token before the effect settles the input. The queue
\* owner's exact no-key proof (retained, or refused past its readiness due) survives a restart;
\* boot settles the record from it, and owner recovery ACKs the cold source pin.
EXTENDS Naturals
CONSTANTS Mode, Keyed, AnyKeyLost, Busy, DuePassed
VARIABLES pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof,
          crashed, bootReady, next, pin, told, life, aged, atBoot, seal, notice, reruns
vars == <<pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof,
          crashed, bootReady, next, pin, told, life, aged, atBoot, seal, notice, reruns>>
Patience == 2
\* Before: no reclaim. Reclaim: custody and token return, no-key debt dropped. RetainedOnly:
\* the debt lands in process or at boot from a retained proof only, and boot adopts only channels
\* holding input. Fixed: a refused proof counts too, and a channel owing a pin is adopted.
\* DropAnyKey: boot settles any record lacking key evidence (the rejected shortcut).
\* Orphans: a record left with no outcome holds the boot gate until O proves its run. BootClose: boot
\* closes it as unverified once its execution ended; CloseLive ignores that, CloseForget loses the
\* outcome and its notice key, CloseResend puts the original back.
Closes == Mode \in {"BootClose", "CloseLive", "CloseForget", "CloseResend"}
Orphans == Closes \/ Mode = "OrphanBefore"
FixedLike == Mode = "Fixed" \/ Orphans
Reclaims == Mode \in {"Reclaim", "RetainedOnly", "DropAnyKey"} \/ FixedLike
Defers == Mode = "RetainedOnly" \/ FixedLike
Admit == ~custody \/ (anyKey /\ ~notSent)
BootProof == proof /\ (FixedLike \/ (Mode = "RetainedOnly" /\ ~DuePassed))
\* Boot adopts a channel whose owner still owes an input, or under Fixed a source pin.
Census == ~told \/ (FixedLike /\ pin)

Init == /\ pc = "Leaf" /\ custody = TRUE /\ token = TRUE /\ notSent = FALSE
        /\ anyKey = FALSE /\ keySent = FALSE /\ tries = 0 /\ lock = (Busy # "None")
        /\ retained = FALSE /\ proof = FALSE /\ crashed = FALSE /\ bootReady = FALSE
        /\ next = FALSE /\ pin = ~Keyed /\ told = FALSE
        /\ life = "Live" /\ aged = FALSE /\ atBoot = FALSE /\ seal = "None"
        /\ notice = 0 /\ reruns = 0

\* A key that went is recorded unless its any-key write was lost; its pin is not this model's.
Leaf == /\ pc = "Leaf" /\ keySent' = Keyed /\ anyKey' = (Keyed /\ ~AnyKeyLost) /\ pc' = "Witness"
        /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, custody, token, notSent, tries, lock, retained, proof, crashed, bootReady, next, pin, told>>
\* A brief lock ends at once; a late one only after the retries ran out; a stuck one never.
Unlock == /\ lock /\ ~crashed
          /\ (Busy = "Brief" \/ (Busy = "Late" /\ pc # "Witness"))
          /\ lock' = FALSE
          /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, pc, custody, token, notSent, anyKey, keySent, tries, retained, proof, crashed, bootReady, next, pin, told>>
WitnessKeyed == /\ pc = "Witness" /\ keySent /\ pc' = "Settled"
                /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, pin, told>>
\* The record lands, and the leaf ACKs its source pin.
WitnessNoKey == /\ pc = "Witness" /\ ~keySent /\ ~lock
                /\ notSent' = TRUE /\ custody' = FALSE /\ pin' = FALSE /\ pc' = "Unwind"
                /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, token, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, told>>
WitnessRetry == /\ pc = "Witness" /\ ~keySent /\ lock /\ Reclaims /\ tries < Patience
                /\ tries' = tries + 1
                /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, pc, custody, token, notSent, anyKey, keySent, lock, retained, proof, crashed, bootReady, next, pin, told>>
WitnessBusy == /\ pc = "Witness" /\ ~keySent /\ lock /\ (~Reclaims \/ tries = Patience)
               /\ custody' = (custody /\ ~Reclaims)
               /\ pc' = IF Reclaims THEN "Unwind" ELSE "Settled"
               /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, pin, told>>
Unwind == /\ pc = "Unwind" /\ token' = (token /\ ~Admit) /\ pc' = "Settled"
          /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, custody, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, pin, told>>
\* The effect settles an unkeyed input whose record failed: retained, or refused when the leaf
\* outlived its original's readiness due. Either way the owner journals the exact attempt.
Settle == /\ pc = "Settled" /\ ~keySent /\ ~notSent /\ ~retained /\ ~crashed
          /\ retained' = TRUE /\ proof' = TRUE
          /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, pc, custody, token, notSent, anyKey, keySent, tries, lock, crashed, bootReady, next, pin, told>>
\* The drive's notice drain tells the person; the owner no longer owes the input.
Tell == /\ retained /\ ~told /\ ~crashed /\ told' = TRUE
        /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, pin>>
\* The owed record and the pin ACK land on a blocking thread once the lock frees.
Deferred == /\ Defers /\ ~crashed /\ ~lock /\ tries = Patience /\ pc # "Witness"
            /\ ~keySent /\ ~notSent /\ notSent' = TRUE /\ pin' = FALSE
            /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, pc, custody, token, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, told>>
Close == /\ pc = "Settled" /\ token /\ Admit /\ ~crashed /\ token' = FALSE
         /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, pc, custody, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, pin, told>>
\* The process dies after the effect settled; memory custody, token and the lock go, the files
\* stay, then boot runs. A death between the unwind and the owner's journal is not modelled.
Restart == /\ pc = "Settled" /\ ~crashed /\ (keySent \/ notSent \/ retained)
           /\ LET settles == ~notSent /\ ~anyKey /\ (BootProof \/ Mode = "DropAnyKey")
              IN /\ notSent' = (notSent \/ settles)
                 /\ bootReady' = (notSent \/ settles \/ (anyKey /\ ~Orphans))
           /\ crashed' = TRUE /\ custody' = FALSE /\ token' = FALSE /\ lock' = FALSE
           /\ life' \in (IF Orphans THEN {"Live", "Ended", "Unsure"} ELSE {"Live"})
           /\ atBoot' = Orphans
           /\ UNCHANGED <<aged, seal, notice, reruns, pc, anyKey, keySent, tries, retained, proof, next, pin, told>>
\* Owner recovery of an adopted channel ACKs a pin whose history proves no key.
Recover == /\ crashed /\ pin /\ notSent /\ Census /\ pin' = FALSE
           /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, told>>
\* Decision, HTTP and routine starts wait on boot readiness after a restart.
StartNext == /\ pc = "Settled" /\ ~token /\ ~next /\ ~atBoot /\ (crashed => bootReady) /\ next' = TRUE
             /\ UNCHANGED <<life, aged, atBoot, seal, notice, reruns, pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, pin, told>>

\* Boot reads the row and the session host before intake opens. Keyed evidence O may still prove waits
\* a day; an unreadable execution waits a day too, and a live one is never closed.
CloseEligible == /\ crashed /\ ~notSent /\ seal = "None"
                 /\ \/ Mode = "CloseLive"
                    \/ life = "Ended" /\ (~anyKey \/ aged)
                    \/ life = "Unsure" /\ aged
BootClose == /\ Closes /\ atBoot /\ CloseEligible /\ bootReady' = TRUE
             /\ seal' = IF Mode = "CloseForget" THEN "None" ELSE IF life = "Live" THEN "ClosedLive" ELSE "Closed"
             /\ notice' = IF aged \/ retained \/ notice = 2 THEN notice ELSE notice + 1
             /\ reruns' = IF Mode = "CloseResend" THEN 1 ELSE reruns
             /\ (Mode = "CloseForget" => ~bootReady)
             /\ UNCHANGED <<pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, next, pin, told, life, aged, atBoot>>
OpenIntake == /\ atBoot /\ ~(Closes /\ CloseEligible /\ (Mode = "CloseForget" => ~bootReady)) /\ atBoot' = FALSE
              /\ UNCHANGED <<pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, pin, told, life, aged, seal, notice, reruns>>
\* O's proof of a keyed run may come or not; an execution may end or not; a day always passes.
Prove == /\ Orphans /\ crashed /\ ~atBoot /\ anyKey /\ seal = "None" /\ seal' = "Proved" /\ bootReady' = TRUE
         /\ UNCHANGED <<pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, next, pin, told, life, aged, atBoot, notice, reruns>>
End == /\ Orphans /\ crashed /\ life = "Live" /\ life' = "Ended"
       /\ UNCHANGED <<pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, pin, told, aged, atBoot, seal, notice, reruns>>
Age == /\ Orphans /\ crashed /\ ~aged /\ aged' = TRUE
       /\ UNCHANGED <<pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, bootReady, next, pin, told, life, atBoot, seal, notice, reruns>>
\* A later boot registers again whatever kept no outcome.
Reboot == /\ Orphans /\ crashed /\ ~atBoot /\ ~next /\ atBoot' = TRUE /\ bootReady' = (notSent \/ seal # "None")
          /\ UNCHANGED <<pc, custody, token, notSent, anyKey, keySent, tries, lock, retained, proof, crashed, next, pin, told, life, aged, seal, notice, reruns>>

Next == Leaf \/ Unlock \/ WitnessKeyed \/ WitnessNoKey \/ WitnessRetry \/ WitnessBusy
        \/ Unwind \/ Settle \/ Tell \/ Deferred \/ Close \/ Restart \/ Recover \/ StartNext
        \/ BootClose \/ OpenIntake \/ Prove \/ End \/ Age \/ Reboot
\* A restart may or may not happen, and a notice may or may not go first: neither is fair.
Spec == Init /\ [][Next]_vars /\ WF_vars(Leaf) /\ WF_vars(Unlock) /\ WF_vars(WitnessKeyed)
        /\ WF_vars(WitnessNoKey) /\ WF_vars(WitnessRetry) /\ WF_vars(WitnessBusy)
        /\ WF_vars(Unwind) /\ WF_vars(Settle) /\ WF_vars(Deferred) /\ WF_vars(Close)
        /\ WF_vars(Recover) /\ SF_vars(StartNext) /\ WF_vars(BootClose)
        /\ WF_vars(OpenIntake) /\ WF_vars(Age) /\ WF_vars(Reboot)

\* Safety: a settled unkeyed input has returned its control custody and cancel token.
RetainedReclaimed == retained => (~custody /\ ~token)
\* Regression guard: a keyed turn keeps custody while its token lives.
KeyedCustodyKept == (keySent /\ token) => custody
\* Safety: a record whose key went never settles as no-key, even with its any-key write lost.
NoKeyOnlyUnkeyed == notSent => ~keySent
\* Liveness: the channel's next input eventually starts, across a restart too.
NextInputStarts == <>next
\* Liveness: once the lock frees or the process restarts, an unkeyed cold source pin is ACKed.
SourcePinReleased == <>(crashed \/ ~lock) => <>(~pin)
\* Safety: boot never closes a live execution's record.
LiveRecordKept == seal # "ClosedLive"
\* Safety: one record tells its channel once at most, over every boot.
CloseToldOnce == notice <= 1
\* Safety: a close never puts an input that may have run back to run again.
InputRunsOnce == (IF keySent THEN 1 ELSE 0) + reruns <= 1
\* Liveness: the machine input of a channel left only with an ended or unreadable run's record starts.
OrphanInputStarts == (crashed /\ life # "Live") ~> next
====================================================================
