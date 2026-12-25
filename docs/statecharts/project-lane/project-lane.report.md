# Project lane pre-enable gate (#7438, T25/T28/T29)

Code coordinates below refer to this revision of the registered lane on `dots/i7438-pre-enable-gate-lanes`, after merging main `539adbeea2fa70132c17114d068b9941ca182db1`. [Chart](project-lane.chart.mmd) and [model](ProjectLane.tla). Contract: factory r10 §5.7.

The lane has one run ID, two possible accounts, one pinned node, and one durable session once a process starts. At most three launches are explored; quota is not a quality failure. A lane with no eligible account gives the work to another candidate even after its session started; a host-space shortage after start keeps the session waiting. The diagram is the phase projection of the model. Repeated polling, account reset while deferred, cancel recording while already unknown, wait and terminal stutters are omitted from the diagram; the model retains these transitions.

| Transition | Code entry point and witness |
| --- | --- |
| Reserve/Acquire | `src/domain/pipeline/plan.rs:331–404` chooses and reserves a candidate. `src/db/projects/runs.rs` `consume` locks the resource and pins the node; `free` counts held resources. `src/services/project_engine/planner.rs` `Room::load` excludes already-deferred, released seats from planned occupancy. |
| Registered host snapshot / Preflight | `scripts/lane_run.sh:2` enters `lane_session.py:395–417`. `scripts/lane_host_adapter.py:58–72,509–539` checks the physical operating system, registered machine, launcher and provider. `snapshot` at 75–123 rejects observation ages outside 0–300 seconds and permits only normalized account metadata and counts. `resume_snapshot` at 179–209 checks the previous store and native record; `lane_session.py:226–274` locks it before selecting/resuming. Snapshot or preflight ambiguity returns no observation (`lane_session.py:168–180,413–417`), not permission to start elsewhere. |
| Launch/RepeatPoll | `src/services/project_engine/tool.rs` `call` serializes dispatch on the run's log lock. `scripts/lane_session.py:255–303` records the durable session before detached spawn and passes both lock FDs; `run_once` at 359–371 checks the request and execution locks before launch. `lane_host_adapter.py:431–458,470–496` rejects existing or conflicting native bindings and passes explicit model/effort/account and resume identity to the registered foreground launcher. |
| LostContact/RecoverContact | `tool.rs` `settle` sends missing/failed lane replies to unknown settlement; `src/services/project_engine/lane.rs:96–127,202–246` checks open run, node/token, immutable run/host/provider/session, and monotonic turn before accepting a handle. `src/services/project_engine/triage.rs:40–47` marks node loss unknown. `runs.rs` `callable` and `consume` restrict taking/polling to the pinned node. `lane_session.py:212–224,305–321` rejects inconsistent local state and rechecks uncertain exits; `lane_host_adapter.py:382–409` accepts an inspection only with matching native identity, completion receipt, settings and supported output contract. |
| NoAccount/NoSeat | `lane.rs` `input` supplies provider-specific running counts and blocked accounts. `lane_accounts.py` `pick` applies eligibility, usage caps, order and counts. `lane_session.py` `select` tells a missing account (`limited: true`) from missing host space. `settle.rs` `defer` closes a non-cancelling lane as NotStarted when it never started or is limited; otherwise it releases the resource and keeps the started run. `plan.rs` `candidate` skips that candidate until its retry time and reports `provider_limited` or `lane_full`. `planner.rs` `Room::load` refuses a single-account provider at its limit before launch. |
| QuotaExit/QuotaReset | `lane_host_adapter.py` `quota_verified` and `run` emit quota status only after a failed native attempt whose own appended transcript ends in an explicit account limit (`lane_quota.py` `exhausted`). `lane_session.py` `run_once` records one block per turn, `select` filters expired blocks and `launch` retains the logical session. `lane.rs` `keep_handle` preserves the longest expiry, and `input` offers the session of a limited run to the same candidate again. |
| ProcessExit/Orphan/ValidReport/InvalidReport/Ask | `lane_session.py:154–165,339–392` records exit and checks result and turn. `lane_host_adapter.py` `attend` stops a process that lingers 60 seconds after a complete submission. A vanished session without an exit record is reported as invalid and asked once when its native record can be resumed; otherwise it is reported as an orphan. `lane.rs:48–52,121–124,140–148,158–191` sends an ask ID, waits for matching acknowledgement, forwards late feedback, and asks once after invalid validation; second invalid settles as execution error. `lane_session.py:199–206,275–277,384–387` acknowledges a recorded ask and does not launch it twice. `src/domain/pipeline/board.rs:246–255` releases resource on terminal settlement. |
| ChangeTarget/RefuseChanged | `lane_host_adapter.py` `run` records the HEAD and file contents of a review tree before its first launch. `target_changed` compares them before every later launch, after every exit and in `inspect`, before any quota or result is read. `refuse` marks the native session so `resume_snapshot` never offers it again, and `lane_session.py` `run_once` reports an execution error without a result. The next review starts on a fresh tree. Implementation and design lanes record no tree. |
| Cancel/StopExit | `src/services/project_engine/mod.rs:91–97` records cancel request. `runs.rs` `due!` and `consume` allow a cancelling pinned lane to be polled without a fresh resource seat. `lane_session.py:133–151,323–337,359–366` records cancellation, signals only a group shown to hold the lock, and waits for lock availability; holding the lock proves the exit, whatever its code. `lane.rs:107–111,192–194` calls again at once when the request arrived during a call. `lane.rs:149–161` accepts explicit cancelled or confirmed stopped/error exits, not an ordinary result in lieu of cancellation proof. |

## Checked model results

TLC 1.7.4 (TLC2 2.19), one worker, isolated metadata directories under `/tmp`. Normal config: **5900 generated states, 2112 distinct, 0 remaining; depth 17; exit 0**. All twelve invariants and deadlock check pass. Negative configs check exactly the corresponding invariant:

| Config | Expected invariant break | Shortest counterexample | Generated / distinct | Exit |
| --- | --- | --- | --- | --- |
| Duplicate | OneLiveProcess | Reserved → Acquire → Launch → RepeatPoll spawns a second live process | 31 / 24 | 12 |
| UnknownRelaunch | UnknownKeepsOwner | Reserved → Acquire → Launch → LostContact → RecoverContact starts a second process on another node | 91 / 68 | 12 |
| QuotaFailure | QuotaDoesNotCountFailure | Reserved → Acquire → Launch → QuotaExit incorrectly records a failure | 33 / 25 | 12 |
| EarlyCancel | CancelNeedsProof | Reserved → Acquire → Launch → Cancel settles while process is still alive | 38 / 30 | 12 |
| AcceptChanged | PassedReviewSawOneTarget | Reserved → Acquire → Launch → ChangeTarget → ProcessExit → ValidReport passes a review of a changed target | 429 / 248 | 12 |
| LateStart | FinishStartsNothing | Reserved → Acquire → FinishAssigned → Launch starts a turn after finish was accepted | 54 / 40 | 12 |

The mapped code guards block these six hypothetical mutants: existing lock returns pending rather than launching; pinned node and durable ownership reject unknown relocation; quota exit updates blocked accounts and resumes/defer rather than entering the execution-error path; cancellation waits for the run lock; a finishing lane reports cancelled instead of launching. These are transition-model counterexamples, not claims that the working code reproduces the mutants. Before enabling a real registration, test the corresponding real Mac and WSL paths with the adapter and existing regression suite. No runtime/production I/O or Rust tests were run for this model.

## Reproduction and scope

Copy only `ProjectLane.tla` and `ProjectLane*.cfg` into a fresh temporary folder. From that folder:

```sh
for cfg in ProjectLane*.cfg; do
    java -XX:+UseSerialGC -XX:ActiveProcessorCount=1 -cp "$TLA2TOOLS" tlc2.TLC \
        -workers 1 -metadir "./meta-${cfg%.cfg}" -config "$cfg" ProjectLane.tla
done
```

The normal config must exit 0 and each expected mutant must exit 12 naming its designated invariant. `expected/project-lane/ProjectLane.tsv` registers these outcomes for CI. The repository checker was also run with `--root` set to a temporary tree containing only these nine configs, their shared model, and their expected TSV: **PASS 9/9, 0 incomplete, STEP_RC=0**.

This finite safety model deliberately does not prove liveness when quota or host access never returns. Lost contact is modeled for an already-known live turn; startup ambiguity, dead host/process details, stale transport responses, concurrent separate runs competing for DB resource locks, account-selection ordering and quota freshness, cancellation process-group mechanics, artifact/commit validation, and actual launcher model/effort semantics require fixture or host tests. No account access, credentials, actual quota values or provider execution is modeled.

## Stop confirmed at the dispatch boundary (#7438)

| Event entering the model | Code boundary | Result |
|---|---|---|
| Finish or immediate stop through the projects API | `src/db/projects/control.rs:18-49`, `src/domain/pipeline/settle.rs:335-356` | The exclusive project lock increments the control epoch. An unstarted reservation is not an assignment that may begin later. Finish retains an already operating stage; immediate additionally requests cancellation. |
| Poll, wake, retry or restart selects a registered tool | `src/db/projects/runs.rs` `due!`, `callable` and `consume`, `src/services/project_engine/tool.rs` `round`, `rests` and `launch` | The runner checks the epoch, commits its intent and starts the process under one hold of the project and item locks, so a stop is ordered before the intent or after the start. An intent left without a start time or handle means the server was lost around the start; while stopping, that run settles as a question for a person, and resuming asks it before any new run. A tool that answers pending or exception with `started: false` withdraws its intent, so its next call passes the build pause and landing rules like a first one. The same boundary respects the global stop. A claimed command with no dispatched input cannot start after a confirmed stop. Both modes can observe an already identified external action through the original run and handle. A log file is not evidence of dispatch. |
| Finish reaches a registered lane | `src/services/project_engine/lane.rs` `input` and `settle`, `scripts/lane_session.py` `launch` and `run_once` | The lane is polled in `finish` mode. A live turn is observed to its end and its result is kept. Any path that would open a turn (first start, quota resume, ask, deferred resume) reports cancelled instead, and an invalid result or a vanished session ends as an execution error without another ask. |
| Thread admission or final stop | `src/services/project_engine/agent.rs:79-93,177-223`, `src/db/projects/mod.rs:216-224`, `src/db/projects/runs.rs` `close_down` | A thread checks its current run and epoch at admission. Final stop requires no open work and no still-live work session belonging to that agent and thread; an unrelated management session is not closed. |

`FinishAssigned` records the number of starts when finish is accepted. `FinishStartsNothing` requires it not to grow. The unrestricted-launch control violates this rule on Reserved → Ready → finish → Launch. `FinishSettled` closes a finishing lane that has no live turn, and neither `InvalidReport` nor `Orphan` opens an ask while finishing. For this single model, the normal config visited 2112 distinct states and exited 0; the six controls each exited 12 on its named invariant. This is a model result, not a live server or Rust test result.

### CI retry and verification contract

The registered `ci_status` tool reports failed test identities in `failures[].tests`. To enable a retry without returning to implementation, its `measures.ci_failure_evidence.complete` must be true only if those identities enumerate every test failure in the required CI checks; missing checks or other failed gates are not eligible. The server scopes evidence to the repository from the item and reads settled `ci_status` failures of other server-owned items in that repository, whether or not those items were themselves eligible for a retry. If the CI tool has verified main-branch failures, it can also provide `measures.ci_failure_evidence.observations` rows with `source: main`, `repo`, exact `test`, string `run_id`, and RFC3339 `failed_at`. Every submission path, including a coordinator report, discards supplied item observations in favor of the server's stored rows. The common route requires each failed test to have an observation in the inclusive last 24 hours and permits at most one retry on the same CI input digest. Missing or malformed evidence, uncovered tests and a repeated failed CI retry take the implementation route. If the history query fails, the submission fails and the run stays unsettled. The retry is not a pass and does not change the merge/deploy gates.

The stage definition selects headless lane candidates for post-deploy verification. It passes the merge commit and rollout receipt to the existing lane reader. Deployment must have settled successfully before the verification starts; the lane must check the receipt before claiming acceptance. Neither real CI nor rollout observation is synthesized by the engine. The registered `ci_status.sh` and `deploy_release.sh` implementations are external to this repository, so their real evidence production must be verified separately before claiming live coverage.

## Planner admission (#7438)

The separate `GateInit`/`GateNext` configuration uses the same module without altering the lane lifecycle. A blocked item can register a typed hold only when it has no open execution. Time, prerequisite release, accepted deployment-tool settlement, or a specific selected decision can supply release proof. An invalid condition is rejected. A hold without a condition is not stored: the item gets an open decision run instead, which keeps its next stage from starting until a person answers. A reason recorded before conditions existed has no condition and does not gate work. The reserve transition checks both the hold and a same-repository file claim before committing a new maker run. Review, decision and existing cancellation paths keep their own gates. An unknown scope is conservatively incompatible with a known scope; two unscoped items are not modeled as proven overlap.

| Transition | Entry and evidence |
|---|---|
| GateHold | `src/db/projects/control.rs` `hold`, `src/db/projects/waiting.rs` `validate`; authenticated item waiting route |
| GateProof / GateRelease | `src/db/projects/waiting.rs` `release`; `runs::plan`, `runs::claim` call `release_hold` under the item lock |
| GateManualClear | Existing authorized waiting route writes null; ordinary stage moves do not erase a pending condition |
| GateReserve | `src/db/projects/runs.rs` `files_available` and `replan_with_files`; `src/domain/pipeline/plan.rs` `begin`; planner and coordinator reservation transactions share the repository lock |
| GateSettle | Existing stage-run settlement via `runs::change_open` / run result handler; only non-settled maker work retains a conflicting claim |

Normal planner model: 896 generated / 199 distinct states, 0 queued, TLC exit 0. The no-exclusion mutation violates `GateOneWriter` (exit 12), and the no-hold mutation violates `GateNoWorkDuringHold` (exit 12). Targeted three configurations only, STEP_RC=0. This model covers admission, not provider process liveness, actual deployment, review or human communication.

## Paused-node seats (#7438)

The separate PauseInit/PauseNext configuration uses two unclaimed reservations in one project with an active-item cap of one and distinct available resources. A parked build does not occupy a planning seat. On resume, the claim transaction must check actual accepted item occupancy before consuming a fresh reservation. Existing accepted work remains eligible for reconciliation.

| Transition | Code |
|---|---|
| PauseReserve | `src/services/project_engine/planner.rs:88-127,136-192,349-449`: shared active calculation, workspace node eligibility, and classification of newly reserved runs before the next item is planned. |
| PauseToggle | `planner.rs:92-115,266-285`: live configuration, allow-listed nodes or online registry; actual standalone node only. `src/services/project_engine/tool.rs` `pause_restricted` and `rests` share the start-pause predicate. |
| PauseAccept | `src/db/projects/runs/active_seats.rs:17-61` and `src/db/projects/runs.rs` `consume`: project lock and item revalidation, count accepted non-evaluation active items, admit only fresh reservations with a project seat, preserve resource lock and existing runs. `src/services/project_engine/agent.rs:177-191` does not start a thread when the claim returns empty. |
| PauseFinish | Existing durable stage result/settlement; no change to termination or receipt proof. |

Normal run: 36 generated / 16 distinct states, 0 remaining, exit 0. The mutation removing the claim-time project limit violates PauseCapacity (39 generated / 17 distinct, exit 12). Lane resource locks, actual process liveness and per-provider execution are not simulated by this admission model.
