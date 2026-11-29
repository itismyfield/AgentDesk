#!/usr/bin/env bash
# #8496: a deploy gate that fails only on degraded reasons the old runtime already
# reported keeps the new binary; one new reason, or a non-serving body, rolls back.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEPLOY="$REPO_ROOT/scripts/deploy-release.sh"
# shellcheck source=/dev/null
. "$REPO_ROOT/scripts/_defaults.sh"
# shellcheck source=/dev/null
. "$REPO_ROOT/scripts/lib/deploy_allow_degraded.sh"
unset AGENTDESK_DEPLOY_ALLOW_DEGRADED
export DEPLOY_E2E_SMOKE_CHANNEL_IDS=""
export DEPLOY_PREEXISTING_READER_CHANNEL_IDS=""

TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-preexisting-degraded.XXXXXX")
cleanup() {
    python3 - "$TMP_ROOT" <<'PY'
from pathlib import Path
import sys

root = Path(sys.argv[1])
for entry in sorted(root.rglob("*"), key=lambda item: len(item.parts), reverse=True):
    entry.rmdir() if entry.is_dir() else entry.unlink()
root.rmdir()
PY
}
trap cleanup EXIT

FAILURES=0
pass() { echo "  ✓ $1"; }
fail() { echo "  ✗ $1" >&2; FAILURES=$((FAILURES + 1)); }
expect_equal() {
    if [ "$2" = "$3" ]; then pass "$1"; else fail "$1 — expected '$3', got '$2'"; fi
}
body() {
    printf '{"db":true,"dashboard":true,"server_up":true,"status":"degraded","degraded_reasons":%s}' "$1"
}

# Function definitions only: sourcing deploy-release would run deployment steps.
extract_function() {
    awk -v start="^${1}[(][)] [{]$" '
        $0 ~ start { printing = 1 }
        printing { print }
        printing && /^}$/ { exit }
    ' "$DEPLOY"
}
# The release gate is top-level code; take it from its flag through the failure branch.
GATE_BLOCK=$(awk '
    /^REL_HEALTHY=false$/ { printing = 1 }
    printing { print }
    printing && /exit 1/ { closing = 1 }
    closing && /^fi$/ { exit }
' "$DEPLOY")

SCHEMA_A='tui_o:schema_blocked:1110000000000000000'
SCHEMA_B='tui_o:schema_blocked:1110000000000000001'
BEFORE="$SCHEMA_A,$SCHEMA_B,relay_verdict_idle"
KNOWN=$(body "[\"$SCHEMA_A\",\"$SCHEMA_B\"]")

CURL_FIXTURE_BODY=""
curl() { printf '%s' "$CURL_FIXTURE_BODY"; }
_kickstart_launchd_job_if_needed() { return 0; }
sleep() { return 0; }
# deploy-release sources this at its top; absent before #8496, so tolerate that here.
HELPER="$REPO_ROOT/scripts/lib/deploy_preexisting_degraded.sh"
# shellcheck source=/dev/null
[ ! -f "$HELPER" ] || . "$HELPER"

# Runs the real gate once against one health body. Exit 1 is the path whose EXIT
# trap restores the previous binary; reaching the end keeps the new one.
run_gate() {
    (
        export PLIST_REL=fixture-release REL_PORT=1 ADK_REL="$TMP_ROOT"
        export DEPLOY_HEALTH_RETRIES=1 DEPLOY_HEALTH_DELAY_SECS=0
        DEPLOY_DEGRADED_BEFORE="$1"
        CURL_FIXTURE_BODY="$2"
        eval "$GATE_BLOCK"
        [ "$REL_HEALTHY" = true ] && echo GATE_KEPT_NEW
    ) > "$TMP_ROOT/gate.log" 2>&1 || true
}
expect_keep() {
    run_gate "$2" "$3"
    if grep -q GATE_KEPT_NEW "$TMP_ROOT/gate.log"; then pass "$1"; else fail "$1 — rolled back: $(tail -3 "$TMP_ROOT/gate.log")"; fi
}
expect_rollback() {
    run_gate "$2" "$3"
    if grep -q GATE_KEPT_NEW "$TMP_ROOT/gate.log"; then fail "$1 — kept the new binary"; else pass "$1"; fi
}

[ -n "$GATE_BLOCK" ] || { echo "release gate block not found" >&2; exit 1; }
# Without the wiring the known-only deploy takes exit 1, i.e. the EXIT-trap rollback.
expect_keep "FIRST: a gate failing only on pre-existing schema_blocked keeps the new binary" "$BEFORE" "$KNOWN"
if grep -q '^▸ \[rollback-verdict\] keep-new blocking=<'"$SCHEMA_A,$SCHEMA_B"'> before=<'"$BEFORE"'> new=<none>$' "$TMP_ROOT/gate.log"; then
    pass "the keep verdict logs its reason comparison on one line"
else
    fail "keep verdict line missing: $(cat "$TMP_ROOT/gate.log")"
fi

echo "§1 a new reason, or a near match, still rolls back"
expect_rollback "one new reason beside known ones rolls back" "$BEFORE" \
    "$(body "[\"$SCHEMA_A\",\"tui_o:ledger_violation:1110000000000000000\"]")"
if grep -q '^▸ \[rollback-verdict\] rollback .* new=<tui_o:ledger_violation:1110000000000000000>$' "$TMP_ROOT/gate.log"; then
    pass "the rollback verdict names only the new reason"
else
    fail "rollback verdict line missing: $(cat "$TMP_ROOT/gate.log")"
fi
expect_rollback "same kind on another channel rolls back" "$BEFORE" \
    "$(body '["tui_o:schema_blocked:1110000000000000002"]')"
expect_rollback "same channel with another kind rolls back" "$BEFORE" \
    "$(body '["tui_o:halted:1110000000000000000"]')"
expect_rollback "a channel prefix is not the same channel" "$BEFORE" \
    "$(body '["tui_o:schema_blocked:111000000000000000"]')"
expect_rollback "a channel suffix is not the same channel" "$BEFORE" \
    "$(body '["tui_o:schema_blocked:11100000000000000000"]')"
expect_rollback "an empty baseline accepts nothing" "" "$KNOWN"
expect_rollback "a regex-shaped baseline is not a pattern" 'tui_o:schema_blocked:.*' "$KNOWN"

echo "§2 a body that is not serving degraded still rolls back"
expect_rollback "unhealthy status" "$BEFORE" \
    "{\"db\":true,\"dashboard\":true,\"server_up\":true,\"status\":\"unhealthy\",\"degraded_reasons\":[\"$SCHEMA_A\"]}"
expect_rollback "db down" "$BEFORE" \
    "{\"db\":false,\"dashboard\":true,\"server_up\":true,\"status\":\"degraded\",\"degraded_reasons\":[\"$SCHEMA_A\"]}"
expect_rollback "server not up" "$BEFORE" \
    "{\"db\":true,\"dashboard\":true,\"server_up\":false,\"status\":\"degraded\",\"degraded_reasons\":[\"$SCHEMA_A\"]}"
expect_rollback "server_up absent" "$BEFORE" \
    "{\"db\":true,\"dashboard\":true,\"status\":\"degraded\",\"degraded_reasons\":[\"$SCHEMA_A\"]}"
expect_rollback "required dashboard down" "$BEFORE" \
    "{\"db\":true,\"dashboard\":false,\"server_up\":true,\"status\":\"degraded\",\"degraded_reasons\":[\"$SCHEMA_A\"]}"
expect_keep "a profile without a dashboard keeps" "$BEFORE" \
    "{\"db\":true,\"dashboard\":false,\"dashboard_required\":false,\"server_up\":true,\"status\":\"degraded\",\"degraded_reasons\":[\"$SCHEMA_A\"]}"
expect_rollback "no body at all" "$BEFORE" ""
expect_rollback "malformed reasons" "$BEFORE" \
    '{"db":true,"dashboard":true,"server_up":true,"status":"degraded","degraded_reasons":["a,b"]}'
expect_keep "known blockers beside nonblocking reasons keep" "$BEFORE" \
    "$(body "[\"$SCHEMA_A\",\"tui_o:released:9\"]")"

echo "§3 the pre-restart snapshot captures the reasons exactly"
definition=$(extract_function _capture_deploy_preexisting_reader_alarms)
[ -n "$definition" ] || { echo "missing function: _capture_deploy_preexisting_reader_alarms" >&2; exit 1; }
eval "$definition"
capture() {
    CURL_FIXTURE_BODY="$1"
    DEPLOY_DEGRADED_BEFORE=stale
    REL_PORT=1 _capture_deploy_preexisting_reader_alarms >/dev/null
}
capture "$(body "[\"$SCHEMA_A\",\"tui_o:too_many_readers:7\"]")"
expect_equal "the snapshot keeps every pre-restart reason" "${DEPLOY_DEGRADED_BEFORE:-}" \
    "$SCHEMA_A,tui_o:too_many_readers:7"
expect_equal "the reader snapshot is unchanged" "$DEPLOY_PREEXISTING_READER_CHANNEL_IDS" 7
for malformed in '' '{' '[]' '{"degraded_reasons":"x"}' '{"degraded_reasons":["a",null]}' \
    '{"degraded_reasons":["a,b"]}'; do
    capture "$malformed"
    expect_equal "an unreadable snapshot clears the baseline: $malformed" "${DEPLOY_DEGRADED_BEFORE:-}" ""
done
capture "$(body '[]')"
expect_equal "a healthy snapshot has an empty baseline" "${DEPLOY_DEGRADED_BEFORE:-}" ""

echo "§4 the decision agrees with and without jq"
if ! command -v jq >/dev/null 2>&1; then
    fail "jq is absent, so the comparison would prove nothing"
else
    for shape in "[\"$SCHEMA_A\"]" "[\"$SCHEMA_A\",\"tui_o:halted:1\"]" '["tui_o:schema_blocked:1"]'; do
        b="$(body "$shape")"
        with_jq=0; _deploy_keep_new_on_preexisting_degraded "$b" "$BEFORE" >/dev/null || with_jq=1
        without_jq=0
        (
            _health_json_has_jq() { return 1; }
            _deploy_keep_new_on_preexisting_degraded "$b" "$BEFORE" >/dev/null
        ) || without_jq=1
        expect_equal "jq and fallback agree on $shape" "$with_jq" "$without_jq"
    done
fi

echo "§5 the real deploy reports a kept degraded release as such"
if python3 - "$DEPLOY" <<'PY'
from pathlib import Path
import sys

text = Path(sys.argv[1]).read_text()
lines = text.splitlines()
sourced = '. "$(dirname "$0")/lib/deploy_preexisting_degraded.sh"' in lines[:10]
healthy = next(i for i, line in enumerate(lines) if line.strip() == 'echo "✓ Release is healthy on :${REL_PORT}"')
kept = [i for i, line in enumerate(lines) if "DEPLOY_KEPT_PREEXISTING_DEGRADED" in line]
raise SystemExit(0 if sourced and len(kept) >= 2 and kept[-1] < healthy else 1)
PY
then
    pass "deploy-release sources the helper and labels the kept release"
else
    fail "deploy-release does not source the helper or label the kept release"
fi

if [ "$FAILURES" -gt 0 ]; then
    echo "$FAILURES failure(s)" >&2
    exit 1
fi
echo "all pre-existing degraded keep checks passed"
