# Three-way list merge driver

`scripts/ci/list_merge.py` merges these files three ways and keeps their rows
sorted by key.

| List | Row key and sort order |
|---|---|
| `scripts/ci/test-removal-justifications.txt` | Binary and test name or prefix, removal kind, then platform scope |
| `scripts/ci/source_text_guard_allowlist.txt` | Crate and test ID |
| `scripts/ci/rust_test_relocations.txt` | Source binary and test ID, with unique destination IDs per binary |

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
the reasons even when neither parent edited the list.

Run `bash scripts/setup-merge-drivers.sh` once per clone to register the
`agentdesk-list` Git driver. In an unregistered clone, landing regeneration
can reconstruct the same lists from the merge inputs.

For a landing PR, merge the target into the branch before publishing its head.
Run `bash scripts/landing/merge_pr_base.sh origin/main` from the PR worktree,
or use the landing regeneration helper that calls it. GitHub computes the PR
merge before the Actions runner starts. When the PR branch contains the target
commit, a clone without the driver can build the same candidate tree.
