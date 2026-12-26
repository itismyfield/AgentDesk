#!/usr/bin/env bash
# The new binary reads runtime/release-source.json at boot, so the deploy writes the
# record before starting it, and a rollback puts the previous record back with .prev.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
DEPLOY_SH="${AGENTDESK_TEST_DEPLOY_SH:-$REPO_ROOT/scripts/deploy-release.sh}"
TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-release-source-order.XXXXXX")
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$TMP_ROOT"' EXIT

FAILURES=0
fail() { echo "  ✗ $1" >&2; FAILURES=$((FAILURES + 1)); }
pass() { echo "  ✓ $1"; }

extract_function() {
    awk -v start="^$1[(][)] [{]$" '
        $0 ~ start { printing = 1 }
        printing { print }
        printing && heredoc && /^PY$/ { heredoc = 0; next }
        printing && /<<.?PY.?$/ { heredoc = 1; next }
        printing && !heredoc && /^}$/ { exit }
    ' "${2:-${DEPLOY_SH%/*}/lib/deploy_rollback.sh}" "${DEPLOY_SH%/*}/lib/deploy_source.sh"
}

for fn in _rollback_release_binary _manifest_source_field _migration_floor_may_advance _latest_postgres_migration_path \
    _rollback_would_brick_on_migration _release_source_provenance_json _prepare_release_source_provenance _write_release_source_manifest; do
    body="$(extract_function "$fn")"
    if [ -z "$body" ]; then
        echo "  ✗ $fn is not defined in $DEPLOY_SH" >&2
        exit 1
    fi
    eval "$body"
done
for fn in _migration_seq_from_name _migration_advanced; do
    eval "$(extract_function "$fn" "$REPO_ROOT/scripts/_defaults.sh")"
done

echo "== the record is written before the new binary starts, never after DEPLOY_OK =="
write_lines="$(grep -n '^_write_release_source_manifest$' "$DEPLOY_SH" | cut -d: -f1 | paste -sd ' ' -)"
start_line="$(grep -n '^if ! launchctl bootstrap "\$LAUNCHD_DOMAIN"' "$DEPLOY_SH" | head -n 1 | cut -d: -f1)"
ok_line="$(grep -n '^DEPLOY_OK=1$' "$DEPLOY_SH" | head -n 1 | cut -d: -f1)"
if [ -n "$write_lines" ] && [ "${write_lines#* }" = "$write_lines" ] && [ -n "$start_line" ] \
    && [ "$write_lines" -lt "$start_line" ] && [ "$start_line" -lt "$ok_line" ]; then
    pass "single top-level write at line $write_lines precedes bootstrap at line $start_line"
else
    fail "top-level writes at '${write_lines:-none}', bootstrap at '${start_line:-none}', DEPLOY_OK at '${ok_line:-none}'"
fi

record_head() {
    python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("repo_head",""))' "$1" 2>/dev/null || echo absent
}

setup_root() {
    ADK_REL="$TMP_ROOT/$1"
    mkdir -p "$ADK_REL/runtime" "$ADK_REL/bin" "$ADK_REL/home/Library/LaunchAgents"
    REL_BINARY="$ADK_REL/bin/agentdesk"
    REL_BINARY_BACKUP="$ADK_REL/bin/agentdesk.prev"
    LIVE="$ADK_REL/runtime/release-source.json"
    printf 'new\n' >"$REL_BINARY"
    printf 'old\n' >"$REL_BINARY_BACKUP"
}

echo "== the backup step pairs the live record with .prev =="
region="$(awk '/^# >>> BEGIN release-source backup$/ {p=1} p {print} /^# <<< END release-source backup$/ {exit}' "${DEPLOY_SH%/*}/lib/deploy_rollback.sh")"
if [ -z "$region" ]; then
    fail "release-source backup region is missing"
else
    setup_root backup-fresh
    printf '{"repo_head":"old"}\n' >"$LIVE"
    export REL_BINARY_BACKUP_FRESH=1
    eval "$region"
    unset REL_BINARY_BACKUP_FRESH
    if [ "$(record_head "$LIVE.prev")" = old ] && [ "$RELEASE_SOURCE_ROLLBACK_RECORD" = "$LIVE.prev" ]; then
        pass "live record copied beside .prev"
    else
        fail "backup record is '$(record_head "$LIVE.prev")'"
    fi
    setup_root backup-kept
    printf '{"repo_head":"failed-forward"}\n' >"$LIVE"
    printf '{"repo_head":"old"}\n' >"$LIVE.prev"
    eval "$region"
    if [ "$(record_head "$LIVE.prev")" = old ]; then
        pass "a kept .prev keeps its own record"
    else
        fail "kept record replaced by '$(record_head "$LIVE.prev")'"
    fi
    setup_root backup-kept-unpaired
    printf '{"repo_head":"failed-forward"}\n' >"$LIVE"
    eval "$region"
    if [ ! -e "$LIVE.prev" ]; then
        pass "a kept .prev without its record never adopts the live record"
    else
        fail "kept .prev adopted the live record '$(record_head "$LIVE.prev")'"
    fi
fi

echo "== a rollback restores the record of the binary it puts back =="
launchctl() { return 0; }
chflags() { return 0; }
tmux() { return 0; }
xattr() { return 0; }
_launchd_domain() { echo "gui/501"; }
_wait_release_stopped() { return 0; }
_rollback_would_brick_on_migration() { return 1; }
_rollback_would_revert_o_writer() { return 1; }
_rollback_would_revert_o_ledger() { return 1; }
_rollback_would_revert_o_child_store() { return 1; }
_rollback_would_revert_o_spool() { return 1; }
_rollback_would_revert_agy_acp() { return 1; }
start_release_tmux_fallback() { return 0; }
wait_for_http_service_health() { return 0; }
export PLIST_REL=com.agentdesk.release REL_PORT=1 DEPLOY_HEALTH_RETRIES=1 DEPLOY_HEALTH_DELAY_SECS=0

setup_root rollback-restore
HOME="$ADK_REL/home"
printf '{"repo_head":"new"}\n' >"$LIVE"
printf '{"repo_head":"old"}\n' >"$LIVE.prev"
export RELEASE_SOURCE_ROLLBACK_RECORD="$LIVE.prev" RELEASE_SOURCE_WRITTEN=1
_rollback_release_binary >"$TMP_ROOT/rollback.out" 2>&1
if [ "$(cat "$REL_BINARY")" = old ] && [ "$(record_head "$LIVE")" = old ] && [ ! -e "$LIVE.prev" ]; then
    pass "previous record restored with the previous binary"
else
    fail "after rollback binary='$(cat "$REL_BINARY")' record='$(record_head "$LIVE")'"
fi

setup_root rollback-no-pair
HOME="$ADK_REL/home"
printf '{"repo_head":"new"}\n' >"$LIVE"
export RELEASE_SOURCE_ROLLBACK_RECORD="$LIVE.prev" RELEASE_SOURCE_WRITTEN=1
_rollback_release_binary >"$TMP_ROOT/rollback.out" 2>&1
if [ "$(cat "$REL_BINARY")" = old ] && [ ! -e "$LIVE" ]; then
    pass "with no previous record the new binary's record does not survive the rollback"
else
    fail "after rollback without a pair record='$(record_head "$LIVE")'"
fi

echo "== the migration guard judges the rollback target's record, not the new one =="
eval "$(extract_function _rollback_would_brick_on_migration)"
setup_root migration-guard
mkdir -p "$ADK_REL/migrations/postgres"
printf '{"latest_postgres_migration":"0002_new.sql"}\n' >"$LIVE"
printf '{"latest_postgres_migration":"0001_old.sql"}\n' >"$LIVE.prev"
REPO="$ADK_REL"
: >"$REPO/migrations/postgres/0002_new.sql"
RELEASE_SOURCE_ROLLBACK_RECORD="$LIVE.prev"
if _rollback_would_brick_on_migration 2>/dev/null; then
    pass "rollback onto 0001 refused after 0002 was recorded for the new binary"
else
    fail "migration guard read the new binary's record and allowed the rollback"
fi

echo "== a timestamp migration merged late still blocks the rollback =="
setup_root timestamp-guard
REPO="$TMP_ROOT/timestamp-repo"
mkdir -p "$REPO/migrations/postgres"
git -C "$REPO" init -q
commit_repo() {
    git -C "$REPO" add -A
    git -C "$REPO" -c user.name=Fixture -c user.email=fixture@example.invalid commit -q --allow-empty -m "$1"
    git -C "$REPO" rev-parse HEAD
}
: >"$REPO/migrations/postgres/0255_old.sql"
echo 'SELECT 1;' >"$REPO/migrations/postgres/20261222233000_late.sql"
RELEASE_SOURCE_ROLLBACK_RECORD="$LIVE.prev"
printf '{"repo_head":"%s","latest_postgres_migration":"20261222233000_late.sql"}\n' "$(commit_repo deployed)" >"$LIVE.prev"
if [ "$(basename "$(_latest_postgres_migration_path)")" = 20261222233000_late.sql ]; then
    pass "the timestamp migration is the latest one after 0255"
else
    fail "latest migration resolved to '$(_latest_postgres_migration_path)'"
fi
commit_repo "code only" >/dev/null
if _rollback_would_brick_on_migration 2>/dev/null; then
    fail "rollback refused although no migration was added"
else
    pass "rollback allowed while the migrations are the same"
fi
echo 'SELECT 2;' >"$REPO/migrations/postgres/20261222120000_early.sql"
commit_repo "merged late with an earlier timestamp" >/dev/null
if _rollback_would_brick_on_migration 2>/dev/null; then
    pass "rollback refused after an earlier-numbered migration was added"
else
    fail "an earlier-numbered new migration did not block the rollback"
fi
printf '{"repo_head":"0000000000000000000000000000000000000001","latest_postgres_migration":"20261222233000_late.sql"}\n' >"$LIVE.prev"
if _rollback_would_brick_on_migration 2>/dev/null; then
    pass "rollback refused when the previous source is unknown to this clone"
else
    fail "an unresolvable previous source allowed the rollback"
fi

echo "== release provenance describes only the staged source =="
if (
    set -e
    setup_root provenance
    SCRIPT_DIR="$REPO_ROOT/scripts"
    REPO="$TMP_ROOT/provenance-repo"
    mkdir "$REPO" "$TMP_ROOT/provenance-bin"
    git -C "$REPO" init -q
    printf 'version = 4\n' >"$REPO/Cargo.lock"
    git -C "$REPO" add Cargo.lock
    git -C "$REPO" -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm lock
    head="$(git -C "$REPO" rev-parse HEAD)"
    lock="$(python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest())' "$REPO/Cargo.lock")"
    export CI_FIXTURE="$TMP_ROOT/ci-run.json"
    printf '{"workflow_runs":[{"head_sha":"%s","head_branch":"main","status":"completed","conclusion":"success","id":83021,"run_attempt":2}]}\n' "$head" >"$CI_FIXTURE"
    printf '#!/bin/sh\n[ -n "$CI_FIXTURE" ] || exit 1\ncat "$CI_FIXTURE"\n' >"$TMP_ROOT/provenance-bin/gh"
    chmod +x "$TMP_ROOT/provenance-bin/gh"
    export PATH="$TMP_ROOT/provenance-bin:$PATH"
    export DEPLOY_BUILD_PROFILE=release
    export CODESIGN_IDENTITY=''
    export ALLOW_ADHOC_RELEASE_SIGN=0
    export STAGED_SOURCE_ID="$head x86_64-unknown-linux-gnu"
    _binary_build_flag() { printf 'unknown\n'; }
    _latest_postgres_migration_path() { :; }
    check_proof() {
        python3 - "$LIVE" "$1" "$2" <<'PY'
import json
import sys

artifact = json.load(open(sys.argv[1]))
run = (83021, 2) if sys.argv[2] == "verified" else (None, None)
assert (artifact["ci_run_id"], artifact["ci_run_attempt"]) == run, artifact
assert artifact["cargo_lock_sha256"] == (sys.argv[3] or None), artifact
PY
    }
    _prepare_release_source_provenance && _write_release_source_manifest && check_proof verified "$lock" || exit 1
    CI_FIXTURE='' _prepare_release_source_provenance
    _write_release_source_manifest && check_proof absent "$lock" || exit 1
    _prepare_release_source_provenance
    printf 'changed\n' >>"$REPO/Cargo.lock"
    git -C "$REPO" -c user.name=Fixture -c user.email=fixture@example.invalid commit -qam changed
    _write_release_source_manifest && check_proof absent "" || exit 1
); then
    pass "verified evidence is retained; missing CI is optional and stale evidence is cleared"
else
    fail "source provenance did not stay with the installed source"
fi

stop="$TMP_ROOT/stop.sh"
{
    extract_function campaign_ledger_detail "$DEPLOY_SH"
    extract_function snapshot_route_calls "$DEPLOY_SH"
    declare -f _launchd_domain _wait_release_stopped
    cat <<'SH'
scenario="$1"
OLD_PID=""
serving=1
wait_for_desktop_handoffs_to_close() { :; }
request_restart_handoff_or_fail() {
    AGENTDESK_RESTART_REQUEST_NONCE=fixture
    if [ "$scenario" = self-exit ]; then serving=0; fi
}
_release_runtime_is_serving() { [ "$serving" = 1 ]; }
_restart_persistence_proof_exists() { return 0; }
wait_for_restart_persistence_or_fail() { [ "$scenario" != unconfirmed ]; }
launchctl() { cp "$ADK_REL/logs/route-calls.jsonl" "$ADK_REL/at-bootout"; }
curl() {
    [ "$serving" = 1 ] || return 7
    [ "$scenario" != timeout ] || return 28
    [[ " $* " == *" --max-time 3 "* ]] || return 1
    if [ "$scenario" = unknown-source ]; then
        printf '%s\n200' '{"release_source":{"deployed_repo_head":"incoming"},"route_calls":{"/api/health":8}}'
    else
        printf '%s\n503' '{"running_binary":{"source_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},"release_source":{"deployed_repo_head":"incoming"},"route_calls":{"/api/health":5}}'
    fi
}
SH
    sed -n '/^wait_for_desktop_handoffs_to_close /,/^_wait_release_stopped /p' "$DEPLOY_SH"
} >"$stop"

stop_release() {
    setup_root "$1"
    mkdir -p "$ADK_REL/logs"
    printf '{}\n' >"$ADK_REL/logs/route-calls.jsonl"
    ADK_REL="$ADK_REL" bash -euo pipefail "$stop" "$1" >/dev/null
}

if stop_release self-exit && jq -se 'length == 2 and .[0] == {} and (.[1] | .sha == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" and .calls == {"/api/health":5} and (.at | endswith("Z")) and (keys == ["at","calls","sha"]))' "$TMP_ROOT/self-exit/at-bootout" >/dev/null; then
    pass "route calls survive a persisted self-exit"
else
    fail "route calls lost at self-exit"
fi
if stop_release unknown-source && jq -se 'length == 2 and (.[1] | has("sha") and .sha == null and .calls == {"/api/health":8})' "$TMP_ROOT/unknown-source/at-bootout" >/dev/null; then
    pass "route calls without a running SHA retain unknown provenance"
else
    fail "missing running SHA discarded or misattributed route calls"
fi
if warning="$(stop_release timeout 2>&1)" && [ "$warning" = "⚠ route calls snapshot unavailable" ] && [ "$(cat "$TMP_ROOT/timeout/at-bootout")" = '{}' ]; then
    pass "a read timeout warns once and deployment continues without appending"
else
    fail "route calls timeout interrupted deployment or changed the log"
fi
if ! stop_release unconfirmed && [ "$(cat "$TMP_ROOT/unconfirmed/logs/route-calls.jsonl")" = '{}' ] && [ ! -e "$TMP_ROOT/unconfirmed/at-bootout" ]; then
    pass "failed persistence leaves the route calls log untouched"
else
    fail "unconfirmed restart published route calls or stopped release"
fi

if [ "$FAILURES" -ne 0 ]; then
    echo "$FAILURES failure(s)" >&2
    exit 1
fi
echo "all release-source order checks passed"
