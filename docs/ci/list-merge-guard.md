# Three-way list merge guard API

The stable entry point is `scripts/ci/list_merge_guard.py`. It owns syntax,
duplicate/scope, three-way and sorted-order checks for these files.

| List | Row key and sort order |
|---|---|
| `scripts/ci/test-removal-justifications.txt` | Binary and test name or prefix, removal kind, then platform scope |
| `scripts/ci/source_text_guard_allowlist.txt` | Crate and test ID |
| `scripts/ci/rust_test_relocations.txt` | Source binary and test ID, with unique destination IDs per binary |
| `scripts/ci/test_wait_allowlist.txt` | Repository-relative path |

The guard also checks the three-way result for the configs registered under
`docs/statecharts/expected/`. It validates and compares the merged cfg, module
and rule sets using the TLC checker's expectation reader.

In `scripts/ci`, put Rust test moves in the `rust_test_relocations`
subdirectory, one six-field row per `.txt` file. Use the lowercase SHA-256 of the UTF-8 string
`<base binary> <base test ID>` (one space, no newline) as the filename stem.
For example, `printf '%s' 'agentdesk old::tests::keeps_config' | shasum -a 256`
prints the stem. Use this field order.

```text
<base binary> <base file> <base test ID> <head binary> <head file> <head test ID>
```

`rust_test_sources.py removed` reads the historical list and the per-test
files together. Each source ID and each destination ID must be unique within
its binary. Git merges independent records as ordinary files during landing.
The guard checks the resulting files against the parent branches and validates
their names and rows together with the historical list.

The driver combines additions, coalesces identical rows, and drops a base key
if either side deletes it, including when the other side edits that row.
Different edits to the same surviving key require manual resolution on the source
branches.

Write new test removal and ignore reasons in `scripts/ci/test-removals/<slice-name>.txt`.
Base comparison reads these files alongside the historical list. Identical lines
in different files count once. Landing deletes a file only when all its reasons
have expired. It still prunes the historical list row by row.

Landing regeneration also clears unscoped removal reasons for tests absent from
both the merge base and the merged sources on Linux, macOS and Windows. It checks
the reasons even when neither parent edited the list. A PR head can contain the
driver's exact merge or the regenerated list. The guard checks missing reasons
against the supplied base and result directory or tree. If it cannot establish
absence, it requires the row. Extra and modified rows still fail.

```bash
python3 "$merged/scripts/ci/list_merge_guard.py" --base "$merge_base" --ours "$ours" --theirs "$theirs" --merged "$merged" --repo "$merged"
```

| Input | Contract |
|---|---|
| `--base SHA` | The unique Git merge-base of `--ours` and `--theirs`, not an older event base. |
| `--ours SHA` | The actual first-parent commit used by the merge. |
| `--theirs SHA` | The actual second-parent commit used by the merge. |
| `--merged DIR_OR_TREE` | An existing directory containing the result lists, or a Git tree-ish (including a tree OID). A directory wins if both interpretations exist. |
| `--repo DIR` | The Git object store used for the three refs and an optional result tree. Defaults to the current directory. |
| `--normalize` | Optional: after every semantic check passes, sort a directory result and move comments into its header. Tree results are read-only and reject this option. |

| Exit | Meaning |
|---|---|
| 0 | All four lists and the model expectations pass their checks. |
| 1 | List contract violation: malformed list, duplicate/overlapping key, conflicting edits, resurrection, missing/extra/changed row, or unsorted result. |
| 2 | Input error: invalid arguments/refs, wrong or ambiguous merge-base, invalid PR candidate provenance, missing/unreadable list, decoding error or Git failure. |

Default operation reads inputs without changing the worktree, index or refs.
Both 1 and 2 block landing; callers must preserve the distinction in logs.
The legacy positional `MERGE_BASE OURS THEIRS --repo DIR [--result REF]` form
remains available, with the same exit codes.

An old branch may lack the entry point. Callers can check
`[ -f "$merged/scripts/ci/list_merge_guard.py" ]` and skip only when it is absent.
A present entry point that returns nonzero must never be skipped.
Run `bash scripts/setup-merge-drivers.sh` once per clone to register the
`agentdesk-list` Git driver. In an unregistered clone, landing regeneration
can reconstruct the same lists from the merge inputs. The guard still rejects
a result that resurrects a deleted row.

For a landing PR, merge the target into the branch before publishing its head.
Run `bash scripts/landing/merge_pr_base.sh origin/main` from the PR worktree,
or use the landing regeneration helper that calls it. GitHub computes the PR
merge before the Actions runner starts. When the PR branch contains the target
commit, a clone without the driver can build the same candidate tree.

After rollout, use a fresh clone on the Mac landing host and a PR with both
sides editing the same list rows. Record the landing helper exit status, the
prepared head and target SHAs, and the tree from
`git merge-tree --write-tree <target> <prepared-head>` in a second unregistered
clone. Pass when the helper and `merge-tree` both exit 0, the result tree equals
the prepared head's tree, and GitHub's required checks pass on that PR head
with `LIST_MERGE_GUARD_OK lists=4`.

Protected function hashes in `scripts/check_legacy_supervision_census.py`
require a reviewed change to the pin. Git and landing regeneration leave
conflicting edits to those pins for manual resolution.

For a tree result, test the same fixed path with
`git -C "$repo" cat-file -e "$tree:scripts/ci/list_merge_guard.py"` instead of a
filesystem check.

The required contracts runner uses `--ci`. For PRs it reads `GFP_CANDIDATE_SHA`,
`GFP_BASE_SHA` and `GFP_HEAD_SHA`, pins the candidate to checked-out HEAD, and
uses the shared `scripts/ci/merge_candidate.py` provenance contract. Exactly two
ordered parents, the event head as second parent and event-base ancestry of the
first parent are required. The validated first parent supplies OURS. Non-PR
checks use HEAD for all three refs to validate the current lists.

The committed deletion/modification fixture is
`tests/fixtures/list_merge/delete-modify/`. Its production-shell and local-API
test creates real base/ours/theirs commits with union attributes and expects
the legacy Git union merge to resurrect a deleted row. Both guard callers
return 1 with `unexpected keys`:

```bash
python3 -m unittest -v tests.test_list_merge_guard.CandidateProvenanceTest.test_delete_modify_fixture_is_rejected_by_production_shell
```
