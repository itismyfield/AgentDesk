# Project lane pre-enable gate (#7438, T25/T28/T29)

Code coordinates below refer to this revision of the registered lane on `dots/i7438-pre-enable-gate-lanes`, after merging main `539adbeea2fa70132c17114d068b9941ca182db1`. [Chart](project-lane.chart.mmd) and [model](ProjectLane.tla). Contract: factory r10 §5.7.

The lane has one run ID, two possible accounts, one pinned node, and one durable session once a process starts. At most three launches are explored; quota is not a quality failure, and an account or host-space shortage before launch is distinct from a running session waiting for a new account. The diagram is the phase projection of the model. Repeated polling, account reset while deferred, cancel recording while already unknown, wait and terminal stutters are omitted from the diagram; the model retains these transitions.

| Transition | Code entry point and witness |
| --- | --- |
| Reserve/Acquire | `src/domain/pipeline/plan.rs:331–404` chooses and reserves a candidate. `src/db/projects/runs.rs:830–927` locks the resource and pins the node; `free` at 815–828 counts held resources. `src/services/project_engine/planner.rs:112–127` excludes already-deferred, released seats from planned occupancy. |
| Registered host snapshot / Preflight | `scripts/lane_run.sh:2` enters `lane_session.py:395–417`. `scripts/lane_host_adapter.py:58–72,509–539` checks the physical operating system, registered machine, launcher and provider. `snapshot` at 75–123 rejects observation ages outside 0–300 seconds and permits only normalized account metadata and counts. `resume_snapshot` at 179–209 checks the previous store and native record; `lane_session.py:226–274` locks it before selecting/resuming. Snapshot or preflight ambiguity returns no observation (`lane_session.py:168–180,413–417`), not permission to start elsewhere. |
| Launch/RepeatPoll | `src/services/project_engine/tool.rs:116–142` serializes dispatch. `scripts/lane_session.py:255–303` records the durable session before detached spawn and passes both lock FDs; `run_once` at 359–371 checks the request and execution locks before launch. `lane_host_adapter.py:431–458,470–496` rejects existing or conflicting native bindings and passes explicit model/effort/account and resume identity to the registered foreground launcher. |
| LostContact/RecoverContact | `tool.rs:208–229` sends missing/failed lane replies to unknown settlement; `src/services/project_engine/lane.rs:96–127,202–246` checks open run, node/token, immutable run/host/provider/session, and monotonic turn before accepting a handle. `src/services/project_engine/triage.rs:40–47` marks node loss unknown. `runs.rs:444–462,876–889` restricts taking/polling to the pinned node. `lane_session.py:212–224,305–321` rejects inconsistent local state and rechecks uncertain exits; `lane_host_adapter.py:382–409` accepts an inspection only with matching native identity, completion receipt, settings and supported output contract. |
| NoAccount before start | `lane.rs:28–47` supplies provider-specific running counts and blocked accounts. `scripts/lane_accounts.py:61–139` applies eligibility, usage caps, order and counts, and `lane_session.py:240–268` returns pending/started=false for definite unavailability. `src/domain/pipeline/settle.rs:115–133` closes an unstarted, non-cancelling lane as NotStarted; `plan.rs:351–369` excludes that candidate until retry. |
| QuotaExit/NoAccount after start/QuotaReset | `lane_host_adapter.py:412–429,482–505` emits quota status only after a failed native attempt whose own appended transcript ends in an explicit account limit (`scripts/lane_quota.py:78–155`). `lane_session.py:375–381` records one block per turn; 240–253 filters expired blocks and 255–303 retains logical session. `lane.rs:129–135,247–277` preserves started time and the longest expiry; `settle.rs:121–129` releases resource without closing a started run. `runs.rs:893–927` reacquires the same run. |
| ProcessExit/Orphan/ValidReport/InvalidReport/Ask | `lane_session.py:154–165,339–392` records exit, checks result and turn or reports orphan/invalid. `lane.rs:48–52,121–124,140–148,158–191` sends an ask ID, waits for matching acknowledgement, forwards late feedback, and asks once after invalid validation; second invalid settles as execution error. `lane_session.py:199–206,275–277,384–387` acknowledges a recorded ask and does not launch it twice. `src/domain/pipeline/board.rs:246–255` releases resource on terminal settlement. |
| Cancel/StopExit | `src/services/project_engine/mod.rs:91–97` records cancel request. `runs.rs:79–85,893–913` allows a cancelling pinned lane to be polled without a fresh resource seat. `lane_session.py:133–151,323–337,359–366` records cancellation, signals only a group shown to hold the lock, and waits for lock availability; holding the lock proves the exit, whatever its code. `lane.rs:107–111,192–194` calls again at once when the request arrived during a call. `lane.rs:149–161` accepts explicit cancelled or confirmed stopped/error exits, not an ordinary result in lieu of cancellation proof. |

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

### CI retry and verification contract

The registered `ci_status` tool reports failed test identities in `failures[].tests`. To enable a retry without returning to implementation, its `measures.ci_failure_evidence.complete` must be true only if those identities enumerate every test failure in the required CI checks; missing checks or other failed gates are not eligible. The server scopes evidence to the repository from the item and reads settled `ci_status` failures of other server-owned items in that repository, whether or not those items were themselves eligible for a retry. If the CI tool has verified main-branch failures, it can also provide `measures.ci_failure_evidence.observations` rows with `source: main`, `repo`, exact `test`, string `run_id`, and RFC3339 `failed_at`. Every submission path, including a coordinator report, discards supplied item observations in favor of the server's stored rows. The common route requires each failed test to have an observation in the inclusive last 24 hours and permits at most one retry on the same CI input digest. Missing or malformed evidence, uncovered tests and a repeated failed CI retry take the implementation route. If the history query fails, the submission fails and the run stays unsettled. The retry is not a pass and does not change the merge/deploy gates.

The stage definition selects headless lane candidates for post-deploy verification. It passes the merge commit and rollout receipt to the existing lane reader. Deployment must have settled successfully before the verification starts; the lane must check the receipt before claiming acceptance. Neither real CI nor rollout observation is synthesized by the engine. The registered `ci_status.sh` and `deploy_release.sh` implementations are external to this repository, so their real evidence production must be verified separately before claiming live coverage.

## Planner admission (#7438)

The separate `GateInit`/`GateNext` configuration uses the same module without altering the lane lifecycle. A blocked item can register a typed hold only when it has no open execution. Time, prerequisite release, accepted deployment-tool settlement, or a specific selected decision can supply release proof. An invalid condition is rejected. A hold without a condition is not stored: the item gets an open decision run instead, which keeps its next stage from starting until a person answers. A reason recorded before conditions existed has no condition and does not gate work. The reserve transition checks both the hold and a same-repository file claim before committing a new maker run. Review, decision and existing cancellation paths keep their own gates. An unknown scope is conservatively incompatible with a known scope; two unscoped items are not modeled as proven overlap.

| Transition | Entry and evidence |
|---|---|
| GateHold | `src/db/projects/control.rs` `hold` (311), `src/db/projects/waiting.rs` `validate` (28); authenticated item waiting route |
| GateProof / GateRelease | `src/db/projects/waiting.rs` `release` (74); `runs::plan` (535), `runs::claim` (584) call `release_hold` (488) under the item lock |
| GateManualClear | Existing authorized waiting route writes null; ordinary stage moves do not erase a pending condition |
| GateReserve | `src/db/projects/runs.rs` `files_available` (500) and `replan_with_files` (215); `src/domain/pipeline/plan.rs` `begin` (446); planner and coordinator reservation transactions share the repository lock |
| GateSettle | Existing stage-run settlement via `runs::change_open` / run result handler; only non-settled maker work retains a conflicting claim |

Normal planner model: 896 generated / 199 distinct states, 0 queued, TLC exit 0. The no-exclusion mutation violates `GateOneWriter` (exit 12), and the no-hold mutation violates `GateNoWorkDuringHold` (exit 12). Targeted three configurations only, STEP_RC=0. This model covers admission, not provider process liveness, actual deployment, review or human communication.
