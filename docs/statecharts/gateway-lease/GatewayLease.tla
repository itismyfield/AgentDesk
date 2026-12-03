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
VARIABLES lease, pRt, nRt, blocker, queued, pRestarts, nRestarts, sawPreferredHolder, refused, checkpointed, remote
leaseRuntime == <<lease, pRt, nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
runtime == <<leaseRuntime, remote>>
vars == <<runtime, sawPreferredHolder>>

PStates == {"down", "booting", "dead", "waiting", "serving"}
NStates == {"down", "booting", "yielding", "graceExpired", "serving", "standby"}

TypeOK == /\ lease \in {"free", "P", "N"} /\ pRt \in PStates /\ nRt \in NStates
          /\ blocker \in {"none", "busy", "refused"} /\ queued \in BOOLEAN /\ sawPreferredHolder \in BOOLEAN
          /\ refused \in BOOLEAN /\ checkpointed \in BOOLEAN

Init == /\ lease = "P" /\ pRt = "serving" /\ nRt = "standby"
        /\ blocker = "none" /\ queued = FALSE /\ pRestarts = 0 /\ nRestarts = 0 /\ sawPreferredHolder = FALSE
        /\ refused = FALSE /\ checkpointed = FALSE
        /\ remote = [history |-> FALSE, held |-> FALSE, expired |-> FALSE, warned |-> FALSE,
                     visible |-> FALSE, deliveries |-> 0, completedHold |-> FALSE,
                     warnedAfterDelivery |-> FALSE]

\* The backend keeps advertising the same provider after P acquires.
PWaiting == pRt = "waiting"
PAdvertises == PWaiting \/ pRt = "serving"

\* ---- preferred node P ----
\* Restart (deploy, restart skill). It may leave a native record whose boot restore refuses.
PRestart == /\ pRestarts < MaxRestarts /\ pRt # "down"
            /\ pRt' = "down" /\ pRestarts' = pRestarts + 1
            /\ lease' = IF lease = "P" THEN "free" ELSE lease
            /\ blocker' \in IF Refusable THEN {"none", "busy", "refused"} ELSE {"none", "busy"}
            /\ UNCHANGED <<nRt, queued, nRestarts, refused, checkpointed>>
PBoot == /\ pRt = "down" /\ pRt' = "booting"
         /\ UNCHANGED <<lease, nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
\* prepare_native_boot returns true: run_bot reaches run_bot_acquire_gateway_lease.
PPrepare == /\ pRt = "booting" /\ blocker = "none" /\ pRt' = "waiting"
            /\ UNCHANGED <<lease, nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
\* prepare_native_boot returns false: run_bot returns with no lease line and no waiter.
\* In "retry" only a refusal gets here; a busy hold stays "booting" and is retried.
PRefuse == /\ pRt = "booting"
           /\ IF Mode = "abandon" THEN blocker # "none" ELSE blocker = "refused"
           /\ pRt' = "dead"
           /\ UNCHANGED <<lease, nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
\* preferred-poll: try the lock every 5s while advertising the waiter.
PAcquire == /\ PWaiting /\ lease = "free" /\ lease' = "P" /\ pRt' = "serving"
            /\ UNCHANGED <<nRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>

\* The history lock holder finishes; a refusal never clears inside the process.
ClearBlocker == /\ blocker = "busy" /\ blocker' = "none"
                /\ UNCHANGED <<lease, pRt, nRt, queued, pRestarts, nRestarts, refused, checkpointed>>

\* ---- non-preferred node N ----
NRestart == /\ nRestarts < MaxRestarts /\ nRt # "down"
            /\ nRt' = "down" /\ nRestarts' = nRestarts + 1
            /\ lease' = IF lease = "N" THEN "free" ELSE lease
            /\ UNCHANGED <<pRt, blocker, queued, pRestarts, refused, checkpointed>>
NBoot == /\ nRt = "down" /\ nRt' = "booting"
         /\ UNCHANGED <<lease, pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
\* The normal advisory-lock attempt decides between serving and standby.
NTryLock == IF lease = "free" THEN nRt' = "serving" /\ lease' = "N"
            ELSE nRt' = "standby" /\ UNCHANGED lease
\* #8520: N checks the holder at boot and on each yield poll, including the deadline.
NStart == /\ nRt = "booting"
          /\ IF PAdvertises /\ lease # "P" THEN nRt' = "yielding" /\ UNCHANGED lease
             ELSE NTryLock
          /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
\* While P is still waiting, earlier polls stutter. graceExpired represents the timeout WARN.
NYieldEnd == /\ nRt = "yielding"
             /\ IF PAdvertises /\ lease # "P" THEN nRt' = "graceExpired" /\ UNCHANGED lease
                ELSE NTryLock
             /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
NAfterGrace == /\ nRt = "graceExpired" /\ NTryLock
               /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
\* spawn_standby_gateway_retry: a standby takes a freed lock.
NStandbyTake == /\ nRt = "standby" /\ lease = "free" /\ nRt' = "serving" /\ lease' = "N"
                /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>
\* Keepalive yield (gateway_lease.rs:787-819): unlock, self-fence, launchd brings N back.
NKeepaliveYield == /\ Mode # "noyield" /\ nRt = "serving" /\ lease = "N" /\ PWaiting
                   /\ lease' = "free" /\ nRt' = "down"
                   /\ UNCHANGED <<pRt, blocker, queued, pRestarts, nRestarts, refused, checkpointed>>

\* ---- an O-channel input ----
\* queued models an unread Discord source available to the home sweep.
Arrive == /\ ~queued /\ queued' = TRUE
          /\ refused' = FALSE /\ checkpointed' = FALSE
          /\ UNCHANGED <<lease, pRt, nRt, blocker, pRestarts, nRestarts>>
\* The home settles the source after recovery under the existing custody and ID guards.
Deliver == /\ queued /\ lease = "P" /\ pRt = "serving" /\ queued' = FALSE
           /\ checkpointed' = TRUE
           /\ UNCHANGED <<lease, pRt, nRt, blocker, pRestarts, nRestarts, refused>>

LeaseNext == /\ \/ PRestart \/ PBoot \/ PPrepare \/ PRefuse \/ PAcquire \/ ClearBlocker
                \/ NRestart \/ NBoot \/ NStart \/ NYieldEnd \/ NAfterGrace \/ NStandbyTake \/ NKeepaliveYield
                \/ Arrive \/ Deliver
             /\ sawPreferredHolder' = ((NStart \/ NYieldEnd) /\ lease = "P")
             /\ UNCHANGED remote

\* #8487: P can have the gateway while the PG execution owner is N.
\* One source, with a deadline that survives either node's restart.
Disabled == FALSE
Enabled == TRUE
ModelRemote == Disabled
DeadlineNotice == Disabled
DiscoverRemoteHistory == Disabled
ReadHomeCompletion == Disabled
RemoteArrive == /\ ModelRemote /\ lease = "P" /\ ~remote.held /\ ~remote.history
                /\ remote' = [remote EXCEPT !.held = TRUE]
\* No gateway receives the event. Discord still retains the original source.
RemoteHistoryArrive == /\ ModelRemote /\ lease = "free" /\ ~remote.held /\ ~remote.history
                       /\ remote' = [remote EXCEPT !.history = TRUE]
\* The execution owner receives an original while it holds the gateway.
RemoteHomeArrive == /\ ModelRemote /\ lease = "N" /\ ~remote.held /\ ~remote.history
                    /\ remote' = [remote EXCEPT !.history = TRUE]
RemoteDiscover == /\ DiscoverRemoteHistory /\ lease = "P" /\ remote.history
                  /\ ~remote.held
                  /\ remote' = [remote EXCEPT !.held = TRUE]
RemoteExpire == /\ remote.held /\ ~remote.expired
                /\ remote' = [remote EXCEPT !.expired = TRUE]
RemoteDeliver == /\ (remote.held \/ remote.history) /\ lease = "N" /\ remote.deliveries = 0
                 /\ remote' = [remote EXCEPT !.deliveries = @ + 1, !.completedHold = remote.held]
RemoteSettled == remote.completedHold \/ (ReadHomeCompletion /\ remote.deliveries = 1)
RemoteWarn == /\ DeadlineNotice /\ lease # "free" /\ remote.expired
              /\ ~RemoteSettled /\ ~remote.warned
              /\ remote' = [remote EXCEPT !.warned = TRUE, !.visible = TRUE,
                                          !.warnedAfterDelivery = remote.deliveries = 1]
RemoteClear == /\ lease # "free" /\ remote.visible /\ RemoteSettled
               /\ remote' = [remote EXCEPT !.visible = FALSE]
RemoteNext == /\ \/ RemoteArrive \/ RemoteHistoryArrive \/ RemoteHomeArrive \/ RemoteDiscover
                 \/ RemoteExpire \/ RemoteDeliver \/ RemoteWarn \/ RemoteClear
              /\ UNCHANGED <<leaseRuntime, sawPreferredHolder>>

Next == LeaseNext \/ RemoteNext

\* PAcquire is strong-fair: the lock is free only between N's unlock and N's own retry.
Spec == Init /\ [][Next]_vars
        /\ WF_leaseRuntime(PBoot) /\ WF_leaseRuntime(PPrepare) /\ WF_leaseRuntime(PRefuse) /\ SF_leaseRuntime(PAcquire)
        /\ WF_leaseRuntime(ClearBlocker) /\ WF_leaseRuntime(NBoot) /\ WF_leaseRuntime(NStart) /\ WF_leaseRuntime(NYieldEnd)
        /\ WF_leaseRuntime(NAfterGrace) /\ WF_leaseRuntime(NStandbyTake) /\ WF_leaseRuntime(NKeepaliveYield) /\ WF_leaseRuntime(Deliver)
        /\ WF_remote(RemoteDiscover) /\ WF_remote(RemoteExpire) /\ SF_remote(RemoteDeliver)
        /\ WF_remote(RemoteWarn) /\ WF_remote(RemoteClear)

\* ---- rules ----
LeaseMatchesRuntime == /\ (lease = "P") <=> (pRt = "serving")
                       /\ (lease = "N") <=> (nRt = "serving")

\* A yield decision made while P holds the lease settles directly as standby.
PreferredHolderSettles == sawPreferredHolder => (nRt = "standby")

\* While the preferred node is online, the lease ends up and stays on it.
LeaseReturnsToPreferred == <>[](lease = "P")
\* While the source waits, neither a user refusal nor a checkpoint settles it.
UnreadSourcePreserved == queued => (~refused /\ ~checkpointed)

\* An input queued on the Foreign holder does not stay queued forever.
ForeignQueueDrains == [](queued => <>~queued)
RemoteHoldResolves == [](remote.held => <>(remote.deliveries = 1 \/ remote.warned))
RemoteHistoryResolves == [](remote.history => <>(remote.deliveries = 1 \/ remote.warned))
RemoteNoticeClears == [](remote.deliveries = 1 => <>~remote.visible)
RemoteAtMostOnce == remote.deliveries <= 1
RemoteNoticeAfterDeadline == remote.warned => remote.expired
RemoteWarningRequiresUnread == ~remote.warnedAfterDelivery
=============================================================================
