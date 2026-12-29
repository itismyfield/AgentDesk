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
    ' "${DEPLOY%/*}/lib/deploy_rollback.sh"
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
BEFORE="$SCHEMA_A,$SCHEMA_B,tui_o:released:1"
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
    ) > "$TMP_ROOT/gate.log" 2>&1 || GATE_RC=$?
}
expect_keep() {
    GATE_RC=0
    run_gate "$2" "$3"
    if grep -q GATE_KEPT_NEW "$TMP_ROOT/gate.log"; then pass "$1"; else fail "$1 — rolled back: $(tail -3 "$TMP_ROOT/gate.log")"; fi
}
# A rollback is the gate's own exit 1 after a rollback verdict, not any other failure.
expect_rollback() {
    GATE_RC=0
    run_gate "$2" "$3"
    if [ "$GATE_RC" = 1 ] && grep -q '^▸ \[rollback-verdict\] rollback ' "$TMP_ROOT/gate.log" \
        && ! grep -q GATE_KEPT_NEW "$TMP_ROOT/gate.log"; then
        pass "$1"
    else
        fail "$1 — rc=$GATE_RC without a rollback verdict: $(tail -3 "$TMP_ROOT/gate.log")"
    fi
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
expect_rollback "the same channel and kind absent from the baseline rolls back" "$SCHEMA_B" \
    "$(body "[\"$SCHEMA_A\"]")"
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
capture "$(body "[\"$SCHEMA_A\",\"tui_o:too_many_readers:7\",\"tui_o:released:9\"]")"
expect_equal "the snapshot keeps only the reasons that already blocked" "${DEPLOY_DEGRADED_BEFORE:-}" \
    "$SCHEMA_A"
expect_equal "the reader snapshot is unchanged" "$DEPLOY_PREEXISTING_READER_CHANNEL_IDS" 7
for malformed in '' '{' '[]' '{"degraded_reasons":"x"}' '{"degraded_reasons":["a",null]}' \
    '{"degraded_reasons":["a,b"]}'; do
    capture "$malformed"
    expect_equal "an unreadable snapshot clears the baseline: $malformed" "${DEPLOY_DEGRADED_BEFORE:-}" ""
done
capture "$(body '[]')"
expect_equal "a healthy snapshot has an empty baseline" "${DEPLOY_DEGRADED_BEFORE:-}" ""

echo "§3b a reason nonblocking before by structural proof is no baseline once the proof is gone"
STANDBY_BEFORE=$(cat "$REPO_ROOT/tests/fixtures/health_mixed_standby_7908.json")
capture "$STANDBY_BEFORE"
expect_equal "the proven standby reasons are not baseline blockers" "${DEPLOY_DEGRADED_BEFORE:-}" ""
STANDBY_LOST=${STANDBY_BEFORE/standby:complete/standby:incomplete}
expect_rollback "the same standby reasons without their proof roll back" "$DEPLOY_DEGRADED_BEFORE" "$STANDBY_LOST"
capture "${STANDBY_BEFORE/\"provider:codex:gateway_standby\",/\"provider:codex:gateway_standby\",\"$SCHEMA_A\",}"
expect_equal "a known blocker beside proven standby reasons is captured alone" "${DEPLOY_DEGRADED_BEFORE:-}" "$SCHEMA_A"
expect_keep "the known blocker with standby proof intact keeps" "$DEPLOY_DEGRADED_BEFORE" \
    "${STANDBY_BEFORE/\"provider:codex:gateway_standby\",/\"provider:codex:gateway_standby\",\"$SCHEMA_A\",}"
expect_rollback "the known blocker with standby proof lost rolls back" "$DEPLOY_DEGRADED_BEFORE" \
    "${STANDBY_LOST/\"provider:codex:gateway_standby\",/\"provider:codex:gateway_standby\",\"$SCHEMA_A\",}"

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
if grep -A1 -xF '. "$(dirname "$0")/lib/deploy_allow_degraded.sh"' "$DEPLOY" \
    | grep -xF '. "$(dirname "$0")/lib/deploy_preexisting_degraded.sh"' >/dev/null; then
    pass "deploy-release sources the helper"
else
    fail "deploy-release does not source the helper"
fi
. "${DEPLOY%/*}/lib/deploy_assets.sh"
summary=$(
    export REL_PORT=1 DEPLOY_KEPT_PREEXISTING_DEGRADED=1
    export WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON="{\"db\":true,\"server_up\":true,\"status\":\"degraded\",\"fully_recovered\":false,\"degraded_reasons\":[\"$SCHEMA_A\"]}"
    _report_release_health
)
if [[ "$summary" == *"degraded only by causes present before the deploy (#8496)"* ]]; then
    pass "the kept-release warning wins over startup recovery in the summary"
else
    fail "the summary hid the kept-release warning: $summary"
fi

echo "§6 the primary re-judges a peer keep-new with the peer's own baseline"
# shellcheck source=/dev/null
. "$REPO_ROOT/scripts/lib/deploy_peer_verdict.sh"
export DEPLOY_PEER_VERDICT_TIMEOUT_SECS=0 DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS=1
PEER_MARKER=success PEER_HEAD=target-head PEER_BODY="$KNOWN" PEER_BASELINE="$SCHEMA_A,$SCHEMA_B"
PEER_READERS="" PEER_SMOKE=""
_probe_peer_deploy_state() {
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$PEER_MARKER" fixture-marker "$PEER_HEAD" read \
        false fixture-health "$PEER_BODY" "$PEER_BASELINE" "$PEER_READERS" "$PEER_SMOKE"
}
_report_peer_verdict_failure() { printf '%s\n' "$@"; }
peer_ok() {
    DEPLOY_DEGRADED_BEFORE="$PRIMARY_BASELINE" _wait_for_peer_deploy_verdict fixture-peer log manifest 1 target-head \
        > "$TMP_ROOT/peer.log" 2>&1
}
expect_peer() {
    if peer_ok; then
        [ "$2" = ok ] && pass "$1" || fail "$1 — the primary accepted the peer"
    else
        [ "$2" = fail ] && pass "$1" || fail "$1 — the primary refused: $(head -3 "$TMP_ROOT/peer.log")"
    fi
}
PRIMARY_BASELINE=""
expect_peer "a peer kept on its own known reasons verifies on the primary" ok
PEER_BODY=$(body "[\"$SCHEMA_A\",\"tui_o:ledger_violation:1110000000000000000\"]")
expect_peer "a new reason on the peer after its keep-new fails" fail
PEER_BODY=$(printf '{"db":false,"dashboard":true,"server_up":true,"status":"degraded","degraded_reasons":["%s"]}' "$SCHEMA_A")
expect_peer "a peer whose DB went down fails" fail
PEER_BODY=$(printf '{"db":true,"dashboard":true,"server_up":false,"status":"degraded","degraded_reasons":["%s"]}' "$SCHEMA_A")
expect_peer "a peer whose server went down fails" fail
PEER_BODY="$KNOWN" PEER_HEAD=other-head
expect_peer "a peer on another target SHA fails" fail
PEER_HEAD=target-head PEER_BASELINE=none
expect_peer "a peer log without its pre-restart baseline fails" fail
PEER_BASELINE=""
expect_peer "a probe without the baseline field fails" fail
PRIMARY_BASELINE="$SCHEMA_A,$SCHEMA_B" PEER_BASELINE=none
expect_peer "the primary's own baseline is never applied to the peer" fail
PRIMARY_BASELINE="" PEER_BASELINE="$SCHEMA_A,$SCHEMA_B" PEER_MARKER=running
expect_peer "a peer without its success marker is not verified" fail

echo "§6b the peer's own reader exemptions go with its baseline; the primary's never do"
READER_A='tui_o:too_many_readers:222'
PEER_MARKER=success PEER_HEAD=target-head PRIMARY_BASELINE=""
PEER_BODY=$(body "[\"$SCHEMA_A\",\"$READER_A\"]") PEER_BASELINE="$SCHEMA_A" PEER_READERS='readers:222'
expect_peer "known schema_blocked plus the peer's own pre-existing reader alarm verifies" ok
PEER_BODY=$(body "[\"$SCHEMA_A\",\"$READER_A\",\"tui_o:too_many_readers:333\"]")
expect_peer "a new reader alarm on the peer fails" fail
PEER_BODY=$(body "[\"$SCHEMA_A\",\"$READER_A\",\"tui_o:halted:222\"]")
expect_peer "another kind on an exempt reader channel fails" fail
PEER_BODY=$(body "[\"$SCHEMA_A\",\"$READER_A\"]")
for readers in '' 'readers:' 'readers:.*' 'readers:222|' 'readers:|222' 'readers:222||333' '222' 'readers:222x'; do
    PEER_READERS="$readers"
    expect_peer "a missing or malformed peer reader list exempts nothing: <$readers>" fail
done
PEER_READERS=''
DEPLOY_PREEXISTING_READER_CHANNEL_IDS=222
expect_peer "a reader alarm exempt only on the primary fails on the peer" fail
DEPLOY_PREEXISTING_READER_CHANNEL_IDS=""
PEER_READERS='readers:222' PEER_BASELINE=none
expect_peer "reader exemptions alone do not verify a peer without a keep-new baseline" fail

PEER_BASELINE="$SCHEMA_A" PEER_READERS='readers:222' PEER_SMOKE='smoke:333'
PEER_BODY=$(body "[\"$SCHEMA_A\",\"$READER_A\",\"tui_o:boundary_pending:333\"]")
expect_peer "keep-new applies both peer lists before comparing the remaining blocker" ok
PEER_SMOKE="" DEPLOY_E2E_SMOKE_CHANNEL_IDS=333
expect_peer "primary-only smoke cannot remove a blocker from the peer's keep-new comparison" fail
DEPLOY_E2E_SMOKE_CHANNEL_IDS=""

echo "§7 the peer probe binds the baseline to the deploy log that carries the marker"
export DEPLOY_SSH_CONNECT_TIMEOUT=1
ssh() { local command="${*: -1}"; eval "${command/bash -lc/bash -c}"; }
probe_baseline() {
    # shellcheck source=/dev/null
    . "$REPO_ROOT/scripts/lib/deploy_peer_verdict.sh"
    printf '%s\n' "$@" > "$TMP_ROOT/peer-deploy.log"
    printf '{"repo_head":"target-head"}' > "$TMP_ROOT/peer-manifest.json"
    _probe_peer_deploy_state fixture-peer "$TMP_ROOT/peer-deploy.log" "$TMP_ROOT/peer-manifest.json" 1 \
        | awk -F '\t' -v field="${PROBE_FIELD:-8}" '{ print $field }'
}
PRESENCE='turn_presence_unknown:agy:~:binding_unreadable:none:1'
CURL_FIXTURE_BODY=$(body "[\"tui_o:halted:222\",\"$PRESENCE:897\"]")
SNAPSHOT=$(REL_PORT=1; eval "$(sed -n '/^_capture_deploy_preexisting_reader_alarms$/ { p; n; p; }' "$DEPLOY")")
expect_keep "the peer passes its first health check" "" '{"ok":true,"db":true,"server_up":true,"dashboard":true,"status":"healthy"}'
PEER_BASELINE=$(probe_baseline "$SNAPSHOT" "$(cat "$TMP_ROOT/gate.log")" '═══ Deploy Complete ═══')
PEER_BODY=$(body "[\"tui_o:halted:222\",\"$PRESENCE:942\"]")
expect_peer "old blockers returning after an immediately healthy gate verify despite elapsed seconds" ok
PEER_BODY=$(body "[\"tui_o:halted:222\",\"$PRESENCE:942\",\"tui_o:halted:223\"]")
expect_peer "one new halted channel beside returning blockers fails" fail
KEEP_LINE="▸ [rollback-verdict] keep-new blocking=<$SCHEMA_A> before=<$SCHEMA_A,$SCHEMA_B> new=<none>"
expect_equal "a keep-new line alone cannot supply a missing snapshot" "$(probe_baseline "$KEEP_LINE")" none
expect_equal "a later rollback verdict clears the baseline" \
    "$(probe_baseline "$SNAPSHOT" "▸ [rollback-verdict] rollback blocking=<x> before=<none> new=<x>")" none
expect_equal "a keep-new verdict preserves the snapshot" \
    "$(probe_baseline "$SNAPSHOT" "$KEEP_LINE")" "tui_o:halted:222,$PRESENCE:897"
expect_equal "a log without a verdict yields none" "$(probe_baseline '═══ Deploy Complete ═══')" none
READER_LINE='▸ Pre-existing reader-count alarms (non-blocking after deploy): '
expect_equal "the peer log's reader exemptions travel after the baseline" \
    "$(PROBE_FIELD=9 probe_baseline "${READER_LINE}222|444" "$KEEP_LINE")" 'readers:222|444'
expect_equal "a peer log with no reader exemptions carries an empty list" \
    "$(PROBE_FIELD=9 probe_baseline "${READER_LINE}none" "$KEEP_LINE")" 'readers:'
expect_equal "a malformed reader list is dropped" \
    "$(PROBE_FIELD=9 probe_baseline "${READER_LINE}222|.*" "$KEEP_LINE")" 'readers:'
expect_equal "a log without the reader line carries an empty list" \
    "$(PROBE_FIELD=9 probe_baseline "$KEEP_LINE")" 'readers:'
SMOKE_LINE='▸ Smoke E2E channels whose reader-count or held-start alarm does not block health: '
expect_equal "the peer log's smoke exemptions travel even with an empty body and reader list" \
    "$(PROBE_FIELD=10 probe_baseline "${SMOKE_LINE}222|444" "$KEEP_LINE")" 'smoke:222|444'
expect_equal "a malformed smoke list is dropped in full" \
    "$(PROBE_FIELD=10 probe_baseline "${SMOKE_LINE}222: 444" "$KEEP_LINE")" 'smoke:'
expect_equal "a log without the smoke line carries an empty list" \
    "$(PROBE_FIELD=10 probe_baseline "$KEEP_LINE")" 'smoke:'

if [ "$FAILURES" -gt 0 ]; then
    echo "$FAILURES failure(s)" >&2
    exit 1
fi
echo "all pre-existing degraded keep checks passed"
