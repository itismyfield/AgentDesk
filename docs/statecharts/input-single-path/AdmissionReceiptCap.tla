------------------------ MODULE AdmissionReceiptCap ------------------------
\* One admitted V2 input whose admission receipt is the oldest of a full 256-entry budget.
\* Code coordinates: see admission-receipt-cap.report.md.
\*
\* Policy: "New" | "Old" (no custody check) | "UnlinkedCap" (the check misses a split ticket).
EXTENDS Naturals

CONSTANT Policy

\* linked: the receipt's digest names exactly the member still in custody. A ticket whose input
\* was split by an older snapshot names a larger original.
VARIABLES linked, receipt, front, sends
vars == <<linked, receipt, front, sends>>

TypeOK ==
    /\ linked \in BOOLEAN /\ receipt \in BOOLEAN
    /\ front \in {"Queued", "Retained", "Delivered"}
    /\ sends \in 0..2

Init ==
    /\ linked \in BOOLEAN
    /\ receipt = TRUE /\ front = "Queued" /\ sends = 0

InCustody == front \in {"Queued", "Retained"}

\* The attempt left no proof of delivery; the original stays until a late confirmation.
Retain ==
    /\ front = "Queued" /\ front' = "Retained"
    /\ UNCHANGED <<linked, receipt, sends>>

\* queued_head/v2/commit.rs `cap_admission_receipts`, on a commit over the budget.
Evictable == ~InCustody \/ Policy = "Old" \/ (Policy = "UnlinkedCap" /\ ~linked)
Overflow ==
    /\ receipt /\ Evictable
    /\ receipt' = FALSE
    /\ UNCHANGED <<linked, front, sends>>

\* An input without its receipt is refused at the ticket check, so nothing settles it.
Deliver ==
    /\ InCustody /\ receipt
    /\ front' = "Delivered" /\ sends' = sends + 1
    /\ UNCHANGED <<linked, receipt>>

Next == Retain \/ Overflow \/ Deliver
Spec == Init /\ [][Next]_vars /\ WF_vars(Deliver)

CustodyReceipt == InCustody => receipt
AtMostOnce == sends <= 1
HeldInputDelivers == InCustody ~> front = "Delivered"
=============================================================================
