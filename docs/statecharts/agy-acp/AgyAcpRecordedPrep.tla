---- MODULE AgyAcpRecordedPrep ----
EXTENDS Naturals, TLC
CONSTANTS RetryUnknown, DualPublish, LeakCancel

VARIABLES retry, selector, hosted, resident, enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop,
          setup, relay, deadline, contextLost, precheck
turn == <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>

lifetime == <<setup, relay, deadline, contextLost>>
vars == <<turn, hosted, resident, lifetime>>

Init == /\ retry = 0 /\ selector = "old" /\ hosted = "None" /\ resident = "Unknown"
        /\ enabled = FALSE /\ permit = FALSE /\ source = "none"
        /\ card = "none" /\ posts = 0 /\ plan = FALSE
        /\ holder = "A" /\ staged = FALSE /\ scan = FALSE /\ quiet = FALSE /\ retired = FALSE
        /\ legacy = FALSE /\ crossed = FALSE /\ controller = FALSE
        /\ permission = "none" /\ stop = "none"
        /\ setup = "none" /\ relay = "open" /\ deadline = "none" /\ contextLost = FALSE
        /\ precheck = "unread"

LegacyPost == /\ ~legacy /\ (~enabled \/ DualPublish) /\ (source = "none" \/ DualPublish)
              /\ legacy' = TRUE
              /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, crossed, controller, permission, stop>>

Prepare == /\ ~enabled /\ source = "none" /\ ~legacy
           /\ enabled' = TRUE /\ permit' = TRUE /\ source' = "owned"
           /\ UNCHANGED <<card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>

Reserve == /\ source = "owned" /\ permit
           /\ source' = "admitted"
           /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>

PromptHandoff == /\ source = "admitted" /\ permit /\ ~retired
                 /\ source' = "possible" /\ crossed' = TRUE /\ controller' = TRUE
                 /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, permission, stop>>

SetupFailed == /\ source = "admitted" /\ ~crossed
               /\ source' = "failed_setup"
               /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>

ProviderWrote == /\ source = "possible" /\ ~retired
                 /\ source' = "written"
                 /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>

Running == source \in {"possible", "written"}
Closed == source \in {"closed", "failed_setup", "failed_exit"}

ControllerLost == /\ Running /\ controller /\ controller' = FALSE
                  /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, permission, stop>>

Reattach == /\ source = "written" /\ permit /\ ~controller /\ ~retired /\ relay = "open"
            /\ controller' = TRUE
            /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, permission, stop>>

AskPermission == /\ source = "written" /\ permission = "none" /\ permission' = "waiting"
                 /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, stop>>

ReplyPermission == /\ source = "written" /\ permit /\ controller /\ permission = "waiting"
                   /\ permission' = IF stop = "none" THEN "policy_reply" ELSE "denied"
                   /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, stop>>

StopPrompt == /\ Running /\ permit /\ controller /\ relay = "open"
              /\ stop = "none" /\ stop' = "cancel" /\ deadline' = "armed"
              /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission>>
              /\ UNCHANGED <<hosted, resident, setup, relay, contextLost>>

ForcePrompt == /\ (Running \/ (source = "closed" /\ ~staged))
               /\ permit /\ controller /\ stop # "force" /\ stop' = "force"
               /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission>>

PrepareCard == /\ source = "written" /\ permit /\ card = "none" /\ ~retired
               /\ card' = "prepared"
               /\ UNCHANGED <<enabled, permit, source, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>
SendCard == /\ permit /\ card = "prepared" /\ posts < 2 /\ ~retired
            /\ card' = "unknown" /\ posts' = posts + 1
            /\ UNCHANGED <<enabled, permit, source, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>
ConfirmCard == /\ permit /\ card = "unknown" /\ card' = "confirmed"
               /\ UNCHANGED <<enabled, permit, source, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>
UnjustifiedRetry == /\ RetryUnknown /\ permit /\ card = "unknown" /\ card' = "prepared"
                    /\ UNCHANGED <<enabled, permit, source, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>

ExactTerminal == /\ source = "written" /\ ~retired /\ relay \in {"open", "retiring"}
                 /\ source' = "closed" /\ deadline' = IF relay = "open" THEN "none" ELSE deadline
                 /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>
                 /\ UNCHANGED <<hosted, resident, setup, relay, contextLost>>

Seal == /\ Closed /\ ~plan /\ permit /\ ~retired
        /\ plan' = TRUE
        /\ UNCHANGED <<enabled, permit, source, card, posts, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>
Complete == /\ plan /\ permit /\ ~staged /\ ~retired
            /\ staged' = TRUE /\ controller' = FALSE
            /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, scan, quiet, retired, legacy, crossed, permission, stop>>

Boot == /\ holder = "A" /\ ~retired
        /\ holder' = "B" /\ permit' = FALSE /\ scan' = FALSE /\ quiet' = FALSE
        /\ controller' = FALSE
        /\ UNCHANGED <<enabled, source, card, posts, plan, staged, retired, legacy, crossed, permission, stop>>
CustodyChecked == /\ holder = "B" /\ ~scan /\ ~retired
                  /\ scan' = TRUE /\ permit' = enabled
                  /\ UNCHANGED <<enabled, source, card, posts, plan, holder, staged, quiet, retired, legacy, crossed, controller, permission, stop>>

SixHoursQuiet == /\ scan /\ staged /\ ~retired /\ quiet' = TRUE
                 /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, retired, legacy, crossed, controller, permission, stop>>
Retire == /\ plan /\ scan /\ quiet /\ staged /\ card \in {"none", "confirmed"}
          /\ ~retired /\ retired' = TRUE /\ permit' = FALSE
          /\ UNCHANGED <<enabled, source, card, posts, plan, holder, staged, scan, quiet, legacy, crossed, controller, permission, stop>>

Launch == /\ Reserve /\ hosted' = "Pending" /\ UNCHANGED <<resident, lifetime>>
Bind == /\ hosted = "Pending" /\ source = "admitted" /\ resident # "Ended"
        /\ hosted' = "Bound" /\ resident' = "Same" /\ setup' = "waiting"
        /\ UNCHANGED <<turn, relay, deadline, contextLost>>
StartupReady == /\ hosted = "Bound" /\ setup = "waiting" /\ relay = "open"
                /\ setup' = "ready"
                /\ UNCHANGED <<turn, hosted, resident, relay, deadline, contextLost>>
ResumeRejected == /\ hosted = "Bound" /\ setup = "waiting" /\ relay = "open" /\ ~crossed
                  /\ setup' = "resume_refused"
                  /\ UNCHANGED <<turn, hosted, resident, relay, deadline, contextLost>>
FreshSession == /\ setup = "resume_refused" /\ relay = "open" /\ ~crossed
                /\ setup' = "ready" /\ contextLost' = TRUE
                /\ UNCHANGED <<turn, hosted, resident, relay, deadline>>
StartupFailed == /\ hosted = "Bound" /\ source = "admitted" /\ ~crossed
                 /\ setup \in {"waiting", "resume_refused", "ready"} /\ relay = "open"
                 /\ setup' = "failed" /\ relay' = "retiring" /\ contextLost' = FALSE
                 /\ UNCHANGED <<turn, hosted, resident, deadline>>
Handoff == /\ hosted = "Bound" /\ setup = "ready" /\ relay = "open" /\ PromptHandoff
           /\ UNCHANGED <<hosted, resident, lifetime>>

SpawnRejected == /\ hosted = "Pending" /\ SetupFailed /\ resident' = "Ended"
                 /\ relay' = "sealed" /\ UNCHANGED <<hosted, setup, deadline, contextLost>>
Fail == /\ hosted = "Pending" /\ resident # "Ended" /\ SetupFailed /\ UNCHANGED <<hosted, lifetime>>
        /\ resident' \in {"Same", "Unknown", "Ended"}
Observe == /\ hosted = "Pending" /\ source = "failed_setup" /\ resident # "Ended"
           /\ resident' \in {"Same", "Unknown", "Ended"} /\ UNCHANGED <<turn, hosted, lifetime>>
RetirePending == /\ hosted = "Pending" /\ source = "failed_setup" /\ resident = "Ended"
                 /\ hosted' = "Retired" /\ UNCHANGED <<turn, resident, lifetime>>

BootObservedUnsent == /\ holder = "B" /\ scan /\ permit
                      /\ hosted = "Pending" /\ source = "admitted" /\ ~crossed /\ resident # "Ended"
                      /\ resident' = "Ended" /\ UNCHANGED <<turn, hosted, lifetime>>
BootPendingInherit == /\ holder = "B" /\ scan /\ permit
                      /\ hosted = "Pending" /\ resident = "Ended" /\ SetupFailed
                      /\ hosted' = "Retired" /\ UNCHANGED <<resident, lifetime>>

EofOrExit == /\ hosted = "Bound" /\ resident = "Same" /\ relay = "open"
             /\ (Running \/ source = "admitted" \/ (source = "closed" /\ stop = "force"))
             /\ relay' = "retiring" /\ UNCHANGED <<turn, hosted, resident, setup, deadline, contextLost>>
ExpireCancel == /\ Running /\ stop = "cancel" /\ deadline = "armed" /\ relay = "open"
                /\ deadline' = "expired" /\ relay' = "retiring"
                /\ UNCHANGED <<turn, hosted, resident, setup, contextLost>>
ForceRetirement == /\ stop = "force" /\ relay = "open" /\ (Running \/ source = "closed")
                   /\ relay' = "retiring" /\ UNCHANGED <<turn, hosted, resident, setup, deadline, contextLost>>
ReapAndSeal == /\ relay = "retiring" /\ resident = "Same"
               /\ relay' = "sealed" /\ resident' = "Ended" /\ controller' = FALSE
               /\ source' = IF Running THEN "failed_exit" ELSE IF source = "admitted" THEN "failed_setup" ELSE source
               /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, permission, stop>>
               /\ UNCHANGED <<hosted, setup, deadline, contextLost>>
ReadyForSuccessor == staged \/ ~crossed
UnsealedCrash == /\ hosted = "Bound" /\ ~crossed /\ relay = "open" /\ resident = "Same"
                 /\ source \in {"none", "admitted"} /\ resident' = "Ended"
                 /\ source' = "none" /\ permit' = FALSE
                 /\ deadline' = IF source = "admitted" THEN "retry1" ELSE deadline
                 /\ UNCHANGED <<enabled, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop, hosted, setup, relay, contextLost>>
RetireFailedBound == /\ hosted = "Bound" /\ resident = "Ended" /\ ReadyForSuccessor
                     /\ (relay = "sealed" \/ ~crossed)
                     /\ hosted' = "Retired" /\ UNCHANGED <<turn, resident, lifetime>>
NextLaunch == /\ hosted = "Retired" /\ ReadyForSuccessor /\ hosted' = "Successor"
              /\ UNCHANGED <<turn, resident, lifetime>>

Deferred == enabled /\ source = "none" /\ ~crossed
AtPrecheck == hosted = "Bound" /\ relay = "open" /\ source = "admitted" /\ ~crossed
Precheck == /\ AtPrecheck /\ precheck = "unread"
            /\ precheck' \in {"quiet", "handover", "blocked"}
            /\ UNCHANGED vars
AnswerInherited == /\ AtPrecheck /\ precheck = "handover"
                   /\ precheck' \in {"quiet", "cancelled"}
                   /\ stop' = IF LeakCancel /\ precheck' = "cancelled" THEN "cancel" ELSE stop
                   /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, hosted, resident, lifetime>>
CancelInherited == /\ AtPrecheck /\ precheck = "cancelled"
                   /\ precheck' \in {"quiet", "blocked"}
                   /\ UNCHANGED vars
UnsettledRetry == /\ hosted = "Bound" /\ relay = "open" /\ source = "admitted" /\ ~crossed
                  /\ source' = "none" /\ permit' = FALSE
                  /\ deadline' = "retry1"
                  /\ UNCHANGED <<enabled, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop, hosted, resident, setup, relay, contextLost>>
ReenterUnsent == /\ source = "failed_setup" /\ staged /\ ~crossed /\ ~retired /\ hosted \in {"Retired", "Successor"}
                 /\ source' = "none" /\ plan' = FALSE /\ staged' = FALSE /\ quiet' = FALSE /\ permit' = FALSE
                 /\ deadline' = "retry1"
                 /\ UNCHANGED <<enabled, card, posts, holder, scan, retired, legacy, crossed, controller, permission, stop, hosted, resident, setup, relay, contextLost>>
RetireMismatchedQuiet == /\ Deferred /\ hosted = "Bound" /\ ReadyForSuccessor /\ resident = "Same" /\ relay = "open" /\ setup = "ready"
                         /\ relay' = "retiring"
                         /\ UNCHANGED <<turn, hosted, resident, setup, deadline, contextLost>>
RetrySetup == /\ Deferred /\ deadline \in {"retry1","retry2","retry3","retry4","retry5"}
              /\ deadline' = CASE deadline = "retry1" -> "retry2" [] deadline = "retry2" -> "retry3"
                                [] deadline = "retry3" -> "retry4" [] deadline = "retry4" -> "retry5"
                                [] OTHER -> "retry6"
              /\ UNCHANGED <<turn, hosted, resident, setup, relay, contextLost>>
PreservationNotice == /\ Deferred /\ deadline = "retry6"
                      /\ source' = "parked"
                      /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop, hosted, resident, lifetime>>
DeliverRetry == /\ Deferred /\ deadline \in {"retry1","retry2","retry3","retry4","retry5"}
                /\ ((hosted = "Bound" /\ resident = "Same" /\ setup = "ready" /\ relay = "open") \/ hosted = "Successor")
                /\ source' = "written" /\ crossed' = TRUE /\ controller' = TRUE /\ permit' = TRUE
                /\ hosted' = "Bound" /\ resident' = "Same" /\ relay' = "open" /\ setup' = "ready"
                /\ staged' = FALSE /\ deadline' = "none" /\ quiet' = FALSE
                /\ UNCHANGED <<enabled, card, posts, plan, holder, scan, retired, legacy, permission, stop, contextLost>>

TurnStep == LegacyPost \/ Prepare \/ ProviderWrote
        \/ PrepareCard \/ SendCard \/ ConfirmCard \/ UnjustifiedRetry
        \/ ControllerLost \/ Reattach \/ AskPermission \/ ReplyPermission \/ ForcePrompt
        \/ Seal \/ Complete \/ Boot \/ CustodyChecked \/ SixHoursQuiet \/ Retire
Next == UnsealedCrash \/ ReenterUnsent \/ RetireMismatchedQuiet \/ RetrySetup \/ PreservationNotice
        \/ Launch \/ Bind \/ StartupReady \/ ResumeRejected \/ FreshSession \/ StartupFailed
        \/ SpawnRejected \/ Fail \/ Observe \/ RetirePending \/ BootObservedUnsent \/ BootPendingInherit
        \/ StopPrompt \/ ExactTerminal \/ EofOrExit \/ ExpireCancel \/ ForceRetirement \/ ReapAndSeal
        \/ RetireFailedBound \/ NextLaunch \/ (TurnStep /\ UNCHANGED <<hosted, resident, lifetime>>)
MediaReady ==
    /\ source = "written" /\ permit /\ controller /\ ~plan /\ ~retired /\ relay = "open" /\ ~contextLost
    /\ card = "none" /\ permission = "none" /\ stop = "none"
MediaRetry ==
    /\ MediaReady
    /\ \/ /\ selector = "old" /\ retry = 0
          /\ selector' = "budget" /\ UNCHANGED <<vars, retry>>
       \/ /\ selector = "budget" /\ retry = 0
          /\ retry' = 1 /\ selector' = "creating" /\ UNCHANGED vars
       \/ /\ selector = "creating" /\ selector' = "created" /\ UNCHANGED <<vars, retry>>
       \/ /\ selector = "created" /\ selector' = "bound" /\ UNCHANGED <<vars, retry>>
       \/ /\ selector = "bound" /\ selector' = "fresh" /\ UNCHANGED <<vars, retry>>
       \/ /\ selector = "bound" /\ selector' = "modelRefused" /\ ExactTerminal /\ UNCHANGED retry
       \/ /\ selector \in {"creating", "bound"} /\ selector' = "timedOut" /\ EofOrExit /\ UNCHANGED retry
MediaEnd ==
    /\ source = "written" /\ ~plan
    /\ \E result \in {"clear","ordinary","budget"} :
          selector' = IF result = "ordinary" THEN selector ELSE "none"
    /\ UNCHANGED retry /\ ExactTerminal
Step == \/ (Next /\ UNCHANGED <<retry, selector, precheck>>)
        \/ ((Precheck \/ AnswerInherited \/ CancelInherited) /\ UNCHANGED <<retry, selector>>)
        \/ (Handoff /\ precheck = "quiet" /\ UNCHANGED <<retry, selector, precheck>>)
        \/ (UnsettledRetry /\ precheck = "blocked" /\ precheck' = "unread" /\ UNCHANGED <<retry, selector>>)
        \/ (DeliverRetry /\ precheck' = "quiet" /\ UNCHANGED <<retry, selector>>)
        \/ ((MediaRetry \/ MediaEnd) /\ UNCHANGED precheck)
Spec == Init /\ [][Step]_<<vars, retry, selector, precheck>> /\ WF_vars(RetirePending) /\ WF_vars(NextLaunch)
        /\ WF_vars(StartupFailed) /\ WF_vars(ExpireCancel) /\ WF_vars(ForceRetirement)
        /\ WF_vars(ReapAndSeal) /\ WF_vars(BootPendingInherit)

        /\ WF_vars(RetrySetup) /\ WF_vars(PreservationNotice) /\ WF_vars(RetireFailedBound)

InputEventuallyHandled == Deferred ~> (crossed \/ source = "parked")

NoDuplicateLaunch == source = "failed_setup" /\ resident \in {"Same", "Unknown"} => hosted = "Pending"
PendingReleased == (source = "failed_setup" /\ resident = "Ended" /\ hosted = "Pending")
                   ~> (hosted \in {"Retired", "Successor"})
NextTurnAllowed == (hosted = "Retired" /\ ReadyForSuccessor) ~> (hosted = "Successor")
StartupBeforePrompt == crossed => setup = "ready"
VerifiedExitBeforeSettlement == source = "failed_exit" => relay = "sealed" /\ resident = "Ended"
ContextLossAfterFresh == contextLost => setup = "ready"
NoEarlyCancelClosure == deadline = "expired" => crossed /\ relay # "open"
CancelEndsOnce == (deadline = "armed" /\ Running) ~> Closed
ObservedBootRetires == (holder = "B" /\ scan /\ hosted = "Pending" /\ resident = "Ended")
                        ~> (hosted \in {"Retired", "Successor"})

DisabledDoesNotStart == ~enabled => source = "none" /\ posts = 0
ExclusivePublisher == source # "none" => ~legacy
OneCardPost == posts <= 1 /\ retry <= 1 /\ (retry = 1 => crossed)
SealOnlyAfterExactEnd == plan => Closed
UnsentNeverDispatched == source = "failed_setup" => ~crossed
ExitRequiresHandoff == source = "failed_exit" => crossed
PromptNeedsQuiet == crossed => precheck = "quiet"
NoPrematureControl == (controller \/ stop # "none" \/ permission # "none") => crossed
RetirementKeepsCustody == retired => scan /\ staged /\ plan /\ quiet
                                    /\ card \in {"none", "confirmed"} /\ ~permit
====
