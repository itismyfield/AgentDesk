#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SCRIPT_DIR/.." && pwd)"
DASHBOARD_DIR="$REPO/dashboard"

bash "$SCRIPT_DIR/check-dashboard-toolchain.sh" "$REPO"

bash "$SCRIPT_DIR/install-dashboard-dependencies.sh" "$DASHBOARD_DIR"

cd "$DASHBOARD_DIR"

echo "==> Dashboard security audit (high+)"
# High/critical advisories fail CI unless dashboard/audit-allowlist.json lists
# their GHSA id and package with a reason and a revisit condition; those are
# reported as warnings. A missing or malformed list fails the gate.
audit_json="$(mktemp)"
npm audit --json > "$audit_json" || true
audit_status=0
node - "$audit_json" "$DASHBOARD_DIR/audit-allowlist.json" <<'JS' || audit_status=$?
const fs = require("fs");
const [auditPath, allowPath] = process.argv.slice(2);
const read = (path, what) => {
  try {
    return JSON.parse(fs.readFileSync(path, "utf8"));
  } catch (error) {
    console.error(`${what} unreadable: ${error.message}`);
    process.exit(1);
  }
};
const report = read(auditPath, "npm audit report");
if (!report.vulnerabilities) {
  console.error(report.error?.summary ?? "npm audit returned no report");
  process.exit(1);
}
const entries = read(allowPath, "audit allowlist").advisories;
const fields = ["id", "package", "reason", "revisit"];
if (!Array.isArray(entries) || !entries.every((entry) => fields.every((key) => typeof entry?.[key] === "string" && entry[key]))) {
  console.error(`${allowPath}: every advisory needs ${fields.join(", ")}`);
  process.exit(1);
}
const allowed = new Map(entries.map((entry) => [entry.id, entry]));
const blocking = new Set();
for (const [pkg, vuln] of Object.entries(report.vulnerabilities)) {
  for (const via of vuln.via) {
    if (typeof via !== "object" || !["high", "critical"].includes(via.severity)) continue;
    const id = via.url.split("/").pop();
    const entry = allowed.get(id);
    if (entry?.package === (via.name ?? pkg)) console.log(`::warning::allow-listed ${id} (${pkg}) — ${entry.reason} Revisit: ${entry.revisit}`);
    else blocking.add(`${via.severity} ${id} ${pkg}: ${via.title}`);
  }
}
for (const line of blocking) console.error(line);
process.exit(blocking.size > 0 ? 1 : 0);
JS
rm -f "$audit_json"
if [ "$audit_status" -ne 0 ]; then
  echo "Error: dashboard audit gate failed (see above): an uncovered high/critical advisory, or an unreadable report or allowlist." >&2
  echo "       Upgrade the affected dependency, or list its GHSA id and package in dashboard/audit-allowlist.json with a reason and a revisit condition." >&2
  exit "$audit_status"
fi

echo "==> Dashboard lint"
npm run lint

echo "==> Dashboard build"
npm run build

echo "==> Dashboard test"
npm test
