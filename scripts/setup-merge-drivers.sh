#!/usr/bin/env bash
# Register merge drivers in this clone (also invoked by scripts/setup-hooks.sh).
set -euo pipefail

if (( $# )); then
  echo "Usage: $0" >&2
  exit 2
fi

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

cd "$PROJECT_ROOT"

# %O ancestor, %A ours (result written here), %B theirs, %P repo-relative path.
git config --local merge.regen-inventory.name \
  "regenerate committed inventory docs from the merged tree (#4724)"
git config --local merge.regen-inventory.driver \
  "bash scripts/git-merge-regen-inventory.sh %O %A %B %P"

chmod +x scripts/git-merge-regen-inventory.sh

echo "Registered git merge driver: regen-inventory"
echo "  name   = $(git config --local merge.regen-inventory.name)"
echo "  driver = $(git config --local merge.regen-inventory.driver)"
