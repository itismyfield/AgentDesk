---------------------------- MODULE SessionChoice ----------------------------
EXTENDS Naturals, FiniteSets
CONSTANTS Windows, Revisions, Boots
VARIABLES win, opened, detail, card, state, rev, shown, known, buttons, done,
          boot, cardBoot, pressing, keys, reads
vars == <<win, opened, detail, card, state, rev, shown, known, buttons, done,
          boot, cardBoot, pressing, keys, reads>>
Init ==
    /\ win = 0 /\ opened = 0 /\ detail = FALSE
    /\ card = 0 /\ state = "none" /\ rev = 0 /\ shown = 0 /\ known = FALSE
    /\ buttons = {} /\ done = 0
    /\ boot = 0 /\ cardBoot = 0 /\ pressing = FALSE
    /\ keys = [w \in 1..Windows, r \in 0..Revisions |-> 0]
    /\ reads = 0

Appear ==
    /\ opened < Windows
    /\ opened' = opened + 1 /\ win' = opened + 1 /\ detail' \in BOOLEAN
    /\ UNCHANGED <<card, state, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, reads>>
Release ==
    /\ win # 0 /\ win' = 0 /\ detail' = FALSE
    /\ UNCHANGED <<opened, card, state, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, reads>>
Details ==
    /\ win # 0 /\ ~detail /\ detail' = TRUE
    /\ UNCHANGED <<win, opened, card, state, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, reads>>
Restart ==
    /\ boot < Boots /\ opened < Windows
    /\ boot' = boot + 1 /\ pressing' = FALSE /\ done' = 0 /\ detail' = FALSE
    /\ opened' = opened + 1 /\ win' \in {0, opened + 1}
    /\ UNCHANGED <<card, state, rev, shown, known, buttons, cardBoot, keys, reads>>

Same == card = win /\ cardBoot = boot
Post ==
    /\ state = "none" /\ win # 0 /\ done # win
    /\ card' = win /\ state' = "open" /\ rev' = 0 /\ shown' = 0
    /\ known' = detail /\ cardBoot' = boot /\ buttons' = buttons \cup {win}
    /\ UNCHANGED <<win, opened, detail, done, boot, pressing, keys, reads>>
Revise ==
    /\ state = "open" /\ Same /\ detail /\ ~known /\ rev < Revisions
    /\ known' = TRUE /\ rev' = rev + 1
    /\ UNCHANGED <<win, opened, detail, card, state, shown, buttons, done, boot, cardBoot, pressing, keys, reads>>
Click(r) ==
    /\ state = "open" /\ known /\ r = rev /\ r = shown
    /\ state' = "clicked"
    /\ UNCHANGED <<win, opened, detail, card, rev, shown, known, buttons, done, boot, cardBoot, pressing, keys, reads>>
Claim ==
    /\ state = "clicked" /\ Same
    /\ state' = "sending" /\ pressing' = TRUE
    /\ UNCHANGED <<win, opened, detail, card, rev, shown, known, buttons, done, boot, cardBoot, keys, reads>>
Press ==
    /\ pressing /\ pressing' = FALSE
    /\ \/ /\ keys' = [keys EXCEPT ![card, rev] = @ + 1]
          /\ state' = "sent" /\ UNCHANGED rev
       \/ /\ rev < Revisions /\ rev' = rev + 1
          /\ state' = "open" /\ UNCHANGED keys
    /\ UNCHANGED <<win, opened, detail, card, shown, known, buttons, done, boot, cardBoot, reads>>
Close ==
    /\ \/ state = "sent"
       \/ state \in {"open", "clicked"} /\ ~Same
       \/ state \in {"sending", "sent"} /\ cardBoot # boot
    /\ state' = "closed" /\ rev' = rev + 1
    /\ done' = IF cardBoot = boot THEN card ELSE done
    /\ UNCHANGED <<win, opened, detail, card, shown, known, buttons, boot, cardBoot, pressing, keys, reads>>
Paint ==
    /\ shown < rev /\ shown' = rev
    /\ buttons' = IF state = "closed" THEN buttons \ {card} ELSE buttons
    /\ UNCHANGED <<win, opened, detail, card, state, rev, known, done, boot, cardBoot, pressing, keys, reads>>
Settle ==
    /\ state = "closed" /\ shown = rev
    /\ state' = "none" /\ card' = 0 /\ rev' = 0 /\ shown' = 0 /\ known' = FALSE
    /\ UNCHANGED <<win, opened, detail, buttons, done, boot, cardBoot, pressing, keys, reads>>
Rest == UNCHANGED vars

Next == Appear \/ Release \/ Details \/ Restart \/ Post \/ Revise
        \/ (\E r \in 0..Revisions: Click(r)) \/ Claim \/ Press \/ Close \/ Paint \/ Settle \/ Rest
Card == Post \/ Claim \/ Press \/ Close \/ Paint \/ Settle
Spec == Init /\ [][Next]_vars /\ WF_vars(Card)

OneKeyPerRevision == \A w \in 1..Windows, r \in 0..Revisions: keys[w, r] <= 1
OneKeyPerWindow == \A w \in 1..Windows:
    Cardinality({r \in 0..Revisions: keys[w, r] > 0}) <= 1
OneCardWithButtons == Cardinality(buttons) <= 1
OnlyThisBootPresses == pressing => cardBoot = boot /\ state = "sending"
ScreenNeverRead == reads = 0
ClosedCardLosesButtons == (state = "closed") ~> (buttons = {} \/ state = "open")
=============================================================================
