# Project lane pre-enable gate (#7438, T25/T28/T29)

Code coordinates below refer to this revision of the registered lane on `dots/i7438-pre-enable-gate-lanes`, after merging main `539adbeea2fa70132c17114d068b9941ca182db1`. [Chart](project-lane.chart.mmd) and [model](ProjectLane.tla). Contract: factory r10 §5.7.

The lane has one run ID, two possible accounts, one pinned node, and one durable session once a process starts. At most three launches are explored; quota is not a quality failure, and an account or host-space shortage before launch is distinct from a running session waiting for a new account. The diagram is the phase projection of the model. Repeated polling, account reset while deferred, cancel recording while already unknown, wait and terminal stutters are omitted from the diagram; the model retains these transitions.

| Transition | Code entry point and witness |
| --- | --- |
| Reserve/Acquire | `src/domain/pipeline/plan.rs:331–404` chooses and reserves a candidate. `src/db/projects/runs.rs:763–861` locks the resource and pins the node; `free` at 748–761 counts held resources. `src/services/project_engine/planner.rs:112–127` excludes already-deferred, released seats from planned occupancy. |
| Registered host snapshot / Preflight | `scripts/lane_run.sh:2` enters `lane_session.py:395–417`. `scripts/lane_host_adapter.py:58–72,509–539` checks the physical operating system, registered machine, launcher and provider. `snapshot` at 75–123 rejects observation ages outside 0–300 seconds and permits only normalized account metadata and counts. `resume_snapshot` at 179–209 checks the previous store and native record; `lane_session.py:226–274` locks it before selecting/resuming. Snapshot or preflight ambiguity returns no observation (`lane_session.py:168–180,413–417`), not permission to start elsewhere. |
| Launch/RepeatPoll | `src/services/project_engine/tool.rs:125–150` serializes dispatch. `scripts/lane_session.py:255–303` records the durable session before detached spawn and passes both lock FDs; `run_once` at 359–371 checks the request and execution locks before launch. `lane_host_adapter.py:431–458,470–496` rejects existing or conflicting native bindings and passes explicit model/effort/account and resume identity to the registered foreground launcher. |
| LostContact/RecoverContact | `tool.rs:339–361` sends missing/failed lane replies to unknown settlement; `src/services/project_engine/lane.rs:96–127,202–246` checks open run, node/token, immutable run/host/provider/session, and monotonic turn before accepting a handle. `src/services/project_engine/triage.rs:40–47` marks node loss unknown. `runs.rs:447–465,809–822` restricts taking/polling to the pinned node. `lane_session.py:212–224,305–321` rejects inconsistent local state and rechecks uncertain exits; `lane_host_adapter.py:382–409` accepts an inspection only with matching native identity, completion receipt, settings and supported output contract. |
| NoAccount before start | `lane.rs:28–47` supplies provider-specific running counts and blocked accounts. `scripts/lane_accounts.py:61–139` applies eligibility, usage caps, order and counts, and `lane_session.py:240–268` returns pending/started=false for definite unavailability. `src/domain/pipeline/settle.rs:115–133` closes an unstarted, non-cancelling lane as NotStarted; `plan.rs:351–369` excludes that candidate until retry. |
| QuotaExit/NoAccount after start/QuotaReset | `lane_host_adapter.py:412–429,482–505` emits quota status only after a failed native attempt whose own appended transcript ends in an explicit account limit (`scripts/lane_quota.py:78–155`). `lane_session.py:375–381` records one block per turn; 240–253 filters expired blocks and 255–303 retains logical session. `lane.rs:129–135,247–277` preserves started time and the longest expiry; `settle.rs:121–129` releases resource without closing a started run. `runs.rs:826–857` reacquires the same run. |
| ProcessExit/Orphan/ValidReport/InvalidReport/Ask | `lane_session.py:154–165,339–392` records exit, checks result and turn or reports orphan/invalid. `lane.rs:48–52,121–124,140–148,158–191` sends an ask ID, waits for matching acknowledgement, forwards late feedback, and asks once after invalid validation; second invalid settles as execution error. `lane_session.py:199–206,275–277,384–387` acknowledges a recorded ask and does not launch it twice. `src/domain/pipeline/board.rs:246–255` releases resource on terminal settlement. |
| Cancel/StopExit | `src/services/project_engine/mod.rs:91–97` records cancel request. `runs.rs:80–89,826–846` allows a cancelling pinned lane to be polled without a fresh resource seat. `lane_session.py:133–151,323–337,359–366` records cancellation, signals only a group shown to hold the lock, and waits for lock availability; holding the lock proves the exit, whatever its code. `lane.rs:107–111,192–194` calls again at once when the request arrived during a call. `lane.rs:149–161` accepts explicit cancelled or confirmed stopped/error exits, not an ordinary result in lieu of cancellation proof. |

## Checked model results

TLC 1.7.4 (TLC2 2.19), one worker, isolated metadata directories under `/tmp`. Normal config: **587 generated states, 217 distinct, 0 remaining; depth 14; exit 0**. All ten invariants and deadlock check pass. Negative configs check exactly the corresponding invariant:

| Config | Expected invariant break | Shortest counterexample | Generated / distinct | Exit |
| --- | --- | --- | --- | --- |
| Duplicate | OneLiveProcess | Reserved → Acquire → Launch → RepeatPoll spawns a second live process | 11 / 8 | 12 |
| UnknownRelaunch | UnknownKeepsOwner | Reserved → Acquire → Launch → LostContact → RecoverContact starts a second process on another node | 24 / 18 | 12 |
| QuotaFailure | QuotaDoesNotCountFailure | Reserved → Acquire → Launch → QuotaExit incorrectly records a failure | 13 / 9 | 12 |
| EarlyCancel | CancelNeedsProof | Reserved → Acquire → Launch → Cancel settles while process is still alive | 16 / 12 | 12 |

The mapped code guards block these four hypothetical mutants: existing lock returns pending rather than launching; pinned node and durable ownership reject unknown relocation; quota exit updates blocked accounts and resumes/defer rather than entering the execution-error path; cancellation waits for the run lock. These are transition-model counterexamples, not claims that the working code reproduces the mutants. Before enabling a real registration, test the corresponding real Mac and WSL paths with the adapter and existing regression suite. No runtime/production I/O or Rust tests were run for this model.

## Reproduction and scope

Copy only `ProjectLane.tla` and `ProjectLane*.cfg` into a fresh temporary folder. From that folder:

```sh
for cfg in ProjectLane*.cfg; do
    java -XX:+UseSerialGC -XX:ActiveProcessorCount=1 -cp "$TLA2TOOLS" tlc2.TLC \
        -workers 1 -metadir "./meta-${cfg%.cfg}" -config "$cfg" ProjectLane.tla
done
```

The normal config must exit 0 and each expected mutant must exit 12 naming its designated invariant. `expected/project-lane/ProjectLane.tsv` registers these outcomes for CI. The repository checker was also run with `--root` set to a temporary tree containing only these five configs, their shared model, and their expected TSV: **PASS 5/5, 0 incomplete, 6.0s, STEP_RC=0**.

This finite safety model deliberately does not prove liveness when quota or host access never returns. Lost contact is modeled for an already-known live turn; startup ambiguity, dead host/process details, stale transport responses, concurrent separate runs competing for DB resource locks, account-selection ordering and quota freshness, cancellation process-group mechanics, artifact/commit validation, and actual launcher model/effort semantics require fixture or host tests. No account access, credentials, actual quota values or provider execution is modeled.

## Stop confirmed at the dispatch boundary (#7438)

| Event entering the model | Code boundary | Result |
|---|---|---|
| Finish or immediate stop through the projects API | `src/db/projects/control.rs:15-46`, `src/domain/pipeline/settle.rs:307-328` | The exclusive project lock increments the control epoch. An unstarted reservation is not an assignment that may begin later. Finish retains an already operating stage; immediate additionally requests cancellation. |
| Poll, wake, retry or restart selects a registered tool | `src/db/projects/runs.rs:80-89,453-471,770-869`, `src/services/project_engine/tool.rs:88-127,204-310` | The runner checks the epoch, commits its intent and starts the process under one hold of the project and item locks, so a stop is ordered before the intent or after the start. An intent left without a start time or handle means the server was lost around the start; while stopping, that run settles as a question for a person, and resuming asks it before any new run. The same boundary respects the global stop. A claimed command with no dispatched input cannot start after a confirmed stop. Both modes can observe an already identified external action through the original run and handle. A log file is not evidence of dispatch. |
| Finish reaches a registered lane | `src/services/project_engine/lane.rs:48-53,96-205`, `scripts/lane_session.py:321-323,435-468` | The lane is polled in `finish` mode. A live turn is observed to its end and its result is kept. Any path that would open a turn (first start, quota resume, ask, deferred resume) reports cancelled instead, and an invalid result ends as an execution error without another ask. |
| Thread admission or final stop | `src/services/project_engine/agent.rs:79-93,177-223`, `src/db/projects/mod.rs:216-224`, `src/db/projects/runs.rs:640-663` | A thread checks its current run and epoch at admission. Final stop requires no open work and no still-live work session belonging to that agent and thread; an unrelated management session is not closed. |

`FinishAssigned` records the number of starts when finish is accepted. `FinishStartsNothing` requires it not to grow. The unrestricted-launch control violates this rule on Reserved → Ready → finish → Launch. `FinishSettled` closes a finishing lane that has no live turn, and `InvalidReport` opens no ask while finishing. For this single model, the normal config visited 468 distinct states and exited 0; the five controls each exited 12 on its named invariant. This is a model result, not a live server or Rust test result.
