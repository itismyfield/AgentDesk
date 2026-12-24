---- MODULE ReminderCommand ----
EXTENDS Naturals
CONSTANT BlindReplay, GuessDelete
VARIABLES phase, copies, witnessed, uncertain, recovering, macVersion, base, reason, applied, running
vars == <<phase, copies, witnessed, uncertain, recovering, macVersion, base, reason, applied, running>>
Init == /\ phase = "empty" /\ copies = 0 /\ witnessed = FALSE /\ uncertain = FALSE
        /\ recovering = FALSE /\ macVersion = 0 /\ base = 0 /\ reason = "none"
        /\ applied = FALSE /\ running = FALSE
Queue == /\ phase = "empty" /\ phase' = "pending"
         /\ UNCHANGED <<copies, witnessed, uncertain, recovering, macVersion, base, reason, applied, running>>
Claim == /\ phase = "pending" /\ ~running /\ running' = TRUE /\ recovering' = uncertain
         /\ uncertain' = TRUE
         /\ UNCHANGED <<phase, copies, witnessed, macVersion, base, reason, applied>>
ApplyCreate == /\ running /\ phase = "pending" /\ (~recovering \/ BlindReplay)
               /\ (copies = 0 \/ BlindReplay) /\ copies < 2
               /\ copies' = copies + 1 /\ applied' = TRUE /\ running' = FALSE
               /\ UNCHANGED <<phase, witnessed, uncertain, recovering, macVersion, base, reason>>
AppliedReply == /\ phase = "pending" /\ applied /\ phase' = "synced" /\ uncertain' = FALSE
                /\ running' = FALSE
                /\ UNCHANGED <<copies, witnessed, recovering, macVersion, base, reason, applied>>
Crash == /\ phase = "pending" /\ uncertain /\ running' = FALSE /\ applied' = FALSE
         /\ UNCHANGED <<phase, copies, witnessed, uncertain, recovering, macVersion, base, reason>>
ProveMarker == /\ copies = 1 /\ ~witnessed /\ witnessed' = TRUE
               /\ UNCHANGED <<phase,copies,uncertain,recovering,macVersion,base,reason,applied,running>>
Resolve == /\ running /\ recovering /\ ~applied /\ phase = "pending"
           /\ phase' = IF witnessed /\ copies=1 THEN "synced" ELSE "failed"
           /\ reason' = IF witnessed /\ copies=1 THEN "none" ELSE "uncertain"
           /\ running' = FALSE /\ uncertain' = FALSE
           /\ UNCHANGED <<copies, witnessed, recovering, macVersion, base, applied>>
Edit == /\ phase = "synced" /\ copies = 1 /\ base = 0 /\ macVersion=0
        /\ base' = 1 /\ macVersion' = 1 /\ phase' = "edit" /\ applied' = FALSE
        /\ UNCHANGED <<copies, witnessed, uncertain, recovering, reason, running>>
MacEdit == /\ phase = "edit" /\ macVersion = base /\ macVersion' = base + 1
           /\ UNCHANGED <<phase, copies, witnessed, uncertain, recovering, base, reason, applied, running>>
Compare == /\ phase = "edit"
           /\ phase' = IF macVersion # base THEN "failed" ELSE "synced"
           /\ reason' = IF macVersion # base THEN "changed_on_device" ELSE "none"
           /\ applied' = (macVersion = base)
           /\ UNCHANGED <<copies, witnessed, uncertain, recovering, macVersion, base, running>>
QueueDelete == /\ phase = "synced" /\ ~running /\ phase' = "deleting"
               /\ applied' = FALSE /\ uncertain' = FALSE
               /\ UNCHANGED <<copies, witnessed, recovering, macVersion, base, reason, running>>
DeleteReceipt == /\ phase = "deleting" /\ phase' = "deleted"
                 /\ reason' = "receipt" /\ applied' = TRUE /\ copies' = 0
                 /\ UNCHANGED <<witnessed, uncertain, recovering, macVersion, base, running>>
LostDelete == /\ phase = "deleting" /\ phase' = "recoverDelete" /\ uncertain' = TRUE
              /\ UNCHANGED <<copies, witnessed, recovering, macVersion, base, reason, applied, running>>
MissingIdentifier == /\ phase = "recoverDelete" /\ phase' = IF GuessDelete THEN "deleted" ELSE "failed"
                     /\ reason' = "no-receipt" /\ uncertain' = FALSE
                     /\ UNCHANGED <<copies, witnessed, recovering, macVersion, base, applied, running>>
Next == Queue \/ Claim \/ ApplyCreate \/ AppliedReply \/ Crash \/ ProveMarker \/ Resolve \/ Edit \/ MacEdit \/ Compare \/ QueueDelete \/ DeleteReceipt \/ LostDelete \/ MissingIdentifier \/ UNCHANGED vars
UniqueCreation == copies <= 1
DeviceWins == (base = 1 /\ macVersion > base /\ phase # "edit") => (phase = "failed" /\ reason = "changed_on_device" /\ ~applied)
ConfirmedDelete == phase = "deleted" => applied /\ reason = "receipt" /\ copies = 0
====
