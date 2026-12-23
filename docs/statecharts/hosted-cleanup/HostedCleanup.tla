------------------------- MODULE HostedCleanup -------------------------
CONSTANT Boundary, Recheck
VARIABLES phase, route, row, snapshot, held, changed, restarted, failed,
          staged, deleted, earlierExists, earlierAtStart, lastOutcome
vars == <<phase, route, row, snapshot, held, changed, restarted, failed,
          staged, deleted, earlierExists, earlierAtStart, lastOutcome>>

Records == {"legacy", "retired", "bound", "unknown", "foreign", "lookup-failed",
            "unreadable", "missing"}
EligibleThread(r) == r.thread /\ r.status = "idle" /\ ~r.dispatch
                     /\ ~r.children /\ ~r.openChild /\ r.stale
HostProven(r) == r.record = "retired"
Eligible(r) == /\ HostProven(r)
               /\ CASE route = "bulk" -> r.status = "disconnected"
                    [] route = "gc" -> EligibleThread(r)
                    [] OTHER -> TRUE
Exact(r, s) == r.generation = s.generation /\ r.record = s.record
                 /\ (route = "explicit" => r.alias = s.alias)
Base(r) == /\ Boundary \in {"DB", "service"} /\ phase = "start"
           /\ row \in [generation : {0}, record : Records, status : {r}, alias : {0},
                       dispatch : {FALSE}, children : {FALSE}, openChild : {FALSE},
                       stale : {TRUE}, thread : {TRUE}, owner : {"local", "foreign", "unreadable"}]
           /\ snapshot = row /\ held \in BOOLEAN
           /\ changed = FALSE /\ restarted = FALSE /\ failed = FALSE
           /\ staged = FALSE /\ deleted = FALSE /\ earlierExists = TRUE
           /\ earlierAtStart = TRUE /\ lastOutcome = "none"
Init == route \in {"bulk", "explicit"} /\ Base("disconnected")
GCInit == route = "gc" /\ Base("idle")

ReadCandidate == /\ phase = "start"
                 /\ snapshot' = row /\ earlierAtStart' = earlierExists
                 /\ phase' = IF Eligible(row)
                              THEN IF route = "gc" THEN "host-ok"
                                   ELSE IF held THEN "waiting"
                                   ELSE IF route = "explicit" THEN "postwait" ELSE "ready"
                              ELSE "done"
                 /\ UNCHANGED <<route, row, held, changed, restarted, failed,
                                staged, deleted, earlierExists, lastOutcome>>
GCObserveOccupancy == /\ phase = "host-ok"
                      /\ phase' \in IF EligibleThread(row) THEN {"occupancy-ok", "done"} ELSE {"done"}
                      /\ UNCHANGED <<route, row, snapshot, held, changed, restarted, failed,
                                     staged, deleted, earlierExists, earlierAtStart, lastOutcome>>
GCObserveOwner == /\ phase = "occupancy-ok"
                  /\ phase' = IF row.owner = "local" THEN "ready" ELSE "done"
                  /\ UNCHANGED <<route, row, snapshot, held, changed, restarted, failed,
                                 staged, deleted, earlierExists, earlierAtStart, lastOutcome>>
ReleasePriorLock == /\ phase = "waiting" /\ held
                    /\ held' = FALSE
                    /\ phase' = IF route = "explicit" THEN "postwait" ELSE "ready"
                    /\ UNCHANGED <<route, row, snapshot, changed, restarted, failed,
                                   staged, deleted, earlierExists, earlierAtStart, lastOutcome>>
ObserveAfterWait == /\ phase = "postwait"
                    /\ phase' = IF Exact(row, snapshot) /\ HostProven(row) THEN "ready" ELSE "done"
                    /\ UNCHANGED <<route, row, snapshot, held, changed, restarted, failed,
                                   staged, deleted, earlierExists, earlierAtStart, lastOutcome>>

Changed == /\ phase \in {"waiting", "postwait", "host-ok", "occupancy-ok", "ready"} /\ ~changed
           /\ row' \in {[row EXCEPT !.status = "active"],
                        [row EXCEPT !.generation = 1, !.record = "bound"],
                        [row EXCEPT !.alias = 1],
                        [row EXCEPT !.dispatch = TRUE],
                        [row EXCEPT !.children = TRUE],
                        [row EXCEPT !.openChild = TRUE],
                        [row EXCEPT !.stale = FALSE],
                        [row EXCEPT !.owner = "foreign"]}
           /\ changed' = TRUE
           /\ UNCHANGED <<phase, route, snapshot, held, restarted, failed,
                          staged, deleted, earlierExists, earlierAtStart, lastOutcome>>

Apply == /\ phase = "ready" /\ (route = "gc" \/ ~held)
         /\ staged' = IF Recheck THEN Exact(row, snapshot) /\ Eligible(row) ELSE Eligible(snapshot)
         /\ phase' = "applied"
         /\ UNCHANGED <<route, row, snapshot, held, changed, restarted, failed,
                        deleted, earlierExists, earlierAtStart, lastOutcome>>
Commit == /\ phase = "applied"
          /\ deleted' = staged /\ earlierExists' = FALSE
          /\ lastOutcome' = "commit" /\ phase' = "done"
          /\ UNCHANGED <<route, row, snapshot, held, changed, restarted, failed, staged, earlierAtStart>>
Rollback == /\ phase = "applied" /\ ~failed
            /\ failed' = TRUE /\ staged' = FALSE
            /\ lastOutcome' = "rollback" /\ phase' = "done"
            /\ UNCHANGED <<route, row, snapshot, held, changed, restarted,
                           deleted, earlierExists, earlierAtStart>>
Restart == /\ phase \in {"waiting", "postwait", "host-ok", "occupancy-ok", "ready", "applied"} /\ ~restarted
           /\ restarted' = TRUE /\ staged' = FALSE /\ phase' = "start"
           /\ UNCHANGED <<route, row, snapshot, held, changed, failed,
                          deleted, earlierExists, earlierAtStart, lastOutcome>>
Retry == /\ route # "gc" /\ phase = "done" /\ ~deleted /\ row.generation = 0 /\ Eligible(row)
         /\ phase' = "start"
         /\ UNCHANGED <<route, row, snapshot, held, changed, restarted, failed,
                        staged, deleted, earlierExists, earlierAtStart, lastOutcome>>
Done == phase = "done" /\ UNCHANGED vars
Next == ReadCandidate \/ GCObserveOccupancy \/ GCObserveOwner \/ ReleasePriorLock \/ ObserveAfterWait
        \/ Changed \/ Apply \/ Commit \/ Rollback \/ Restart \/ Retry \/ Done
Fairness == WF_vars(ReadCandidate) /\ WF_vars(ReleasePriorLock) /\ WF_vars(ObserveAfterWait)
            /\ WF_vars(Apply) /\ WF_vars(Commit) /\ WF_vars(Retry)
Spec == Init /\ [][Next]_vars /\ Fairness
GCSpec == GCInit /\ [][Next]_vars

OnlyProvenRetiredDeleted == deleted => HostProven(snapshot)
ChangedRowRechecked == deleted => row.generation = snapshot.generation
ExplicitAliasRechecked == deleted /\ route = "explicit" => row.alias = snapshot.alias
BulkDisconnectedRechecked == deleted /\ route = "bulk" => row.status = "disconnected"
RollbackKeepsEarlier == lastOutcome = "rollback" => earlierExists = earlierAtStart
AllAliasesRechecked == deleted => row.alias = snapshot.alias
ExplicitActivePreserved == deleted /\ route = "explicit" => row.status # "active"
StableTarget == row.generation = 0 /\ Eligible(row)
EligibleEventuallyDeleted == (<>[]StableTarget) => <>deleted
GCConditionalRefusalsKept == deleted => Exact(row, snapshot) /\ EligibleThread(row) /\ HostProven(row)
GCCurrentOwnerLocal == deleted => row.owner = "local"
GCAliasesRechecked == deleted => row.alias = snapshot.alias
=============================================================================
