if run_check guards "shellcheck scripts"; then
if command -v shellcheck >/dev/null 2>&1; then
  shellcheck_jobs="${SHELLCHECK_JOBS:-${SCRIPT_CHECK_INNER_JOBS:-4}}"
  if [[ ! "$shellcheck_jobs" =~ ^[1-9][0-9]*$ ]]; then
    echo "ERROR: invalid shellcheck concurrency '$shellcheck_jobs' (expected positive integer)" >&2
    exit 1
  fi
  # Keep batches small to limit the run time of multi-file ShellCheck invocations.
  find . -name '*.sh' -not -path './target/*' -not -path './.git/*' -print0 |
    xargs -0 -r -n 4 -P "$shellcheck_jobs" shellcheck -S warning
else
  echo "::warning::shellcheck not found; skipping shell script lint"
fi
fi
