# CI list fragments

Keep new rows in a named `.txt` fragment rather than appending to a shared
base file. These paths are relative to `scripts/ci/`. The readers load the legacy base first, then the fragments in
filename order. Git merges independent fragment files normally; the combined
list rejects duplicate keys rather than silently coalescing them.

| Base | Fragment directory | Row identity |
|---|---|---|
| `test-removal-justifications.txt` | `test-removal-justifications.d/*.txt` | Binary, test or module prefix, removal kind, and optional platform; overlapping scopes are rejected |
| `source_text_guard_allowlist.txt` | `source_text_guard_allowlist.d/*.txt` | Crate and test ID |
| `rust_test_relocations.txt` | `rust_test_relocations.d/*.txt` | Binary and test ID, unique on both the source and destination sides |
| `test_wait_allowlist.txt` | `test_wait_allowlist.d/*.txt` | Repository-relative path |

A relocation row has six fields:

```text
<base binary> <base file> <base test ID> <head binary> <head file> <head test ID>
```

The required `CI list fragment contract` checks syntax and uniqueness across
each base-plus-fragments list and rejects rows added to a legacy base relative
to the comparison commit. To run it directly from the repository root:

```bash
python3 -m scripts.ci.list_fragments --base-ref <comparison-commit>
```

A successful check prints `LIST_FRAGMENTS_OK` with all four row counts. Failure
exits 1 and identifies the invalid input. This check does not rewrite lists,
configure Git attributes, or normalize a merge candidate.

Model expectations are stored per model under `docs/statecharts/expected/`.
The fragment contract validates their shape with the TLC expectation reader;
their contents and transitions still belong to the statechart checks.

`scripts/ci/list_merge_guard.py` (removed) and its custom Git merge driver are
no longer used. New rows go into fragments; edits to the same file use ordinary
Git conflict resolution.
