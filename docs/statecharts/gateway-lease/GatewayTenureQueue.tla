--------------------------- MODULE GatewayTenureQueue ---------------------------
\* #8518: what a non-preferred node N does with Discord inputs while it holds the gateway lease
\* of the preferred node P, and what it leaves on disk when it hands it back.
\* Two inputs: "old" was taken by P before the window, "new" is posted later.
\* Each queued item on N remembers its source: "live" (gateway or forwarded intake), "cprov"
\* (catch-up in a provisional tenure) or "cset" (catch-up in a settled tenure).
\* Mode = "main":   N's catch-up runs in every tenure (recovery_flush.rs:43, spawns.rs:526,
\*                  mailbox_ops.rs:286); nothing consults another node's receipts.
\* Mode = "design": D1 a non-preferred tenure settles once P is offline, or after T without P
\*                  asking for the gateway, and catch-up waits for that; D4 a non-preferred
\*                  holder's catch-up treats a completed PG receipt as settled.
\* Mode = "nogate" | "noreceipt": the design minus D1 or D4 ("noreceipt" is slice S1 alone).
\* Mode = "repair": slice S1 plus the shared completion check before catch-up enqueue.
\* Mode = "r1":     the rejected r1 rule: settle only once P is seen offline.
\* Mode = "r3":     the rejected r3 slice: settle at once when P is offline (also inside one
\*                  restart past the heartbeat TTL), a None gate epoch denies the retry, and the
\*                  one-time cleanup archives items-only V2 files.
\* NCanExec:   N can run the provider (mac-mini Claude on 11-28 could not).
\* FrontGuard: a start retires a front whose recorded turn completed (queued.rs:325-331; V2 fronts
\*             with unjoined text only, so FALSE is the legacy / joined-text path).
\* Refusable:  P's provider boot can be refused (native_input.rs:120-124): P stays online and never
\*             asks for the gateway again inside the process.
\* SlowBoot:   P's boot takes longer than T before it asks for the gateway.
\* Failover:   P can die for good (FALSE = deploy restarts only).
\* PReturns:   a dead or refused P is started again later (failover, then recovery).
\* Not modelled: the sweep's own steps (the tenure is checked when a sweep starts; a lease lost
\* inside one sweep is a listed rare edge), two live gateways while N re-acquires, the handback breaker, the catch-up age window,
\* the D4 receipt lookup failing, and the one-time cleanup of pre-fix residue.
EXTENDS Naturals
CONSTANTS Mode, NCanExec, FrontGuard, Refusable, SlowBoot, Failover, PReturns, MaxRestarts
VARIABLES lease, pRt, nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale,
          bRequeue, bResidue, bDup, bRerun, bLiveDup, bRevDup, pRestarts, nFaults, lr, bDrop
vars == <<lease, pRt, nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale,
          bRequeue, bResidue, bDup, bRerun, bLiveDup, bRevDup, pRestarts, nFaults, lr, bDrop>>
flags == <<bRequeue, bResidue, bDup, bRerun, bLiveDup, bRevDup>>

Msgs == {"old", "new"}
Gate    == Mode \in {"design", "noreceipt", "repair", "r1", "r3"}
Receipt == Mode \in {"design", "repair", "nogate", "r1"}

TypeOK == /\ lease \in {"free", "P", "N"}
          /\ pRt \in {"serving", "down", "booting", "waiting", "refused", "dead"}
          /\ nRt \in {"standby", "prov", "settled"} /\ nLost \in BOOLEAN
          /\ posted \in [Msgs -> BOOLEAN]
          /\ pSt \in [Msgs -> {"none", "running", "completed"}]
          /\ nQ \in [Msgs -> {"none", "mem", "disk"}]
          /\ nOrig \in [Msgs -> {"none", "live", "cprov", "cset"}]
          /\ nRun \in [Msgs -> BOOLEAN] /\ stale \in [Msgs -> BOOLEAN]
          /\ lr \in {"pending", "taken", "blocked"} /\ bDrop \in BOOLEAN

Init == /\ lease = "P" /\ pRt = "serving" /\ nRt = "standby" /\ nLost = FALSE
        /\ posted = [m \in Msgs |-> m = "old"]
        /\ pSt \in {[m \in Msgs |-> IF m = "old" THEN s ELSE "none"] : s \in {"running", "completed"}}
        /\ nQ = [m \in Msgs |-> "none"] /\ nOrig = [m \in Msgs |-> "none"]
        /\ nRun = [m \in Msgs |-> FALSE] /\ stale = [m \in Msgs |-> FALSE]
        /\ bRequeue = FALSE /\ bResidue = FALSE /\ bDup = FALSE /\ bRerun = FALSE
        /\ bLiveDup = FALSE /\ bRevDup = FALSE /\ pRestarts = 0 /\ nFaults = 0
        /\ lr = "pending" /\ bDrop = FALSE

\* P will still run its own turn: it is alive and its provider runtime is not refused.
PWillServe == pRt \notin {"dead", "refused"}
PHandled(m) == pSt[m] = "completed" \/ (pSt[m] = "running" /\ PWillServe)
NHolds == nRt \in {"prov", "settled"}
\* While nLost the admission gate is Unknown, even if N's previous backend still holds the lock.
NActive == NHolds /\ lease = "N" /\ ~nLost
Catch(o) == o \in {"cprov", "cset"}

\* ---- preferred node P ----
PRestart == /\ pRt = "serving" /\ pRestarts < MaxRestarts
            /\ pRt' = "down" /\ lease' = "free" /\ pRestarts' = pRestarts + 1
            /\ UNCHANGED <<nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale, flags, nFaults, lr, bDrop>>
PDie == /\ Failover /\ pRt \notin {"dead"} /\ pRt' = "dead" /\ lease' = (IF lease = "P" THEN "free" ELSE lease)
        /\ UNCHANGED <<nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>
PReturn == /\ PReturns /\ pRt \in {"dead", "refused"} /\ pRestarts < MaxRestarts
           /\ pRt' = "down" /\ pRestarts' = pRestarts + 1
           /\ UNCHANGED <<lease, nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale, flags, nFaults, lr, bDrop>>
PUp == /\ pRt = "down" /\ pRt' = "booting"
       /\ UNCHANGED <<lease, nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>
\* The waiter is published only from acquire_as_preferred_gateway (gateway_lease.rs:243-261).
PAdvertise == /\ pRt = "booting" /\ pRt' = "waiting"
              /\ UNCHANGED <<lease, nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>
PRefuse == /\ Refusable /\ pRt = "booting" /\ pRt' = "refused"
           /\ UNCHANGED <<lease, nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>
\* What N left on disk now sits behind another node's tenure.
PAcquire == /\ pRt = "waiting" /\ lease = "free" /\ lease' = "P" /\ pRt' = "serving"
            /\ stale' = [m \in Msgs |-> stale[m] \/ nQ[m] = "disk"]
            /\ UNCHANGED <<nRt, nLost, posted, pSt, nQ, nOrig, nRun, flags, pRestarts, nFaults, lr, bDrop>>
\* Live intake or P's own boot catch-up; an input N already ran is retired only by FrontGuard.
PWork(m) == /\ pRt = "serving" /\ posted[m] /\ pSt[m] = "none"
            /\ IF nRun[m] /\ FrontGuard
               THEN pSt' = [pSt EXCEPT ![m] = "completed"] /\ UNCHANGED bRevDup
               ELSE pSt' = [pSt EXCEPT ![m] = "running"] /\ bRevDup' = (bRevDup \/ nRun[m])
            /\ UNCHANGED <<lease, pRt, nRt, nLost, posted, nQ, nOrig, nRun, stale,
                           bRequeue, bResidue, bDup, bRerun, bLiveDup, pRestarts, nFaults, lr, bDrop>>
PDone(m) == /\ pRt = "serving" /\ pSt[m] = "running"
            /\ pSt' = [pSt EXCEPT ![m] = "completed"]
            /\ UNCHANGED <<lease, pRt, nRt, nLost, posted, nQ, nOrig, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>

\* A person posts; a serving N takes it live (gateway or forwarded intake, write-through).
Post == /\ ~posted["new"] /\ posted' = [posted EXCEPT !["new"] = TRUE]
        /\ nQ' = IF NActive THEN [nQ EXCEPT !["new"] = "mem"] ELSE nQ
        /\ nOrig' = IF NActive THEN [nOrig EXCEPT !["new"] = "live"] ELSE nOrig
        /\ UNCHANGED <<lease, pRt, nRt, nLost, pSt, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>

\* ---- non-preferred node N ----
\* Startup or standby acquire (gateway_lease.rs:500-528, :154-225, gateway_lease_recovery.rs:628),
\* then the boot restore of the disk queue (queued_recovery.rs:76, :57).
NAcquire == /\ nRt = "standby" /\ lease = "free" /\ pRt # "waiting"
            /\ lease' = "N" /\ nRt' = "prov" /\ nLost' = FALSE
            /\ nQ' = [m \in Msgs |-> IF nQ[m] = "disk" THEN "mem" ELSE nQ[m]]
            /\ UNCHANGED <<pRt, posted, pSt, nOrig, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>
\* D1: T passed (tenure age or P's heartbeat age) and P is not asking for the gateway. P that
\* cannot ask again settles here; a P still restarting settles only when its boot outlasts T.
\* "r3" also settles a P whose restart outlasted the 30 s heartbeat TTL (offline at once).
NSettle == /\ Gate /\ nRt = "prov" /\ lease = "N" /\ ~nLost /\ pRt # "waiting"
           /\ CASE Mode = "r1" -> pRt = "dead"
                [] Mode = "r3" -> pRt \in {"dead", "refused", "down", "booting"}
                [] OTHER -> pRt \in {"dead", "refused"} \/ (SlowBoot /\ pRt \in {"down", "booting"})
           /\ nRt' = "settled"
           /\ UNCHANGED <<lease, pRt, nLost, posted, pSt, nQ, nOrig, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>
\* Boot, periodic and retry catch-up; only N's own queue and ledger are consulted on main.
NCatchUp(m) == /\ NActive /\ posted[m] /\ nQ[m] = "none" /\ ~nRun[m]
               /\ (Gate => nRt = "settled")
               /\ (Receipt => pSt[m] # "completed")
               /\ nQ' = [nQ EXCEPT ![m] = "mem"]
               /\ nOrig' = [nOrig EXCEPT ![m] = IF nRt = "prov" THEN "cprov" ELSE "cset"]
               /\ bRequeue' = (bRequeue \/ PHandled(m))
               /\ UNCHANGED <<lease, pRt, nRt, nLost, posted, pSt, nRun, stale,
                              bResidue, bDup, bRerun, bLiveDup, bRevDup, pRestarts, nFaults, lr, bDrop>>
\* N's turn, once started, completes on N: the execution owner survives a self-fence
\* (gateway_lease_tests.rs:672).
NExec(m) == /\ NCanExec /\ NActive /\ nQ[m] = "mem"
            /\ nQ' = [nQ EXCEPT ![m] = "none"] /\ stale' = [stale EXCEPT ![m] = FALSE]
            /\ IF FrontGuard /\ pSt[m] = "completed"
               THEN UNCHANGED <<nRun, bDup, bRerun, bLiveDup, lr, bDrop>>
               ELSE /\ nRun' = [nRun EXCEPT ![m] = TRUE]
                    /\ bDup' = (bDup \/ (Catch(nOrig[m]) /\ PHandled(m)))
                    /\ bRerun' = (bRerun \/ (Catch(nOrig[m]) /\ stale[m]))
                    /\ bLiveDup' = (bLiveDup \/ (nOrig[m] = "live" /\ PHandled(m)))
            /\ UNCHANGED <<lease, pRt, nRt, nLost, posted, pSt, nOrig, bRequeue, bResidue,
                           bRevDup, pRestarts, nFaults, lr, bDrop>>

\* The self-fence persists the whole queue (gateway_lease.rs:627-696, drain :664).
Fenced == [m \in Msgs |-> IF nQ[m] = "mem" THEN "disk" ELSE nQ[m]]
\* A provisional catch-up item, or a settled one for an input P handled, is residue.
Residue == \E m \in Msgs : nQ[m] = "mem" /\ (nOrig[m] = "cprov" \/ (nOrig[m] = "cset" /\ PHandled(m)))
\* Keepalive yield to the waiting preferred node, or an operator release (gateway_lease.rs:787-818).
NYield == /\ NActive /\ pRt = "waiting"
          /\ lease' = "free" /\ nRt' = "standby" /\ nLost' = FALSE
          /\ nQ' = Fenced /\ bResidue' = (bResidue \/ Residue)
          /\ UNCHANGED <<pRt, posted, pSt, nOrig, nRun, stale, bRequeue, bDup, bRerun,
                         bLiveDup, bRevDup, pRestarts, nFaults, lr, bDrop>>
\* Keepalive failure is a client-side socket EOF: admission goes Unknown and the gateway stays
\* up, while N's previous backend keeps the lock until PostgreSQL sees the close
\* (run_bot_spawn_gateway_lease_keepalive, ping failure).
NLose == /\ NActive /\ nFaults < 1 /\ nLost' = TRUE /\ nFaults' = nFaults + 1
         /\ UNCHANGED <<lease, pRt, nRt, posted, pSt, nQ, nOrig, nRun, stale, flags, pRestarts, lr, bDrop>>
\* PostgreSQL ends the previous backend (upstream close or idle expiry) and frees the lock;
\* meanwhile a reacquire sees that backend as the holder and retries.
NBackendEnd == /\ nLost /\ lease = "N" /\ lease' = "free"
               /\ UNCHANGED <<pRt, nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale, flags, pRestarts,
                              nFaults, lr, bDrop>>
\* Re-acquired on a fresh connection: D1 restarts the provisional clock (gateway_lease.rs:868-876).
NReacquire == /\ nLost /\ lease = "free" /\ lease' = "N" /\ nLost' = FALSE
              /\ nRt' = IF Gate THEN "prov" ELSE nRt
              /\ UNCHANGED <<pRt, posted, pSt, nQ, nOrig, nRun, stale, flags, pRestarts, nFaults, lr, bDrop>>
\* The lock went to P meanwhile: self-fence (gateway_lease.rs:888-899).
NTaken == /\ nLost /\ lease = "P" /\ nRt' = "standby" /\ nLost' = FALSE
          /\ nQ' = Fenced /\ bResidue' = (bResidue \/ Residue)
          /\ stale' = [m \in Msgs |-> stale[m] \/ Fenced[m] = "disk"]
          /\ UNCHANGED <<lease, pRt, posted, pSt, nOrig, nRun, bRequeue, bDup, bRerun,
                         bLiveDup, bRevDup, pRestarts, nFaults, lr, bDrop>>
\* N dies without a self-fence; the write-through file stays.
NCrash == /\ NHolds /\ nFaults < 1 /\ nFaults' = nFaults + 1
          /\ lease' = (IF lease = "N" THEN "free" ELSE lease) /\ nRt' = "standby" /\ nLost' = FALSE
          /\ nQ' = Fenced /\ bResidue' = (bResidue \/ Residue)
          /\ stale' = [m \in Msgs |-> stale[m] \/ (lease = "P" /\ Fenced[m] = "disk")]
          /\ UNCHANGED <<pRt, posted, pSt, nOrig, nRun, bRequeue, bDup, bRerun,
                         bLiveDup, bRevDup, pRestarts, lr, bDrop>>

\* ---- other runtimes and the one-time cleanup ----
\* A runtime that never takes a lease (no keepalive, gate epoch stays None) drains its queue and
\* takes its pending catch-up retry (mailbox_ops.rs:270). "r3" read a None epoch as a lost gate.
LeaselessRetry == /\ lr = "pending" /\ lr' = IF Mode = "r3" THEN "blocked" ELSE "taken"
                  /\ UNCHANGED <<lease, pRt, nRt, nLost, posted, pSt, nQ, nOrig, nRun, stale,
                                 flags, pRestarts, nFaults, bDrop>>
\* "r3" D5 step 3: archive an items-only V2 file while N is stopped. Later designs only list.
D5Archive(m) == /\ Mode = "r3" /\ ~NHolds /\ nQ[m] = "disk"
                /\ nQ' = [nQ EXCEPT ![m] = "none"] /\ bDrop' = (bDrop \/ ~PHandled(m))
                /\ UNCHANGED <<lease, pRt, nRt, nLost, posted, pSt, nOrig, nRun, stale,
                               flags, pRestarts, nFaults, lr>>

Next == \/ PRestart \/ PDie \/ PReturn \/ PUp \/ PAdvertise \/ PRefuse \/ PAcquire
        \/ (\E m \in Msgs : PWork(m) \/ PDone(m) \/ NCatchUp(m) \/ NExec(m))
        \/ Post \/ NAcquire \/ NSettle \/ NYield \/ NLose \/ NBackendEnd \/ NReacquire \/ NTaken \/ NCrash
        \/ LeaselessRetry \/ (\E m \in Msgs : D5Archive(m))

Spec == Init /\ [][Next]_vars
        /\ WF_vars(PUp) /\ WF_vars(PAdvertise) /\ SF_vars(PAcquire)
        /\ (\A m \in Msgs : WF_vars(PWork(m)) /\ WF_vars(PDone(m)))
        /\ WF_vars(NAcquire) /\ WF_vars(NSettle) /\ WF_vars(NYield)
        /\ WF_vars(NBackendEnd) /\ WF_vars(NReacquire) /\ WF_vars(NTaken)
        /\ (\A m \in Msgs : WF_vars(NCatchUp(m)) /\ WF_vars(NExec(m)))

\* ---- rules (issue scope) ----
\* N never queues from history an input P completed, or is running and will finish.
NoHandledRequeue == ~bRequeue
\* No catch-up item of a provisional tenure is left for the self-fence or a crash to persist.
NoCatchUpResidue == ~bResidue
\* N never starts a catch-up item P completed, or is running and will finish.
NoDuplicateRun == ~bDup
\* N never starts a catch-up item it left on disk behind another node's tenure.
NoSilentRerun == ~bRerun
\* A posted input is completed by some node, unless no node can ever run it.
NewInputServed == posted["new"] ~> (pSt["new"] = "completed" \/ nRun["new"]
                                    \/ (~NCanExec /\ ~PWillServe))
\* ---- rules outside this change (known gaps on main and in the design) ----
\* N never starts a live input it left behind that P then ran.
NoLiveLeftDuplicate == ~bLiveDup
\* P never starts an input N already ran.
NoReverseDuplicate == ~bRevDup
\* ---- rules of the cleanup and other runtimes ----
\* No queued input that P has not handled is removed from automatic recovery.
NoUnsettledDrop == ~bDrop
\* A runtime without a lease keeps its catch-up retry.
NoLeaselessRetryBlock == lr # "blocked"
=============================================================================
