# Reusing a full CI sweep

CI PR runs the entire Linux lib inventory and the same non-lib and doctest
commands as CI Main when its Rust lanes are required. Main-target and
`land/` PRs use one wave of 12 workers. Other PRs keep scope-first
execution. Reusable PR runs disable input-based self-test skips in all
script shards. The lib evidence job publishes a plan and worker evidence
indexed by the tree SHA. The verifier requires the proof's full-script
marker and successful shard jobs.

## CI PR

The lookup key is the synthetic PR merge commit's tree SHA. The checkout
must have the event's base and head as its parents. A completed, successful
first attempt of CI PR or CI Main can supply the lib and non-lib sweep.
The comparison base tree must also match. A different base SHA with
identical contents is eligible, including a stacked PR originally based on
the lower PR's branch and then rebased onto its squash merge.

An earlier run of that same PR can also supply the PR-only checks if both
head trees match and both PR heads were based on their respective bases.
CI PR runs the current PR cap and verifies its required gate wiring before
publishing green. A source from CI Main or a different PR supplies only
the sweep. The current PR still runs its base comparison and PR-specific
checks, including checks that need the archived lib build. Fork runs,
reruns, cancelled runs, and changes to the protected CI definitions are
ineligible. A cache hit does not issue a new proof.

## CI Main

On a push to main, CI Main looks up the PR that GitHub associated with the
landed commit. It considers completed, successful first attempts of CI PR
from this repository for that PR's head. If that PR reused a sweep, CI Main
can look up the original proof by tree and verify the comparison base tree.
GitHub's run and job results must
show that the build, every planned worker, evidence audit, non-lib tests,
lint, script shards and required check passed. Forks, reruns, cancelled runs
and PRs that skipped required work fall back to the full main sweep.

The PR plan identifies the synthetic merge commit checked out by CI PR.
CI Main resolves that commit in GitHub, verifies its two parents against
the pre-push main SHA and the merged PR head, and compares its tree SHA with
the landed commit's tree SHA. This supports squash merges with the same
tree. Changes to workflows, actions, runner configuration or checked-in
scripts require a fresh sweep. CI Main independently audits the
first-attempt worker artifacts and treats their contents as data.

Original sweep proofs from both workflows are retained for 7 days.
CI Main publishes one bundle with the baseline and the original
JUnit timings for 14 days. It records the source run and merge commit and
binds the baseline to the landed SHA for comparison only. Base comparison
still looks up the plan for its exact comparison base and keeps its rebuild
and ancestor fallbacks. Timing history still uses a seven-day window and
reads every worker in each producer's plan, including direct CI Main sweeps.

Missing or invalid evidence, a tree or parent mismatch, an API failure,
and an unsuccessful bundle upload all select the normal CI Main sweep.
Manual dispatch also selects the full sweep. A successful reused run is
an ordinary CI Main green for deployment. The PR run retains the original
diagnostics, including any commit-specific release census evidence.

## Rollout measurement

For the first stacked rebase and the next five landing PRs after rollout,
record PR and CI Main run IDs, lookup duration, the reuse mode, workflow
start and completion times, the merge timestamp, and the deployment
`DEPLOY_BEGIN` timestamp. Use the CI required log for a full PR hit, the
verified sweep and skipped Rust worker jobs for a sweep-only hit, and a
successful publication with the build skipped for a CI Main hit. Report
the hit counts over eligible first attempts in each workflow.

The stacked rebase and a matching-tree CI Main hit each target green
within five minutes. The average CI PR duration from workflow start to
completion across the five landing PRs must be at most 46m 46s,
ten minutes above the 36m 46s pre-rollout average. For deployments
triggered by those landings, the median merge-to-`DEPLOY_BEGIN` interval
must fall by at least 30 minutes against the previous five deployed
landings. Report the CI waiting time and deployment queue time separately,
alongside the count of landings with a matching deployment.
