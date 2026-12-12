---------------------- MODULE ThreadIngressLiveEnd ----------------------
EXTENDS Naturals
CONSTANTS Source, Exact, ExecutionEnded, Mutation
VARIABLES source, phase, posted, notices, finished, token, inflight, readerWoken, readerOwns
vars == <<source, phase, posted, notices, finished, token, inflight, readerWoken, readerOwns>>
Eligible == Exact /\ ExecutionEnded
Cases == IF Source = "matrix"
         THEN {"absent", "terminal", "replaced", "mixed", "restart", "posted",
               "prefix", "unsealed", "delayed", "unknown"}
         ELSE {Source}
Residual == source \in {"prefix", "unsealed", "delayed"}
Uncertain == ~Eligible \/ source \in {"unknown", "mixed", "replaced"}
Prior == IF source \in {"prefix", "posted"} THEN 1 ELSE 0
Init == source \in Cases /\ phase = "active" /\ posted = Prior /\ notices = 0 /\ finished = 0
        /\ token = 1 /\ inflight = 1 /\ readerWoken = FALSE /\ readerOwns = FALSE

Inspect ==
    /\ phase = "active"
    /\ phase' = IF ~Eligible THEN "held"
                 ELSE IF source = "terminal" /\ Mutation # "stealTerminal"
                      THEN "reader"
                 ELSE IF source \in {"unknown", "replaced"} /\ Mutation # "ignoreUnknown"
                      THEN "held"
                 ELSE IF Mutation = "omitLiveEnd" THEN "held"
                 ELSE IF Mutation = "noticeOnly" THEN "notice"
                 ELSE IF source = "mixed" THEN "held"
                 ELSE IF Residual THEN "witness"
                      ELSE "notice"
    /\ UNCHANGED <<source, posted, notices, finished, token, inflight, readerWoken, readerOwns>>

Reader ==
    /\ phase = "reader"
    /\ phase' = "done" /\ posted' = 1 /\ finished' = 1
    /\ token' = 0 /\ inflight' = 0 /\ readerWoken' = TRUE /\ readerOwns' = TRUE
    /\ UNCHANGED <<source, notices>>

Witness ==
    /\ phase = "witness" /\ phase' = "pending"
    /\ UNCHANGED <<source, posted, notices, finished, token, inflight, readerWoken, readerOwns>>

Writer ==
    /\ phase = "pending" /\ phase' = "confirm" /\ posted' = posted + 1
    /\ UNCHANGED <<source, notices, finished, token, inflight, readerWoken, readerOwns>>

Confirm ==
    /\ phase = "confirm" /\ posted = Prior + 1 /\ phase' = "settle"
    /\ UNCHANGED <<source, posted, notices, finished, token, inflight, readerWoken, readerOwns>>

Notice ==
    /\ phase = "notice"
    /\ phase' = "settle" /\ notices' = notices + 1
    /\ UNCHANGED <<source, posted, finished, token, inflight, readerWoken, readerOwns>>

Settle ==
    /\ phase = "settle" /\ Mutation # "noSettlement"
    /\ phase' = "settled" /\ finished' = 1 /\ token' = 0 /\ inflight' = 0
    /\ UNCHANGED <<source, posted, notices, readerWoken, readerOwns>>

Wake ==
    /\ phase = "settled" /\ Mutation # "noWake"
    /\ phase' = "done" /\ readerWoken' = TRUE
    /\ UNCHANGED <<source, posted, notices, finished, token, inflight, readerOwns>>

Next == Inspect \/ Reader \/ Witness \/ Writer \/ Confirm \/ Notice \/ Settle \/ Wake \/ UNCHANGED vars
Spec == Init /\ [][Next]_vars /\ WF_vars(Inspect) /\ WF_vars(Reader)
        /\ WF_vars(Witness) /\ WF_vars(Writer) /\ WF_vars(Confirm)
        /\ WF_vars(Notice) /\ WF_vars(Settle) /\ WF_vars(Wake)
TypeOK == phase \in {"active", "reader", "witness", "pending", "confirm", "notice",
                    "settle", "settled", "done", "held"}
          /\ posted \in Prior..(Prior + 1) /\ notices \in 0..1
          /\ finished \in 0..1 /\ token \in 0..1 /\ inflight \in 0..1
          /\ readerWoken \in BOOLEAN /\ readerOwns \in BOOLEAN
TerminalReaderOnly == source = "terminal" =>
                      (phase \notin {"notice", "settle", "settled"} /\
                       (finished = 1 => readerOwns))
UnknownHeld == Uncertain =>
                (posted = Prior /\ notices = 0 /\ finished = 0 /\ token = 1 /\ inflight = 1 /\ ~readerWoken)
SettlementAfterDelivery == finished = 1 => posted + notices = Prior + 1
ResidualPosted == Residual => (notices = 0 /\ (finished = 1 => posted = Prior + 1))
NoticeOnlyWhenEmpty == source \in {"posted", "absent", "restart"} =>
                       (posted = Prior /\ (finished = 1 => notices = 1))
DoneNoResidue == phase = "done" =>
                  (finished = 1 /\ token = 0 /\ inflight = 0 /\ readerWoken)
EligibleEnds == <>(IF Uncertain THEN phase = "held" ELSE phase = "done")
NextCanProgress == <>(IF Uncertain THEN phase = "held" /\ token = 1 /\ inflight = 1
                     ELSE readerWoken /\ token = 0 /\ inflight = 0)
=============================================================================
