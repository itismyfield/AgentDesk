#!/usr/bin/env bash
# deploy-dashboard.sh — Build and deploy dashboard to the release runtime.
# Usage: deploy-dashboard.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SCRIPT_DIR/.." && pwd)"
DASHBOARD_SRC="$REPO/dashboard"
. "$SCRIPT_DIR/lib/dashboard_build_commit.sh"

# Dependencies: install from package-lock.json only when node_modules no longer matches it (same check as deploy-release.sh).
node "$SCRIPT_DIR/check-dashboard-install-state.mjs" "$DASHBOARD_SRC" \
    || bash "$SCRIPT_DIR/install-dashboard-dependencies.sh" "$DASHBOARD_SRC"

# Build
echo "▸ Building dashboard..."
cd "$DASHBOARD_SRC"
DASHBOARD_BUILD_COMMIT="$(_dashboard_build_commit capture "$REPO")" || DASHBOARD_BUILD_COMMIT=""
npm run lint --silent
npm run build --silent
_dashboard_build_commit write "$DASHBOARD_BUILD_COMMIT" "$DASHBOARD_SRC/dist" 2>/dev/null || echo "⚠ dashboard build commit not recorded"
echo "  ✓ Built → $DASHBOARD_SRC/dist/"

ADK_REL="${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}"
DEST="$ADK_REL/dashboard/dist"
DEST_TMP="$ADK_REL/dashboard/dist.new"
DEST_OLD="$ADK_REL/dashboard/dist.old"

# Atomic swap: copy to temp dir, then rename
rm -rf "$DEST_TMP" "$DEST_OLD"
mkdir -p "$DEST_TMP"
cp -r "$DASHBOARD_SRC/dist/." "$DEST_TMP/"

# Verify before swap
if [[ ! -f "$DEST_TMP/index.html" ]]; then
    echo "  ✗ ERROR: index.html missing in staging dir" >&2
    rm -rf "$DEST_TMP"
    exit 1
fi

# Swap: old → dist.old, new → dist (near-atomic on same filesystem)
# dist.old is a rollback backup. Open pages cannot fetch old chunks from it.
rm -rf "$DEST_OLD"
if [[ -d "$DEST" ]]; then
    mv "$DEST" "$DEST_OLD"
fi
mv "$DEST_TMP" "$DEST"

echo "  ✓ Deployed → $DEST/ (atomic swap, previous build kept in dist.old)"
echo "  ✓ index.html present"

echo "Done. Hard-refresh browser to see changes."
