#!/usr/bin/env bash

_schema_order_peers() {
    [ "$DEPLOY_PEER_INVOCATION" != "1" ] || return 0
    [ "${AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS:-0}" != "1" ] || return 0
    _resolve_deploy_peers
}

_schema_order_refusal() {
    local peers="$1" peer_count peer_list
    peer_count="$(printf '%s\n' "$peers" | grep -c .)"
    peer_list="$(printf '%s\n' "$peers" | tr '\n' ' ')"
    if [ "$DEPLOY_ALL_NODES" != "1" ]; then
        echo "✗ [schema-order] this deploy advances the shared Postgres schema, but peer(s) ${peer_list}would keep a binary that cannot boot on it; rerun with --all-nodes"
    elif [ "$peer_count" -gt 1 ]; then
        echo "✗ [schema-order] a schema-advancing cluster deploy supports one peer; got $peer_count (${peer_list% })"
    else
        return 0
    fi
    echo "  Set AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS=1 only when the peers may stay unable to boot until redeployed."
    return 1
}

_cluster_target_refusal() {
    [ "$DEPLOY_ALL_NODES" = "1" ] && [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 0
    echo "✗ [schema-order] AGENTDESK_DEPLOY_BINARY cannot be tied to the source the peers receive; deploy a build of this source"
    echo "  Set AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS=1 only when the peers may stay on another source."
    return 1
}

_schema_order_guard_before_build() {
    local peers
    peers="$(_schema_order_peers)"
    [ -n "$peers" ] || return 0
    _cluster_target_refusal || return 1
    _migration_floor_may_advance || return 0
    _schema_order_refusal "$peers"
}

_doctor_migration_snapshot() {
    local binary="$1" json_tmp
    json_tmp=$(mktemp "${TMPDIR:-/tmp}/agentdesk-schema-snapshot.XXXXXX") || return 1
    "$binary" doctor --json >"$json_tmp" 2>/dev/null || true
    python3 - "$json_tmp" <<'PY'
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        data = json.load(handle)
except Exception:
    sys.exit(1)
check = next((c for c in data.get("checks", []) if c.get("id") == "postgres_connection"), None)
evidence = (check or {}).get("evidence")
if not isinstance(evidence, dict):
    sys.exit(1)
pending = evidence.get("pending_versions")
applied = evidence.get("applied_count")
if not isinstance(pending, list) or not isinstance(applied, int):
    sys.exit(1)

def versions(key):
    return json.dumps(sorted(evidence.get(key) or []), separators=(",", ":"))

print(
    f"applied_count={applied} pending={versions('pending_versions')}"
    f" missing={versions('missing_from_resolved')}"
    f" unsuccessful={versions('unsuccessful_versions')}"
)
PY
    local rc=$?
    rm -f "$json_tmp"
    return "$rc"
}

_classify_schema_peer_failure() {
    local launched="$1" marker="$2" before="$3" after="$4"
    if [ -z "$before" ] || [ -z "$after" ]; then
        echo unresolved
    elif [ "$before" != "$after" ]; then
        echo advanced
    elif [ "$launched" = "1" ] && [ "$marker" != "failure" ] && [ "$marker" != "success" ]; then
        echo unresolved
    else
        echo unchanged
    fi
}

_pin_cluster_target_to_built_source() {
    local head_sha
    [ "$DEPLOY_ALL_NODES" = "1" ] && [ -n "$(_schema_order_peers)" ] || return 0
    _cluster_target_refusal || return 1
    head_sha="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    if [ -z "$DEPLOY_BUILT_SOURCE_SHA" ] || [ "$head_sha" != "$DEPLOY_BUILT_SOURCE_SHA" ]; then
        echo "✗ [schema-order] workspace HEAD (${head_sha:-unknown}) is not the source this node built (${DEPLOY_BUILT_SOURCE_SHA:-unknown}); refusing to send the peer another schema"
        return 1
    fi
    if [ -n "$(git -C "$REPO" status --porcelain -- migrations/postgres 2>/dev/null)" ]; then
        echo "✗ [schema-order] uncommitted changes under migrations/postgres cannot reach the peer; commit them first"
        return 1
    fi
    if [ -n "${DEPLOY_TARGET_SHA:-}" ] && [ "$DEPLOY_TARGET_SHA" != "$DEPLOY_BUILT_SOURCE_SHA" ]; then
        echo "✗ [schema-order] pinned target ${DEPLOY_TARGET_SHA} is not the built source ${DEPLOY_BUILT_SOURCE_SHA}"
        return 1
    fi
    DEPLOY_TARGET_SHA="$DEPLOY_BUILT_SOURCE_SHA"
    AGENTDESK_DEPLOY_TARGET_SHA="$DEPLOY_BUILT_SOURCE_SHA"
    export AGENTDESK_DEPLOY_TARGET_SHA
    echo "▸ [schema-order] peers pinned to the built source ${DEPLOY_BUILT_SOURCE_SHA}"
}

_run_schema_peers_first() {
    local peers before after verdict
    peers="$(_schema_order_peers)"
    [ -n "$peers" ] || return 0
    before="$(_doctor_migration_snapshot "$STAGED_BINARY")" || before=""
    if ! _migration_floor_may_advance && [[ "$before" == *" pending=[] "* ]]; then
        if [ "$DEPLOY_ALL_NODES" = 1 ] && [[ "$peers" != *$'\n'* && "$before" == *" missing=[] unsuccessful=[]" ]]; then
            exec 7</dev/null
            PARALLEL_PEER="$peers"
            echo "═══ Cluster Deploy → Peers ═══"
            exec 7< <(
                if _deploy_to_one_peer "$peers" "$@" 3>&1 >&2; then
                    printf 'verified\n%s' "${CAMPAIGN_LEDGER_PEER_ROWS:-}"
                fi
            )
        fi
        return 0
    fi
    _schema_order_refusal "$peers" || return 1
    echo "▸ [schema-order] the shared Postgres schema advances — deploying the peer before this node migrates or restarts"
    PEER_LEG_LAUNCHED=0
    PEER_VERDICT_MARKER="unknown"
    SCHEMA_PEERS_FIRST_STATE=running
    if _deploy_to_all_peers "$@"; then
        MIGRATION_FLOOR_ARMED=1
        SCHEMA_PEERS_FIRST_STATE=completed
        return 0
    fi
    after="$(_doctor_migration_snapshot "$STAGED_BINARY")" || after=""
    verdict="$(_classify_schema_peer_failure "$PEER_LEG_LAUNCHED" "$PEER_VERDICT_MARKER" "$before" "$after")"
    case "$verdict" in
        unchanged)
            SCHEMA_PEERS_FIRST_STATE=failed
            echo "✗ [schema-order] the peer leg failed and the shared schema is unchanged ($after); this node was not migrated or restarted"
            return 1
            ;;
        advanced)
            # shellcheck disable=SC2034
            MIGRATION_FLOOR_ARMED=1
            SCHEMA_PEERS_FIRST_STATE=failed
            SCHEMA_PEERS_FIRST_FAILED=1
            echo "⚠ [schema-order] the peer leg failed after the shared schema moved (before: $before; after: $after); finishing this node on the new binary"
            return 0
            ;;
        *)
            SCHEMA_PEERS_FIRST_STATE=unresolved
            echo "✗ [schema-order] the peer leg failed and the shared schema state is unknown (before: ${before:-unknown}; after: ${after:-unknown}; peer marker: $PEER_VERDICT_MARKER)"
            echo "  The staged binary is kept, not installed; check the peer log and doctor, then redeploy."
            return 1
            ;;
    esac
}

_finish_cluster_stage() {
    if [ -n "${PARALLEL_PEER:-}" ]; then
        local verdict=""
        IFS= read -r verdict <&7 || true
        CAMPAIGN_LEDGER_PEER_ROWS="$(cat <&7)"
        [ -z "$CAMPAIGN_LEDGER_PEER_ROWS" ] || CAMPAIGN_LEDGER_PEER_ROWS+=$'\n'
        PARALLEL_PEER=""
        exec 7<&-
        if [ "$verdict" != verified ]; then echo "✗ Cluster deploy: 1 peer(s) failed"; return 1; fi
    elif [ "$SCHEMA_PEERS_FIRST_STATE" != completed ]; then
        if [ "$SCHEMA_PEERS_FIRST_FAILED" = "1" ]; then
            echo "✗ [schema-order] this node finished on the new binary, but the peer leg failed after the shared schema advanced"
            return 1
        fi
        [ "$DEPLOY_ALL_NODES" = "1" ] && [ -z "$SCHEMA_PEERS_FIRST_STATE" ] || return 0
        _deploy_to_all_peers "$@" || return 1
        return 0
    fi
    echo "═══ Cluster Deploy Complete (all peer verdicts verified) ═══"
}

_prepare_release_migrations() {
    _pin_cluster_target_to_built_source || return 1
    _run_schema_peers_first "$@"
}

_doctor_postgres_preflight() {
    local label=$1 doctor_json_tmp doctor_rc
    doctor_json_tmp=$(mktemp "${TMPDIR:-/tmp}/agentdesk-doctor.XXXXXX.json") || return 1
    set +e
    "$SOURCE_BINARY" doctor --json >"$doctor_json_tmp" 2>/dev/null
    doctor_rc=$?
    set -e
    if [ ! -s "$doctor_json_tmp" ]; then
        echo "✗ ${label} did not return JSON output."
        rm -f "$doctor_json_tmp"
        return 1
    fi
    if ! python3 - "$doctor_json_tmp" <<'PY'
import json
import sys

path = sys.argv[1]
with open(path, "r", encoding="utf-8") as f:
    data = json.load(f)

checks = data.get("checks", [])
postgres = next((c for c in checks if c.get("id") == "postgres_connection"), None)
if not postgres:
    print("✗ Doctor preflight missing postgres_connection check.")
    raise SystemExit(1)

status = str(postgres.get("status", "")).lower()
evidence = postgres.get("evidence") or {}
drift_fields = {
    "missing_from_resolved": evidence.get("missing_from_resolved") or [],
    "unsuccessful_versions": evidence.get("unsuccessful_versions") or [],
    "checksum_mismatches": evidence.get("checksum_mismatches") or [],
}
drift = {key: value for key, value in drift_fields.items() if value}
if status in {"pass", "ok", "info"} and not drift:
    raise SystemExit(0)

detail = postgres.get("detail") or "no detail"
actual = postgres.get("actual") or "unknown"
if drift:
    drift_json = json.dumps(drift, sort_keys=True)
    print(f"✗ Doctor postgres preflight failed: status={status}, drift={drift_json}, detail={detail}, actual={actual}")
else:
    print(f"✗ Doctor postgres preflight failed: status={status}, detail={detail}, actual={actual}")
raise SystemExit(1)
PY
    then
        rm -f "$doctor_json_tmp"
        return 1
    fi
    if [ "$doctor_rc" -ne 0 ]; then
        echo "⚠ doctor command returned non-zero ($doctor_rc), but postgres preflight check passed."
    fi
    rm -f "$doctor_json_tmp"
}
