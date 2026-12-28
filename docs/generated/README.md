# Generated Docs Drift Policy

Generated docs drift means a committed generated report no longer matches the
current source tree. Drift is allowed to surface as a warning on pull requests;
it should not block ordinary feature work unless the change is specifically
about the generated report or its generator.

## Current Policy

- `module-inventory.md` and `giant-file-registry.md` are deliberately untracked
  checkout-local views. Generate them before reading them; CI does so before
  maintenance checks. Their absence from git is what removes production-line
  churn from concurrent PR merges (#4724).
- The top-level module map in the architecture guide is available through
  `python3 scripts/generate_inventory_docs.py --top-level-map`. The command
  renders Markdown from the current checkout. Inventory regeneration also
  validates that every top-level `src/` entry has a purpose description.
- PR CI in `.github/workflows/ci-pr.yml` does not hard-block solely on
  inventory-doc markdown freshness drift.
- `ci-pr.yml` and `ci-main.yml` run `scripts/ci-script-checks.sh`, which runs
  `GFP_REFRESH_DOCS=1 python3 scripts/giant_file_progress.py` via
  `scripts/ci/checks.d/0820-generate-inventory-docs-refresh-workspace-gate-source-of-tru.sh`
  in the CI workspace (rather than invoking `generate_inventory_docs.py`
  directly). That keeps downstream maintainability checks on the current
  generated view, but generic committed markdown freshness drift is not the hard
  failure and does not need to be committed in unrelated PRs.
- `ci-nightly.yml` regenerates all inventory views, then reports drift only for
  the tracked outputs: `ARCHITECTURE.md`, route inventory, and worker inventory.
  The warning points to the daily landing bundle; no separate PR is opened.
- `python3 scripts/audit_maintainability.py --check` is still allowed to fail
  for configured hard or baseline maintainability gates. The warning-only drift
  policy applies to the committed markdown report freshness, not to new
  maintainability violations.
- `scripts/generate_inventory_docs.py` is still allowed to hard-fail on
  unreadable source inputs, malformed registry documents, or top-level
  architecture map parse errors. Giant registration, owner/deadline/issue
  fields and size growth are warnings, including newly crossing the giant
  threshold. Those planning warnings do not require a repair commit.
- For changes to source files, generators or tracked reports, the local
  `.githooks/pre-push` hook runs the inventory, environment and CLI generators.
  A generator failure stops the push. The hook leaves the refreshed files
  in the working tree without comparing them to HEAD.
- Do not re-introduce a hard PR gate solely because generated docs drifted.

## Rationale

The previous hard gate created CI backlog because contributors had to refresh
large generated reports even when their changes did not depend on those reports.
That cost was disproportionate to the review value. Generated docs are useful
for navigation and periodic architecture review, but most PRs should not have to
carry mechanical report churn.

## Refresh Path

The first landing bundle of the day runs `scripts/landing/regen_after_merge.py`
and includes changed outputs in the bundle. No landing means no scheduled
refresh. A failed regeneration can be retried by the next bundle.

`docs/generated/maintainability-audit.md` is refreshed intentionally with
`python3 scripts/audit_maintainability.py --write-report` when maintainability
rules, baselines, or report text change. CI also uploads the structured audit
artifact from the current run, so stale committed markdown should not be treated
as a reason to hard-fail unrelated PRs.

## When to Regenerate Locally

Regenerate locally when the PR itself changes route or module structure and the
updated report would help reviewers inspect the diff, or when the PR changes the
generator, maintainability rules, baselines, or report wording.

Commands:

- `python3 scripts/generate_inventory_docs.py`
- `python3 scripts/generate_env_reference.py`
- `python3 scripts/generate_cli_reference.py`
- `python3 scripts/audit_maintainability.py --write-report`

Search terms: generated docs drift, generated-docs drift, inventory docs drift,
maintainability audit drift.
