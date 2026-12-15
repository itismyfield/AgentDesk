---- MODULE AgyAcpRecordedPrep ----
EXTENDS Naturals, TLC
CONSTANTS RetryUnknown, DualPublish

VARIABLES hosted, resident, enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop
turn == <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>

vars == <<turn, hosted, resident>>

Init == /\ hosted = "None" /\ resident = "Unknown"
        /\ enabled = FALSE /\ permit = FALSE /\ source = "none"
        /\ card = "none" /\ posts = 0 /\ plan = FALSE
        /\ holder = "A" /\ staged = FALSE /\ scan = FALSE /\ quiet = FALSE /\ retired = FALSE
        /\ legacy = FALSE /\ crossed = FALSE /\ controller = FALSE
        /\ permission = "none" /\ stop = "none"

LegacyPost == /\ ~legacy /\ (source = "none" \/ DualPublish)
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

Reattach == /\ source = "written" /\ permit /\ ~controller /\ ~retired
            /\ controller' = TRUE
            /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, permission, stop>>

AskPermission == /\ source = "written" /\ permission = "none" /\ permission' = "waiting"
                 /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, stop>>

ReplyPermission == /\ source = "written" /\ permit /\ controller /\ permission = "waiting"
                   /\ permission' = IF stop = "none" THEN "policy_reply" ELSE "denied"
                   /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, stop>>

StopPrompt == /\ Running /\ permit /\ controller /\ stop = "none" /\ stop' = "cancel"
              /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission>>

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

ExactTerminal == /\ source = "written" /\ ~retired
                 /\ source' = "closed"
                 /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>
ExactExit == /\ Running /\ ~retired
             /\ source' = "failed_exit" /\ controller' = FALSE
             /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, permission, stop>>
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
Retire == /\ scan /\ quiet /\ staged /\ card \in {"none", "confirmed"}
          /\ ~retired /\ retired' = TRUE /\ permit' = FALSE
          /\ UNCHANGED <<enabled, source, card, posts, plan, holder, staged, scan, quiet, legacy, crossed, controller, permission, stop>>

Launch == /\ Reserve /\ hosted' = "Pending" /\ UNCHANGED resident
Bind == /\ hosted = "Pending" /\ PromptHandoff /\ hosted' = "Bound" /\ UNCHANGED resident
Fail == /\ hosted = "Pending" /\ SetupFailed /\ UNCHANGED hosted
        /\ resident' \in {"Same", "Unknown", "Ended"}
Observe == /\ hosted = "Pending" /\ source = "failed_setup" /\ resident # "Ended"
           /\ resident' \in {"Same", "Unknown", "Ended"} /\ UNCHANGED <<turn, hosted>>
RetirePending == /\ hosted = "Pending" /\ source = "failed_setup" /\ resident = "Ended"
                 /\ hosted' = "Retired" /\ UNCHANGED <<turn, resident>>
NextLaunch == /\ hosted = "Retired" /\ staged /\ hosted' = "Successor"
              /\ UNCHANGED <<turn, resident>>

TurnStep == LegacyPost \/ Prepare \/ ProviderWrote
        \/ PrepareCard \/ SendCard \/ ConfirmCard \/ UnjustifiedRetry
        \/ ControllerLost \/ Reattach \/ AskPermission \/ ReplyPermission \/ StopPrompt \/ ForcePrompt
        \/ ExactTerminal \/ ExactExit \/ Seal \/ Complete \/ Boot \/ CustodyChecked \/ SixHoursQuiet \/ Retire
Next == Launch \/ Bind \/ Fail \/ Observe \/ RetirePending \/ NextLaunch
        \/ (TurnStep /\ UNCHANGED <<hosted, resident>>)
Spec == Init /\ [][Next]_vars /\ WF_vars(RetirePending) /\ WF_vars(NextLaunch)

NoDuplicateLaunch == source = "failed_setup" /\ resident \in {"Same", "Unknown"} => hosted = "Pending"
PendingReleased == (source = "failed_setup" /\ resident = "Ended") ~> (hosted \in {"Retired", "Successor"})
NextTurnAllowed == (hosted = "Retired" /\ staged) ~> (hosted = "Successor")

DisabledDoesNotStart == ~enabled => source = "none" /\ posts = 0
ExclusivePublisher == source # "none" => ~legacy
OneCardPost == posts <= 1
SealOnlyAfterExactEnd == plan => Closed
UnsentNeverDispatched == source = "failed_setup" => ~crossed
ExitRequiresHandoff == source = "failed_exit" => crossed
NoPrematureControl == (controller \/ stop # "none" \/ permission # "none") => crossed
RetirementKeepsCustody == retired => scan /\ staged /\ plan /\ quiet
                                    /\ card \in {"none", "confirmed"} /\ ~permit
====
