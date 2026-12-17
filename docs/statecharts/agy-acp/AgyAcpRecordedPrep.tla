---- MODULE AgyAcpRecordedPrep ----
EXTENDS Naturals, TLC
CONSTANTS RetryUnknown, DualPublish

VARIABLES retry, selector, enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop
vars == <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy, crossed, controller, permission, stop>>

Init == /\ retry = 0 /\ selector = "old" /\ enabled = FALSE /\ permit = FALSE /\ source = "none"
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

Next == LegacyPost \/ Prepare \/ Reserve \/ PromptHandoff \/ SetupFailed \/ ProviderWrote
        \/ PrepareCard \/ SendCard \/ ConfirmCard \/ UnjustifiedRetry
        \/ ControllerLost \/ Reattach \/ AskPermission \/ ReplyPermission \/ StopPrompt \/ ForcePrompt
        \/ ExactTerminal \/ ExactExit \/ Seal \/ Complete \/ Boot \/ CustodyChecked \/ SixHoursQuiet \/ Retire
MediaRetry ==
    /\ source = "written" /\ permit /\ controller /\ ~plan /\ ~retired
    /\ card = "none" /\ permission = "none" /\ stop = "none"
    /\ selector = "old" /\ retry = 0
    /\ retry' = retry + 1 /\ selector' = "fresh" /\ UNCHANGED vars
MediaEnd ==
    /\ source = "written" /\ ~plan
    /\ \E result \in {"clear","ordinary","budget"} :
          selector' = IF result = "ordinary" THEN selector ELSE "none"
    /\ UNCHANGED retry /\ ExactTerminal
Step == (Next /\ UNCHANGED <<retry, selector>>) \/ MediaRetry \/ MediaEnd
Spec == Init /\ [][Step]_<<vars,retry,selector>>

DisabledDoesNotStart == ~enabled => source = "none" /\ posts = 0
ExclusivePublisher == source # "none" => ~legacy
OneCardPost == posts <= 1 /\ retry <= 1 /\ (retry = 1 => crossed)
SealOnlyAfterExactEnd == plan => Closed
UnsentNeverDispatched == source = "failed_setup" => ~crossed
ExitRequiresHandoff == source = "failed_exit" => crossed
NoPrematureControl == (controller \/ stop # "none" \/ permission # "none") => crossed
RetirementKeepsCustody == retired => scan /\ staged /\ plan /\ quiet
                                    /\ card \in {"none", "confirmed"} /\ ~permit
====
