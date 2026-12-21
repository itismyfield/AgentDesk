---------------------------- MODULE ThreadHostS1b ----------------------------
EXTENDS Naturals

CONSTANTS Mode, Entries

VARIABLES entry,
          exec, made, tabs, inq, submits, oready, late, epoch, restarts2, idle, slot,
          judged, unsent, receipt,
          \* design w2 (review-design-s2-1 P1 1,2,3,5,7)
          reserved, hkey, boot, other, v2, rst,
          relationState

s2vars == <<exec, made, tabs, inq, submits, oready, late, epoch, restarts2, idle, slot,
            judged, unsent, receipt>>
w2vars == <<reserved, hkey, boot, other, v2, rst>>
allvars == <<entry, s2vars, w2vars, relationState>>

S2Entries == {"NewThread", "UnboundParent", "UnconfiguredParent", "ParentReadFailed",
              "SelUnknown", "RetiredNative",
              "RetryNew", "DispatchNew", "StaleBound", "RestartVacant"}
HerdrParentS2 == S2Entries \ {"UnconfiguredParent", "ParentReadFailed"}
Q14Cases == {"Q14Selected", "Q14Unselected", "Q14NonThread", "Q14Reserved", "Q14Configured"}
S2Init == /\ exec = CASE entry = "SelUnknown" -> "Unread"
                      [] entry = "RetiredNative" -> "Retired"
                      [] entry \in {"StaleBound", "KnownBound"} -> "Bound"
                      [] OTHER -> "None"
          /\ made = "None" /\ tabs = 0
          /\ inq = IF entry \in {"UnconfiguredParent", "ParentReadFailed"} THEN "Held" ELSE IF entry \in S2Entries \ {"StaleBound", "RestartVacant"} THEN "Queued" ELSE "None"
          /\ submits = 0
          \* turn_host.rs:446 o_writer_ready(child, kind) at the first judgement; a child that
          \* already ran on Herdr (RetiredNative) has its writer.
          /\ oready \in (IF entry \in Q14Cases THEN {FALSE}
                         ELSE IF entry \in HerdrParentS2 \ {"RetiredNative", "StaleBound"}
                         THEN BOOLEAN ELSE {TRUE})
          \* Late origin (tui_o/cutover/claude_thread.rs:14-22, Deferred or parked) or an ordinary
          \* fresh adoption (channel_policy/children.rs:205-212 Adoption::Pending).
          /\ late \in (IF entry \in HerdrParentS2 THEN BOOLEAN ELSE {FALSE})
          /\ epoch = 0 /\ restarts2 = 0 /\ idle = FALSE /\ slot = "Bound"
          /\ judged = "None" /\ unsent = FALSE /\ receipt = "None"
          \* w2: output reservation and first key (P1-1, P1-2); boot gate with a stale Bound and one
          \* other channel's work (P1-5); V2 owner adopted (P1-7); a dispatch reset pending (P1-3).
          /\ reserved = FALSE /\ hkey = FALSE
          /\ boot = IF entry = "StaleBound" THEN "Gate" ELSE "Started"
          /\ other = IF entry = "StaleBound" THEN "Waiting" ELSE "Served"
          /\ v2 = (entry # "RestartVacant")
          /\ rst = (entry = "DispatchNew")

Init == /\ entry \in Entries /\ entry \in (S2Entries \cup Q14Cases)
        /\ S2Init
        /\ relationState = [status |-> IF entry = "Q14Reserved" THEN "Reserved" ELSE "Unchecked",
                            writerCandidate |-> FALSE]

S2Like == Mode \in {"S2", "MutS2NoPermit", "MutS2NoBootResolve", "MutS2NoRelease",
                    "MutS2TabNoMarker", "MutS2ReplayResubmit",
                    "MutS2NoFreshSuccessor", "MutS2SeedOnAdopt",
                    "MutS2PlanSeeds", "MutS2IgnoreVerified", "MutS2SlotFuturePolicy",
                    "MutW1BindFirst", "MutW1RetrySkipsReserve", "MutW1ResetRefuses",
                    "MutW1BootGateBlocks", "MutW1RestartNoSeed"}
HerdrExec == {"Pending", "Placed", "Bound"}
FreshStart == {"None", "Retired", "Gone"}

LaunchHost == CASE entry = "UnconfiguredParent" -> "Unconfigured"
                [] entry = "ParentReadFailed" -> "Hold"
                [] OTHER -> "Herdr"

PermitMissing == Mode \in {"S2Naive", "MutS2NoPermit"}
\* An unplaced fresh run retired before its create (KnownNotSent) lets the next nonce take a permit.
SuccessorWithoutPermit == Mode = "MutS2NoFreshSuccessor" /\ exec = "Retired" /\ unsent
\* Boot unplaced pass: herdr_reader.rs:363 reads herdr_endpoint(owner.channel_id), own boot only.
BootResolves == S2Like /\ Mode # "MutS2NoBootResolve"
\* Idle release of a Herdr thread: session_idle_cleanup.rs:75-81 skips any Herdr decision.
HerdrIdleReleased == S2Like /\ Mode # "MutS2NoRelease"
\* Slot gate on a Retired row: runtime.rs:555-590 row_host_refusal admits a confirmed legacy row
\* only (host_teardown_gate.rs:223-251); S2 admits the exact Retired row.
RetiredSlotReleasable == S2Like
\* MutS2SlotFuturePolicy: the slot asks the next host (runtime.rs:498-507 host_decision_for_rows
\* once no execution answers Herdr) instead of the release state, so a released thread whose next
\* run is Herdr is never reset.
SlotAsksNextHost == Mode = "MutS2SlotFuturePolicy" /\ LaunchHost = "Herdr"
Released == {"Retired", "Gone"}

\* guards tui_session_launch.rs:91-94,106-108 (own boot entry only), then claude_tui/session.rs:499.
\* Herdr: Pending row first. An ordinary fresh adoption whose writer is not ready waits in the
\* owner's WRITER_HELD hold (provider_dispatch/owner_input.rs:192-224) in every mode.
Launch == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ entry \in S2Entries /\ inq = "Queued"
          /\ LaunchHost = "Herdr"
          /\ exec \in FreshStart /\ ~rst
          /\ ~(LaunchHost = "Herdr" /\ ~oready /\ ~late)
          /\ ~(LaunchHost = "Herdr" /\ ~oready /\ late /\ SuccessorWithoutPermit)
          /\ IF PermitMissing /\ ~oready /\ late
                  \* turn_host.rs:171-187 records the gate refusal as a current Herdr.
                  THEN /\ inq' = "Refused" /\ judged' = "Herdr"
                       /\ UNCHANGED <<exec, made, submits, epoch, receipt>>
                  ELSE /\ exec' = "Pending" /\ made' = "None" /\ epoch' = restarts2
                       \* MutS2PlanSeeds: a fresh plan recorded as the current execution.
                       /\ judged' = IF Mode = "MutS2PlanSeeds" THEN "Herdr" ELSE judged
                       /\ UNCHANGED <<inq, submits, receipt>>
          /\ UNCHANGED <<tabs, oready, late, restarts2, idle, slot, unsent>>
\* writer/host/first_init.rs:282 activate_owner: an ordinary adoption's writer becomes ready.
OrdinaryReady == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ entry \in HerdrParentS2 /\ ~late /\ ~oready
                 /\ oready' = TRUE
                 /\ UNCHANGED <<exec, made, tabs, inq, submits, late, epoch, restarts2,
                                idle, slot, judged, unsent, receipt>>
\* A gate refusal (admission, O writer) of an unverified thread. S2 records nothing; main and
\* MutS2IgnoreVerified record a current Herdr (turn_host.rs:171-187, no verified_bound).
GateRefused == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ Mode = "MutS2IgnoreVerified" /\ inq = "Queued"
               /\ exec \in FreshStart /\ LaunchHost = "Herdr" /\ judged = "None"
               /\ judged' = "Herdr"
               /\ UNCHANGED <<exec, made, tabs, inq, submits, oready, late, epoch,
                              restarts2, idle, slot, unsent, receipt>>
\* The row read recovers (turn_host.rs:233-238 refuses it in main; S2 holds the input).
ReadRecovers == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ exec = "Unread" /\ exec' = "None"
                /\ UNCHANGED <<made, tabs, inq, submits, oready, late, epoch, restarts2,
                               idle, slot, judged, unsent, receipt>>
ReadRefused == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ exec = "Unread" /\ inq = "Queued" /\ ~S2Like
               /\ inq' = "Refused"
               /\ UNCHANGED <<exec, made, tabs, submits, oready, late, epoch, restarts2,
                              idle, slot, judged, unsent, receipt>>
\* At most two panes per thread keep the model finite (only MutS2TabNoMarker reaches two).
\* session_host/herdr/launch_host.rs:594-655 create in this process: answered (location recorded,
\* Placed) or answer lost (Pending).
Create == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ exec = "Pending" /\ epoch = restarts2 /\ made = "None" /\ tabs < 2
          /\ made' = (IF entry = "UnboundParent" THEN "Workspace" ELSE "ParentTab") /\ tabs' = tabs + 1
          /\ exec' \in {"Placed", "Pending"}
          /\ UNCHANGED <<inq, submits, oready, late, epoch, restarts2, idle, slot, judged,
                         unsent, receipt>>
\* Unplaced resolution (herdr_launch/unplaced.rs:229-311; after a restart the boot pass): a found
\* pane is adopted with its location, not bound (Resolution::Adopted); none retires the row with
\* no create sent. MutS2TabNoMarker cannot find a tab. MutS2SeedOnAdopt seeds the adoption.
Resolve == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ exec = "Pending"
           /\ IF epoch = restarts2 THEN made # "None" ELSE BootResolves
           /\ exec' = IF made # "None" /\ Mode # "MutS2TabNoMarker" THEN "Placed" ELSE "Retired"
           /\ unsent' = (made = "None")
           /\ judged' = IF made # "None" /\ Mode = "MutS2SeedOnAdopt" THEN "Herdr" ELSE judged
           /\ UNCHANGED <<made, tabs, inq, submits, oready, late, epoch, restarts2, idle,
                          slot, receipt>>
\* A cold Claude start binds only after its first prompt made the transcript: the first record is
\* read, then bind_pg (claude/herdr_turn/first_input.rs:534-601, herdr_source.rs:177-190). The
\* current execution is recorded here. After a restart only a boot that resolves the parent's
\* endpoint reaches it.
Bind == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ exec = "Placed" /\ hkey
        /\ (epoch = restarts2 \/ BootResolves)
        /\ exec' = "Bound" /\ judged' = "Herdr"
        /\ UNCHANGED <<made, tabs, inq, submits, oready, late, epoch, restarts2, idle,
                       slot, unsent, receipt>>
\* The replayed input meets the unresolved Pending row: turn_host.rs:239-241
\* HostedHerdrUnconfigured. S2 holds it until the row resolves.
Rejudge == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ exec \in {"Pending", "Placed"} /\ epoch # restarts2
           /\ inq = "Queued" /\ ~BootResolves
           /\ inq' = "Refused"
           /\ UNCHANGED <<exec, made, tabs, submits, oready, late, epoch, restarts2, idle,
                          slot, judged, unsent, receipt>>
\* w2 order (P1-1): verified placed Pending, then the durable output reservation, then the first key.
\* The reservation sits in the common first_input write that submit and submit_owned share
\* (P1-2: an exact retry has no owner hook, herdr_turn.rs:764-773, ingress.rs:415-417).
ReserveRequired == S2Like /\ ~(Mode = "MutW1RetrySkipsReserve" /\ entry = "RetryNew")
Reserve == /\ UNCHANGED entry /\ ReserveRequired /\ exec = "Placed" /\ inq = "Queued" /\ ~reserved
           /\ reserved' = TRUE
           /\ UNCHANGED <<s2vars, hkey, boot, other, v2, rst>>
\* claude/herdr_turn/first_input.rs:269-333: the first input once. MutW1BindFirst is design w1's
\* order (Bound before the first key). A replayed input (MutS2ReplayResubmit) keys a Bound pane.
SubmitHerdr == /\ UNCHANGED entry
               /\ IF Mode = "MutW1BindFirst" THEN exec = "Bound" ELSE exec \in {"Placed", "Bound"}
               /\ inq = "Queued" /\ (ReserveRequired => reserved)
               /\ inq' = "Submitted" /\ submits' = submits + 1 /\ receipt' = "Sent" /\ hkey' = TRUE
               /\ UNCHANGED <<exec, made, tabs, oready, late, epoch, restarts2, idle, slot,
                              judged, unsent>>
               /\ UNCHANGED <<reserved, boot, other, v2, rst>>
\* P1-3: implementation, review and rework dispatches reset the provider first
\* (dispatch/dispatch_context.rs:205-212). A refused reset hands the input back and ends the turn
\* (intake_turn.rs:867-888) before for_turn; design w1 refuses a Herdr child there
\* (admin_host_guard.rs:96-142). w2 reads a confirmed vacant child's reset as fresh intent.
DispatchReset == /\ UNCHANGED entry /\ entry = "DispatchNew" /\ rst /\ inq = "Queued"
                 /\ exec \in FreshStart
                 /\ IF LaunchHost = "Herdr" /\ Mode \in {"S2Naive", "MutW1ResetRefuses"}
                    THEN inq' = "Refused" /\ rst' = rst
                    ELSE inq' = inq /\ rst' = FALSE
                 /\ UNCHANGED <<exec, made, tabs, submits, oready, late, epoch, restarts2,
                                idle, slot, judged, unsent, receipt>>
                 /\ UNCHANGED <<reserved, hkey, boot, other, v2>>
\* P1-5: after a restart with Herdr restarted restore-off, a Bound row names a gone pane. Main has no
\* seed gate: consumers start (runtime_bootstrap.rs:302-311). Design w1 waits for every Bound to
\* verify before them; w2 retires rows the existing end judgement confirms dead, holds only an
\* unknown owner, then starts consumers.
BootNoGate == /\ UNCHANGED entry /\ boot = "Gate" /\ ~S2Like
              /\ boot' = "Started"
              /\ UNCHANGED <<s2vars, reserved, hkey, other, v2, rst>>
BootRetireDead == /\ UNCHANGED entry /\ boot = "Gate" /\ S2Like /\ Mode # "MutW1BootGateBlocks"
                  /\ exec = "Bound" /\ exec' = "Retired" /\ boot' = "Started" /\ judged' = "None"
                  /\ UNCHANGED <<made, tabs, inq, submits, oready, late, epoch, restarts2,
                                 idle, slot, unsent, receipt>>
                  /\ UNCHANGED <<reserved, hkey, other, v2, rst>>
\* The relay's rehydrate pass retires a Bound row whose pane is gone
\* (tui_prompt_relay/rehydration.rs:270-274 -> recovery_engine/herdr_reader.rs:436-470).
RelayRetire == /\ UNCHANGED entry /\ entry = "StaleBound" /\ boot = "Started" /\ exec = "Bound"
               /\ exec' = "Retired" /\ judged' = "None"
               /\ UNCHANGED <<made, tabs, inq, submits, oready, late, epoch, restarts2,
                              idle, slot, unsent, receipt>>
               /\ UNCHANGED w2vars
\* Another channel's queued work runs once consumers started (REST worker, gateway intake).
OtherServe == /\ UNCHANGED entry /\ boot = "Started" /\ other = "Waiting" /\ other' = "Served"
              /\ UNCHANGED <<s2vars, reserved, hkey, boot, v2, rst>>
\* P1-7: /restart on a vacant child (restart/herdr.rs:279-310) seeds through the V2 owner; with none
\* installed Seed::of fails (input_owner/restart_seed.rs:56-58) and nothing starts. w2 adopts the
CmdRestartVacant == /\ UNCHANGED entry /\ entry = "RestartVacant" /\ inq = "None"
                    /\ Mode # "MutW1RestartNoSeed"
                    /\ inq' = "Queued" /\ v2' = TRUE
                    /\ UNCHANGED <<exec, made, tabs, submits, oready, late, epoch,
                                   restarts2, idle, slot, judged, unsent, receipt>>
                    /\ UNCHANGED <<reserved, hkey, boot, other, rst>>
\* Success removes the original with its terminal identity (queued_head/v2/retained.rs:122-146).
Settle == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ receipt = "Sent" /\ receipt' = "Settled"
          /\ UNCHANGED <<exec, made, tabs, inq, submits, oready, late, epoch, restarts2,
                         idle, slot, judged, unsent>>
\* Process restart: rows and panes stay; a sent, unsettled input is kept Unconfirmed
\* (retained.rs:77). MutS2ReplayResubmit replays a submitted input.
Restart2 == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ entry # "StaleBound" /\ restarts2 = 0 /\ restarts2' = IF S2Like THEN 2 ELSE 1
            /\ inq' = IF Mode = "MutS2ReplayResubmit" /\ inq = "Submitted" /\ exec = "Bound"
                      THEN "Queued" ELSE inq
            /\ receipt' = IF receipt = "Sent" THEN "Unconfirmed" ELSE receipt
            \* JUDGED is process memory (thread_host.rs:87); S2 seeds a Bound row before any reader
            \* starts (design C9, runtime_bootstrap.rs:302-311).
            /\ judged' = "None"
            /\ UNCHANGED <<exec, made, tabs, submits, oready, late, epoch, idle, slot,
                           unsent>>
\* The turn ended and the thread stayed idle past thread_gc's hour (db/.../thread_gc.rs:69).
Idle == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ exec = "Bound" /\ inq = "Submitted" /\ ~idle
        /\ idle' = TRUE
        /\ UNCHANGED <<exec, made, tabs, inq, submits, oready, late, epoch, restarts2,
                       slot, judged, unsent, receipt>>
\* session_idle_cleanup.rs:87 skips a channel whose mailbox holds a turn: no release under a queued
\* input. A released execution is no longer recorded (thread_host.rs:90-97 forgets on None).
ReleaseIdle == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ idle /\ inq # "Queued"
               /\ exec = "Bound" /\ HerdrIdleReleased /\ exec' = "Retired" /\ tabs' = tabs - 1
               /\ judged' = "None"
               /\ UNCHANGED <<made, inq, submits, oready, late, epoch, restarts2, idle,
                              slot, unsent, receipt>>
\* (hosted_cleanup/thread_gc.rs:78-89, migrations 0131 agentdesk_hosted_execution_deletable).
Gc == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ idle /\ exec = "Retired" /\ exec' = "Gone"
      /\ UNCHANGED <<made, tabs, inq, submits, oready, late, epoch, restarts2, idle, slot,
                     judged, unsent, receipt>>
\* auto_queue/runtime.rs:498-507 host_decision_for_rows: Bound -> Herdr, Pending -> Hold: skipped.
SlotReset == /\ UNCHANGED entry /\ UNCHANGED w2vars /\ idle /\ slot = "Bound"
             /\ (exec = "Gone" \/ (exec = "Retired" /\ RetiredSlotReleasable))
             /\ ~(exec \in Released /\ SlotAsksNextHost)
             /\ slot' = "Reset"
             /\ UNCHANGED <<exec, made, tabs, inq, submits, oready, late, epoch, restarts2,
                            idle, judged, unsent, receipt>>

RecoverThread == /\ restarts2 = 2 /\ restarts2' = 1
                 /\ judged' = IF exec = "Bound" THEN "Herdr" ELSE "None"
                 /\ UNCHANGED <<entry, w2vars, relationState, exec, made, tabs, inq,
                                submits, oready, late, epoch, idle, slot, unsent, receipt>>
ReplayHeld == /\ (restarts2 = 2 ~> restarts2 = 1)
              /\ [][restarts2 = 2 => UNCHANGED <<inq, submits, receipt, tabs>>]_allvars
SeedBeforeInput == restarts2 = 1 /\ exec = "Bound" => judged = "Herdr"

PlacementS2 == Launch \/ OrdinaryReady \/ GateRefused \/ ReadRecovers \/ ReadRefused \/ Create
          \/ Resolve \/ Bind \/ Rejudge \/ Reserve \/ SubmitHerdr \/ Settle
          \/ Restart2 \/ Idle \/ ReleaseIdle \/ Gc \/ SlotReset \/ DispatchReset \/ BootNoGate
          \/ BootRetireDead \/ RelayRetire \/ OtherServe \/ CmdRestartVacant

\* Q14 exercises the recorder before any input has been admitted. The two thread cases
\* have the same checked parent policy and differ only in their O selection.
Q14Record == /\ relationState.status \in {"Unchecked", "Reserved", "ReadFailed"}
             /\ relationState' = [status |-> IF entry \in {"Q14NonThread", "Q14Configured"}
                                              THEN "NotChild" ELSE "Child",
                                  writerCandidate |-> entry \in {"Q14Selected", "Q14Reserved"}]
Q14ReadFails == /\ relationState.status \in {"Unchecked", "Reserved", "Child", "NotChild"}
                /\ relationState' = [relationState EXCEPT !.status =
                     IF @ \in {"Child", "NotChild"} \/ entry = "Q14Configured" THEN @ ELSE "ReadFailed"]
Q14Conflict == /\ relationState.status \in {"Child", "NotChild"}
               /\ relationState' = [status |-> "Conflict", writerCandidate |-> FALSE]
Q14Next == /\ (Q14Record \/ Q14ReadFails \/ Q14Conflict)
           /\ UNCHANGED <<entry, s2vars, w2vars>>

Q14Relation == CASE relationState.status = "Child" -> "Child"
                   [] relationState.status \in {"Unchecked", "Reserved", "NotChild"} -> "NotChild"
                   [] OTHER -> "Unresolved"
Q14CommandHost == CASE Q14Relation = "Unresolved" -> "Hold"
                       [] Q14Relation = "Child" -> "HerdrPolicy"
                       [] OTHER -> "Unconfigured"
Q14RelationshipIndependent == entry \in Q14Cases =>
    /\ (relationState.status = "Reserved" => Q14CommandHost = "Unconfigured")
    /\ (entry = "Q14Configured" /\ relationState.status = "Unchecked" => Q14CommandHost = "Unconfigured")
    /\ (relationState.status = "NotChild" => Q14CommandHost = "Unconfigured")
    /\ (relationState.status \in {"ReadFailed", "Conflict"} => Q14CommandHost = "Hold")
    /\ (relationState.status = "Child" => Q14CommandHost = "HerdrPolicy")
    /\ (relationState.writerCandidate <=> entry \in {"Q14Selected", "Q14Reserved"}
        /\ relationState.status = "Child")

NextS2 == IF entry \in Q14Cases THEN Q14Next ELSE IF restarts2 = 2 THEN RecoverThread ELSE PlacementS2 /\ UNCHANGED relationState
SpecS2 == WF_allvars(RecoverThread) /\ Init /\ [][NextS2]_allvars
          /\ WF_allvars(Launch /\ UNCHANGED relationState) /\ WF_allvars(OrdinaryReady /\ UNCHANGED relationState) /\ WF_allvars(ReadRecovers /\ UNCHANGED relationState)
          /\ WF_allvars(Create /\ UNCHANGED relationState) /\ WF_allvars(Resolve /\ UNCHANGED relationState) /\ WF_allvars(Bind /\ UNCHANGED relationState)
          /\ WF_allvars(SubmitHerdr /\ UNCHANGED relationState) /\ WF_allvars(Settle /\ UNCHANGED relationState)
          /\ WF_allvars(Idle /\ UNCHANGED relationState) /\ WF_allvars(ReleaseIdle /\ UNCHANGED relationState) /\ WF_allvars(Gc /\ UNCHANGED relationState) /\ WF_allvars(SlotReset /\ UNCHANGED relationState)
          /\ WF_allvars(Reserve /\ UNCHANGED relationState) /\ WF_allvars(DispatchReset /\ UNCHANGED relationState) /\ WF_allvars(BootNoGate /\ UNCHANGED relationState)
          /\ WF_allvars(BootRetireDead /\ UNCHANGED relationState) /\ WF_allvars(RelayRetire /\ UNCHANGED relationState) /\ WF_allvars(OtherServe /\ UNCHANGED relationState)
          /\ WF_allvars(CmdRestartVacant /\ UNCHANGED relationState)

NoInputRefused == inq # "Refused"
SingleSubmit == submits <= 1
NoDuplicatePane == tabs <= 1
SeedMatchesBound == judged = "Herdr" => exec = "Bound"
\* Liveness: the first input is placed and submitted; an idle execution and its slot are released.
FirstInputResolves == <>(submits >= 1)
EligibleInputResolves == <>(submits >= 1 \/ inq = "Held")
ThreadHostOnly == /\ (inq = "Held" <=> entry \in {"UnconfiguredParent", "ParentReadFailed"})
                  /\ (inq = "Held" => tabs = 0 /\ submits = 0 /\ exec = "None")
NewThreadFollowsParent == submits > 0 => made \in {"ParentTab", "Workspace"} /\ exec \notin {"None", "Unread", "Pending"}
RetiredFollowsHerdr == entry = "RetiredNative" /\ submits > 0 => made = "ParentTab"
ChildPlacement == /\ (tabs > 0 => made # "None")
                  /\ (made = "Workspace" => entry = "UnboundParent")
                  /\ (made = "ParentTab" => entry \in HerdrParentS2 \ {"UnboundParent"})
EventuallyReleased == [](idle => <>(exec \in Released))
SlotRotates == [](idle => <>(slot = "Reset"))
\* Replay: a sent input ends settled or kept Unconfirmed; success is not claimed without its
\* receipt, so FirstInputSettles breaks where a restart lands between the key and the receipt.
FirstInputClassified == <>(receipt \in {"Settled", "Unconfirmed"})
FirstInputSettles == <>(receipt = "Settled")
\* w2: no first key before its output reservation (P1-1, P1-2); a stale Bound child never stops
\* other channels' work at boot (P1-5).
KeyAfterReservation == hkey => reserved
BootServesOthers == <>(other = "Served")

ControlInit == /\ entry \in Entries
               /\ S2Init
               /\ relationState \in [proof : {"Missing", "Verified"}, phase : {"Unread"}]

ControlDecision == CASE entry = "KnownBound" -> "Herdr"
                     [] entry = "ConfiguredVacant" -> "Herdr"
                     [] entry = "UnconfiguredParent" -> "Refused"
                     [] OTHER -> "Hold"
ConsentDecision == IF entry = "KnownBound" THEN "VerifiedBound"
                   ELSE IF entry = "ConfiguredVacant"
                        THEN IF relationState.proof = "Verified" THEN "Admitted" ELSE "AwaitConsent"
                        ELSE "NoStart"

ControlCheck == /\ relationState.phase = "Unread"
                /\ relationState' = [proof |-> relationState.proof, phase |-> "Judged",
                                      restart |-> ControlDecision, admission |-> ConsentDecision]
                /\ UNCHANGED <<entry, s2vars, w2vars>>

ControlSpec == ControlInit /\ [][ControlCheck]_allvars /\ WF_allvars(ControlCheck)
UnknownRunsNoHost == relationState.phase = "Judged" /\ entry = "ParentReadFailed" =>
                        relationState.restart = "Hold" /\ relationState.admission = "NoStart"
UnconfiguredRunsNoHost == relationState.phase = "Judged" /\ entry = "UnconfiguredParent" =>
                             relationState.restart = "Refused" /\ relationState.admission = "NoStart"
HerdrInputUnderConsent == relationState.phase = "Judged" /\ entry = "ConfiguredVacant" =>
    ((relationState.admission = "Admitted") <=> relationState.proof = "Verified")
BoundUsesItsExecution == relationState.phase = "Judged" /\ entry = "KnownBound" =>
                            relationState.restart = "Herdr" /\ relationState.admission = "VerifiedBound"
CommandsAnswer == <>(relationState.phase = "Judged")
=============================================================================
