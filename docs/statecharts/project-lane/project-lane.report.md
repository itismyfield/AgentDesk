# Project lane pre-enable gate (#7438, T25/T28/T29)

Code coordinates below refer to this revision of the registered lane on `dots/i7438-pre-enable-gate-lanes`, after merging main `539adbeea2fa70132c17114d068b9941ca182db1`. [Chart](project-lane.chart.mmd) and [model](ProjectLane.tla). Contract: factory r10 §5.7.

The lane has one run ID, two possible accounts, one pinned node, and one durable session once a process starts. At most three launches are explored; quota is not a quality failure. A lane with no eligible account gives the work to another candidate even after its session started; a host-space shortage after start keeps the session waiting. The diagram is the phase projection of the model. Repeated polling, account reset while deferred, cancel recording while already unknown, wait and terminal stutters are omitted from the diagram; the model retains these transitions.

| Transition | Code entry point and witness |
| --- | --- |
| Reserve/Acquire | `src/domain/pipeline/plan.rs:331–404` chooses and reserves a candidate. `src/db/projects/runs.rs:830–927` locks the resource and pins the node; `free` at 815–828 counts held resources. `src/services/project_engine/planner.rs:112–127` excludes already-deferred, released seats from planned occupancy. |
| Registered host snapshot / Preflight | `scripts/lane_run.sh:2` enters `lane_session.py:395–417`. `scripts/lane_host_adapter.py:58–72,509–539` checks the physical operating system, registered machine, launcher and provider. `snapshot` at 75–123 rejects observation ages outside 0–300 seconds and permits only normalized account metadata and counts. `resume_snapshot` at 179–209 checks the previous store and native record; `lane_session.py:226–274` locks it before selecting/resuming. Snapshot or preflight ambiguity returns no observation (`lane_session.py:168–180,413–417`), not permission to start elsewhere. |
| Launch/RepeatPoll | `src/services/project_engine/tool.rs:116–142` serializes dispatch. `scripts/lane_session.py:255–303` records the durable session before detached spawn and passes both lock FDs; `run_once` at 359–371 checks the request and execution locks before launch. `lane_host_adapter.py:431–458,470–496` rejects existing or conflicting native bindings and passes explicit model/effort/account and resume identity to the registered foreground launcher. |
| LostContact/RecoverContact | `tool.rs:208–229` sends missing/failed lane replies to unknown settlement; `src/services/project_engine/lane.rs:96–127,202–246` checks open run, node/token, immutable run/host/provider/session, and monotonic turn before accepting a handle. `src/services/project_engine/triage.rs:40–47` marks node loss unknown. `runs.rs:444–462,876–889` restricts taking/polling to the pinned node. `lane_session.py:212–224,305–321` rejects inconsistent local state and rechecks uncertain exits; `lane_host_adapter.py:382–409` accepts an inspection only with matching native identity, completion receipt, settings and supported output contract. |
| NoAccount/NoSeat | `lane.rs` `input` supplies provider-specific running counts and blocked accounts. `lane_accounts.py` `pick` applies eligibility, usage caps, order and counts. `lane_session.py` `select` tells a missing account (`limited: true`) from missing host space. `settle.rs` `defer` closes a non-cancelling lane as NotStarted when it never started or is limited; otherwise it releases the resource and keeps the started run. `plan.rs` `candidate` skips that candidate until its retry time and reports `provider_limited` or `lane_full`. `planner.rs` `Room::load` refuses a single-account provider at its limit before launch. |
| QuotaExit/QuotaReset | `lane_host_adapter.py` `quota_verified` and `run` emit quota status only after a failed native attempt whose own appended transcript ends in an explicit account limit (`lane_quota.py` `exhausted`). `lane_session.py` `run_once` records one block per turn, `select` filters expired blocks and `launch` retains the logical session. `lane.rs` `keep_handle` preserves the longest expiry, and `input` offers the session of a limited run to the same candidate again. |
| ProcessExit/Orphan/ValidReport/InvalidReport/Ask | `lane_session.py:154–165,339–392` records exit and checks result and turn. `lane_host_adapter.py` `attend` stops a process that lingers 60 seconds after a complete submission. A vanished session without an exit record is reported as invalid and asked once when its native record can be resumed; otherwise it is reported as an orphan. `lane.rs:48–52,121–124,140–148,158–191` sends an ask ID, waits for matching acknowledgement, forwards late feedback, and asks once after invalid validation; second invalid settles as execution error. `lane_session.py:199–206,275–277,384–387` acknowledges a recorded ask and does not launch it twice. `src/domain/pipeline/board.rs:246–255` releases resource on terminal settlement. |
| ChangeTarget/RefuseChanged | `lane_host_adapter.py` `run` records the HEAD and file contents of a review tree before its first launch. `target_changed` compares them before every later launch, after every exit and in `inspect`, before any quota or result is read. `refuse` marks the native session so `resume_snapshot` never offers it again, and `lane_session.py` `run_once` reports an execution error without a result. The next review starts on a fresh tree. Implementation and design lanes record no tree. |
| Cancel/StopExit | `src/services/project_engine/mod.rs:91–97` records cancel request. `runs.rs:79–85,893–913` allows a cancelling pinned lane to be polled without a fresh resource seat. `lane_session.py:133–151,323–337,359–366` records cancellation, signals only a group shown to hold the lock, and waits for lock availability; holding the lock proves the exit, whatever its code. `lane.rs:107–111,192–194` calls again at once when the request arrived during a call. `lane.rs:149–161` accepts explicit cancelled or confirmed stopped/error exits, not an ordinary result in lieu of cancellation proof. |

## Checked model results

TLC 1.7.4 (TLC2 2.19), one worker, isolated metadata directories under `/tmp`. Normal config: **2652 generated states, 990 distinct, 0 remaining; depth 16; exit 0**. All eleven invariants and deadlock check pass. Negative configs check exactly the corresponding invariant:

| Config | Expected invariant break | Shortest counterexample | Generated / distinct | Exit |
| --- | --- | --- | --- | --- |
| Duplicate | OneLiveProcess | Reserved → Acquire → Launch → RepeatPoll spawns a second live process | 23 / 16 | 12 |
| UnknownRelaunch | UnknownKeepsOwner | Reserved → Acquire → Launch → LostContact → RecoverContact starts a second process on another node | 64 / 49 | 12 |
| QuotaFailure | QuotaDoesNotCountFailure | Reserved → Acquire → Launch → QuotaExit incorrectly records a failure | 25 / 17 | 12 |
| EarlyCancel | CancelNeedsProof | Reserved → Acquire → Launch → Cancel settles while process is still alive | 29 / 21 | 12 |
| AcceptChanged | PassedReviewSawOneTarget | Reserved → Acquire → Launch → ChangeTarget → ProcessExit → ValidReport passes a review of a changed target | 279 / 162 | 12 |

The mapped code guards block these five hypothetical mutants: existing lock returns pending rather than launching; pinned node and durable ownership reject unknown relocation; quota exit updates blocked accounts and resumes/defer rather than entering the execution-error path; cancellation waits for the run lock. These are transition-model counterexamples, not claims that the working code reproduces the mutants. Before enabling a real registration, test the corresponding real Mac and WSL paths with the adapter and existing regression suite. No runtime/production I/O or Rust tests were run for this model.

## Reproduction and scope

Copy only `ProjectLane.tla` and `ProjectLane*.cfg` into a fresh temporary folder. From that folder:

```sh
for cfg in ProjectLane*.cfg; do
    java -XX:+UseSerialGC -XX:ActiveProcessorCount=1 -cp "$TLA2TOOLS" tlc2.TLC \
        -workers 1 -metadir "./meta-${cfg%.cfg}" -config "$cfg" ProjectLane.tla
done
```

The normal config must exit 0 and each expected mutant must exit 12 naming its designated invariant. `expected/project-lane/ProjectLane.tsv` registers these outcomes for CI. The repository checker was also run with `--root` set to a temporary tree containing only these eight configs, their shared model, and their expected TSV: **PASS 8/8, 0 incomplete, STEP_RC=0**.

This finite safety model deliberately does not prove liveness when quota or host access never returns. Lost contact is modeled for an already-known live turn; startup ambiguity, dead host/process details, stale transport responses, concurrent separate runs competing for DB resource locks, account-selection ordering and quota freshness, cancellation process-group mechanics, artifact/commit validation, and actual launcher model/effort semantics require fixture or host tests. No account access, credentials, actual quota values or provider execution is modeled.

### CI retry and verification contract

The registered `ci_status` tool reports failed test identities in `failures[].tests`. To enable a retry without returning to implementation, its `measures.ci_failure_evidence.complete` must be true only if those identities enumerate every test failure in the required CI checks; missing checks or other failed gates are not eligible. The server scopes evidence to the repository from the item and reads settled `ci_status` failures of other server-owned items in that repository, whether or not those items were themselves eligible for a retry. If the CI tool has verified main-branch failures, it can also provide `measures.ci_failure_evidence.observations` rows with `source: main`, `repo`, exact `test`, string `run_id`, and RFC3339 `failed_at`. Every submission path, including a coordinator report, discards supplied item observations in favor of the server's stored rows. The common route requires each failed test to have an observation in the inclusive last 24 hours and permits at most one retry on the same CI input digest. Missing or malformed evidence, uncovered tests and a repeated failed CI retry take the implementation route. If the history query fails, the submission fails and the run stays unsettled. The retry is not a pass and does not change the merge/deploy gates.

The stage definition selects headless lane candidates for post-deploy verification. It passes the merge commit and rollout receipt to the existing lane reader. Deployment must have settled successfully before the verification starts; the lane must check the receipt before claiming acceptance. Neither real CI nor rollout observation is synthesized by the engine. The registered `ci_status.sh` and `deploy_release.sh` implementations are external to this repository, so their real evidence production must be verified separately before claiming live coverage.

## Paused-node seats (#7438)

The separate PauseInit/PauseNext configuration uses two unclaimed reservations in one project with an active-item cap of one and distinct available resources. A parked build does not occupy a planning seat. On resume, the claim transaction must check actual accepted item occupancy before consuming a fresh reservation. Existing accepted work remains eligible for reconciliation.

| Transition | Code |
|---|---|
| PauseReserve | `src/services/project_engine/planner.rs:88-127,136-192,349-449`: shared active calculation, workspace node eligibility, and classification of newly reserved runs before the next item is planned. |
| PauseToggle | `planner.rs:92-115,266-285`: live configuration, allow-listed nodes or online registry; actual standalone node only. `src/services/project_engine/tool.rs:66-79,129-144` shares the start-pause predicate. |
| PauseAccept | `src/db/projects/runs/active_seats.rs:17-61` and `src/db/projects/runs.rs:830-951`: project lock and item revalidation, count accepted non-evaluation active items, admit only fresh reservations with a project seat, preserve resource lock and existing runs. `src/services/project_engine/agent.rs:177-191` does not start a thread when the claim returns empty. |
| PauseFinish | Existing durable stage result/settlement; no change to termination or receipt proof. |

Normal run: 36 generated / 16 distinct states, 0 remaining, exit 0. The mutation removing the claim-time project limit violates PauseCapacity (39 generated / 17 distinct, exit 12). Lane resource locks, actual process liveness and per-provider execution are not simulated by this admission model.
