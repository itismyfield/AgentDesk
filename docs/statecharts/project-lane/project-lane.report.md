# Project lane pre-enable gate (#7438, T25/T28/T29)

Code coordinates below refer to this revision of the registered lane on `dots/i7438-pre-enable-gate-lanes`, after merging main `539adbeea2fa70132c17114d068b9941ca182db1`. [Chart](project-lane.chart.mmd) and [model](ProjectLane.tla). Contract: factory r10 §5.7.

The lane has one run ID, two possible accounts, one pinned node, and one durable session once a process starts. At most three launches are explored; quota is not a quality failure. A lane with no eligible account gives the work to another candidate even after its session started; a host-space shortage after start keeps the session waiting. The diagram is the phase projection of the model. Repeated polling, account reset while deferred, cancel recording while already unknown, wait and terminal stutters are omitted from the diagram; the model retains these transitions.

| Transition | Code entry point and witness |
| --- | --- |
| Reserve/Acquire | `src/domain/pipeline/plan.rs:331–404` chooses and reserves a candidate. `src/db/projects/runs.rs:769–866` locks the resource and pins the node; `free` at 754–767 counts held resources. `src/services/project_engine/planner.rs:112–127` excludes already-deferred, released seats from planned occupancy. |
| Registered host snapshot / Preflight | `scripts/lane_run.sh:2` enters `lane_session.py:395–417`. `scripts/lane_host_adapter.py:58–72,509–539` checks the physical operating system, registered machine, launcher and provider. `snapshot` at 75–123 rejects observation ages outside 0–300 seconds and permits only normalized account metadata and counts. `resume_snapshot` at 179–209 checks the previous store and native record; `lane_session.py:226–274` locks it before selecting/resuming. Snapshot or preflight ambiguity returns no observation (`lane_session.py:168–180,413–417`), not permission to start elsewhere. |
| Launch/RepeatPoll | `src/services/project_engine/tool.rs:116–142` serializes dispatch. `scripts/lane_session.py:255–303` records the durable session before detached spawn and passes both lock FDs; `run_once` at 359–371 checks the request and execution locks before launch. `lane_host_adapter.py:431–458,470–496` rejects existing or conflicting native bindings and passes explicit model/effort/account and resume identity to the registered foreground launcher. |
| LostContact/RecoverContact | `tool.rs:208–229` sends missing/failed lane replies to unknown settlement; `src/services/project_engine/lane.rs:96–127,202–246` checks open run, node/token, immutable run/host/provider/session, and monotonic turn before accepting a handle. `src/services/project_engine/triage.rs:40–47` marks node loss unknown. `runs.rs:444–462,815–828` restricts taking/polling to the pinned node. `lane_session.py:212–224,305–321` rejects inconsistent local state and rechecks uncertain exits; `lane_host_adapter.py:382–409` accepts an inspection only with matching native identity, completion receipt, settings and supported output contract. |
| NoAccount/NoSeat | `lane.rs` `input` supplies provider-specific running counts and blocked accounts. `lane_accounts.py` `pick` applies eligibility, usage caps, order and counts. `lane_session.py` `select` tells a missing account (`limited: true`) from missing host space. `settle.rs` `defer` closes a non-cancelling lane as NotStarted when it never started or is limited; otherwise it releases the resource and keeps the started run. `plan.rs` `candidate` skips that candidate until its retry time and reports `provider_limited` or `lane_full`. `planner.rs` `Room::load` refuses a single-account provider at its limit before launch. |
| QuotaExit/QuotaReset | `lane_host_adapter.py` `quota_verified` and `run` emit quota status only after a failed native attempt whose own appended transcript ends in an explicit account limit (`lane_quota.py` `exhausted`). `lane_session.py` `run_once` records one block per turn, `select` filters expired blocks and `launch` retains the logical session. `lane.rs` `keep_handle` preserves the longest expiry, and `input` offers the session of a limited run to the same candidate again. |
| ProcessExit/Orphan/ValidReport/InvalidReport/Ask | `lane_session.py:154–165,339–392` records exit and checks result and turn. `lane_host_adapter.py` `attend` stops a process that lingers 60 seconds after a complete submission. A vanished session without an exit record is reported as invalid and asked once when its native record can be resumed; otherwise it is reported as an orphan. `lane.rs:48–52,121–124,140–148,158–191` sends an ask ID, waits for matching acknowledgement, forwards late feedback, and asks once after invalid validation; second invalid settles as execution error. `lane_session.py:199–206,275–277,384–387` acknowledges a recorded ask and does not launch it twice. `src/domain/pipeline/board.rs:246–255` releases resource on terminal settlement. |
| Cancel/StopExit | `src/services/project_engine/mod.rs:91–97` records cancel request. `runs.rs:79–85,832–852` allows a cancelling pinned lane to be polled without a fresh resource seat. `lane_session.py:133–151,323–337,359–366` records cancellation, signals only a group shown to hold the lock, and waits for lock availability; holding the lock proves the exit, whatever its code. `lane.rs:107–111,192–194` calls again at once when the request arrived during a call. `lane.rs:149–161` accepts explicit cancelled or confirmed stopped/error exits, not an ordinary result in lieu of cancellation proof. |

## Checked model results

TLC 1.7.4 (TLC2 2.19), one worker, isolated metadata directories under `/tmp`. Normal config: **662 generated states, 249 distinct, 0 remaining; depth 15; exit 0**. All ten invariants and deadlock check pass. Negative configs check exactly the corresponding invariant:

| Config | Expected invariant break | Shortest counterexample | Generated / distinct | Exit |
| --- | --- | --- | --- | --- |
| Duplicate | OneLiveProcess | Reserved → Acquire → Launch → RepeatPoll spawns a second live process | 12 / 8 | 12 |
| UnknownRelaunch | UnknownKeepsOwner | Reserved → Acquire → Launch → LostContact → RecoverContact starts a second process on another node | 27 / 20 | 12 |
| QuotaFailure | QuotaDoesNotCountFailure | Reserved → Acquire → Launch → QuotaExit incorrectly records a failure | 14 / 9 | 12 |
| EarlyCancel | CancelNeedsProof | Reserved → Acquire → Launch → Cancel settles while process is still alive | 18 / 13 | 12 |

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
