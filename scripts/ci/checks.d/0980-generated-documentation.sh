if run_check e2e "Check generated documentation at PR head"; then
if [[ ${GFP_EVENT_NAME:-} == pull_request ]]; then
(
  worktree="${RUNNER_TEMP:+$RUNNER_TEMP/landing-regen-head}"
  if [[ -z "$worktree" ]]; then
    worktree=$(mktemp -d "${TMPDIR:-/tmp}/landing-regen-head.XXXXXX")
  elif [[ ! -e "$worktree" && ! -L "$worktree" ]] &&
     git worktree list --porcelain | grep -Fx "worktree $worktree" >/dev/null; then
    git worktree remove "$worktree"
  fi
  git worktree add --detach "$worktree" "$GFP_HEAD_SHA"
  trap 'git worktree remove --force "$worktree"' EXIT
  mkdir -p target/landing-regen
  artifact_dir=$(mktemp -d target/landing-regen/attempt.XXXXXX)
  "$PYTHON" scripts/landing/regen_after_merge.py --check --pr-head \
    --worktree "$worktree" --artifact-dir "$artifact_dir"
)
fi
fi
