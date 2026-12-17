---------------------------- MODULE GatewayLease ----------------------------
\* #8351: the Claude Discord gateway lease between the preferred node P (tui_o home)
\* and a non-preferred node N (tui_o Foreign). One provider, one advisory lock.
\* blocker = "busy":    boot restore is held (observed: "native control history busy").
\* blocker = "refused": preparation or the boot reaper refuses (not observed on 11-23).
\* Mode = "abandon": P's Claude runtime returns before the lease phase on either
\*        (runtime_bootstrap.rs:299-301 at b012692), and never retries.
\* Mode = "retry":   a held restore is retried every 5s until it passes, then P enters
\*        preferred-poll (#8351 round 2, native_input.rs await_native_boot); a refusal
\*        still ends the runtime. Refusable = FALSE limits P's restarts to busy holds.
\* Mode = "noyield": like "retry", but N's keepalive never hands the lease back
\*        (mutation: shows the keepalive yield is the only return path while N serves).
EXTENDS Naturals
CONSTANTS Mode, MaxRestarts, Refusable
VARIABLES lease, pRt, nRt, blocker, queued, pRestarts, nRestarts, sawPreferredHolder, refused, checkpointed, deliveries
runtime == <<lease, pRt, nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
VARIABLE custody
vars == <<runtime, sawPreferredHolder, custody>>
Late == Mode \in {"late", "lateRefusal", "lateCheckpoint"}
Authority == {"Local", "ForeignBeforeCommit", "Unconfirmed"}

PStates == {"down", "booting", "dead", "waiting", "serving"}
NStates == {"down", "booting", "yielding", "graceExpired", "serving", "standby"}

TypeOK == /\ lease \in {"free", "P", "N"} /\ pRt \in PStates /\ nRt \in NStates
          /\ blocker \in {"none", "busy", "refused"} /\ queued \in BOOLEAN /\ sawPreferredHolder \in BOOLEAN
          /\ custody \in [phase : {"Idle", "LocalDeferred", "Checked", "Locked", "Settled"},
                          owner : Authority, enqueued : BOOLEAN]
          /\ refused \in BOOLEAN /\ checkpointed \in BOOLEAN /\ deliveries \in Nat

Init == /\ lease = "P" /\ pRt = "serving" /\ nRt = "standby"
        /\ blocker = "none" /\ queued = FALSE /\ pRestarts = 0 /\ nRestarts = 0 /\ sawPreferredHolder = FALSE
        /\ refused = FALSE /\ checkpointed = FALSE /\ deliveries = 0
        /\ custody = [phase |-> "Idle", owner |-> "Local", enqueued |-> FALSE]

\* The backend keeps advertising the same provider after P acquires.
PWaiting == pRt = "waiting"
PAdvertises == PWaiting \/ pRt = "serving"

\* ---- preferred node P ----
\* Restart (deploy, restart skill). It may leave a native record whose boot restore refuses.
PRestart == /\ pRestarts < MaxRestarts /\ pRt # "down"
            /\ pRt' = "down" /\ pRestarts' = pRestarts + 1
            /\ lease' = IF lease = "P" THEN "free" ELSE lease
            /\ blocker' \in IF Refusable THEN {"none", "busy", "refused"} ELSE {"none", "busy"}
            /\ UNCHANGED <<nRt, queued, nRestarts, refused, checkpointed, deliveries>>
PBoot == /\ pRt = "down" /\ pRt' = "booting"
         /\ UNCHANGED <<lease, nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
\* prepare_native_boot returns true: run_bot reaches run_bot_acquire_gateway_lease.
PPrepare == /\ pRt = "booting" /\ blocker = "none" /\ pRt' = "waiting"
            /\ UNCHANGED <<lease, nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
\* prepare_native_boot returns false: run_bot returns with no lease line and no waiter.
\* In "retry" only a refusal gets here; a busy hold stays "booting" and is retried.
PRefuse == /\ pRt = "booting"
           /\ IF Mode = "abandon" THEN blocker # "none" ELSE blocker = "refused"
           /\ pRt' = "dead"
           /\ UNCHANGED <<lease, nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
\* preferred-poll: try the lock every 5s while advertising the waiter.
PAcquire == /\ PWaiting /\ lease = "free" /\ lease' = "P" /\ pRt' = "serving"
            /\ UNCHANGED <<nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>

\* The history lock holder finishes; a refusal never clears inside the process.
ClearBlocker == /\ blocker = "busy" /\ blocker' = "none"
                /\ UNCHANGED <<lease, pRt, nRt, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>

\* ---- non-preferred node N ----
NRestart == /\ nRestarts < MaxRestarts /\ nRt # "down"
            /\ nRt' = "down" /\ nRestarts' = nRestarts + 1
            /\ lease' = IF lease = "N" THEN "free" ELSE lease
            /\ UNCHANGED <<pRt, blocker, queued, pRestarts, refused, checkpointed, deliveries>>
NBoot == /\ nRt = "down" /\ nRt' = "booting"
         /\ UNCHANGED <<lease, pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
\* The normal advisory-lock attempt decides between serving and standby.
NTryLock == IF lease = "free" THEN nRt' = "serving" /\ lease' = "N"
            ELSE nRt' = "standby" /\ UNCHANGED lease
\* #8520: N checks the holder at boot and on each yield poll, including the deadline.
NStart == /\ nRt = "booting"
          /\ IF PAdvertises /\ lease # "P" THEN nRt' = "yielding" /\ UNCHANGED lease
             ELSE NTryLock
          /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
\* While P is still waiting, earlier polls stutter. graceExpired represents the timeout WARN.
NYieldEnd == /\ nRt = "yielding"
             /\ IF PAdvertises /\ lease # "P" THEN nRt' = "graceExpired" /\ UNCHANGED lease
                ELSE NTryLock
             /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
NAfterGrace == /\ nRt = "graceExpired" /\ NTryLock
               /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
\* spawn_standby_gateway_retry: a standby takes a freed lock.
NStandbyTake == /\ nRt = "standby" /\ lease = "free" /\ nRt' = "serving" /\ lease' = "N"
                /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>
\* Keepalive yield (gateway_lease.rs:787-819): unlock, self-fence, launchd brings N back.
NKeepaliveYield == /\ Mode # "noyield" /\ nRt = "serving" /\ lease = "N" /\ PWaiting
                   /\ lease' = "free" /\ nRt' = "down"
                   /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed, deliveries>>

\* #8487: one original arrives on Foreign N. Discord retains it for home P.
Arrive == /\ lease = "N" /\ ~queued /\ ~checkpointed /\ queued' = TRUE
          /\ refused' = FALSE
          /\ UNCHANGED <<lease, pRt, nRt, blocker, pRestarts, nRestarts, checkpointed, deliveries>>
\* A durable home custody commit settles the original. A repeated scan stutters.
Deliver == /\ queued /\ lease = "P" /\ pRt = "serving" /\ queued' = FALSE
           /\ checkpointed' = TRUE /\ deliveries' = deliveries + 1
           /\ UNCHANGED <<lease, pRt, nRt, blocker, pRestarts, nRestarts, refused>>

LocalDeferred == /\ Late /\ Arrive
                 /\ custody' = [custody EXCEPT !.phase = "LocalDeferred"]

CheckAuthority == /\ custody.phase = "LocalDeferred"
                  /\ \E current \in IF lease = "N" THEN Authority ELSE {"Unconfirmed"} :
                       custody' = [custody EXCEPT !.owner = current,
                          !.phase = IF current = "Local" THEN "Locked" ELSE "Checked"]
                  /\ UNCHANGED runtime

FinishDeferred == /\ custody.phase \in {"Locked", "Checked"}
                  /\ LET owner == IF custody.phase = "Locked" /\ lease # "N"
                                  THEN "Unconfirmed" ELSE custody.owner
                         local == custody.phase = "Locked" /\ lease = "N"
                     IN /\ custody' = [phase |-> "Settled", owner |-> owner, enqueued |-> local]
                        /\ queued' = ~local
                        /\ checkpointed' = (local \/ Mode = "lateCheckpoint")
                        /\ refused' = (~local /\ Mode = "lateRefusal")
                        /\ deliveries' = IF local THEN deliveries + 1 ELSE deliveries
                  /\ UNCHANGED <<lease, pRt, nRt, blocker, pRestarts, nRestarts>>

HomeDelivery == /\ custody.phase \in {"Idle", "Settled"} /\ ~checkpointed /\ Deliver

CoreStep == \/ PRestart \/ PBoot \/ PPrepare \/ PRefuse \/ PAcquire \/ ClearBlocker
            \/ NRestart \/ NBoot \/ NStart \/ NYieldEnd \/ NAfterGrace \/ NStandbyTake \/ NKeepaliveYield
            \/ (~Late /\ Arrive) \/ HomeDelivery

Next == /\ \/ CoreStep /\ UNCHANGED custody
           \/ LocalDeferred \/ CheckAuthority \/ FinishDeferred
        /\ sawPreferredHolder' = ((NStart \/ NYieldEnd) /\ lease = "P")

\* PAcquire is strong-fair: the lock is free only between N's unlock and N's own retry.
Spec == Init /\ [][Next]_vars
        /\ WF_runtime(PBoot) /\ WF_runtime(PPrepare) /\ WF_runtime(PRefuse) /\ SF_runtime(PAcquire)
        /\ WF_runtime(ClearBlocker) /\ WF_runtime(NBoot) /\ WF_runtime(NStart) /\ WF_runtime(NYieldEnd)
        /\ WF_runtime(NAfterGrace) /\ WF_runtime(NStandbyTake) /\ WF_runtime(NKeepaliveYield) /\ WF_runtime(HomeDelivery)
        /\ WF_custody(CheckAuthority) /\ WF_custody(FinishDeferred)

\* ---- rules ----
LeaseMatchesRuntime == /\ (lease = "P") <=> (pRt = "serving")
                       /\ (lease = "N") <=> (nRt = "serving")

\* A yield decision made while P holds the lease settles directly as standby.
PreferredHolderSettles == sawPreferredHolder => (nRt = "standby")

\* While the preferred node is online, the lease ends up and stays on it.
LeaseReturnsToPreferred == <>[](lease = "P")
\* Foreign leaves the original unread with zero refusals.
NoForeignRefusal == ~refused
NoForeignEnqueue == custody.enqueued => custody.owner = "Local"
LocalCustodyCommitted == (custody.phase = "Settled" /\ custody.owner = "Local")
                         => (custody.enqueued /\ checkpointed /\ deliveries = 1)
UnreadSourcePreserved == queued => ~checkpointed

\* The original arrives in home custody once handback lets the sweep run.
ForeignAtMostOnce == deliveries <= 1
ForeignQueueDrains == queued ~> (deliveries = 1)
=============================================================================
