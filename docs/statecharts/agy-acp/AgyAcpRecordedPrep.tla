---- MODULE AgyAcpRecordedPrep ----
EXTENDS Naturals, TLC
CONSTANTS RetryUnknown, DualPublish

VARIABLES enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy
vars == <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired, legacy>>

Init == /\ enabled = FALSE /\ permit = FALSE /\ source = "none"
        /\ card = "none" /\ posts = 0 /\ plan = FALSE
        /\ holder = "A" /\ staged = FALSE /\ scan = FALSE /\ quiet = FALSE /\ retired = FALSE
        /\ legacy = FALSE

LegacyPost == /\ ~legacy /\ (source = "none" \/ DualPublish)
              /\ legacy' = TRUE
              /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, quiet, retired>>

Prepare == /\ ~enabled /\ source = "none" /\ ~legacy
           /\ enabled' = TRUE /\ permit' = TRUE /\ source' = "owned"
           /\ UNCHANGED <<card, posts, plan, holder, staged, scan, quiet, retired, legacy>>

Reserve == /\ source = "owned" /\ permit
           /\ source' = "admitted"
           /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy>>

ProviderWrote == /\ source = "admitted" /\ permit /\ ~retired
                 /\ source' = "written"
                 /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy>>

PrepareCard == /\ source = "written" /\ permit /\ card = "none" /\ ~retired
               /\ card' = "prepared"
               /\ UNCHANGED <<enabled, permit, source, posts, plan, holder, staged, scan, quiet, retired, legacy>>
SendCard == /\ permit /\ card = "prepared" /\ posts < 2 /\ ~retired
            /\ card' = "unknown" /\ posts' = posts + 1
            /\ UNCHANGED <<enabled, permit, source, plan, holder, staged, scan, quiet, retired, legacy>>
ConfirmCard == /\ permit /\ card = "unknown" /\ card' = "confirmed"
               /\ UNCHANGED <<enabled, permit, source, posts, plan, holder, staged, scan, quiet, retired, legacy>>
UnjustifiedRetry == /\ RetryUnknown /\ permit /\ card = "unknown" /\ card' = "prepared"
                    /\ UNCHANGED <<enabled, permit, source, posts, plan, holder, staged, scan, quiet, retired, legacy>>

ExactTerminal == /\ source = "written" /\ ~retired
                 /\ source' = "closed"
                 /\ UNCHANGED <<enabled, permit, card, posts, plan, holder, staged, scan, quiet, retired, legacy>>
Seal == /\ source = "closed" /\ ~plan /\ permit /\ ~retired
        /\ plan' = TRUE
        /\ UNCHANGED <<enabled, permit, source, card, posts, holder, staged, scan, quiet, retired, legacy>>
Complete == /\ plan /\ permit /\ ~staged /\ ~retired
            /\ staged' = TRUE
            /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, scan, quiet, retired, legacy>>

Boot == /\ holder = "A" /\ ~retired
        /\ holder' = "B" /\ permit' = FALSE /\ scan' = FALSE /\ quiet' = FALSE
        /\ UNCHANGED <<enabled, source, card, posts, plan, staged, retired, legacy>>
CustodyChecked == /\ holder = "B" /\ ~scan /\ ~retired
                  /\ scan' = TRUE /\ permit' = enabled
                  /\ UNCHANGED <<enabled, source, card, posts, plan, holder, staged, quiet, retired, legacy>>

SixHoursQuiet == /\ scan /\ staged /\ ~retired /\ quiet' = TRUE
                 /\ UNCHANGED <<enabled, permit, source, card, posts, plan, holder, staged, scan, retired, legacy>>
Retire == /\ scan /\ quiet /\ staged /\ card \in {"none", "confirmed"}
          /\ ~retired /\ retired' = TRUE /\ permit' = FALSE
          /\ UNCHANGED <<enabled, source, card, posts, plan, holder, staged, scan, quiet, legacy>>

Next == LegacyPost \/ Prepare \/ Reserve \/ ProviderWrote \/ PrepareCard \/ SendCard \/ ConfirmCard \/ UnjustifiedRetry
        \/ ExactTerminal \/ Seal \/ Complete \/ Boot \/ CustodyChecked \/ SixHoursQuiet \/ Retire
Spec == Init /\ [][Next]_vars

DisabledDoesNotStart == ~enabled => source = "none" /\ posts = 0
ExclusivePublisher == source # "none" => ~legacy
OneCardPost == posts <= 1
SealOnlyAfterExactEnd == plan => source = "closed"
RetirementKeepsCustody == retired => scan /\ staged /\ plan /\ quiet
                                    /\ card \in {"none", "confirmed"} /\ ~permit
====
