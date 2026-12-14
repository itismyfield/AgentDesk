#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

fail() {
  echo "pg-audit: $*" >&2
  exit 1
}

require_fixed_string() {
  local needle="$1"
  local file="$2"
  if ! grep -Fq "$needle" "$file"; then
    fail "missing expected marker in $file: $needle"
  fi
}

echo "=== pg-audit category-5 guard ==="

pending_rows="$(
  awk '
    /^## 5\. SQLite <-> PG dual-write propagation gaps/ { in_section=1; next }
    /^## / && in_section { in_section=0 }
    in_section && /`follow-up`/ { print }
  ' docs/generated/pg-audit-checklist.md
)"
if [ -n "$pending_rows" ]; then
  echo "$pending_rows" >&2
  fail "category-5 checklist still contains follow-up rows"
fi

require_fixed_string "postgres pool is required for API friction capture; sqlite fallback is unavailable" src/services/api_friction/core.rs
require_fixed_string "postgres pool is required for API friction processing; sqlite fallback is unavailable" src/services/api_friction/issues.rs
require_fixed_string "PG outbox rows are authoritative whenever a pool is configured." src/services/message_outbox.rs
require_fixed_string "PG pending_dm_replies rows are authoritative in mixed mode." src/services/discord_dm_reply_store.rs

echo "pg-audit: category-5 guard passed"
