---------------------------- MODULE SessionChoice ----------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Windows, Revisions, Boots
VARIABLES win, opened, detail, card, state, rev, shown, known, buttons, done,
          boot, cardBoot, pressing, keys, lastPress, reads
vars == <<win, opened, detail, card, state, rev, shown, known, buttons, done,
          boot, cardBoot, pressing, keys, lastPress, reads>>
Init ==
    /\ win = 0 /\ opened = 0 /\ detail = FALSE
    /\ card = 0 /\ state = "none" /\ rev = 0 /\ shown = 0 /\ known = FALSE
    /\ buttons = {} /\ done = 0
    /\ boot = 0 /\ cardBoot = 0 /\ pressing = FALSE
    /\ keys = [w \in 1..Windows, r \in 0..Revisions |-> 0]
    /\ lastPress = <<0, 0>> /\ reads = 0

Appear ==
    /\ opened < Windows
    /\ opened' = opened + 1 /\ win' = opened + 1 /\ detail' \in BOOLEAN
    /\ UNCHANGED <<card, state, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, lastPress, reads>>
Release ==
    /\ win # 0 /\ win' = 0 /\ detail' = FALSE
    /\ UNCHANGED <<opened, card, state, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, lastPress, reads>>
Details ==
    /\ win # 0 /\ ~detail /\ detail' = TRUE
    /\ UNCHANGED <<win, opened, card, state, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, lastPress, reads>>
Restart ==
    /\ boot < Boots /\ opened < Windows
    /\ boot' = boot + 1 /\ pressing' = FALSE /\ done' = 0 /\ detail' = FALSE
    /\ opened' = opened + 1 /\ win' \in {0, opened + 1}
    /\ UNCHANGED <<card, state, rev, shown, known, buttons, cardBoot, keys, lastPress, reads>>

Same == card = win /\ cardBoot = boot
Post ==
    /\ state = "none" /\ win # 0 /\ done # win
    /\ card' = win /\ state' = "posting" /\ rev' = IF detail THEN 1 ELSE 0
    /\ shown' = 0 /\ known' = detail /\ cardBoot' = boot
    /\ UNCHANGED <<win, opened, detail, buttons, done, boot, pressing, keys, lastPress, reads>>
Store ==
    /\ state = "posting" /\ cardBoot = boot
    /\ state' = "open"
    /\ UNCHANGED <<win, opened, detail, card, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, lastPress, reads>>
LosePost ==
    /\ state = "posting" /\ cardBoot # boot
    /\ state' = "none" /\ card' = 0 /\ rev' = 0 /\ shown' = 0 /\ known' = FALSE
    /\ UNCHANGED <<win, opened, detail, buttons, done, boot, cardBoot, pressing, keys, lastPress, reads>>
Revise ==
    /\ state = "open" /\ Same /\ detail /\ ~known /\ rev < Revisions
    /\ known' = TRUE /\ rev' = rev + 1
    /\ UNCHANGED <<win, opened, detail, card, state, shown, buttons, done, boot, cardBoot, pressing, keys, lastPress, reads>>
Click(r) ==
    /\ state = "open" /\ known /\ card \in buttons /\ r = rev /\ r = shown
    /\ state' = "clicked"
    /\ UNCHANGED <<win, opened, detail, card, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, lastPress, reads>>
Claim ==
    /\ state = "clicked" /\ Same
    /\ state' = "sending" /\ pressing' = TRUE
    /\ UNCHANGED <<win, opened, detail, card, rev, shown, known, buttons, done, boot, cardBoot, keys, lastPress, reads>>
Press ==
    /\ pressing /\ Same /\ pressing' = FALSE
    /\ \/ /\ keys' = [keys EXCEPT ![card, rev] = @ + 1]
          /\ state' = "sent" /\ lastPress' = <<card, win>> /\ UNCHANGED rev
       \/ /\ rev < Revisions /\ rev' = rev + 1
          /\ state' = "open" /\ UNCHANGED <<keys, lastPress>>
    /\ UNCHANGED <<win, opened, detail, card, shown, known, buttons, done, boot, cardBoot, reads>>
Close ==
    /\ (state = "sent" \/ (state \in {"open", "clicked", "sending"} /\ ~Same))
    /\ state' = "closed" /\ rev' = rev + 1 /\ pressing' = FALSE
    /\ done' = IF cardBoot = boot THEN card ELSE done
    /\ UNCHANGED <<win, opened, detail, card, shown, known, buttons, boot, cardBoot, keys, lastPress, reads>>
EditDue == shown < rev /\ (state = "closed" \/ (state = "open" /\ Same /\ known))
Forbidden == EditDue /\ UNCHANGED vars
Paint ==
    /\ EditDue /\ shown' = rev
    /\ buttons' = IF state = "closed" THEN buttons \ {card} ELSE buttons \cup {card}
    /\ UNCHANGED <<win, opened, detail, card, state, rev, known, done, boot, cardBoot, pressing, keys, lastPress, reads>>
Settle ==
    /\ state = "closed" /\ shown = rev
    /\ state' = "none" /\ card' = 0 /\ rev' = 0 /\ shown' = 0 /\ known' = FALSE
    /\ UNCHANGED <<win, opened, detail, buttons, done, boot, cardBoot, pressing, keys, lastPress, reads>>
Rest == UNCHANGED vars

Next == Appear \/ Release \/ Details \/ Restart \/ Post \/ Store \/ LosePost \/ Revise \/ Forbidden
        \/ (\E r \in 0..Revisions: Click(r)) \/ Claim \/ Press \/ Close \/ Paint \/ Settle \/ Rest
Card == Post \/ Store \/ LosePost \/ Claim \/ Press \/ Close \/ Paint \/ Settle
Spec == Init /\ [][Next]_vars /\ WF_vars(Card)

OneKeyPerRevision == \A w \in 1..Windows, r \in 0..Revisions: keys[w, r] <= 1
OneKeyPerWindow == \A w \in 1..Windows:
    Cardinality({r \in 0..Revisions: keys[w, r] > 0}) <= 1
OneCardWithButtons == Cardinality(buttons) <= 1
StoredBeforeActivation == buttons # {} => state \notin {"none", "posting"} /\ buttons = {card}
KeysMatchWindow == lastPress[1] = lastPress[2]
OnlyThisBootPresses == pressing => cardBoot = boot /\ state = "sending"
ScreenNeverRead == reads = 0
ClosedCardLosesButtons == (state = "closed") ~> (buttons = {})
=============================================================================
