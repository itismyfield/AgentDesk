# Reusing a full CI sweep

CI PR runs the full Linux lib inventory and the same non-lib and ClaudeBinary
doctest commands as CI Main when Rust tests are required. PRs targeting main
and PRs from `land/` use one wave of 12 workers. Other PRs may schedule scope and remaining
workers in parallel after the build. Eligible first attempts disable input-based skips for script
self-tests and publish the audited plan and worker records under the tested
tree SHA. GitHub must report a successful audit, an upload receipt, and green
build, worker, fake E2E (including non-lib tests and doctests), lint and script shard jobs before CI can use a proof.

## CI PR

For same-repository assembly PRs from `stitch/` to `main`, CI skips changed-path
selection and the build and test jobs. The required judge rejects a skipped
selection. Reviewed changes run through the normal gates on the landing PR.

The checkout must be the event's synthetic merge commit with the event base
and head as its parents. The tested tree and the comparison base tree both
have to match a successful run from the same repository. A
comparison base can have a different commit SHA with the same contents.
For example, a stacked PR can rebase onto a squash merge of its lower PR.

A prior run of the same PR and head branch can also supply PR-only results
when both head trees match and each head is based on its corresponding base.
CI PR still checks the current PR cap and pinned gate wiring. It also keeps
the existing macOS compile and Win32 build-token paths. A source from CI Main
or another PR supplies the Linux lib and non-lib sweep only. The current PR
still builds the archive and runs the base comparison, lint, script shards,
and applicable PR-specific checks. A reuse hit publishes no new sweep proof.

New reuse lookups run only on eligible first attempts; fork runs, reruns of the
consumer, and changes to protected CI paths take the normal route. A successful
source run may have been retried: `verify_jobs` resolves the actual attempt of
each required job and `verify_source` checks the worker records against those
attempts. Incomplete, expired, or inconsistent evidence and API failures also
take the normal route.

## CI Main

A push to main runs only `ci-main-build.yml`, which builds the test archives and
uploads `nextest-plan` and `nextest-baseline`. This job has no test workers, so it
plans without fetching historical timings. A successful build alone cannot authorize deployment.
CI Main (`ci-main.yml`) runs on `workflow_dispatch` from main for a deployment
candidate. The run belongs to the main head at dispatch time.

For a dispatch, the verifier checks that GitHub associates the head
commit with a unique merged PR from the same repository. It checks the
landed tree and its first parent's tree against the tested commit and its first
parent. A completed original sweep can also be found by tree when the merged
PR reused an earlier result. Changes to CI paths do not block the main
reuse because the matched tree already contains them.

CI Main independently audits the matched worker execution records as data. It
publishes one `nextest-reused` bundle
before skipping the normal sweep, fake E2E included. The bundle records the original execution
identity, binds the inventory baseline to the landed SHA, and keeps the
original JUnit timings. The baseline is retained for 14 days, and timing
lookup uses the last seven days. Base comparison keeps its exact-SHA lookup,
base rebuild and first-parent ancestor fallback. Commit-specific optional
release census evidence remains tied to the run that produced it.

A cache miss or unsuccessful bundle upload selects the regular CI Main
sweep. On a first dispatch, the build job can reuse the test archives of a
successful `ci-main-build.yml` push to main in the same repository at the exact
checkout SHA. It checks the source run, build identity, archive names and digests
before using any archive. Missing or incompatible artifacts, reruns and
`cold_build` dispatches use a fresh build.

CI Main lists the binaries, plans the 12 workers with current timings and the
current run ID, and runs the full sweep in either case. Only a successful CI Main
result satisfies the deployment gate.

## Rollout measurement

For the first stacked rebase and the next five landing PRs, record the PR
and CI Main run IDs, reuse mode, lookup duration, workflow start and
completion times, merge time and deployment `DEPLOY_BEGIN` time. Count
hits over eligible first attempts in each workflow. Use the required judge
log for a full PR hit, skipped workers with verified proof for a sweep-only
hit, and successful publication with the build skipped for a main hit.

Target a green result within five minutes for the stacked rebase and a
matching-tree main hit. Target an average CI PR duration of at most
46m 46s across the five landing PRs, compared with the 36m 46s pre-rollout
average. For landings with deployments, compare the median merge to
`DEPLOY_BEGIN` with the previous five deployments and target a decrease
of at least 30 minutes. Report CI waiting time, deployment queue time,
and the number of matched deployments.
