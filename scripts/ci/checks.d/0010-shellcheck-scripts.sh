if run_check guards "shellcheck scripts"; then
if command -v shellcheck >/dev/null 2>&1; then
  # Keep batches small to limit the run time of multi-file ShellCheck invocations.
  find . -name '*.sh' -not -path './target/*' -not -path './.git/*' -print0 |
    xargs -0 -r -n 4 -P 4 shellcheck -S warning
else
  echo "::warning::shellcheck not found; skipping shell script lint"
fi
fi
