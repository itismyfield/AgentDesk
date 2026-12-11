#!/usr/bin/env bash
# Run from the PR worktree before publishing its head.
set -euo pipefail

base=${1:?usage: merge_pr_base.sh BASE_REF}
bash scripts/setup-merge-drivers.sh --lists-only
exec git merge --no-edit -q -- "$base"
