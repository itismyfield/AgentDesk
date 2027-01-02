# Code Comment Policy

New code comments are prohibited across the repository. Explain rationale and
context in commit messages, PR descriptions, and issues instead.

## Allowed Exceptions

Only three kinds of comments may be added:

- `SAFETY:` justifications required for `unsafe` blocks.
- License and copyright notices.
- Tool-consumed markers registered in [`scripts/comment_markers.txt`](../../scripts/comment_markers.txt)
  (and CLI doc attributes read by `clap` or `poise` code generation).

Write any allowed exception comment or required doc-comment in English. Do not
bulk-translate existing comments, because doing so pollutes `git blame`.

## CI Enforcement

CI enforces this rule on added diff lines in Rust (`.rs`) and TypeScript
(`.ts`, `.tsx`) files through
[`scripts/ci/checks.d/0670-new-production-file-comment-ratio-gate.sh`](../../scripts/ci/checks.d/0670-new-production-file-comment-ratio-gate.sh)
(`scripts/check_new_file_comment_ratio.py` and `scripts/strip_comments.py`).
User-facing strings and messages are out of scope.
