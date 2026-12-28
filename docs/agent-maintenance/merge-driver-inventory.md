# Inventory Docs Merge Driver (`regen-inventory`)

The local driver resolves inventory and API catalog conflicts. Review the merged result against the merged source.

## One-time developer setup (REQUIRED)

A merge-driver assignment in `.gitattributes` is **inert** until the driver
command is registered in your local git config. Run once per clone:

```bash
bash scripts/setup-merge-drivers.sh
```

This is also invoked by `bash scripts/setup-hooks.sh`, so if you already ran the
hooks bootstrap you are covered. Verify with:

```bash
git config --local --get merge.regen-inventory.driver
# → bash scripts/git-merge-regen-inventory.sh %O %A %B %P
```

## What it covers

See [`.gitattributes`](../../.gitattributes) for the covered files. The driver runs `git merge-file` first and keeps a clean three-way merge. On conflict, [the driver](../../scripts/git-merge-regen-inventory.sh) handles two formats.

- For the route and worker inventories it regenerates Markdown from the working tree. If generation fails, resolve the conflict manually.
- For `docs/data/api-endpoints.json` it merges entries by HTTP method and path. Resolve conflicting edits to the same endpoint manually.

## Reviewing the result

Git can invoke the driver before all merged sources reach the working tree. Check regenerated inventories after the merge. See the [generated docs policy](../generated/README.md) for pre-push behavior, CI checks and refresh commands.

## Integration step: who guarantees freshness, and how

This section owns the *merge-time* half of the contract that the sections above
describe from the git-driver side. It is the named alternative guarantee for
per-PR gates that are deliberately pinned to immutable inputs.

### Per-PR verification is base-pinned on purpose

A required PR context verifies the immutable synthetic merge `candidate`
provided by `github.sha`, with the checkout required to equal that SHA.
`scripts/giant_file_progress.py::pr_comparison_base` requires exactly two ordered
parents: the candidate's comparison base first, and the event's exact PR head
second. The event's `pull_request.base.sha` can lag that first parent (as in
#5904/#5905). Equality is accepted directly; a different event base must be an
ancestor of the comparison base. Rewinds, unrelated histories, unavailable
objects and Git errors fail closed. The candidate is trusted as GitHub's event
input; this check does not independently reconstruct its merge tree.

Archives, diffs, size warnings and debt accounting all use the candidate's
actual first parent, so another PR's intervening changes cannot be credited or
charged to this PR. Evidence preserves the original `event_base_sha` separately
from `comparison_base_sha` / `merge_first_parent`; `base_tree` belongs to the
comparison base. Malformed provenance is rejected before the evaluator archives
or scans inventory, with the observed event and parent IDs retained in failure
evidence. This does not move the evaluator ahead of earlier CI script checks.

No live `origin/main` lookup or fetch participates in this verdict. Moving that
ref later cannot invalidate the same immutable candidate. A different candidate
needs its own verification, and merge-time freshness remains the integrator's
separate responsibility below.

### The freshness guarantee lives at the merge step

There is **no merge queue** on this repository (no ruleset, and no workflow
carries a `merge_group` trigger), so nothing automatically re-verifies a
candidate against the latest `main`. The guarantee is therefore procedural, and
a single orchestrator owns it end to end:

1. **One integrator.** One orchestrator performs integration and merge for the
   batch. Contributors do not self-merge into `main`.
2. **Build the final candidate.** Immediately before merging, run
   `gh pr update-branch` so the PR's candidate sits on top of current `main`.
3. **Re-pass on that candidate.** Merge only after the **required contexts pass
   on that final candidate**. A green run from an earlier candidate is not a
   merge authorization.
4. **A changed candidate voids the previous evidence.** If `main` moves again
   between step 2 and the merge, the candidate is a different artifact: repeat
   steps 2-3. Never carry the previous candidate's CI result forward as
   approval for the new one.
5. **Reuse review; re-review what integration changed.** Source review of a PR
   whose own commits did not change is reused as-is. Re-review is scoped to
   what integration actually altered: conflict resolutions, and any shared
   contract the merge touched (public signature, DB schema, gate semantics,
   generated-doc surface).

### Why "I just checked `main`" is not the guarantee

Reading `main` immediately before merging leaves the entire lookup→merge window
open; another integrator can land in it. What actually closes the race is step
3 — **the re-pass on the final candidate**, which is the artifact being merged —
not how recently `main` was queried. Evidence supports this because
`scripts/giant_file_progress.py` attributes every record to its own candidate
(`merge_sha`, `merge_first_parent`, `head_sha`, `event_base_sha`,
`candidate_tree`), so a stale result cannot be silently read as covering a
newer candidate.
