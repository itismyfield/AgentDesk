---------------------------- MODULE WriterWake ----------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS ParkRule, Case
VARIABLE restart, transient
TransientDormant == transient = [stage |-> "dormant"]
RestartDormant == restart = [mode |-> "dormant"]
VARIABLES presence, loss, drain, unsealed, successor, writer, parked, alarm,
          boots, restarted, input, newSource, posted, oldDebt, parkReplay
vars == <<presence, loss, drain, unsealed, successor, writer, parked, alarm,
          boots, restarted, input, newSource, posted, oldDebt, parkReplay>>

\* Source baseline 7a0c819e12; park-and-run contract, issue 7845.
\* One unretired missing cursor, no live capture; retained spool debt may remain.
\* drain is unread capture debt; unsealed is unfinished derivation, not posted debt.
\* family has no EOF witness; superseded models durable successor/link seq.
BaseInit ==
        /\ presence \in IF Case = "active" THEN {"present", "unknown"}
                        ELSE IF Case = "superseded" THEN {"present"}
                        ELSE {"absent"}
        /\ loss \in IF Case = "unsafe" THEN {"missing", "replaced", "denied", "shrunk"}
                    ELSE {"missing"}
        /\ drain \in IF Case = "unsafe" THEN {TRUE, FALSE} ELSE {FALSE}
        /\ unsealed \in IF Case = "unsafe" THEN {TRUE, FALSE} ELSE {FALSE}
        /\ successor = (Case = "superseded")
        /\ writer = "booting" /\ parked = FALSE /\ alarm \in {FALSE, TRUE} /\ boots = 1
        /\ restarted = FALSE
        /\ input = (IF Case = "superseded" THEN "launched" ELSE "waiting")
        /\ newSource = (Case = "superseded") /\ posted = 0 /\ oldDebt = 1
        /\ parkReplay = [warned |-> FALSE, settled |-> FALSE, warnings |-> 0, skipped |-> FALSE]

CanPark == loss = "missing" /\ ~drain
           /\ (successor \/ presence = "absent")
           /\ (successor \/ ~unsealed)
Min2(n) == IF n > 2 THEN 2 ELSE n

\* Every gateway, execution/standby and owner_cleanup entry reaches this resume.
\* src/services/tui_o/writer/rotation/missing_park.rs:27 and :88
ResumePark == /\ writer = "booting" /\ ParkRule /\ CanPark
              /\ writer' = "running" /\ parked' = TRUE /\ alarm' = FALSE
              /\ parkReplay' = [parkReplay EXCEPT !.warned = TRUE, !.skipped = parkReplay.settled,
                   !.warnings = IF parkReplay.warned THEN @ ELSE Min2(@ + 1)]
              /\ UNCHANGED <<presence,loss,drain,unsealed,successor,boots,
                              restarted,input,newSource,posted,oldDebt>>
\* src/services/tui_o/writer/actor/publishing.rs:280 and writer/rotation/missing_park.rs:97
MarkParkReplaySettled == /\ writer = "running" /\ parked /\ oldDebt = 0 /\ ~unsealed
                         /\ parkReplay' = [parkReplay EXCEPT !.settled = TRUE]
                         /\ UNCHANGED <<presence,loss,drain,unsealed,successor,writer,parked,
                                         alarm,boots,restarted,input,newSource,posted,oldDebt>>
\* src/services/tui_o/writer/rotation/readers.rs:164
ResumeReopened == /\ writer = "booting" /\ restarted /\ loss = "missing" /\ parkReplay.warned
                  /\ loss' = "restored" /\ writer' = "running" /\ parked' = FALSE /\ alarm' = FALSE
                  /\ parkReplay' = [parkReplay EXCEPT !.warned = FALSE, !.settled = FALSE,
                                      !.skipped = FALSE]
                  /\ UNCHANGED <<presence,drain,unsealed,successor,boots,
                                  restarted,input,newSource,posted,oldDebt>>
ResumeHalt == /\ writer = "booting" /\ ~(ParkRule /\ CanPark)
              /\ writer' = "halted" /\ alarm' = TRUE
              /\ UNCHANGED <<presence,loss,drain,unsealed,successor,parked,boots,
                              restarted,input,newSource,posted,oldDebt,parkReplay>>
HostEnds == /\ writer = "halted" /\ writer' = "ended"
            /\ UNCHANGED <<presence,loss,drain,unsealed,successor,parked,alarm,
                            boots,restarted,input,newSource,posted,oldDebt,parkReplay>>
PeriodicBoot == /\ writer = "ended" /\ writer' = "booting"
                /\ boots' = Min2(boots + 1)
                /\ UNCHANGED <<presence,loss,drain,unsealed,successor,parked,alarm,
                                restarted,input,newSource,posted,oldDebt,parkReplay>>

\* Pending input cannot create a session until the unchanged readiness gate admits it.
InputArrives == /\ input = "waiting" /\ input' = "held"
                /\ UNCHANGED <<presence,loss,drain,unsealed,successor,writer,
                                parked,alarm,boots,restarted,newSource,posted,oldDebt,parkReplay>>
AdmitInput == /\ input = "held" /\ writer = "running"
              /\ input' = "accepted"
              /\ UNCHANGED <<presence,loss,drain,unsealed,successor,writer,
                              parked,alarm,boots,restarted,newSource,posted,oldDebt,parkReplay>>
\* FreshSubstitution chooses a fresh UUID/resume=false; startup creates Owed{0}.
NewSessionSource == /\ input = "accepted" /\ writer = "running"
                    /\ input' = "launched" /\ presence' = "present"
                    /\ newSource' = TRUE /\ successor' = TRUE
                    /\ UNCHANGED <<loss,drain,unsealed,writer,parked,alarm,
                                    boots,restarted,posted,oldDebt,parkReplay>>
PostFirstReply == /\ input \in {"launched", "done"} /\ newSource /\ writer = "running"
                  /\ posted = 0 /\ posted' = Min2(posted + 1) /\ input' = "done"
                  /\ UNCHANGED <<presence,loss,drain,unsealed,successor,writer,
                                  parked,alarm,boots,restarted,newSource,oldDebt,parkReplay>>
\* Redundant bind and periodic refresh cannot post a second durable reply.
RepeatNotification == /\ writer = "running" /\ input = "done" /\ UNCHANGED vars
\* One bounded process restart resets memory, retaining the new binding/source.
\* src/services/tui_o/writer/rotation/readers.rs:85
Restart == /\ ~restarted /\ writer = "running"
           /\ restarted' = TRUE /\ writer' = "booting" /\ parked' = FALSE /\ boots' = 1
           /\ parkReplay' = [parkReplay EXCEPT !.skipped = FALSE]
           /\ UNCHANGED <<presence,loss,drain,unsealed,successor,alarm,input,
                           newSource,posted,oldDebt>>
\* A parked source with outstanding spool debt still replays and delivers.
DeliverRetainedSpool == /\ writer = "running" /\ oldDebt = 1 /\ oldDebt' = 0
                       /\ UNCHANGED <<presence,loss,drain,unsealed,successor,writer,
                                       parked,alarm,boots,restarted,input,newSource,posted,parkReplay>>
Rest == UNCHANGED vars
BaseNext == ResumePark \/ MarkParkReplaySettled \/ ResumeReopened \/ ResumeHalt \/ HostEnds \/
        PeriodicBoot \/ InputArrives \/
        AdmitInput \/ NewSessionSource \/ PostFirstReply \/ RepeatNotification \/
        Restart \/ DeliverRetainedSpool \/ Rest
\* Boot ingress uses one stable (provider, channel, source-id) across gateway and catch-up.
\* ParkRule selects old FALSE / custody design TRUE only in BootSpec; old cfgs retain Spec.
VARIABLES bootHandler, bootCustody, bootNotice, bootCheckpoint, bootExecutions,
          bootWake, bootReady, bootPermanent, bootPersistFails, bootNoticeFails,
          bootCatchup, bootRestarted, bootHeld, bootReason
bootVars == <<bootHandler, bootCustody, bootNotice, bootCheckpoint, bootExecutions,
              bootWake, bootReady, bootPermanent, bootPersistFails, bootNoticeFails,
              bootCatchup, bootRestarted, bootHeld, bootReason>>
VARIABLES routeGateway, routeCheck, routeBadWake
routeVars == <<routeGateway, routeCheck, routeBadWake>>
RouteDormant == /\ routeGateway = TRUE /\ routeCheck = FALSE /\ routeBadWake = FALSE
bootAll == <<vars, bootVars, routeVars, restart, transient>>
BootDormant ==
    /\ bootHandler = "dormant" /\ bootCustody = FALSE /\ bootNotice = FALSE
    /\ bootCheckpoint = FALSE /\ bootExecutions = 0 /\ bootWake = FALSE
    /\ bootReady = FALSE /\ bootPermanent = FALSE /\ bootPersistFails = FALSE
    /\ bootNoticeFails = FALSE /\ bootCatchup = FALSE /\ bootRestarted = FALSE
    /\ bootHeld = FALSE /\ bootReason = "none"

Init == BaseInit /\ BootDormant /\ RouteDormant /\ RestartDormant /\ TransientDormant
Next == BaseNext /\ UNCHANGED <<bootVars, routeVars, restart, transient>>
Spec == Init /\ [][Next]_bootAll
        /\ WF_vars(ResumePark) /\ WF_vars(ResumeHalt) /\ WF_vars(HostEnds)
        /\ WF_vars(PeriodicBoot) /\ WF_vars(InputArrives) /\ WF_vars(AdmitInput)
        /\ WF_vars(NewSessionSource) /\ WF_vars(PostFirstReply)
        /\ WF_vars(DeliverRetainedSpool)

NoQuietReboot == (presence = "absent" /\ loss = "missing" /\ ~drain /\ ~unsealed)
                 => boots <= 1
ParkOnlySafe == parked => CanPark
ActiveLossVisible == (~CanPark /\ writer \in {"halted", "ended"}) => alarm
ReadyHasNoStaleHalt == writer = "running" => ~alarm
FirstReplyOnce == posted <= 1
FirstReplyNeedsAdmission == posted = 1 => newSource /\ input = "done"
ParkedKeepsHost == (writer = "running" /\ parked) => boots = 1
ParkWarnsOnce == parkReplay.warnings <= 1
ParkSkipRequiresSettlement == parkReplay.skipped => oldDebt = 0
ReopenClearsParkReplay == loss = "restored" => ~parkReplay.warned /\ ~parkReplay.settled
NewSourceGetsFirstReply == (input = "launched") ~> (posted = 1)
RetainedSpoolDelivered == (writer = "running" /\ oldDebt = 1) ~> (oldDebt = 0)
WaitingInputGetsFirstReply == (input = "held") ~> (posted = 1)

BootInit ==
    /\ RestartDormant /\ TransientDormant
    /\ BaseInit
    /\ bootHandler = "unseen" /\ bootCustody = FALSE /\ bootNotice = FALSE
    /\ bootCheckpoint = FALSE /\ bootExecutions = 0 /\ bootWake = FALSE
    /\ bootReady = FALSE /\ bootCatchup = FALSE /\ bootRestarted = FALSE
    /\ bootPermanent \in BOOLEAN /\ bootPersistFails \in BOOLEAN
    /\ bootNoticeFails \in BOOLEAN /\ bootHeld = FALSE /\ bootReason = "none"
    /\ RouteDormant

\* intake_gate -> admit_text_intake: handler work is not yet a completed intake.
GatewayArrivalRaw ==
    /\ bootHandler = "unseen" /\ bootHandler' = "classify"
    /\ UNCHANGED <<bootCustody, bootNotice, bootCheckpoint, bootExecutions, bootWake,
                   bootReady, bootPermanent, bootPersistFails, bootNoticeFails,
                   bootCatchup, bootRestarted, bootHeld, bootReason>>
\* Route Hold guards are distinct from a permanent destination/provider refusal.
GatewayClassifyRaw ==
    /\ bootHandler = "classify"
    /\ IF bootPermanent
       THEN /\ bootHandler' = "notice" /\ bootReason' = "permanent"
            /\ bootHeld' = FALSE
       ELSE /\ bootHeld' = FALSE
            /\ IF ~bootReady /\ ~ParkRule
               THEN /\ bootHandler' = "notice" /\ bootReason' = "transient"
               ELSE /\ bootHandler' = "custody" /\ bootReason' = "none"
    /\ UNCHANGED <<bootCustody, bootNotice, bootCheckpoint, bootExecutions, bootWake,
                   bootReady, bootPermanent, bootPersistFails, bootNoticeFails,
                   bootCatchup, bootRestarted>>
\* defer_live_submission: enqueue/merge/source-id duplicate is custody only without IO error.
GatewayCustodyRaw ==
    /\ bootHandler = "custody"
    /\ (~bootPersistFails \/ bootCustody)
    /\ bootCustody' = TRUE /\ bootHandler' = "complete"
    /\ bootWake' = (bootWake \/ bootReady)
    /\ bootHeld' = (bootHeld \/ (~bootReady /\ ParkRule))
    /\ UNCHANGED <<bootNotice, bootCheckpoint, bootExecutions, bootReady, bootPermanent,
                   bootPersistFails, bootNoticeFails, bootCatchup, bootRestarted, bootReason>>
GatewayCustodyFailureRaw ==
    /\ bootHandler = "custody" /\ bootPersistFails /\ ~bootCustody
    /\ bootHandler' = "notice" /\ bootReason' = "custody_failed" /\ bootHeld' = FALSE
    /\ UNCHANGED <<bootCustody, bootNotice, bootCheckpoint, bootExecutions, bootWake,
                   bootReady, bootPermanent, bootPersistFails, bootNoticeFails,
                   bootCatchup, bootRestarted>>
\* A failed notice is explicitly unfinished/retry-required; never reported as completed.
NoticeFailureRaw ==
    /\ bootHandler = "notice" /\ bootNoticeFails
    /\ bootHandler' = (IF ParkRule THEN "retry_required" ELSE "complete")
    /\ UNCHANGED <<bootCustody, bootNotice, bootCheckpoint, bootExecutions, bootWake,
                   bootReady, bootPermanent, bootPersistFails, bootNoticeFails,
                   bootCatchup, bootRestarted, bootHeld, bootReason>>
NoticeDeliveredRaw ==
    /\ bootHandler = "notice" /\ ~bootNoticeFails
    /\ bootNotice' = TRUE /\ bootHandler' = "complete"
    /\ UNCHANGED <<bootCustody, bootCheckpoint, bootExecutions, bootWake, bootReady,
                   bootPermanent, bootPersistFails, bootNoticeFails, bootCatchup,
                   bootRestarted, bootHeld, bootReason>>
\* Explicit retry is an environment action, not a promised production retry loop.
NoticeRetryRaw ==
    /\ bootHandler = "retry_required" /\ bootHandler' = "notice"
    /\ bootNoticeFails' = FALSE
    /\ UNCHANGED <<bootCustody, bootNotice, bootCheckpoint, bootExecutions, bootWake,
                   bootReady, bootPermanent, bootPersistFails, bootCatchup,
                   bootRestarted, bootHeld, bootReason>>
GatewayCompleteRaw ==
    /\ bootHandler = "complete" /\ bootHandler' = "done"
    /\ bootCheckpoint' = (IF ParkRule THEN (bootCustody \/ bootExecutions > 0) ELSE TRUE)
    /\ UNCHANGED <<bootCustody, bootNotice, bootExecutions, bootWake, bootReady,
                   bootPermanent, bootPersistFails, bootNoticeFails, bootCatchup,
                   bootRestarted, bootHeld, bootReason>>
\* Writer readiness summarizes ready/live/Owned/not-stopping/resumed; readiness eventually returns.
WriterReadyRaw ==
    /\ ~bootReady /\ bootReady' = TRUE
    /\ UNCHANGED <<bootHandler, bootCustody, bootNotice, bootCheckpoint, bootExecutions,
                   bootWake, bootPermanent, bootPersistFails, bootNoticeFails,
                   bootCatchup, bootRestarted, bootHeld, bootReason>>
\* Existing owner/start/reconcile wakes are preserved in both behaviors.
\* boot_no_wake alone removes the proposed readiness notification for the liveness mutant.
ReadyWakeRaw ==
    /\ (Case # "boot_no_wake" \/ ~bootHeld) /\ bootReady /\ bootCustody /\ bootExecutions = 0 /\ ~bootWake
    /\ bootWake' = TRUE
    /\ UNCHANGED <<bootHandler, bootCustody, bootNotice, bootCheckpoint, bootExecutions,
                   bootReady, bootPermanent, bootPersistFails, bootNoticeFails,
                   bootCatchup, bootRestarted, bootHeld, bootReason>>
ExecuteSourceRaw ==
    /\ bootReady /\ bootCustody /\ bootWake /\ bootExecutions = 0
    /\ bootExecutions' = bootExecutions + 1 /\ bootWake' = FALSE
    /\ UNCHANGED <<bootHandler, bootCustody, bootNotice, bootCheckpoint, bootReady,
                   bootPermanent, bootPersistFails, bootNoticeFails, bootCatchup,
                   bootRestarted, bootHeld, bootReason>>
\* Catch-up overlaps gateway custody/finalization and reuses its source-id dedupe result.
CatchupSameSourceRaw ==
    /\ bootHandler \notin {"unseen", "classify"} /\ ~bootCatchup /\ ~bootPermanent
    /\ bootCatchup' = TRUE
    /\ IF bootCheckpoint \/ bootReason = "custody_failed" \/ bootPersistFails
       THEN UNCHANGED <<bootCustody, bootCheckpoint, bootWake>>
       ELSE /\ bootCustody' = TRUE /\ bootCheckpoint' = TRUE
            /\ bootWake' = (bootWake \/ bootReady)
    /\ UNCHANGED <<bootHandler, bootNotice, bootExecutions, bootReady, bootPermanent,
                   bootPersistFails, bootNoticeFails, bootRestarted, bootHeld, bootReason>>
\* Only a confirmed durable row is promised to survive restart; memory wakes disappear.
BootRestartRaw ==
    /\ bootCustody /\ ~bootRestarted
    /\ bootRestarted' = TRUE /\ bootReady' = FALSE /\ bootWake' = FALSE
    /\ UNCHANGED <<bootHandler, bootCustody, bootNotice, bootCheckpoint, bootExecutions,
                   bootPermanent, bootPersistFails, bootNoticeFails, bootCatchup,
                   bootHeld, bootReason>>
GatewayArrival == GatewayArrivalRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
GatewayClassify == GatewayClassifyRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
GatewayCustody == GatewayCustodyRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
GatewayCustodyFailure == GatewayCustodyFailureRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
NoticeFailure == NoticeFailureRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
NoticeDelivered == NoticeDeliveredRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
NoticeRetry == NoticeRetryRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
GatewayComplete == GatewayCompleteRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
WriterReady == WriterReadyRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
ReadyWake == ReadyWakeRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
ExecuteSource == ExecuteSourceRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
CatchupSameSource == CatchupSameSourceRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
BootRestart == BootRestartRaw /\ UNCHANGED <<vars, routeVars, restart, transient>>
BootDone == UNCHANGED bootAll
BootNext ==
    /\ (GatewayArrival \/ GatewayClassify \/ GatewayCustody \/ GatewayCustodyFailure \/ NoticeFailure \/ NoticeDelivered \/ NoticeRetry \/ GatewayComplete \/ WriterReady \/ ReadyWake \/ ExecuteSource \/ CatchupSameSource \/ BootRestart \/ BootDone)
    /\ UNCHANGED <<routeVars, restart, transient>>
BootSpec == BootInit /\ [][BootNext]_bootAll
            /\ WF_bootAll(GatewayArrival) /\ WF_bootAll(GatewayClassify)
            /\ WF_bootAll(GatewayCustody) /\ WF_bootAll(GatewayCustodyFailure)
            /\ WF_bootAll(NoticeFailure) /\ WF_bootAll(NoticeDelivered)
            /\ WF_bootAll(GatewayComplete) /\ WF_bootAll(WriterReady)
            /\ WF_bootAll(ReadyWake) /\ WF_bootAll(ExecuteSource)
\* Completed processing needs durable custody, execution, or a refusal visible to the user.
BootNoSilentLoss == bootHandler = "done" =>
    bootCustody \/ bootExecutions > 0 \/ bootNotice
BootExecuteOnce == bootExecutions <= 1
BootCheckpointOnlyAccepted == bootCheckpoint => bootCustody \/ bootExecutions > 0
BootPermanentNeverExecutes == bootPermanent => bootExecutions = 0 /\ ~bootCustody
BootHeldEventuallyExecutes == bootHeld ~> (bootExecutions = 1)

\* RouteSpec starts after one real ready callback or post-commit kick reached a held front.
\* host readiness and input placement are independent: successor_unproved precedes accepts.
\* No clock or periodic wake is modeled. Gateway progress and a later existing owner event
\* are explicit environment obligations, not promises of the two self-wake checks.
RouteInit ==
    /\ RestartDormant /\ TransientDormant
    /\ BaseInit
    /\ bootHandler = "done" /\ bootCustody = TRUE /\ bootNotice = FALSE
    /\ bootCheckpoint = TRUE /\ bootExecutions = 0 /\ bootWake = TRUE
    /\ bootReady = TRUE /\ bootPermanent = FALSE /\ bootPersistFails = FALSE
    /\ bootNoticeFails = FALSE /\ bootCatchup = FALSE /\ bootRestarted = FALSE
    /\ bootHeld = TRUE /\ bootReason = "none"
    /\ routeGateway = FALSE /\ routeCheck = FALSE /\ routeBadWake = FALSE

\* Both common preclaim and late claimed-front holds commit before their level recheck.
RouteOwnerHold ==
    /\ bootCustody /\ bootWake /\ bootExecutions = 0 /\ ~routeGateway /\ ~routeCheck
    /\ bootWake' = FALSE /\ routeCheck' = TRUE
    /\ UNCHANGED <<vars, bootHandler, bootCustody, bootNotice, bootCheckpoint,
                   bootExecutions, bootReady, bootPermanent, bootPersistFails,
                   bootNoticeFails, bootCatchup, bootRestarted, bootHeld, bootReason,
                   routeGateway, routeBadWake>>
    /\ UNCHANGED <<restart, transient>>
RouteSelfWakeRecheck ==
    /\ routeCheck /\ bootExecutions = 0
    /\ LET current == Case = "boot_route_current"
           wantsWake == bootReady /\ (current \/ routeGateway)
       IN /\ bootWake' = (bootWake \/ wantsWake)
          /\ routeBadWake' = (routeBadWake \/ (wantsWake /\ ~routeGateway))
    /\ routeCheck' = FALSE
    /\ UNCHANGED <<vars, bootHandler, bootCustody, bootNotice, bootCheckpoint,
                   bootExecutions, bootReady, bootPermanent, bootPersistFails,
                   bootNoticeFails, bootCatchup, bootRestarted, bootHeld, bootReason,
                   routeGateway>>
    /\ UNCHANGED <<restart, transient>>
\* A source/owner fact becoming eligible is not itself this code's notification.
RouteGatewayOpens ==
    /\ ~routeGateway /\ routeGateway' = TRUE
    /\ UNCHANGED <<vars, bootVars, routeCheck, routeBadWake>>
    /\ UNCHANGED <<restart, transient>>
\* Existing owner/start/reconcile notifications remain an external event, not a self-poll.
RouteExistingOwnerWake ==
    /\ bootReady /\ routeGateway /\ bootCustody /\ ~routeCheck
    /\ ~bootWake /\ bootExecutions = 0 /\ bootWake' = TRUE
    /\ UNCHANGED <<vars, bootHandler, bootCustody, bootNotice, bootCheckpoint,
                   bootExecutions, bootReady, bootPermanent, bootPersistFails,
                   bootNoticeFails, bootCatchup, bootRestarted, bootHeld, bootReason,
                   routeVars>>
    /\ UNCHANGED <<restart, transient>>
RouteExecute ==
    /\ bootReady /\ routeGateway /\ bootCustody /\ bootWake
    /\ ~routeCheck /\ bootExecutions = 0
    /\ bootExecutions' = 1 /\ bootWake' = FALSE
    /\ UNCHANGED <<vars, bootHandler, bootCustody, bootNotice, bootCheckpoint,
                   bootReady, bootPermanent, bootPersistFails, bootNoticeFails,
                   bootCatchup, bootRestarted, bootHeld, bootReason, routeVars>>
    /\ UNCHANGED <<restart, transient>>
RouteDone == UNCHANGED bootAll
RouteNext == (RouteOwnerHold \/ RouteSelfWakeRecheck \/ RouteGatewayOpens \/
             RouteExistingOwnerWake \/ RouteExecute \/ RouteDone) /\ UNCHANGED <<restart, transient>>
RouteSpec == RouteInit /\ [][RouteNext]_bootAll
             /\ WF_bootAll(RouteOwnerHold) /\ WF_bootAll(RouteSelfWakeRecheck)
             /\ WF_bootAll(RouteGatewayOpens) /\ WF_bootAll(RouteExistingOwnerWake)
             /\ WF_bootAll(RouteExecute)
BootRouteNoBlockedSelfWake == ~routeBadWake
BootRouteEligibleHeldExecutes ==
    (bootHeld /\ bootReady /\ routeGateway) ~> (bootExecutions = 1)

RestartExactScope == restart.scope = "exact"
RestartCheckedScope == RestartExactScope \/
    (Case = "restart-unscoped" /\ restart.scope \in {"nonce", "cutoff"})
RestartFrame == UNCHANGED <<vars, bootVars, routeVars, transient>>
RestartInit ==
    /\ BaseInit /\ BootDormant /\ RouteDormant /\ TransientDormant
    /\ \E scope \in (IF Case = "restart-guarded"
                     THEN {"nonce", "cutoff", "source", "prefix", "opener", "range", "inode"}
                     ELSE IF Case = "restart-unscoped" THEN {"nonce", "cutoff"}
                     ELSE {"exact"}) :
       \E seen \in (IF Case = "restart-fixed" THEN {0, 1} ELSE {0}) :
       \E tail \in (CASE Case = "restart-fixed" -> {"body", "torn", "opener"}
                    [] Case = "restart-native" -> {"closer", "closerLF"}
                    [] OTHER -> {"body"}) :
       restart = [tail |-> tail, folds |-> 0, secondFolds |-> 0, secondCut |-> 0, drained |-> FALSE,
           lateLF |-> FALSE, stale |-> FALSE, separator |-> 0, nativeCount |-> 0,
           successorEffects |-> 0, wrongOrder |-> FALSE,
           scope |-> scope, stage |-> "start", physicalEnd |-> FALSE,
           witness |-> FALSE, witnessEver |-> FALSE, installed |-> FALSE,
           accepted |-> FALSE, applied |-> FALSE, oldIdle |-> FALSE,
           open |-> 0, opener |-> 0, nativeRead |-> FALSE, nativeWrites |-> 0,
           newPrompt |-> (Case \in {"restart-fixed", "restart-late", "restart-new-open",
                                   "restart-current-nonce", "restart-repost", "restart-drop-prepared"}),
           currentNonce |-> (IF Case \in {"restart-fixed", "restart-late", "restart-new-open",
                                        "restart-current-nonce", "restart-repost", "restart-drop-prepared"}
                            THEN 2 ELSE 1),
           promptRead |-> FALSE, newOpened |-> FALSE, absorbed |-> FALSE,
           sealTried |-> FALSE, installedAtSeal |-> FALSE,
           prepared |-> (Case \in {"restart-fixed", "restart-repost", "restart-drop-prepared"}),
           preparedEver |-> (Case \in {"restart-fixed", "restart-repost", "restart-drop-prepared"}),
           effects |-> seen, acked |-> FALSE, restarted |-> FALSE, effectBeforeCrash |-> FALSE,
           freshPrepared |-> FALSE, confirmed |-> "none", response |-> "none", receipt |-> "none",
           live |-> TRUE, replayed |-> FALSE]

\* Authority is a historical binding, old nonce, source identity and validated prefix cut.
RestartPhysicalEnd ==
    /\ RestartFrame /\ restart.stage = "start"
    /\ restart' = [restart EXCEPT !.physicalEnd = TRUE, !.stage = "install",
        !.witness = Case # "restart-current" /\ restart.tail # "closerLF",
        !.witnessEver = Case # "restart-current" /\ restart.tail # "closerLF"]
RestartInstall ==
    /\ RestartFrame /\ restart.stage = "install"
    /\ LET scopeOK == RestartCheckedScope /\
              (Case # "restart-current-nonce" \/ restart.currentNonce = 1)
       IN restart' = [restart EXCEPT
          !.installed = restart.witness /\ Case # "restart-late",
          !.accepted = scopeOK /\ Case # "restart-late",
          !.live = scopeOK, !.stale = FALSE,
          !.stage = IF scopeOK THEN "old" ELSE "held"]
RestartReadOld ==
    /\ RestartFrame /\ restart.stage = "old"
    /\ restart' = [restart EXCEPT !.open = 1, !.opener = 1,
        !.stage = IF restart.tail = "torn" /\ ~restart.lateLF THEN "grow" ELSE "boundary",
        !.drained = Case = "restart-order"]
RestartGrow ==
    /\ RestartFrame /\ restart.stage = "grow"
    /\ restart' = [restart EXCEPT !.lateLF = TRUE, !.stale = TRUE, !.stage = "install",
        !.installed = FALSE, !.accepted = FALSE]
\* This runs before the next record whose start is at/after cutoff, or at cutoff EOF.
RestartBoundary ==
    /\ RestartFrame /\ restart.stage = "boundary"
    /\ ~restart.stale
    /\ LET native == restart.tail = "closerLF" \/ (restart.tail = "closer" /\ restart.installed /\ restart.accepted)
           apply == ~native /\ restart.installed /\ restart.accepted /\ restart.open = 1 /\ restart.opener = 1
       IN restart' = [restart EXCEPT !.stage = IF restart.lateLF THEN "separator" ELSE "new",
          !.folds = IF restart.installed /\ restart.accepted THEN @ + 1 ELSE @,
          !.nativeCount = IF native THEN @ + 1 ELSE @,
          !.drained = @ \/ apply \/ native,
          !.applied = @ \/ apply,
          !.oldIdle = @ \/ apply \/ native,
          !.nativeRead = @ \/ native,
          !.open = IF apply \/ native THEN 0 ELSE @]
\* Prompt inside Open is ignored by TurnTracker; only the reset lets the new prompt open.
RestartSeparator ==
    /\ RestartFrame /\ restart.stage = "separator"
    /\ restart' = [restart EXCEPT !.separator = @ + 1, !.stage = "new"]
RestartReadNew ==
    /\ RestartFrame /\ restart.stage = "new"
    /\ restart' = [restart EXCEPT !.stage = IF Case = "restart-fixed" THEN "second" ELSE "seal",
        !.promptRead = restart.newPrompt,
        !.absorbed = @ \/ (restart.newPrompt /\ restart.open # 0),
        !.newOpened = restart.newPrompt /\ restart.open = 0,
        !.open = IF restart.newPrompt /\ restart.open = 0 THEN 2 ELSE @,
        !.opener = IF restart.newPrompt /\ restart.open = 0 THEN 2 ELSE @]
RestartSecondCut ==
    /\ RestartFrame /\ restart.stage = "second"
    /\ restart.open = 2 /\ restart.opener = 2 /\ restart.folds = 1
    /\ restart' = [restart EXCEPT !.stage = "secondBoundary",
        !.secondCut = IF @ = 0 THEN restart.currentNonce ELSE @]
RestartSecondBoundary ==
    /\ RestartFrame /\ restart.stage = "secondBoundary"
    /\ restart.secondCut = 2 /\ restart.open = restart.secondCut /\ restart.installed
    /\ restart' = [restart EXCEPT !.stage = "seal",
        !.secondFolds = @ + 1, !.open = 0]
RestartSeal ==
    /\ RestartFrame /\ restart.stage = "seal"
    /\ restart' = [restart EXCEPT !.stage = "ready", !.sealTried = TRUE,
        !.installedAtSeal = restart.installed /\ ~restart.stale,
        !.prepared = @ \/ restart.oldIdle,
        !.preparedEver = @ \/ restart.oldIdle,
        !.freshPrepared = @ \/ (restart.oldIdle /\ ~restart.preparedEver)]
RestartLateInstall ==
    /\ RestartFrame /\ Case = "restart-late" /\ restart.stage = "ready" /\ ~restart.installed
    /\ restart' = [restart EXCEPT !.installed = TRUE, !.accepted = TRUE,
        !.applied = TRUE, !.oldIdle = TRUE, !.folds = @ + 1, !.drained = TRUE,
        !.open = IF restart.open = 1 THEN 0 ELSE @]
RestartReplayOld ==
    /\ RestartFrame /\ restart.stage = "ready" /\ restart.promptRead /\ restart.installed /\ ~restart.replayed
    /\ restart' = [restart EXCEPT !.replayed = TRUE,
        !.open = IF Case = "restart-new-open" THEN 0 ELSE @]
\* Prepared and Posted identities survive; network effect may precede its ledger ack.
RestartSuccessor ==
    /\ RestartFrame /\ restart.live /\ restart.successorEffects = 0
    /\ restart.drained
    /\ ((restart.stage = "boundary" /\ ~restart.oldIdle)
        \/ (restart.stage = "ready" /\ restart.acked))
    /\ restart' = [restart EXCEPT !.successorEffects = @ + 1,
        !.wrongOrder = restart.effects = 0 \/ ~restart.acked]
RestartPost ==
    /\ RestartFrame /\ restart.live /\ restart.prepared /\ ~restart.acked
    /\ restart.stage = "ready"
    /\ (restart.freshPrepared \/
        (Case = "restart-repost" /\ restart.restarted /\ restart.effectBeforeCrash))
    /\ \E outcome \in {"created", "uncertain"} :
       restart' = [restart EXCEPT !.effects = Min2(@ + 1), !.freshPrepared = FALSE,
           !.confirmed = "none", !.response = outcome]
\* A readable exact-history verdict is observed before a restored Prepared may be retried.
RestartConfirm ==
    /\ RestartFrame /\ restart.live /\ restart.prepared /\ ~restart.acked
    /\ ~restart.freshPrepared /\ restart.response # "created"
    /\ restart.confirmed \in {"none", "unknown"}
    /\ restart.stage = "ready"
    /\ restart' = [restart EXCEPT
        !.confirmed = IF restart.effects > 0 THEN "posted" ELSE "missing"]
RestartHistoryUnavailable ==
    /\ RestartFrame /\ restart.live /\ restart.prepared /\ ~restart.acked
    /\ ~restart.freshPrepared /\ restart.response # "created"
    /\ restart.confirmed \in {"none", "unknown"}
    /\ restart' = [restart EXCEPT !.confirmed = "unknown"]
RestartRecordMissing ==
    /\ RestartFrame /\ restart.live /\ restart.confirmed = "missing" /\ ~restart.acked
    /\ restart' = [restart EXCEPT !.receipt = "missing", !.confirmed = "none"]
RestartPrepareRetry ==
    /\ RestartFrame /\ restart.live /\ restart.receipt = "missing" /\ ~restart.acked
    /\ restart' = [restart EXCEPT !.receipt = "none", !.freshPrepared = TRUE,
        !.confirmed = "none", !.response = "none"]
RestartRecordPosted ==
    /\ RestartFrame /\ restart.live /\ restart.prepared /\ ~restart.acked
    /\ (restart.response = "created" \/ restart.confirmed = "posted")
    /\ restart' = [restart EXCEPT !.acked = TRUE, !.receipt = "posted",
        !.confirmed = "none", !.response = "none", !.freshPrepared = FALSE]
RestartCrash ==
    /\ RestartFrame /\ restart.physicalEnd /\ ~restart.restarted
    /\ restart' = [restart EXCEPT !.restarted = TRUE, !.stage = "boot", !.live = FALSE,
        !.effectBeforeCrash = restart.effects > 0, !.folds = 0, !.secondFolds = 0,
        !.nativeCount = 0, !.separator = 0, !.stale = FALSE, !.drained = FALSE,
        !.freshPrepared = FALSE, !.confirmed = "none", !.response = "none",
        !.witness = IF Case = "restart-witness-lost" THEN FALSE ELSE @,
        !.installed = FALSE, !.accepted = FALSE, !.applied = FALSE, !.oldIdle = FALSE,
        !.open = 0, !.opener = 0, !.nativeRead = FALSE, !.promptRead = FALSE,
        !.newOpened = FALSE, !.replayed = FALSE, !.sealTried = FALSE, !.installedAtSeal = FALSE,
        !.prepared = IF Case = "restart-drop-prepared" /\ ~restart.acked THEN FALSE ELSE @]
RestartBoot ==
    /\ RestartFrame /\ restart.stage = "boot"
    /\ restart' = [restart EXCEPT !.stage = "install"]
RestartRest == UNCHANGED bootAll
RestartNext == RestartPhysicalEnd \/ RestartInstall \/ RestartReadOld \/ RestartBoundary \/
    RestartGrow \/ RestartSeparator \/ RestartReadNew \/ RestartSecondCut \/ RestartSecondBoundary \/ RestartSeal \/
    RestartLateInstall \/ RestartReplayOld \/ RestartSuccessor \/
    RestartPost \/ RestartConfirm \/ RestartHistoryUnavailable \/ RestartRecordMissing \/
    RestartPrepareRetry \/ RestartRecordPosted \/ RestartCrash \/ RestartBoot \/ RestartRest
RestartSpec == RestartInit /\ [][RestartNext]_bootAll
    /\ WF_bootAll(RestartPhysicalEnd) /\ WF_bootAll(RestartInstall)
    /\ WF_bootAll(RestartReadOld) /\ WF_bootAll(RestartBoundary)
    /\ WF_bootAll(RestartReadNew) /\ WF_bootAll(RestartSeal)
    /\ WF_bootAll(RestartLateInstall) /\ WF_bootAll(RestartPost)
    /\ WF_bootAll(RestartConfirm) /\ WF_bootAll(RestartRecordMissing)
    /\ WF_bootAll(RestartPrepareRetry) /\ WF_bootAll(RestartRecordPosted)
    /\ WF_bootAll(RestartGrow) /\ WF_bootAll(RestartSeparator) /\ WF_bootAll(RestartSecondCut) /\ WF_bootAll(RestartSecondBoundary)
    /\ WF_bootAll(RestartSuccessor) /\ WF_bootAll(RestartReplayOld) /\ WF_bootAll(RestartBoot)
RestartReplyOnce == restart.effects <= 1 /\ restart.successorEffects <= 1
RestartSourceOrder == ~restart.wrongOrder
RestartReplayVerified == restart.replayed => ~restart.absorbed
RestartRangeOnce ==
    /\ restart.folds <= 1 /\ restart.secondFolds <= 1 /\ restart.separator <= 1
    /\ (restart.stale => restart.folds = 0)
    /\ (restart.secondFolds = 1 => restart.folds = 1 /\ restart.opener = 2)
    /\ (Case = "restart-fixed" /\ restart.stage = "ready" =>
        restart.secondCut = 2 /\ restart.secondFolds = 1 /\ (restart.lateLF => restart.separator = 1))
RestartSuccessorEventuallyPosted == restart.physicalEnd ~> (restart.successorEffects = 1)
RestartExactEndOnly == restart.applied => RestartExactScope
RestartNewPromptNotAbsorbed == ~restart.absorbed
RestartOldEndCannotCloseNewOpen == restart.newOpened => (restart.open = 2 \/ (restart.secondCut = 2 /\ restart.secondFolds = 1 /\ restart.opener = 2))
RestartWitnessBeforeSeal == (restart.sealTried /\ restart.witnessEver) => restart.installedAtSeal
RestartPreparedNotLost == (restart.preparedEver /\ ~restart.acked) => restart.prepared
RestartWitnessSurvivesBoot == restart.witnessEver => restart.witness
RestartNoNativeForgery ==
    /\ restart.nativeWrites = 0 /\ restart.nativeCount <= 1
    /\ (restart.nativeRead => Case = "restart-native" /\ ~restart.applied)
    /\ (Case = "restart-native" /\ restart.stage = "ready" => restart.nativeCount = 1)
RestartExactEndEventuallyCloses == (restart.physicalEnd /\ RestartExactScope) ~> restart.oldIdle
RestartPreparedEventuallyPosted == restart.prepared ~> restart.acked

\* #8620. One stable Discord source, a readiness edge before or after custody,
\* and a deadline that can interleave with both dependencies opening.
TransientInit ==
    /\ BaseInit /\ BootDormant /\ RouteDormant /\ RestartDormant
    /\ \E origin \in {"lease", "writerStartup", "executionRead"} :
        transient = [stage |-> "unseen", origin |-> origin,
            lease |-> origin # "lease", pg |-> origin # "executionRead", writer |-> FALSE,
            stored |-> FALSE, checkpoint |-> FALSE, wake |-> FALSE,
            expired |-> FALSE, repeated |-> FALSE, executions |-> 0, notices |-> 0,
            visible |-> FALSE, failed |-> FALSE, blocked |-> 0]

TransientReady == transient.lease /\ transient.pg /\ transient.writer /\ ~transient.failed

TransientInput ==
    /\ transient.stage = "unseen"
    /\ transient' = [transient EXCEPT !.stage = "held"]
TransientStored ==
    /\ transient.stage = "held" /\ ~transient.stored
    /\ transient' = [transient EXCEPT !.stored = TRUE]
TransientCheckpoint ==
    /\ transient.stored /\ ~transient.checkpoint
    /\ transient' = [transient EXCEPT !.checkpoint = TRUE]
TransientLease ==
    /\ transient.stage # "unseen" /\ ~transient.lease
    /\ transient' = [transient EXCEPT !.lease = TRUE,
         !.wake = @ \/ (transient.pg /\ transient.writer /\ transient.stored)]
TransientWriter ==
    /\ transient.stage # "unseen" /\ ~transient.writer /\ ~transient.failed
    /\ transient' = [transient EXCEPT !.writer = TRUE,
         !.wake = @ \/ (transient.lease /\ transient.pg /\ transient.stored)]
TransientExecutionRead ==
    /\ transient.stage # "unseen" /\ ~transient.pg
    /\ transient' = [transient EXCEPT !.pg = TRUE,
         !.wake = @ \/ (transient.lease /\ transient.writer /\ transient.stored)]
TransientLevel ==
    /\ transient.stage = "held" /\ transient.stored /\ TransientReady /\ ~transient.wake
    /\ transient' = [transient EXCEPT !.wake = TRUE]
TransientRedelivery ==
    /\ transient.stage # "unseen" /\ ~transient.repeated
    /\ transient' = [transient EXCEPT !.repeated = TRUE]
TransientDeadline ==
    /\ transient.stored /\ ~transient.expired
    /\ transient' = [transient EXCEPT !.expired = TRUE]
TransientNotice ==
    /\ transient.stage = "held" /\ transient.stored /\ transient.expired
    /\ ~transient.failed /\ transient.notices = 0
    /\ transient' = [transient EXCEPT !.notices = @ + 1, !.visible = TRUE]
TransientClaim ==
    /\ transient.stage = "held" /\ transient.stored /\ transient.wake /\ TransientReady
    /\ transient' = [transient EXCEPT !.executions = @ + 1, !.stage = "executed", !.wake = FALSE]
TransientClearNotice ==
    /\ transient.stage \in {"executed", "rejected"} /\ transient.visible
    /\ transient' = [transient EXCEPT !.visible = FALSE]
TransientStartupFailed ==
    /\ transient.stage = "held" /\ transient.stored /\ ~transient.writer /\ ~transient.failed
    /\ transient' = [transient EXCEPT !.failed = TRUE, !.wake = TRUE]
TransientRefuse ==
    /\ transient.stage = "held" /\ transient.stored /\ transient.failed
    /\ transient' = [transient EXCEPT !.blocked = @ + 1, !.stage = "rejected", !.wake = FALSE]
TransientNext ==
    /\ TransientInput \/ TransientStored \/ TransientCheckpoint \/ TransientLease
         \/ TransientWriter \/ TransientExecutionRead \/ TransientLevel \/ TransientRedelivery \/ TransientDeadline
         \/ TransientNotice \/ TransientClaim \/ TransientStartupFailed \/ TransientRefuse \/ TransientClearNotice
    /\ UNCHANGED <<vars, bootVars, routeVars, restart>>
TransientSpec ==
    /\ TransientInit /\ [][TransientNext]_bootAll
    /\ WF_transient(TransientStored) /\ WF_transient(TransientLevel) /\ WF_transient(TransientClaim)
    /\ WF_transient(TransientNotice) /\ WF_transient(TransientRefuse) /\ WF_transient(TransientClearNotice)
TransientAtMostOnce == transient.executions + transient.blocked <= 1 /\ transient.notices <= 1
TransientSafeCheckpoint == transient.checkpoint => transient.stored
TransientSafeNotice == transient.notices = 1 => transient.stored /\ transient.expired
TransientRecovers == (transient.stage = "held" /\ TransientReady) ~> (transient.executions = 1)
TransientLongHoldNotified ==
    (transient.stored /\ transient.expired) ~> (TransientReady \/ transient.notices = 1 \/ transient.blocked = 1)

TransientFailureSettled == transient.failed ~> (transient.stage = "rejected" /\ transient.blocked = 1)
TransientNoStaleNotice == (transient.stage \in {"executed", "rejected"}) ~> ~transient.visible

NoticeFrame == UNCHANGED <<vars, bootVars, routeVars, transient>>
NoticeInit ==
    /\ BaseInit /\ BootDormant /\ RouteDormant /\ TransientDormant
    /\ \E basis \in {"Delivered", "VerifiedGap", "WrongEpisode"} :
       \E pg \in {"Absent", "Pending", "Fenced", "Sent", "Unkeyed"} :
          restart = [basis |-> basis, evidence |-> "Unknown", pg |-> pg,
              seen |-> {}, stage |-> "Empty", home |-> TRUE, outage |-> 0,
              restarted |-> FALSE, ready |-> FALSE, delivery |-> "none",
              historyReadable |-> Case # "notice-history-missing",
              posts |-> IF pg = "Sent" THEN 1 ELSE 0, bad |-> FALSE]

NoticeObserve ==
    /\ NoticeFrame /\ \E representation \in {"Anchor", "Nonce"} \ restart.seen :
        restart' = [restart EXCEPT !.seen = @ \cup {representation}]
NoticeReplayPending ==
    /\ NoticeFrame /\ restart.evidence = "Unknown" /\ restart.seen # {}
    /\ restart' = [restart EXCEPT !.evidence = "ReplayPending"]
NoticeVerify ==
    /\ NoticeFrame /\ restart.evidence = "ReplayPending"
    /\ restart.home /\ restart.basis # "WrongEpisode"
    /\ restart' = [restart EXCEPT !.evidence = restart.basis]
NoticeRelinquish ==
    /\ NoticeFrame /\ restart.pg = "Pending" /\ restart.evidence = "VerifiedGap" /\ restart.home
    /\ restart' = [restart EXCEPT !.pg = "Relinquished"]
NoticeOldFence ==
    /\ NoticeFrame /\ restart.pg = "Pending"
    /\ restart' = [restart EXCEPT !.pg = "Fenced"]
NoticeOldAck ==
    /\ NoticeFrame /\ restart.pg = "Fenced"
    /\ restart' = [restart EXCEPT !.pg = "Sent", !.posts = Min2(@ + 1)]
NoticeEligible == /\ restart.evidence = "VerifiedGap" /\ restart.home
                  /\ restart.pg \in {"Absent", "Relinquished"}
NoticePrepare ==
    /\ NoticeFrame /\ restart.stage = "Empty"
    /\ (NoticeEligible \/ (Case = "notice-no-proof" /\ restart.pg = "Absent" /\ restart.seen # {}))
    /\ restart' = [restart EXCEPT !.stage = "Prepared", !.ready = TRUE]
NoticeLoseHome ==
    /\ NoticeFrame /\ restart.home /\ restart.outage = 0
    /\ Case \in {"notice-move", "notice-stale"}
    /\ restart' = [restart EXCEPT !.home = FALSE, !.outage = 1]
NoticeHomeReturns ==
    /\ NoticeFrame /\ ~restart.home /\ restart.outage = 1
    /\ restart' = [restart EXCEPT !.home = TRUE, !.outage = 2]
NoticePost ==
    /\ NoticeFrame /\ restart.stage = "Prepared" /\ restart.ready
    /\ (NoticeEligible \/ Case = "notice-no-proof" \/ Case = "notice-stale")
    /\ \E delivery \in {"not-sent", "accepted-unacked"} :
        restart' = [restart EXCEPT !.ready = FALSE, !.delivery = delivery,
            !.posts = IF delivery = "accepted-unacked" THEN Min2(@ + 1) ELSE @,
            !.bad = @ \/ ~NoticeEligible]
NoticeRestart ==
    /\ NoticeFrame /\ restart.stage = "Prepared" /\ ~restart.restarted /\ ~restart.ready
    /\ restart' = [restart EXCEPT !.restarted = TRUE,
        !.ready = Case = "notice-repost" /\ restart.delivery = "accepted-unacked"]
NoticeConfirmHistory ==
    /\ NoticeFrame /\ NoticeEligible /\ restart.stage = "Prepared" /\ ~restart.ready
    /\ restart.delivery = "accepted-unacked" /\ restart.historyReadable
    /\ restart' = [restart EXCEPT !.stage = "Settled"]
NoticeRetryNotSent ==
    /\ NoticeFrame /\ NoticeEligible /\ restart.stage = "Prepared" /\ ~restart.ready
    /\ restart.delivery = "not-sent"
    /\ restart' = [restart EXCEPT !.ready = TRUE]
NoticeRecordDelivered ==
    /\ NoticeFrame /\ restart.stage = "Empty"
    /\ (restart.evidence = "Delivered" \/ restart.pg = "Sent")
    /\ restart' = [restart EXCEPT !.stage = "Settled"]
NoticeSecondRepresentation ==
    /\ NoticeFrame /\ Case = "notice-split-key" /\ NoticeEligible
    /\ restart.stage = "Settled" /\ restart.posts = 1 /\ Cardinality(restart.seen) = 2
    /\ restart' = [restart EXCEPT !.stage = "Prepared", !.ready = TRUE]
NoticeNext == \/ NoticeObserve \/ NoticeReplayPending \/ NoticeVerify
              \/ NoticeRelinquish \/ NoticeOldFence \/ NoticeOldAck
              \/ NoticePrepare \/ NoticeLoseHome \/ NoticeHomeReturns \/ NoticePost
              \/ NoticeRestart \/ NoticeConfirmHistory \/ NoticeRetryNotSent
              \/ NoticeRecordDelivered \/ NoticeSecondRepresentation
              \/ UNCHANGED bootAll
NoticeSpec == NoticeInit /\ [][NoticeNext]_bootAll
    /\ WF_bootAll(NoticeObserve) /\ WF_bootAll(NoticeReplayPending) /\ WF_bootAll(NoticeVerify)
    /\ WF_bootAll(NoticeRelinquish) /\ WF_bootAll(NoticePrepare) /\ WF_bootAll(NoticeHomeReturns)
    /\ SF_bootAll(NoticePost /\ restart.delivery' = "accepted-unacked")
    /\ WF_bootAll(NoticeConfirmHistory) /\ WF_bootAll(NoticeRetryNotSent) /\ WF_bootAll(NoticeRecordDelivered)
RestartNoticeOnce == restart.posts <= 1
RestartNoticeVerified == ~restart.bad
RestartNoticeGapSettles == (NoticeEligible /\ restart.stage = "Prepared") ~> restart.stage = "Settled"

=============================================================================
