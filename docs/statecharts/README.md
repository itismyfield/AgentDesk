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

## Run

Needs the `statechart` skill (`~/.claude/skills/statechart`, from cursor/plugins pstack), Node 23.6+, Java 11+, and `tla2tools.jar` 1.7.4.

```sh
export TLA2TOOLS=~/.local/share/tla2tools/tla2tools-1.7.4.jar   # sha256 936a2620…050e88
export JAVA=/opt/homebrew/opt/openjdk/bin/java
cd docs/statecharts/session-lifecycle
~/.claude/skills/statechart/scripts/statechart TmuxSession.tla --config TmuxSession.cfg --view tmux.view.mjs --out /tmp/sc-tmux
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

From runner commit `81975c1a9b61f513410c306ca8b987323f9a4432`, both the fairness precheck and TLC receive
`-XX:-BackgroundCompilation` at `--jobs 8` or higher. The CI setting of two jobs keeps the previous JVM flags.

Run the changed checker from the repository root with the original model tree in a fresh directory.
The checked input contains 2,624 sorted configs. Shard 0 contains 328 entries from `selected[0::8]`,
including `input-single-path/I7651RestartBlindRetry.cfg` at zero-based index 102 (816 overall).
The SHA-256 of the shard's root-relative paths, each followed by LF, is
`21c1cef649777525ae26b37bd2cc7e8ba95830ceb8e0d1d4c603c8b910adc9fc`.

```sh
set -e
input=34e86b2d2879d716d73082480532cba371ce35ce
out=$(mktemp -d)
git archive "$input" docs/statecharts | tar -x -C "$out"
unset TLC_ACTIVE_PROCESSOR_COUNT TLC_JIT_THREADS JAVA_TOOL_OPTIONS JDK_JAVA_OPTIONS _JAVA_OPTIONS JAVA_OPTS
export TLA2TOOLS="$HOME/.local/share/tla2tools/tla2tools-1.7.4.jar"
printf '%s  %s\n' 936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88 "$TLA2TOOLS" | sha256sum -c -
/usr/bin/java -version
cat /proc/loadavg
taskset -c 0-8 python3 scripts/ci/statecharts_tlc.py --root "$out/docs/statecharts" \
  --java /usr/bin/java --jar "$TLA2TOOLS" --jobs 8 --shard-count 8 --shard-index 0 \
  --timeout 300 --report-json "$out/tlc.json"
```

The available x86-64 host runs Linux `6.18.33.2-microsoft-standard-WSL2` with 22 online CPUs (0–21)
and OpenJDK 21.0.13.1. Affinity limits the checker and its children to CPUs 0–8.
`/proc/loadavg` still includes other workloads on the shared host. This prevents a direct comparison
with the isolated nine-CPU Linux 6.18.64 VM above.

Sample every 10 s from launch through exit. Keep every sample at or after 120 s with 7–8 live child JVMs.
Alongside the previous columns, count runnable (R) and uninterruptible (D) threads by Java thread name,
for the Python runner and for other processes excluding the sampler. Check the sampled child command lines for
one `-XX:-BackgroundCompilation` before `-cp` and `-workers 1` only on TLC.
Acceptance on the isolated VM requires a raw load1 median of at most 12.00, at least 37.81 cfg/min,
full coverage and no new timeouts or failures. Any repeat of the previous timeout still counts as a failure.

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

The [Claude Herdr watcher completion row](index.d/690-input-single-path-herdr-watcher-completion.md) checks held input delivery after the same-episode soft terminal, including strict deadline deferral, restart, and nonce and file boundaries.

The Claude readiness refinement also checks terminal-free self-compact completion: [before](input-single-path/InputPathReadyCompactNoCompletion.cfg) breaks next-input liveness; [after](input-single-path/InputPathReadyCompactCompletion.cfg) satisfies it. Source, generation, reservation and Unknown-transfer guards remain caller obligations documented in [the readiness report](input-single-path/transcript-readiness.report.md).

AwaitingClear's authenticated, one-use source retirement is refined in
[input readiness](input-single-path/transcript-readiness.design.md#awaitingclear-pre-source-certificate),
including restart, forged proof, cursor loss and split-publication counterexamples.

The #8080/#8114 readiness merge keeps clear retirement/consumption and pre-source Pending/modal-watch as separate Mode projections. The bounded integration check preserves both parent result sets (42 and 40 cfg) in 49 merged ReadinessSpec cfg: 27 GREEN and 22 expected RED, with no expected-rule changes. This check does not replace the wider changed-model CI selection; the separate 83 Herdr busy/source/reobserve/cold-Idle cfg and their expected rows remain byte-identical.

The resumed-start readiness refinement starts a `--resume` execution over the transcript its earlier run left: [before](input-single-path/InputPathReadyResumeMetaBefore.cfg) a queued input is held forever; [after](input-single-path/InputPathReadyResumeMetaAfter.cfg) its own SessionStart admits it while no turn of this run exists, and [the mutant](input-single-path/InputPathReadyResumeNoQuiet.cfg) without that condition submits into a running turn. [Evidence](input-single-path/resume-history.report.md). A daemon restart over that idle session drops the start: [before](input-single-path/InputPathReadyResumeRestartBefore.cfg) the queued input is held forever; [after](input-single-path/InputPathReadyResumeRestartAfter.cfg) the readiness budget ends it retained with one resend ask.

The managed idle-stash readiness refinement keeps a person draft intact through the existing C-s round trip: [before](input-single-path/InputPathReadyManagedStashBefore.cfg) breaks queued-input liveness; [after](input-single-path/InputPathReadyManagedStashAfter.cfg) preserves the draft and sends once after current source readiness. [Evidence](input-single-path/readiness-managed-stash.report.md).

The clear-authority integration adds six direct `ClaudeReadiness` / `Spec` configs to the merged dependency selection of 68 (including both managed-stash configs). All 74 selected configs ran: 37 GREEN and 37 expected RED, with all 68 pre-extension result sets and 574 existing expected rows preserved. Public source readiness and disk-certificate adoption remain separate: invalid disk proof can retain a public-Ready input before its first key. [Report and charts](input-single-path/clear-authorities.report.md). The earlier 49-config paragraph above records its historical bounded run.

The six `ClaudeReadinessDual*` configs and their independent-public-readiness result above are historical **S2-before at 41ace13c**, not a claim about the latest B1 source. Latest B1 requires a current durable certificate in public readiness. The separate `ClaudeReadinessCurrentClear*` family checks valid/invalid current proof, certificate invalidation after observation before the first key, and the missing-current-certificate guard mutant. Its safety rules and expected rows are distinct; the old DualCoupled RED is not a latest-B1 counterexample. The common clear claim/replay/source-retention projection follows B1 082c77aa. Actual bounded TLC checked S2-before74 (37 GREEN/37 expected RED), B1-before73 (37/36), and the merged readiness selection83 (44/39). Every B1 result set and the six historical Dual result sets are preserved. PermanentUnread is explicitly RED in S2-before and GREEN under the latest B1 common model; its row is not silently retained as an obsolete RED.

The [gateway tenure row](index.d/741-gateway-tenure.md) models a non-preferred node that briefly holds the preferred node's gateway: [before](gateway-lease/GatewayTenureMainHandback.cfg) its history catch-up queues inputs the preferred node handled and the hand-back self-fence leaves them on disk; [the rejected r3 slice](gateway-lease/GatewayTenureR3Handback.cfg) repeats that inside one restart past the heartbeat TTL; [after](gateway-lease/GatewayTenureSlice1Handback.cfg) catch-up waits until the tenure settles. [Report](gateway-lease/gateway-tenure.report.md).

The [injected-frame retention row](index.d/human-frame-retention.md) prunes settled frame evidence once its transcript is gone or idle seven days with no live reader: [before](human-frame-retention/RetentionCurrent.cfg) keeps it forever and drops every channel view on any write; [the time-only mutant](human-frame-retention/RetentionAgeOnly.cfg) prunes a live turn's entry; [after](human-frame-retention/RetentionSurvival.cfg) holds both. [Report](human-frame-retention/frame-retention.report.md).
