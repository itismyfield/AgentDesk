# Nightly failure notification and readiness (#6006)

`Main CI Triage` receives completed `CI Main` and `CI Nightly` runs. Both the
workflow and helper require the trusted repository and `main`. Main keeps its
push/streak/recovery policy. Nightly accepts schedule or workflow_dispatch and
records each completed workflow failure, including runner shutdowns, without
fetching logs. This happens after the whole workflow completes, not immediately
when its first job fails. Cancellation makes no writes.

A failure comment also counts the consecutive failed nightly runs on main back to
the last pass, from one page of run history (cancelled/skipped/neutral runs
neither count nor break the streak; failure/timed_out/startup_failure count). A
failed or malformed history read, or any other conclusion before the last pass,
prints `unavailable`, never a number. A completed pass closes the open canonical issue with a green
marker comment, so an open issue always means "nightly is red now" and the next
failure is a reopen, not one more comment under a standing red. A pass handled
after a newer recorded failure leaves the issue open; a failure older than a
recorded pass is commented without reopening. Run ID, then attempt, orders them.
A newer pass on a closed issue rewrites a single green marker line inside the folded issue
details instead of commenting, so a later rerun of an older run (same ID, higher
attempt) that fails cannot reopen it and closed issues gain no daily comment.

Nightly creates `야간 검사에서 발견한 실패를 해결한다` and also recognizes the old
title `[ci-red] CI Nightly 실패(main)`. Both titles require the exact marker
`<!-- agentdesk:ci-nightly:main -->` on its own line. New issues keep it in the folded details.

[CI Main](release-gates.md) creates `기본 브랜치에서 반복해서 실패한 검사를 복구한다`
and identifies each failure by the folded `CI Main ID: <identifier>` line on a
`ci-red` issue. It still reads the old title `[ci-red] <identifier> 실패 (main)`.
Nightly tracks its own recovery. The issue body and every comment page are checked for an exact-line marker
containing repository, upstream run ID and upstream run_attempt. Triage's own
attempt is irrelevant. A first create includes its marker in the body; subsequent
failures include theirs in a comment. Keep these markers when editing the issue.

Closed issues are included: an old marker means no writes; a new failure reopens
before commenting. A replay of a pass whose comment landed but whose close failed
only closes. Ambiguous candidates, malformed responses and GitHub API errors
fail the triage job. If a write was applied but its response failed, rerunning
reads persisted state first. Lookup/write is not a transaction or exactly-once
promise. Marker deletion and manual concurrent edits require operator inspection.

Only eligible nightly failure jobs enter a fixed concurrency group with
`cancel-in-progress: false` and `queue: max`. GitHub currently documents up to 100
pending runs; full queues can cancel additional jobs. Queue entry order is not
upstream event order. See [GitHub concurrency documentation](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency).
Cancelled/error triage runs or missing upstream run/attempt markers require manual
comparison and rerunning the corresponding triage run. No automatic reconciliation
is provided. Local actionlint 1.7.12 rejects `queue`; this schema lag is not a
successful lint result. The setting must also be verified on GitHub after merge.

GitHub recording is mandatory. AgentDesk immediate sync uses the existing route
as best-effort, with a 5-second connect and 15-second total timeout. A replay does
not repeat labels, issue writes or sync POSTs, even after sync failure. Check actual
AgentDesk receipt separately; use the normal repository sync operation to recover
a missed immediate sync. A green mock or GitHub issue is not receipt evidence.

On 2026-09-20, run 35533824414 (63b27abc1e5025783d629f20d393aad27e07564e)
failed its PostgreSQL cargo step at 20:00:01 UTC after starting at 19:55:06 UTC,
with exit 143 and a runner shutdown signal during compilation. The 30-minute
step timeout was not reached. These facts do not establish OOM or shutdown cause.
The inspected 2026-09-13–20 window contains eight failed runs, not 100 days.
macOS, Windows and Playwright failures are separate unresolved observations.

Keep #6006 open (`Refs #6006`) until actual schedule/dispatch delivery is recorded
separately, upstream attempt replay is checked, shutdown cause is established,
and PostgreSQL readiness, compilation, selected tests/results/skips and the
required complete nightly lanes are observed. This notification change does not
change PostgreSQL filters, profiles, timeouts or repair those other failing lanes.

## N1 mitigation: profiles and macOS tmux (Refs #6006)

`full_macos`, `full_windows`, `rust_build`, `postgres_full` and `relay_authority_mutations_full`
set both `CARGO_PROFILE_DEV_DEBUG` and `CARGO_PROFILE_TEST_DEBUG` to `"0"` at job level.
This aligns their debug-information settings with Main/PR, reducing build/link
work at the cost of native backtrace detail. Panic/assertion text remains.
The native Windows lib tests run through `scripts/ci/nextest-native.sh`.
The macOS job runs non-PG, non-lib targets while its lib build is paused for
hosted-runner memory pressure (#6082). The one exception is the `adk-runtime`
test `mac_reads_the_start_of_another_users_process`, run by exact name.
macOS installs tmux and prints `tmux -V`; three historical failures directly
reported missing tmux, two were inferred. Inspect all five, not a promised 55→50.

Selectors, direct foreground Cargo statements, false-positive replay, runners,
timeouts, registry/git-only cache, baselines and required contexts are unchanged.
Both Cargo extractors must retain their full inventories: a generic wrapper can
vanish from target-integrity extraction while membership still sees a substring.
The focused regression module is in the PR/Main script-check aggregate, not the
Nightly inline scripts job. No new required context or guard pin is introduced.

The captured PG 143 occurred about five minutes into a 30-minute compile step,
before tests; its cause is UNKNOWN. Debug-off is mitigation, not proof of OOM or
causal identity with #4245. Workflow-red counts are not days or PG-failure counts;
the Windows timings are not an isolated 3.7× debuginfo experiment. Repeated
warnings do not establish link units or compiler phases. A build banner or a
static inventory count does not establish PG test execution/readiness.

Notification #6080/#6082/card/replay is already complete. Root will observe one
post-merge Nightly at its exact SHA/run/attempt using the event-only watch.
Require actual PG startup/readiness, compilation and selected per-target test
results; legitimate zero-selected auxiliary targets are not themselves failure.
Report PG separately from overall Nightly. B/C/E are outside N1, not dependent
on one another; the old Windows residual is not current after #6081. #6006 stays OPEN.

### Opt-in boundary-only diagnostics (reduced N1 observation objective)

`resource_diagnostics` is a default-false boolean, enabled only by explicit
workflow_dispatch. The PG step takes bounded foreground snapshots before Cargo
and from its EXIT handler; there is no periodic sampler or long-lived child.
Cargo stays direct and executes once. EXIT captures its status first and preserves
0/101/130/143 even if directory publication or diagnostics fail. The separately
gated, non-advisory verifier runs before service stop with a one-minute timeout.

Each of the two snapshots is streamed and flushed independently to an owned file,
with run/attempt/SHA, UTC/monotonic time, sequence/phase and final owner status.
Host memory/swap, workspace/target and runner-temp filesystems, and narrow Docker
stats for `POSTGRES_SERVICE_CONTAINER` (empty means `agentdesk-postgres`) are required.
A non-cancellation failure also collects only the container's selected State fields.
Probe capture and cleanup are bounded, and only each probe's own process group is
terminated. Errors remain errors; the verifier never labels partial fields complete.
Verification bounds: `State.Status` must belong to the documented `docker container ls`
vocabulary; an unfamiliar label is still recorded verbatim but is never complete evidence.
`State.ExitCode` deliberately keeps the nonnegative-integer policy, because its domain is
the container's rather than the shell owner's; no `0..255` or other undocumented bound is
imposed. `measured_path` must be `requested_path` or one of its lexical POSIX parents,
reproducing the collector's nearest-existing-ancestor fallback without `resolve()`, `stat()`
or the current runner environment, so exported evidence stays checkable after paths vanish.

This cannot observe pressure during compilation, transient peaks, or the last
minutes before a runner disappears. SIGKILL/host loss can remove the EXIT snapshot;
a missing boundary is incomplete/unknown. Even two valid boundaries do not prove
resources were adequate between them. Container OOMKilled concerns that container,
not Cargo's host. This trades mid-run 143-investigation evidence for a smaller,
coherent implementation while retaining profile mitigation and real PG execution.
Root must accept this reduced objective before shipping and the one actual dispatch.
