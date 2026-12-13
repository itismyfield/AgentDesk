if run_check cargo "Check generated documentation at PR head"; then
if [[ ${GFP_EVENT_NAME:-} == pull_request ]]; then
(
  worktree="$RUNNER_TEMP/landing-regen-head"
  if [[ ! -e "$worktree" && ! -L "$worktree" ]] &&
     git worktree list --porcelain | grep -Fx "worktree $worktree" >/dev/null; then
    git worktree remove "$worktree"
  fi
  git worktree add --detach "$worktree" "$GFP_HEAD_SHA"
  trap 'git worktree remove --force "$worktree"' EXIT
  "$PYTHON" scripts/landing/regen_after_merge.py --check --pr-head \
    --worktree "$worktree" --artifact-dir target/landing-regen
)
fi
fi
