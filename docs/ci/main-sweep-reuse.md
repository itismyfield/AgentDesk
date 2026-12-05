# Reusing a full CI sweep

CI PR runs the entire Linux lib inventory and the same non-lib and doctest
commands as CI Main when its Rust lanes are required. Both use one wave of
12 workers. The lib evidence job publishes a plan and worker evidence
indexed by the tree SHA.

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
