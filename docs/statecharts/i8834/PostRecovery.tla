------------------------- MODULE PostRecovery -------------------------
EXTENDS Naturals
CONSTANT CloseDisplay
VARIABLES owner, sender, dest, same, card, speech, sealed, part, phase, sent, copies,
          proofs, retry, receipt, released, nextInput
ctx == <<owner, sender, dest, same>>
display == <<card, speech, sealed>>
body == <<part, phase, sent, copies, proofs, retry, receipt>>
tail == <<released, nextInput>>
vars == <<ctx, display, body, tail>>
Destinations == {"parent", "thread"}
Parts == 1..2
Init == /\ owner = 1 /\ sender = 1 /\ dest \in Destinations /\ same \in BOOLEAN
        /\ card = "unknown" /\ speech \in {"waiting", "none"} /\ sealed = FALSE
        /\ part = 1 /\ phase = "waiting" /\ proofs = 0 /\ retry = {}
        /\ sent = [i \in Parts |-> 0] /\ copies = sent /\ receipt = {}
        /\ released = FALSE /\ nextInput = FALSE
Close == /\ card = "unknown" /\ (sealed \/ speech = "waiting") /\ CloseDisplay
         /\ card' = "omitted" /\ UNCHANGED <<ctx, speech, sealed, body, tail>>
Seal == /\ ~sealed /\ sealed' = TRUE
        /\ UNCHANGED <<ctx, card, speech, body, tail>>
Speak == /\ card = "omitted" /\ speech = "waiting"
         /\ speech' \in {"confirmed", "unknown"}
         /\ UNCHANGED <<ctx, card, sealed, body, tail>>
ConfirmSpeech == /\ speech = "unknown" /\ speech' = "confirmed"
                 /\ UNCHANGED <<ctx, card, sealed, body, tail>>
Post == /\ sealed /\ card = "omitted" /\ speech \in {"none", "confirmed"}
        /\ phase = "waiting" /\ sent' = [sent EXCEPT ![part] = @ + 1]
        /\ \E landed \in 0..1 :
             /\ copies' = [copies EXCEPT ![part] = @ + landed]
             /\ phase' \in (IF landed = 1 THEN {"unknown", "ack"} ELSE {"unknown"})
        /\ sender' = owner
        /\ UNCHANGED <<owner, dest, same, display, part, proofs, retry, receipt, tail>>
Late == /\ phase = "unknown" /\ copies[part] = 0 /\ proofs < 2
        /\ copies' = [copies EXCEPT ![part] = 1]
        /\ UNCHANGED <<ctx, display, part, phase, sent, proofs, retry, receipt, tail>>
Confirm == /\ phase \in {"unknown", "ack"}
           /\ \E id \in Destinations \X (0..2) :
                /\ IF phase = "ack" THEN id = <<dest, part>>
                   ELSE /\ ~same /\ id[1] = dest /\ id[2] \in Parts
                        /\ id \notin receipt /\ copies[id[2]] = 1
                /\ receipt' = receipt \cup {id}
           /\ phase' = IF part = 2 THEN "done" ELSE "waiting"
           /\ part' = 2 /\ proofs' = 0
           /\ UNCHANGED <<ctx, display, sent, copies, retry, tail>>
Absent == /\ phase = "unknown" /\ ~same /\ copies[part] = 0
          /\ part \notin retry /\ proofs < 2 /\ proofs' = proofs + 1
          /\ UNCHANGED <<ctx, display, part, phase, sent, copies, retry, receipt, tail>>
Retry == /\ phase = "unknown" /\ proofs = 2 /\ part \notin retry
         /\ phase' = "waiting" /\ retry' = retry \cup {part} /\ proofs' = 0
         /\ UNCHANGED <<ctx, display, part, sent, copies, receipt, tail>>
Restart == /\ owner = 1 /\ owner' = 2 /\ proofs' = 0
           /\ phase' = IF phase = "ack" THEN "unknown" ELSE phase
           /\ UNCHANGED <<sender, dest, same, display, part, sent, copies, retry, receipt, tail>>
Release == /\ phase = "done" /\ ~released /\ released' = TRUE
           /\ UNCHANGED <<ctx, display, body, nextInput>>
StartNext == /\ released /\ ~nextInput /\ nextInput' = TRUE
             /\ UNCHANGED <<ctx, display, body, released>>
Write == Close \/ Seal \/ Speak \/ ConfirmSpeech \/ Post \/ Confirm \/ Absent \/ Retry \/ Release \/ StartNext
Next == Write \/ Restart \/ Late \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars /\ WF_vars(Seal) /\ WF_vars(Close) /\ WF_vars(Speak)
        /\ WF_vars(Post) /\ WF_vars(Release) /\ WF_vars(StartNext)
NoDuplicateAnswer == \A i \in Parts : copies[i] <= 1 /\ sent[i] <= 2 /\ (sent[i] = 2 => i \in retry)
NoTruncation == sent[1] > 0 => speech \in {"none", "confirmed"}
NoBorrowedReceipt == receipt = {<<dest, i>> : i \in {j \in Parts : j < part \/ phase = "done"}}
                     /\ (\A id \in receipt : copies[id[2]] = 1)
NoEarlyRelease == (released => phase = "done") /\ (nextInput => released)
RepostNeedsProof == [][retry' # retry => proofs = 2 /\ copies[part] = 0 /\ ~same]_vars
NoReopenOmitted == [][card = "omitted" => card' = "omitted"]_vars
OnlyOwnerWrites == [][phase = "ack" /\ receipt' # receipt => sender = owner]_vars
DisplayCannotBlockAnswer == <>(sent[1] > 0 \/ speech = "unknown")
ConfirmedProgress == (phase = "done") ~> nextInput
======================================================================
