#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SCRIPT_DIR/.." && pwd)"
DASHBOARD_DIR="$REPO/dashboard"

bash "$SCRIPT_DIR/check-dashboard-toolchain.sh" "$REPO"

bash "$SCRIPT_DIR/install-dashboard-dependencies.sh" "$DASHBOARD_DIR"

cd "$DASHBOARD_DIR"

echo "==> Dashboard security audit (high+)"
# High/critical dashboard advisories fail CI unless their GHSA id is listed in
# dashboard/audit-allowlist.json with a reason and a revisit condition; listed
# ones are reported as warnings. DASHBOARD_AUDIT_WAIVER (a short documented
# reason, echoed into the CI log) still downgrades every remaining finding.
audit_status=0
audit_json="$(mktemp)"
npm audit --json > "$audit_json" || true
node - "$audit_json" "$DASHBOARD_DIR/audit-allowlist.json" <<'JS' || audit_status=$?
const fs = require("fs");
const [auditPath, allowPath] = process.argv.slice(2);
const report = JSON.parse(fs.readFileSync(auditPath, "utf8"));
if (!report.vulnerabilities) {
  console.error(report.error?.summary ?? "npm audit returned no report");
  process.exit(1);
}
const allowed = new Map(JSON.parse(fs.readFileSync(allowPath, "utf8")).advisories.map((a) => [a.id, a]));
const blocking = new Set();
for (const [pkg, vuln] of Object.entries(report.vulnerabilities)) {
  for (const via of vuln.via) {
    if (typeof via !== "object" || !["high", "critical"].includes(via.severity)) continue;
    const id = via.url.split("/").pop();
    const entry = allowed.get(id);
    if (entry) console.log(`::warning::allow-listed ${id} (${pkg}) — ${entry.reason} Revisit: ${entry.revisit}`);
    else blocking.add(`${via.severity} ${id} ${pkg}: ${via.title}`);
  }
}
for (const line of blocking) console.error(line);
process.exit(blocking.size > 0 ? 1 : 0);
JS
rm -f "$audit_json"
if [ "$audit_status" -ne 0 ]; then
  if [ -n "${DASHBOARD_AUDIT_WAIVER:-}" ]; then
    echo "::warning::Dashboard high/critical npm audit findings WAIVED — reason: ${DASHBOARD_AUDIT_WAIVER}" >&2
  else
    echo "Error: dashboard npm audit found high/critical advisories." >&2
    echo "       Upgrade the affected dependency, list its GHSA id in dashboard/audit-allowlist.json" >&2
    echo "       with a reason and a revisit condition, or waive every finding with a documented reason:" >&2
    echo "       DASHBOARD_AUDIT_WAIVER='<reason>' ./scripts/verify-dashboard.sh" >&2
    exit "$audit_status"
  fi
fi

echo "==> Dashboard build"
npm run build

echo "==> Dashboard test"
npm test
