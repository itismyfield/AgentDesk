# State charts

Small TLA+ models of AgentDesk's state-based code, checked with TLC and drawn as Mermaid state charts.
They catch stuck states and broken invariants before a change lands. They are not tests of the code.

## When to add one

A node that creates or substantially changes state-based code draws a chart during its investigation/design leg.
Examples are sessions, turns, inflight rows, Herdr executions, gateway leases, queues, and campaign ledger deployment checks.
Skip code that the I/O migration is about to delete.
Every counterexample is replayed step by step against the code, and only the ones that the code confirms go to design review or acceptance tests.

## Layout

One folder per area: `<area>/<Model>.tla`, `.cfg`, `<name>.view.mjs` (labels in the reader's words),
plus the committed output `<name>.chart.mmd` and `<name>.report.md`.
Each report states the code SHA the model was written against.

[Discord chat cards](chat-cards/chat-cards.report.md) covers revision claims, session delivery and restart recovery.

[agy thought card translation](agy-acp/agy-thinking-translate.report.md) covers
asynchronous results, durable edits and turn closure.

## Run

Needs the `statechart` skill (`~/.claude/skills/statechart`, from cursor/plugins pstack), Node 23.6+, Java 11+, and `tla2tools.jar` 1.7.4.

```sh
export TLA2TOOLS=~/.local/share/tla2tools/tla2tools-1.7.4.jar   # sha256 936a2620…050e88
export JAVA=/opt/homebrew/opt/openjdk/bin/java
cd docs/statecharts/thread-host
~/.claude/skills/statechart/scripts/statechart ThreadHostS1b.tla --config ThreadHostS1bS2W2All.cfg --view thread-host-s2.view.mjs --out /tmp/sc-thread
```

The command exits 1 when any rule breaks, which is the expected result for a model that documents a known gap.

CI (`.github/workflows/statecharts-tlc.yml`, alert only) runs plain TLC through `scripts/ci/statecharts_tlc.py` for affected configs on PRs and for all configs on nightly and manual runs. Run it locally with `TLA2TOOLS` and `JAVA` set as above.
Register a model in `expected/<area>/<Model>.tsv`, mirroring the directory and name of its `.tla` file. Update that file and the model report when a change adds a config, breaks a rule or closes a known gap.
Each config has one tab-separated row with its path relative to the statecharts root, module name, expected safety violations, and optional expected liveness violations.
List rule names with commas. Use `-` for no violations, or omit the fourth field when no liveness property is expected to break.
Safety rules are invariant names and `NoDeadlock` for deadlock. Liveness names come from `PROPERTY` or `PROPERTIES`.
An unlisted violation or an expected violation that now holds fails the check.
Model inputs that change without selecting a config fail with `NO_TARGETS`. PRs with only documentation changes report `NO_TARGETS(skip)`.

`PROPERTY` and `PROPERTIES` require `SPECIFICATION <name>` instead of `INIT`/`NEXT`.
Before model checking, the same TLC jar interprets the selected Spec and must find at least one applied temporal assumption.
Unused fairness definitions and comments do not count. This checks that an assumption is present, not that it is sufficient.
`SYMMETRY` together with PROPERTY is refused because TLC can miss liveness violations with symmetry reduction.
Invariant-only configs can still use symmetry.
Safety rules run first, then each temporal property runs alone: TLC 1.7.4 reports a temporal violation without its name.
A temporal run must report temporal checking and a clean finish or exit 13 with a temporal violation.
Constant or state-only PROPERTY formulas that TLC optimizes away from temporal checking are refused; use INVARIANT for state predicates.
ExecutionAuthorityMain expects `AdmissionResumes` to break, while ExecutionAuthority expects it to hold.

Add a new model only with small constants that finish within the CI limits (300 seconds default per config, 45 minutes per shard across the 8-shard matrix in `.github/workflows/statecharts-tlc.yml` with `--timeout 300 --jobs 2`).
The per-config budget includes the fairness precheck, every safety rerun and every property; timeout always fails.
The precheck uses a Java 11+ source-file launcher and adds one JVM per config that declares PROPERTY.
Measure the full checker and its per-config times before and after adding liveness.
If a config still exceeds the default 300-second budget after bounding its constants, declare an explicit per-config override in `CONFIG_TIMEOUTS` in `scripts/ci/statecharts_tlc.py` (for example, the 600-second override applied by `config_timeout`) with justification; do not omit a config from `expected/` to hide a timeout.

### T3: interactive session host retirement

T3 retires the old managed tmux session and cross-host migration models. Current guarantees live in
[Herdr session lifecycle](session-lifecycle/HerdrSession.tla),
[session host selection and remote mirror approval](session-lifecycle/SessionHostSelection.tla),
[exact Herdr effort resume](session-lifecycle/EffortHerdrResume.tla),
[thread placement on Herdr and the session cores](thread-host/ThreadHostS1b.tla), and
[the move of a channel to another session core](host-migration/TerminalSwitch.tla).
The service socket, isolation and naming probes in `TmuxSocketBoot`, `SessionNameDualRead` and
`SessionNaming` remain in scope; their appearances of tmux do not authorize a managed TUI session.

### #7651: old Discord relay retirement

The turn bridge, its watcher and the in-flight row file are deleted, so their models are gone too:
`InflightLock`, `HerdrWatcherCompletion`, `WatcherRetryReceipt`, `WatcherReacquire` and
`PreKeyHoldCapRowEnd`.
`StaleTurnRelease` kept only its receipt budget half, now
[`AdmissionReceiptCap`](input-single-path/admission-receipt-cap.report.md).
`AtomicWrite`, `HerdrComposerWaitCause`, `ClaudeReadiness`, `DeleteOwnership`, `HerdrRootRecovery` and
`WriterAdoption` lost only their row transitions.

`NativeReceiptRestart`, `HerdrSyntheticStart`, `ThreadIngressTerminal`, `InputOwnership`,
`HerdrBusyActiveSource` and `UnkeyedEvidenceLifetime` still name an in-flight row. They are projections
of the code SHA in their report, not claims about current code.

### SerialGC load at eight jobs (#8701)

Did not meet the load target: steady-state load1 median **13.65** (1.71× jobs; limit 12.00), maximum **15.24** (1.91×). The executor width is a limit on concurrent configs, not on OS runnable threads. Partial and final JSON record this width as `jobs`.

Reproduce from the repository root at `34e86b2d2879d716d73082480532cba371ce35ce` with the verified TLC 1.7.4 jar above:

```sh
python3 scripts/ci/statecharts_tlc.py --java /usr/bin/java --jar "$TLA2TOOLS" --jobs 8 --shard-count 8 --shard-index 0 --report-json /tmp/tlc-8701.json
```

- Isolated x86-64 Linux 6.18.64 VM, 9 visible CPUs (affinity 0–8), OpenJDK 21.0.13.1. Run: 2026-12-18T16:58:44Z to 2026-12-18T17:07:25Z; pre-run load1 0.15. Both TLC cap overrides, `JAVA_TOOL_OPTIONS`, `JDK_JAVA_OPTIONS`, `_JAVA_OPTIONS`, and `JAVA_OPTS` were unset.
- Existing round-robin shard 0 of 8: sorted report `selected[0::8]`, 328 of 2624 configs, default 300 s limit. 327/328 passed; 0 pending; exit 1. Elapsed 520.5 s, 37.81 cfg/min; longest `input-single-path/I7651RestartBlindRetry.cfg` 300.1 s (5 TLC runs), the only failure: it hit its unchanged 300 s timeout.
- At fixed 10 s intervals, follow the runner’s descendants in `/proc`. Read load1 and the runnable count from `/proc/loadavg`, Java process and thread counts from `stat`, runnable Java threads from `task/*/stat`, and completed configs from the atomic report’s `results`. Exclude the first 120 s for load1 warm-up; use **every** remaining sample with 7–8 live child JVMs (37/53 total samples). All load ratios use raw load1 divided by 8.
- All 309 distinct sampled child JVM command lines (264 TLC, 45 fairness prechecks) contained `-XX:+UseSerialGC -XX:ActiveProcessorCount=1 -XX:CICompilerCount=2`; every sampled TLC invocation used `-workers 1`. Steady-state JVMs 7–8, Java threads 106–162, runnable Java threads 6–21 (median 14), system run queue 7–23 (median 17). No other runnable user-space process leader was observed in the measurement namespace apart from the sampler. The [Java launch and worker count](../../scripts/ci/statecharts_tlc.py#L238-L277) and [config executor](../../scripts/ci/statecharts_tlc.py#L739-L742) do not limit an entire JVM to one runnable thread. Thread counts do not identify a particular compiler or GC thread as the cause.

<details>
<summary>All fixed-interval samples (seconds after 2026-12-18T16:58:44Z)</summary>

```csv
t_s,load1,system_runnable,jvms,java_threads,java_runnable,completed_cfg
0,0.15,2,0,0,0,0
10,2.78,16,8,143,17,9
20,4.80,10,8,163,11,10
30,5.82,9,8,162,10,13
40,7.00,14,8,146,13,19
50,8.22,12,8,143,11,26
60,9.41,15,8,117,14,31
70,10.28,14,8,131,12,38
80,11.00,15,8,126,12,47
90,11.83,9,8,126,12,58
100,11.14,18,8,108,16,67
110,11.78,12,8,120,11,81
120,12.51,21,7,106,14,89
130,13.12,18,8,129,13,102
140,13.39,14,8,160,13,106
150,13.02,12,8,162,9,109
160,13.38,17,8,144,17,117
170,13.56,16,8,134,13,123
180,13.68,17,8,128,16,127
190,13.34,18,8,141,14,129
200,13.21,11,8,140,13,133
210,13.34,13,8,144,12,137
220,12.79,11,8,153,11,141
230,11.54,18,8,148,12,145
240,11.77,15,8,132,15,152
250,12.17,17,8,132,15,157
260,12.62,16,8,144,13,163
270,12.83,10,8,131,9,173
280,13.02,7,8,141,6,179
290,13.25,14,8,135,14,188
300,13.77,11,8,149,11,195
310,14.34,18,8,138,13,202
320,14.85,20,8,136,17,206
330,14.93,16,8,148,19,209
340,14.78,16,8,130,15,211
350,14.36,17,8,131,16,216
360,13.65,17,8,143,15,225
370,14.53,15,8,122,13,236
380,14.55,23,8,112,21,245
390,14.55,18,8,122,17,247
400,14.47,17,8,130,16,253
410,13.88,11,8,132,13,265
420,14.21,17,8,120,14,273
430,14.03,19,8,112,14,277
440,15.18,21,8,144,16,283
450,15.21,20,8,120,17,291
460,15.24,19,8,139,14,296
470,14.99,14,8,131,14,299
480,13.55,20,8,124,18,312
490,13.90,16,6,109,12,322
500,13.33,3,2,42,2,326
510,11.44,2,1,21,1,327
520,9.76,2,1,21,1,327
```

</details>

### Foreground compilation at eight jobs (#8701)

**The runner leaves background compilation at the JVM default for every job count.** An experiment added
`-XX:-BackgroundCompilation` to the fairness precheck and TLC at `--jobs 8` or higher. All 328 configs
passed on shared WSL2, but the run missed both performance thresholds. Competing workloads prevent
attributing the difference to the JVM option.

Adoption requires a repeat on the isolated nine-CPU Linux 6.18.64 VM described above. With the same
shard, sampling rule and time limit, the raw load1 median must be at most **12.00** and throughput
must reach **37.81 cfg/min**. Reject runs with new timeouts or failures or with missing or duplicate results.

| Metric | Isolated VM with SerialGC | Shared WSL2 with SerialGC and foreground compilation |
|---|---:|---:|
| Pre-run load1 | 0.15 | 14.23 |
| Accepted / total samples | 37/53 | 63/77 |
| Raw load1 median (× jobs) | 13.65 (1.71×) | 18.10 (2.26×) |
| Raw load1 maximum (× jobs) | 15.24 (1.91×) | 38.68 (4.84×) |
| Accepted samples above 12.00 | 35/37 | 63/63 |
| Median runnable Java threads | 14 | 9 |
| Samples with more runnable Java threads than JVMs | 36/37 | 39/63 |
| Elapsed | 520.5 s | 764.3 s |
| Throughput | 37.81 cfg/min | 25.75 cfg/min |
| Passed / selected | 327/328 | 328/328 |
| Longest config, 5 TLC runs each | 300.1 s (timeout) | 293.8 s (pass) |
| Missing configs | 0 | 0 |
| Exit code | 1 | 0 |

The longest config in both runs was `input-single-path/I7651RestartBlindRetry.cfg`. It passed within the same
300 s limit on WSL2. The baseline timeout remains a failure in the earlier record. The new run had zero
timeouts, failures, duplicate results or pending configs.

The run lasted from 2026-12-19T18:34:40.565Z to 2026-12-19T18:47:24.885Z on x86-64 Linux
`6.18.33.2-microsoft-standard-WSL2` with 22 online CPUs (0–21), OpenJDK 21.0.13.1 and verified TLC 1.7.4.
CPU affinity restricted the checker and its children to CPUs 0–8. The host-wide load1 already exceeded
12.00 before launch. Every accepted sample included 3–47 runnable external threads (median 7),
including other Python and Rust compiler workloads. The load figures use raw `/proc/loadavg` values.

To reproduce the experiment from the repository root, extract the baseline runner, fairness helper
and models together. The commands below apply the experimental change only to the temporary copy
and check the resulting runner against the SHA-256 of the measured script.
The checked input contains 2,624 sorted configs. Shard 0 contains 328 entries from `selected[0::8]`,
including the previous timeout at zero-based index 102 (816 overall).
The SHA-256 of the shard's root-relative paths, each followed by LF, is
`21c1cef649777525ae26b37bd2cc7e8ba95830ceb8e0d1d4c603c8b910adc9fc`.

```sh
set -e
input=34e86b2d2879d716d73082480532cba371ce35ce
out=$(mktemp -d)
git archive "$input" docs/statecharts scripts/ci/statecharts_tlc.py scripts/ci/StatechartFairness.java | tar -x -C "$out"
runner="$out/scripts/ci/statecharts_tlc.py"
sed -i '/^    root = args.root.resolve()$/i\
    if args.jobs >= 8:\
        JVM_THREAD_FLAGS.append("-XX:-BackgroundCompilation")' "$runner"
printf '%s  %s\n' 5ad1523e6b3005b85f9a2d4b4c79fa4cd7081a62f264bf091a154f299a29f34a "$runner" | sha256sum -c -
unset TLC_ACTIVE_PROCESSOR_COUNT TLC_JIT_THREADS JAVA_TOOL_OPTIONS JDK_JAVA_OPTIONS _JAVA_OPTIONS JAVA_OPTS
export TLA2TOOLS="$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar"
printf '%s  %s\n' 936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88 "$TLA2TOOLS" | sha256sum -c -
/usr/bin/java -version
cat /proc/loadavg
taskset -c 0-8 python3 "$runner" --root "$out/docs/statecharts" \
  --java /usr/bin/java --jar "$TLA2TOOLS" --jobs 8 --shard-count 8 --shard-index 0 \
  --timeout 300 --report-json "$out/tlc.json"
```

The sampler followed the checker every 10 s from launch through exit. All samples at or after 120 s
with 7–8 live child JVMs qualified (120–740 s inclusive). Two JVMs remained at 750 s and one at 760 s.
The partial and final JSON reports kept `jobs=8`. The final report listed all 2,624 configs in `selected`
and exactly the 328 configs from `selected[0::8]` in `results`.

Of 506 distinct child JVMs observed, 505 had readable command lines (431 TLC, 74 fairness).
All 505 had `-XX:+UseSerialGC -XX:ActiveProcessorCount=1 -XX:CICompilerCount=2` and exactly one
`-XX:-BackgroundCompilation` before `-cp`. All 431 sampled TLC commands used `-workers 1` and all 74
fairness commands omitted `-workers`. One JVM's argv was unavailable at 360 s. That sample remains in
the load statistics.

Runnable Java threads outnumbered JVMs in 39 of 63 samples, including 11 of the 21 samples with at
most four runnable external threads. C1 and C2 compiler threads accounted for 321 of 562 runnable
Java thread observations. The isolated repeat should also record runnable and uninterruptible threads
by name to distinguish compilation work from other sources of load.

<details>
<summary>All fixed-interval samples (seconds after launch)</summary>

R counts runnable threads and D counts threads in uninterruptible sleep from `/proc/*/task/*/stat`.
External counts exclude the checker, its JVMs and the sampler. Java thread names use the kernel's truncated
names. Each entry in the last column gives the runnable count for that name. No Java thread was sampled in D.

```csv
t_s,load1,system_runnable,jvms,java_threads,java_R,java_D,python_R,python_D,external_R,external_D,completed_cfg,java_R_by_name
0,14.23,7,0,0,0,0,1,0,3,0,0,
10,14.21,15,8,131,9,0,0,0,5,0,6,C1 CompilerThre=3|C2 CompilerThre=5|TLCWorkerThread=1
20,14.18,14,8,173,9,0,0,0,3,0,9,C2 CompilerThre=2|TLCStatePoolRea=1|TLCWorkerThread=6
30,13.85,14,8,165,8,0,0,0,3,0,11,C1 CompilerThre=1|TLCWorkerThread=3|VM Thread=3|pool-1-thread-1=1
40,13.88,15,8,140,10,0,0,0,5,0,16,C1 CompilerThre=2|C2 CompilerThre=3|TLCWorkerThread=3|VM Thread=1|java=1
50,14.34,21,8,137,9,0,0,0,6,0,20,C1 CompilerThre=1|C2 CompilerThre=3|TLCWorkerThread=2|java=2|pool-1-thread-1=1
60,14.28,16,8,150,7,0,0,0,6,0,26,C1 CompilerThre=1|C2 CompilerThre=3|TLCWorkerThread=1|pool-1-thread-1=2
70,14.01,10,8,128,9,0,0,0,3,0,33,C1 CompilerThre=1|C2 CompilerThre=3|java=3|pool-1-thread-1=2
80,13.93,13,8,130,8,0,0,0,4,0,38,C1 CompilerThre=4|C2 CompilerThre=3|java=1
90,13.48,10,8,127,6,0,0,0,3,0,45,C1 CompilerThre=2|C2 CompilerThre=2|TLCWorkerThread=1|java=1
100,13.33,14,8,133,13,0,0,0,3,0,53,C1 CompilerThre=5|C2 CompilerThre=2|java=4|pool-1-thread-1=2
110,13.46,23,8,129,8,0,0,0,14,0,59,C1 CompilerThre=2|C2 CompilerThre=3|java=1|pool-1-thread-1=2
120,14.82,18,8,111,10,0,0,0,7,0,66,C1 CompilerThre=3|C2 CompilerThre=6|java=1
130,15.09,16,8,123,6,0,0,0,6,0,74,C1 CompilerThre=1|C2 CompilerThre=2|java=3
140,15.14,14,8,104,8,0,0,0,3,0,82,C1 CompilerThre=1|C2 CompilerThre=5|java=2
150,14.89,12,7,132,7,0,0,1,3,0,85,C2 CompilerThre=6|java=1
160,14.45,12,8,120,11,0,0,0,3,0,95,C1 CompilerThre=3|C2 CompilerThre=3|java=5
170,14.15,12,8,113,7,0,0,0,3,0,103,C1 CompilerThre=1|C2 CompilerThre=3|java=3
180,13.81,12,8,138,10,0,0,0,3,0,106,C1 CompilerThre=2|C2 CompilerThre=6|java=1|pool-1-thread-1=1
190,13.62,13,8,167,8,0,0,0,3,0,106,C1 CompilerThre=1|C2 CompilerThre=2|TLCWorkerThread=4|VM Thread=1
200,13.14,13,8,133,10,0,0,0,3,0,110,C1 CompilerThre=3|C2 CompilerThre=3|VM Thread=1|java=2|pool-3-thread-1=1
210,13.36,17,8,115,7,0,0,0,4,0,116,C2 CompilerThre=4|TLCWorkerThread=2|java=1
220,13.30,16,8,122,8,0,0,0,6,0,118,C2 CompilerThre=5|TLCWorkerThread=1|java=2
230,13.89,17,8,131,9,0,0,0,8,0,122,C1 CompilerThre=1|C2 CompilerThre=5|TLCWorkerThread=3
240,19.08,65,8,145,6,0,0,0,47,3,122,C2 CompilerThre=2|TLCWorkerThread=4
250,28.18,66,8,140,8,0,0,0,45,0,124,C2 CompilerThre=1|TLCWorkerThread=4|java=3
260,32.91,52,8,135,10,0,0,0,38,0,126,C1 CompilerThre=1|C2 CompilerThre=3|TLCStatePoolRea=1|TLCWorkerThread=3|java=2
270,35.92,52,8,129,11,0,0,0,34,1,128,C2 CompilerThre=5|TLCStatePoolWri=1|TLCWorkerThread=2|VM Periodic Tas=1|VM Thread=1|java=1
280,37.83,41,8,134,8,0,0,0,28,0,128,C1 CompilerThre=1|C2 CompilerThre=3|TLCWorkerThread=3|java=1
290,38.47,38,8,128,10,0,0,0,25,1,130,C1 CompilerThre=1|C2 CompilerThre=4|TLCWorkerThread=2|java=3
300,38.15,37,8,147,9,0,0,0,25,0,133,C1 CompilerThre=1|C2 CompilerThre=4|TLCWorkerThread=3|java=1
310,38.68,35,8,137,11,0,0,0,24,2,133,C1 CompilerThre=2|C2 CompilerThre=3|TLCWorkerThread=3|java=2|pool-1-thread-1=1
320,38.06,35,8,121,10,0,0,0,24,0,136,C1 CompilerThre=2|C2 CompilerThre=3|TLCWorkerThread=2|java=3
330,37.44,32,8,139,9,0,0,0,17,0,138,C1 CompilerThre=1|C2 CompilerThre=1|TLCWorkerThread=3|java=3|pool-4-thread-1=1
340,35.75,27,8,123,11,0,0,0,15,0,140,C1 CompilerThre=2|C2 CompilerThre=1|TLCWorkerThread=2|java=5|pool-1-thread-1=1
350,34.78,28,8,147,9,0,0,0,14,0,143,C2 CompilerThre=5|TLCWorkerThread=3|java=1
360,33.36,25,8,151,9,0,0,0,14,0,144,C2 CompilerThre=1|Monitor Deflati=1|TLCWorkerThread=4|java=2|pool-1-thread-1=1
370,33.00,33,8,128,8,0,0,0,18,0,146,C2 CompilerThre=3|TLCWorkerThread=2|java=3
380,31.98,18,8,132,12,0,0,0,8,0,151,C1 CompilerThre=2|C2 CompilerThre=3|TLCWorkerThread=2|java=4|pool-1-thread-1=1
390,30.60,23,8,129,9,0,0,0,9,0,156,C2 CompilerThre=6|TLCWorkerThread=2|pool-1-thread-1=1
400,28.90,23,8,120,10,0,0,0,9,0,159,C1 CompilerThre=2|C2 CompilerThre=2|TLCWorkerThread=2|java=4
410,28.06,22,8,144,9,0,0,0,8,0,161,C2 CompilerThre=5|TLCWorkerThread=2|pool-1-thread-1=2
420,26.59,20,8,129,7,0,0,0,8,0,167,C1 CompilerThre=2|C2 CompilerThre=2|TLCWorkerThread=2|java=1
430,25.27,17,8,121,10,0,0,0,7,0,171,C1 CompilerThre=1|C2 CompilerThre=5|TLCWorkerThread=2|java=2
440,24.09,15,8,152,9,0,0,0,7,0,174,C1 CompilerThre=1|C2 CompilerThre=5|TLCWorkerThread=1|java=1|pool-1-thread-1=1
450,22.63,14,8,128,8,0,0,0,7,0,180,C1 CompilerThre=1|C2 CompilerThre=3|TLCWorkerThread=1|java=2|pool-4-thread-1=1
460,21.44,16,8,118,9,0,0,0,5,0,189,C1 CompilerThre=2|C2 CompilerThre=4|java=2|pool-1-thread-1=1
470,20.30,14,8,122,7,0,0,0,5,0,199,C1 CompilerThre=2|C2 CompilerThre=5
480,19.48,12,8,135,6,0,0,0,5,0,204,C1 CompilerThre=1|C2 CompilerThre=2|TLCWorkerThread=2|java=1
490,18.64,15,8,136,7,0,0,0,7,0,207,C1 CompilerThre=2|C2 CompilerThre=4|TLCWorkerThread=1
500,18.31,19,8,130,12,0,1,0,8,0,210,C1 CompilerThre=2|C2 CompilerThre=5|TLCWorkerThread=1|java=3|pool-1-thread-1=1
510,18.01,13,8,136,8,0,0,0,4,0,211,C2 CompilerThre=2|TLCWorkerThread=2|java=3|pool-1-thread-1=1
520,17.72,16,8,121,9,0,0,0,5,0,213,C1 CompilerThre=1|C2 CompilerThre=4|java=3|pool-1-thread-1=1
530,17.08,14,8,124,10,0,0,0,3,0,217,C1 CompilerThre=2|C2 CompilerThre=3|TLCWorkerThread=1|java=3|pool-1-thread-1=1
540,16.30,15,8,119,8,0,0,0,3,0,221,C1 CompilerThre=2|C2 CompilerThre=5|pool-1-thread-1=1
550,15.57,14,8,111,11,0,0,0,3,0,234,C1 CompilerThre=2|C2 CompilerThre=6|java=2|pool-1-thread-1=1
560,15.10,15,8,110,4,0,0,0,7,0,238,C1 CompilerThre=1|C2 CompilerThre=2|java=1
570,15.16,16,8,108,9,0,0,0,7,0,244,C1 CompilerThre=1|C2 CompilerThre=3|java=4|pool-1-thread-1=1
580,16.00,24,8,113,13,0,0,0,11,0,247,C1 CompilerThre=4|C2 CompilerThre=5|java=4
590,16.68,21,8,128,10,0,0,0,9,0,248,C1 CompilerThre=1|C2 CompilerThre=4|ForkJoinPool.co=1|java=2|pool-1-thread-1=2
600,17.35,21,7,91,7,0,0,0,12,0,249,C1 CompilerThre=1|C2 CompilerThre=5|java=1
610,18.53,23,8,128,12,0,0,0,11,0,251,C1 CompilerThre=2|C2 CompilerThre=5|ForkJoinPool.co=1|java=3|pool-1-thread-1=1
620,19.47,27,8,116,11,0,0,0,15,1,256,C1 CompilerThre=3|C2 CompilerThre=4|java=4
630,19.72,16,8,119,10,0,0,0,5,0,265,C1 CompilerThre=2|C2 CompilerThre=6|java=2
640,19.21,15,8,126,7,0,0,0,4,0,273,C1 CompilerThre=1|C2 CompilerThre=6
650,18.10,13,8,118,7,0,0,0,4,0,275,C1 CompilerThre=1|C2 CompilerThre=2|java=4
660,17.65,18,8,112,9,0,0,0,8,0,280,C1 CompilerThre=2|C2 CompilerThre=3|java=3|pool-2-thread-1=1
670,17.60,15,8,129,10,0,0,0,4,0,284,C1 CompilerThre=1|C2 CompilerThre=6|java=2|pool-1-thread-1=1
680,16.82,14,8,113,9,0,0,0,4,0,290,C1 CompilerThre=3|C2 CompilerThre=4|TLCWorkerThread=1|java=1
690,16.00,15,8,126,9,0,0,0,4,0,294,C1 CompilerThre=1|C2 CompilerThre=4|TLCWorkerThread=1|java=3
700,15.31,14,8,110,9,0,0,0,4,0,297,C1 CompilerThre=1|C2 CompilerThre=5|java=2|pool-2-thread-1=1
710,14.96,13,8,134,7,0,0,0,4,0,300,C2 CompilerThre=4|VM Thread=1|java=2
720,14.48,16,8,126,10,0,0,0,4,0,309,C1 CompilerThre=2|C2 CompilerThre=4|VM Periodic Tas=1|java=2|pool-1-thread-1=1
730,14.71,17,8,144,8,0,0,0,8,0,314,C1 CompilerThre=1|C2 CompilerThre=5|TLCWorkerThread=2
740,14.67,13,7,128,10,0,0,0,4,0,321,C1 CompilerThre=4|TLCWorkerThread=3|java=2|pool-1-thread-1=1
750,13.88,7,2,44,2,0,0,0,4,0,326,TLCWorkerThread=1|VM Thread=1
760,12.83,9,1,22,1,0,0,0,7,0,327,TLCWorkerThread=1
```

</details>

## Index

Browse the [index fragments](index.d/) for model areas, code revisions, results, and reports.
Render the full table locally from the repository root:

```sh
python3 scripts/ci/statechart_index.py --output docs/statecharts/index.generated.md
```

Open the generated index alongside this README for working relative links. The PR and main
contracts jobs publish the full tables and an index change summary as an artifact named `statechart-index-*`.

The [campaign ledger deploy-check row](index.d/campaign-ledger-deploy-check.md) covers verified deployment receipts, restart, expiry, and dependent handoff.

The [clear-authorities integration row](index.d/650-input-single-path-clear-authorities.md) records the
historical **41ace S2-before** public-Ready/invalid-certificate scenario and DualCoupled
counterexample. Latest B1 public readiness requires a current certificate,
and its separate CurrentClear family includes a proof-observed-then-invalidated TOCTOU case.

The #8055 implementation code snapshot is `7f7e47d0b397d97527e5fefd92e48ac03fdfb9a4`; the index Code SHA records the frozen Current baseline. The #8055 `InputPathBootDesign` and `InputPathBootDesignTwo` GREEN configurations exceed the tool's 500-state chart budget, so they have complete reports but no generated chart. Their absence is not a skipped check; the [Writer design chart](tui-o-writer/i8055-writer-design.chart.mmd) shows the shared custody/ready flow. The scoped models leave normal V1 local execution unchanged and outside their proof.

F7 transition-release configs cover only `/resume` and the common clear function (`/clear` and `!clear`).
They require one busy paste after those operations release their guard. Other short transition locks
may defer an input until the running turn A ends; their configs require one delivery after that
existing boundary wake. Every F7 fixed config checks duplicate delivery, and the short-transition
configs also check that the original is not silently lost. Recovery completion is an active-runtime
event; standby marking reconcile complete never wakes an owner.

The #7768 execution observation pair uses `ReadMode = custody | snapshot` on the #7731 `fix3` baseline.
`ExecutionAuthorityCustody` expects `OutputDelayKeepsAdmission` to break: an output holds custody,
then refresh times out and suspends admission without an independent DB failure.
`ExecutionAuthoritySnapshot` preserves admission while output waits. Both check
`OutputSerializesOwner` and the existing permit-host safety rules. Existing historical configs
keep custody reads and their existing properties; this pair adds no liveness property.
The model abstracts the full raw wait into `output = held`; the real guard has an effective
upper bound of about 65 seconds from the server `idle_in_transaction_session_timeout`.
Routing/staging can still wait for that guard; admission here does not mean durable staging has completed.

The Claude readiness refinement also checks terminal-free self-compact completion: [before](input-single-path/InputPathReadyCompactNoCompletion.cfg) breaks next-input liveness; [after](input-single-path/InputPathReadyCompactCompletion.cfg) satisfies it. Source, generation, reservation and Unknown-transfer guards remain caller obligations documented in [the readiness report](input-single-path/transcript-readiness.report.md).

AwaitingClear's authenticated, one-use source retirement is refined in
[input readiness](input-single-path/transcript-readiness.design.md#awaitingclear-pre-source-certificate),
including restart, forged proof, cursor loss and split-publication counterexamples.

The #8080/#8114 readiness merge keeps clear retirement/consumption and pre-source Pending/modal-watch (removed by #8081) as separate Mode projections. The bounded integration check preserves both parent result sets (42 and 40 cfg) in 49 merged ReadinessSpec cfg: 27 GREEN and 22 expected RED, with no expected-rule changes. This check does not replace the wider changed-model CI selection; the separate 83 Herdr busy/source/reobserve/cold-Idle cfg and their expected rows remain byte-identical.

The resumed-start readiness refinement starts a `--resume` execution over the transcript its earlier run left: [before](input-single-path/InputPathReadyResumeMetaBefore.cfg) a queued input is held forever; [after](input-single-path/InputPathReadyResumeMetaAfter.cfg) its own SessionStart admits it while no turn of this run exists, and [the mutant](input-single-path/InputPathReadyResumeNoQuiet.cfg) without that condition submits into a running turn. [Evidence](input-single-path/resume-history.report.md). A daemon restart over that idle session drops the start: [before](input-single-path/InputPathReadyResumeRestartBefore.cfg) the queued input is held forever; [after](input-single-path/InputPathReadyResumeRestartAfter.cfg) the readiness budget ends it retained with one resend ask.

The clear-authority integration added six direct `ClaudeReadiness` / `Spec` configs to the 68 selected at the time. That historical count includes two managed-stash configs retired in #9791. All 74 selected configs ran: 37 GREEN and 37 expected RED, with all 68 pre-extension result sets and 574 existing expected rows preserved. Public source readiness and disk-certificate adoption remain separate: invalid disk proof can retain a public-Ready input before its first key. [Report and charts](input-single-path/clear-authorities.report.md). The earlier 49-config paragraph above records its historical bounded run.

The six `ClaudeReadinessDual*` configs and their independent-public-readiness result above are historical **S2-before at 41ace13c**, not a claim about the latest B1 source. Latest B1 requires a current durable certificate in public readiness. The separate `ClaudeReadinessCurrentClear*` family checks valid/invalid current proof, certificate invalidation after observation before the first key, and the missing-current-certificate guard mutant. Its safety rules and expected rows are distinct; the old DualCoupled RED is not a latest-B1 counterexample. The common clear claim/replay/source-retention projection follows B1 082c77aa. Actual bounded TLC checked S2-before74 (37 GREEN/37 expected RED), B1-before73 (37/36), and the merged readiness selection83 (44/39). Every B1 result set and the six historical Dual result sets are preserved. PermanentUnread is explicitly RED in S2-before and GREEN under the latest B1 common model; its row is not silently retained as an obsolete RED.

The [gateway tenure row](index.d/741-gateway-tenure.md) models a non-preferred node that briefly holds the preferred node's gateway: [before](gateway-lease/GatewayTenureMainHandback.cfg) its history catch-up queues inputs the preferred node handled and the hand-back self-fence leaves them on disk; [the rejected r3 slice](gateway-lease/GatewayTenureR3Handback.cfg) repeats that inside one restart past the heartbeat TTL; [after](gateway-lease/GatewayTenureSlice1Handback.cfg) catch-up waits until the tenure settles. [Report](gateway-lease/gateway-tenure.report.md).

The [injected-frame retention row](index.d/human-frame-retention.md) prunes settled frame evidence once its transcript is gone or idle seven days with no live reader: [before](human-frame-retention/RetentionCurrent.cfg) keeps it forever and drops every channel view on any write; [the time-only mutant](human-frame-retention/RetentionAgeOnly.cfg) prunes a live turn's entry; [after](human-frame-retention/RetentionSurvival.cfg) holds both. [Report](human-frame-retention/frame-retention.report.md).
