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

for fn in _rollback_release_binary _manifest_latest_migration_name _migration_floor_may_advance \
    _rollback_would_brick_on_migration _write_release_source_manifest; do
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

source_manifest_census() (
    setup_root "census-$1"
    REPO="$ADK_REL/repo"
    SCRIPT_DIR="$REPO_ROOT/scripts"
    export DEPLOY_BUILD_PROFILE=release CODESIGN_IDENTITY=fixture ALLOW_ADHOC_RELEASE_SIGN=1
    _latest_postgres_migration_path() { :; }
    _binary_build_flag() { echo false; }
    mkdir -p "$REPO/scripts"
    printf 'lock\n' >"$REPO/Cargo.lock"
    printf '{}\n' >"$REPO/scripts/tui_o_body_probes.json"
    git -C "$REPO" init -q
    git -C "$REPO" add .
    git -C "$REPO" -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm fixture
    export AGENTDESK_CENSUS_EVIDENCE_DIR="$ADK_REL/evidence"
    export AGENTDESK_CENSUS_CI_RUN_ID=71 AGENTDESK_CENSUS_CI_RUN_ATTEMPT=1
    SOURCE_BINARY="$ADK_REL/before-signing"
    printf 'unsigned\n' >"$SOURCE_BINARY"
    if [ "$1" = attempt-2 ]; then
        AGENTDESK_CENSUS_CI_RUN_ATTEMPT=2
    fi
    if [ "$1" = dirty ]; then
        touch "$REPO/untracked"
    fi
    export STAGED_SOURCE_ID
    head="$(git -C "$REPO" rev-parse HEAD)"
    STAGED_SOURCE_ID="$head aarch64-apple-darwin"
    case "$1" in
        binary-sha-mismatch) STAGED_SOURCE_ID="$(printf '%040d' 0) aarch64-apple-darwin" ;;
        unverified-binary) STAGED_SOURCE_ID="" ;;
    esac
    python3 - "$REPO" "$head" "$1" <<'PY' || return 1
import hashlib
import json
import os
from pathlib import Path
import sys

repo, head, case = Path(sys.argv[1]), sys.argv[2], sys.argv[3]
if case != "no-evidence":
    directory = Path(os.environ["AGENTDESK_CENSUS_EVIDENCE_DIR"])
    directory.mkdir()
    build_sha = "0" * 40 if case == "sha-mismatch" else head
    identity = dict(build_sha=build_sha, dependency_hash=hashlib.sha256((repo / "Cargo.lock").read_bytes()).hexdigest(),
                    census_hash=hashlib.sha256((repo / "scripts/tui_o_body_probes.json").read_bytes()).hexdigest(),
                    ci_run_id="71", ci_run_attempt=os.environ["AGENTDESK_CENSUS_CI_RUN_ATTEMPT"],
                    binary_sha256="test-binary", archive_sha256="archive", plan_digest="plan", required_test_ids=["test"])
    for kind in ("evidence", "identity"):
        (directory / f"legacy_body_census-test-{kind}.json").write_text(json.dumps(identity))
PY
    _write_release_source_manifest >"$ADK_REL/deploy.log" 2>&1 || return 1
    if [ "$1" = rollback-census ]; then
        cp "$REL_BINARY" "$REL_BINARY_BACKUP"
        REL_BINARY_BACKUP_FRESH=1
        eval "$region"
        cp "$LIVE" "$ADK_REL/expected.json"
        printf 'replacement\n' >"$REL_BINARY"
        git -C "$REPO" -c user.name=Fixture -c user.email=fixture@example.invalid commit --allow-empty -qm replacement || return 1
        head="$(git -C "$REPO" rev-parse HEAD)"
        STAGED_SOURCE_ID="$head aarch64-apple-darwin"
        python3 - "$AGENTDESK_CENSUS_EVIDENCE_DIR" "$head" <<'PYTHON' || return 1
import json
from pathlib import Path
import sys

for path in Path(sys.argv[1]).glob("legacy_body_census-test-*.json"):
    data = json.loads(path.read_text())
    data.update(build_sha=sys.argv[2], ci_run_id="72")
    path.write_text(json.dumps(data))
PYTHON
        AGENTDESK_CENSUS_CI_RUN_ID=72
        _write_release_source_manifest >>"$ADK_REL/deploy.log" 2>&1 || return 1
        python3 -c 'import json,sys; assert json.load(open(sys.argv[1]))["legacy_body_census"]["ci_run_id"] == "72"' "$LIVE" || return 1
        RELEASE_SOURCE_WRITTEN=1
        HOME="$ADK_REL/home"
        _rollback_release_binary >>"$ADK_REL/deploy.log" 2>&1 || return 1
        cmp "$LIVE" "$ADK_REL/expected.json" || return 1
    fi
    python3 - "$LIVE" "$REL_BINARY" "$1" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import sys

manifest, binary, case = Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3]
payload = json.loads(manifest.read_text())
if case in ("matching-evidence", "rollback-census"):
    attestation = payload["legacy_body_census"]
    assert attestation["available"] is True
    assert attestation["runtime_binary_sha256"] == hashlib.sha256(binary.read_bytes()).hexdigest()
    assert (attestation["ci_run_id"], attestation["ci_run_attempt"]) == ("71", "1")
    for kind in ("evidence", "identity"):
        name = f"legacy_body_census-test-{kind}.json"
        raw = manifest.with_name(name).read_bytes()
        if case == "matching-evidence":
            assert raw == (Path(os.environ["AGENTDESK_CENSUS_EVIDENCE_DIR"]) / name).read_bytes()
        assert attestation[f"{kind}_sha256"] == hashlib.sha256(raw).hexdigest()
else:
    assert "legacy_body_census" not in payload
    assert not list(manifest.parent.glob("legacy_body_census-test-*.json"))
    assert (manifest.parent.parent / "deploy.log").read_text().count("Census attestation skipped") == 1
PY
)

echo "== source releases attest matching CI evidence and deploy without unavailable evidence =="
for census_case in matching-evidence no-evidence attempt-2 dirty sha-mismatch binary-sha-mismatch unverified-binary; do
    if source_manifest_census "$census_case"; then
        pass "source census: $census_case"
    else
        fail "source census: $census_case"
    fi
done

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
_restore_policy_generation() { return 0; }
_rollback_would_brick_on_migration() { return 1; }
_rollback_would_revert_o_writer() { return 1; }
_rollback_would_revert_o_ledger() { return 1; }
_rollback_would_revert_o_child_store() { return 1; }
_rollback_would_revert_o_spool() { return 1; }
start_release_tmux_fallback() { return 0; }
wait_for_http_service_health() { return 0; }
export PLIST_REL=com.agentdesk.release REL_PORT=1 DEPLOY_HEALTH_RETRIES=1 DEPLOY_HEALTH_DELAY_SECS=0

if source_manifest_census rollback-census; then
    pass "rollback restores the previous manifest and census evidence"
else
    fail "rollback restores the previous manifest and census evidence"
fi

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
mkdir -p "$ADK_REL/migrations"
printf '{"latest_postgres_migration":"0002_new.sql"}\n' >"$LIVE"
printf '{"latest_postgres_migration":"0001_old.sql"}\n' >"$LIVE.prev"
_latest_postgres_migration_path() { echo "$ADK_REL/migrations/0002_new.sql"; }
RELEASE_SOURCE_ROLLBACK_RECORD="$LIVE.prev"
if _rollback_would_brick_on_migration 2>/dev/null; then
    pass "rollback onto 0001 refused after 0002 was recorded for the new binary"
else
    fail "migration guard read the new binary's record and allowed the rollback"
fi

if [ "$FAILURES" -ne 0 ]; then
    echo "$FAILURES failure(s)" >&2
    exit 1
fi
echo "all release-source order checks passed"
