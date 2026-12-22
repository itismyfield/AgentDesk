if run_check guards "Repo agent contract files must stay out of git (docs/source-of-truth.md)"; then
git ls-files | grep -E '(^|/)(CLAUDE|AGENTS)\.md$' || true
test -z "$(git ls-files | grep -E '(^|/)(CLAUDE|AGENTS)\.md$' || true)"
fi
