# Project lane pre-enable gate (#7438, T25/T28/T29)

Code snapshot: base `96356fee914b6600698bf71d4207a3edc3a50087`, plus the in-progress `dots/i7438-pre-enable-gate-lanes` working changes. [Chart](project-lane.chart.mmd) and [model](ProjectLane.tla). Contract: factory r10 §5.7.

The lane has one run ID, two possible accounts, one pinned node, and one durable session once a process starts. At most three launches are explored; quota is not a quality failure, and an account or host-space shortage before launch is distinct from a running session waiting for a new account. The diagram is the phase projection of the model. Repeated polling, account reset while deferred, cancel recording while already unknown, wait and terminal stutters are omitted from the diagram; the model retains these transitions.

| Transition | Code witness in the working changes |
| --- | --- |
| Reserve/Acquire | `src/domain/pipeline/plan.rs:331–404` chooses and reserves a candidate. `src/db/projects/runs.rs:753–846` locks resource acquisition and pins the node; `free` at 738–751 counts held resources. |
| Launch/RepeatPoll | `src/services/project_engine/tool.rs:116–142` serializes dispatch. `scripts/lane_session.py:220–258` writes the durable session and starts the detached supervisor with both lock FDs; `run_once` at 296–308 checks lock before launch or repeated poll. |
| LostContact/RecoverContact | `tool.rs:215–221` sends missing/failed replies to lane settlement as unknown; `src/services/project_engine/lane.rs:99–105` retains handle, and `src/services/project_engine/triage.rs:40–47` marks node loss unknown. `runs.rs:442–459` and 799–812 restrict polling/taking to the pinned node. `lane_session.py:185–197` rejects inconsistent session identity. |
| NoAccount before start | `scripts/lane_accounts.py:100–138` applies availability, quota and account counts; `lane_session.py:211–224` returns pending/started=false. `src/domain/pipeline/settle.rs:110–126` closes an unstarted lane as NotStarted; `plan.rs:351–369` excludes that candidate until retry. |
| QuotaExit/NoAccount after start/QuotaReset | `lane_session.py:313–320` distinguishes quota exit and records the blocked account; 220–258 retains session across launch; expiry filtering at 211–218 removes expired blocks. `lane.rs:116–123,182–211` preserves started time and handle; `settle.rs:116–123` releases resource without closing a started run. `runs.rs:816–846` reacquires the same run. |
| ProcessExit/Orphan/ValidReport/InvalidReport | `lane_session.py:127–138,276–329` records process exit and checks result for the current turn, or reports orphan/invalid. `lane.rs:128–136,137–174` asks once after rejected validation, settles a valid report through `Case::settle`, or records execution error. `src/domain/pipeline/board.rs:246–255` releases resource on terminal settlement. |
| Cancel/StopExit | `src/services/project_engine/mod.rs:91–97` records cancel request. `lane_session.py:260–274,296–303` marks cancellation and waits until execution lock is available. `lane.rs:137–148` does not accept a normal terminal report in lieu of explicit cancel acknowledgement. |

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
