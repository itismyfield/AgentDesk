---------------------------- MODULE WriterReceiptHead ----------------------------
EXTENDS Naturals
CONSTANTS Mode
VARIABLES rcpt, phase, check, input
vars == <<rcpt, phase, check, input>>

Tickets == {"old", "new"}
Order == <<"old", "new">>

Init ==
    /\ rcpt = [t \in Tickets |-> "none"]
    /\ phase = [t \in Tickets |-> "open"]
    /\ check = [t \in Tickets |-> FALSE]
    /\ input = "none"

Pending == {i \in 1..2 : rcpt[Order[i]] # "ok"}
Head == Order[CHOOSE i \in Pending : \A j \in Pending : i <= j]

OldRefused == Mode \in {"before", "skip"}

Receipt ==
    /\ Pending # {}
    /\ IF Head = "old" /\ OldRefused
       THEN IF Mode = "skip"
            THEN /\ rcpt["new"] # "ok"
                 /\ rcpt' = [rcpt EXCEPT !["old"] = "held", !["new"] = "ok"]
            ELSE /\ rcpt["old"] = "none"
                 /\ rcpt' = [rcpt EXCEPT !["old"] = "held"]
       ELSE rcpt' = [rcpt EXCEPT ![Head] = "ok"]
    /\ UNCHANGED <<phase, check, input>>

Evidence ==
    /\ \E t \in Tickets :
        /\ rcpt[t] = "ok"
        /\ phase[t] = "open"
        /\ (Mode = "skip" \/ Pending = {})
        /\ phase' = [phase EXCEPT ![t] = "complete"]
        /\ check' = [check EXCEPT ![t] = TRUE]
    /\ UNCHANGED <<rcpt, input>>

Poll == Receipt \/ Evidence

NextInput ==
    /\ input = "none"
    /\ ~ENABLED Poll
    /\ IF phase["new"] = "open"
       THEN /\ phase' = [phase EXCEPT !["new"] = "cancelled"]
            /\ input' = "queued"
       ELSE /\ input' = "injected"
            /\ UNCHANGED phase
    /\ UNCHANGED <<rcpt, check>>

Next == Poll \/ NextInput

Spec == Init /\ [][Next]_vars /\ WF_vars(Poll) /\ WF_vars(NextInput)

TypeOK ==
    /\ rcpt \in [Tickets -> {"none", "held", "ok"}]
    /\ phase \in [Tickets -> {"open", "complete", "cancelled"}]
    /\ check \in [Tickets -> BOOLEAN]
    /\ input \in {"none", "queued", "injected"}

NoOvertakeUncommitted ==
    /\ rcpt["new"] = "ok" => rcpt["old"] = "ok"
    /\ check["new"] => rcpt["old"] = "ok"

CancelHasNoCheck == \A t \in Tickets : phase[t] = "cancelled" => ~check[t]

NewEventuallyComplete == <>(phase["new"] = "complete")
NextInputInjected == <>(input = "injected")
==================================================================================
