#!/usr/bin/env bash

_manifest_source_field() {
    local manifest="${RELEASE_SOURCE_ROLLBACK_RECORD:-$ADK_REL/runtime/release-source.json}"
    [ -f "$manifest" ] || return 1
    python3 - "$manifest" "$1" <<'PY' 2>/dev/null
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        data = json.load(handle)
except Exception:
    sys.exit(1)
value = data.get(sys.argv[2]) or ""
if not value:
    sys.exit(1)
print(value)
PY
}

_migration_floor_may_advance() {
    local new_path new_name old_name old_head added
    new_path="$(_latest_postgres_migration_path 2>/dev/null || true)"
    if [ -z "$new_path" ]; then
        echo "  ⚠ [migration-floor] cannot resolve the latest migration under $REPO/migrations/postgres — assuming it may advance" >&2
        return 0
    fi
    new_name="$(basename "$new_path")"
    old_name="$(_manifest_source_field latest_postgres_migration || true)"
    if [ -z "$old_name" ]; then
        echo "  ⚠ [migration-floor] no previous-deploy migration record ($ADK_REL/runtime/release-source.json) — assuming ${new_name} may advance" >&2
        return 0
    fi
    _migration_advanced "$new_name" "$old_name" && return 0
    old_head="$(_manifest_source_field repo_head || true)"
    if [ -z "$old_head" ] || ! added="$(git -C "$REPO" diff --name-only --no-renames --diff-filter=A \
        "$old_head" -- ':(glob)migrations/postgres/*.sql' 2>/dev/null)"; then
        echo "  ⚠ [migration-floor] cannot compare migrations with the previous deploy (${old_head:-no repo_head}) — assuming they may advance" >&2
        return 0
    fi
    [ -n "$added" ]
}

_rollback_would_brick_on_migration() {
    if [ "${AGENTDESK_DEPLOY_FORCE_ROLLBACK:-0}" = "1" ]; then
        echo "  ▸ [rollback-guard] AGENTDESK_DEPLOY_FORCE_ROLLBACK=1 — skipping migration-advance guard" >&2
        return 1
    fi
    if _migration_floor_may_advance; then
        echo "  ▸ [rollback-guard] the new source's migration is ahead of the rollback target — unsafe to roll back" >&2
        return 0
    fi
    echo "  ▸ [rollback-guard] the rollback target is at/ahead of the new migration — safe to roll back" >&2
    return 1
}

_binary_build_flag() {
    local value
    value="$(python3 - "$1" "$2" 2>/dev/null <<'PY'
import json
import subprocess
import sys

binary, field = sys.argv[1], sys.argv[2]
try:
    run = subprocess.run([binary, "build-info"], capture_output=True, timeout=30, check=True)
    data = json.loads(run.stdout)
except Exception:
    data = None
value = data.get(field) if isinstance(data, dict) and type(data.get("schema")) is int and data["schema"] == 1 else None
print("true" if value is True else "false" if value is False else "unknown")
PY
)" || value=unknown
    echo "${value:-unknown}"
}

_manifest_o_tui_writer() {
    local manifest="${RELEASE_SOURCE_ROLLBACK_RECORD:-$ADK_REL/runtime/release-source.json}"
    [ -f "$manifest" ] || return 1
    python3 - "$manifest" <<'PY' 2>/dev/null
import json
import sys

try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        data = json.load(handle)
except Exception:
    sys.exit(1)
value = data.get("o_tui_writer")
if not isinstance(value, str) or not value:
    sys.exit(1)
print(value)
PY
}

_rollback_would_revert_o_ledger() {
    local floor field
    for field in o_ledger_operator_resume o_ledger_input_notice o_ledger_scheduled_input_notice; do
        floor="$ADK_REL/o_store/${field#o_ledger_}.floor"
        [ -e "$floor" ] || [ -L "$floor" ] || continue
        if ! python3 - "${RELEASE_SOURCE_ROLLBACK_RECORD:-$ADK_REL/runtime/release-source.json}" "$field" <<'PY' 2>/dev/null
import json
import sys
try:
    with open(sys.argv[1], encoding="utf-8") as handle:
        compatible = json.load(handle).get(sys.argv[2]) is True
except (OSError, ValueError, AttributeError):
    compatible = False
sys.exit(0 if compatible else 1)
PY
        then
            return 0
        fi
    done
    return 1
}

_binary_would_revert_o_ledger() {
    local floor field
    for field in o_ledger_operator_resume o_ledger_input_notice o_ledger_scheduled_input_notice; do
        floor="$ADK_REL/o_store/${field#o_ledger_}.floor"
        [ -e "$floor" ] || [ -L "$floor" ] || continue
        [ "$(_binary_build_flag "$1" "$field")" = "true" ] || return 0
    done
    return 1
}

_rollback_would_revert_o_writer() {
    local new_value old_value
    new_value="$(_binary_build_flag "${REL_BINARY:-}" o_tui_writer)"
    if [ "$new_value" = "false" ]; then
        return 1
    fi
    old_value="$(_manifest_o_tui_writer || true)"
    if [ "$old_value" = "true" ]; then
        echo "  ▸ [rollback-guard] the rollback target is also an O writer build — safe to roll back" >&2
        return 1
    fi
    echo "  ▸ [rollback-guard] O writer switch is ${new_value} here and ${old_value:-unrecorded} on the rollback target — unsafe to roll back" >&2
    return 0
}

_rollback_would_revert_o_spool() {
    local reason
    if reason="$(python3 - "${REL_BINARY:-}" "${REL_BINARY_BACKUP:-}" 2>/dev/null <<'PY'
import json
import subprocess
import sys

def capability(binary):
    run = subprocess.run([binary, "build-info"], capture_output=True, timeout=30, check=True)
    data = json.loads(run.stdout)
    if not isinstance(data, dict) or type(data.get("schema")) is not int or data["schema"] != 1:
        raise ValueError("unknown build-info schema")
    return data

try:
    version = capability(sys.argv[1]).get("o_spool_write_version")
    versions = capability(sys.argv[2]).get("o_spool_readable_versions")
    if type(version) is not int or version <= 0 or not isinstance(versions, list) or not versions:
        raise ValueError("missing or malformed spool capabilities")
    if any(type(item) is not int or item <= 0 for item in versions):
        raise ValueError("malformed spool reader versions")
except Exception:
    print("could not read valid O spool build-info capabilities")
    sys.exit(1)
if version not in versions:
    print(f"rollback target cannot read O spool write version {version}")
    sys.exit(1)
PY
)"; then
        return 1
    fi
    echo "  ▸ [rollback-guard] ${reason:-O spool capability check failed} — unsafe to roll back" >&2
    return 0
}

_rollback_would_revert_agy_acp() {
    local reason
    if reason="$(python3 -I "$SCRIPT_DIR/agy_acp_rollback.py" "${ADK_REL:-}" "${REL_BINARY_BACKUP:-}" 2>/dev/null)"; then
        return 1
    fi
    echo "  ▸ [rollback-guard] ${reason:-recorded ACP compatibility could not be checked} — unsafe to roll back" >&2
    return 0
}

_external_artifact_would_skip_o_writer() {
    local value
    [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 1
    if [ "$(_binary_build_flag "$AGENTDESK_DEPLOY_BINARY" o_ledger_operator_resume)" != "false" ]; then
        echo "✗ OperatorResume capability requires this source's own build; external artifact refused" >&2
        return 0
    fi
    value="$(_binary_build_flag "$AGENTDESK_DEPLOY_BINARY" o_tui_writer)"
    [ "$value" != "false" ] || return 1
    echo "✗ O writer switch is ${value} in this artifact; AGENTDESK_DEPLOY_BINARY is refused — deploy a build of this source" >&2
    return 0
}

_signal_release_lock_pid() {
    local pid="$1" signal="$2" args=""
    if [[ "$pid" =~ ^[1-9][0-9]*$ ]]; then
        args=$(ps -ww -o args= -p "$pid" 2>/dev/null || true)
    fi
    case "$args" in
        "$ADK_REL/bin/agentdesk dcserver"|"$ADK_REL/bin/agentdesk dcserver "*|\
        "$ADK_REL/bin/agentdesk --json dcserver"|"$ADK_REL/bin/agentdesk --json dcserver "*)
            kill "$signal" "$pid" 2>/dev/null ;;
        *)
            echo "  ⚠ Refusing signal $signal to lock PID $pid: not the release agentdesk dcserver" >&2
            return 1 ;;
    esac
}

_wait_release_stopped() {
    local target="$1" pid="$2" allow_sigkill="${3:-0}" wait_secs=0 job_loaded pid_alive
    while :; do
        job_loaded=0
        pid_alive=0
        if launchctl print "$target" >/dev/null 2>&1; then job_loaded=1; fi
        if [ -n "$pid" ] && _signal_release_lock_pid "$pid" -0; then
            pid_alive=1
        else
            pid=""
        fi
        if [ "$job_loaded" = 0 ] && [ "$pid_alive" = 0 ]; then
            echo "  ✓ release job unloaded and old process terminated (${wait_secs}s)"
            return 0
        fi
        if [ "$wait_secs" -ge 15 ]; then
            if [ "$allow_sigkill" = 1 ] && [ "$pid_alive" = 1 ] && [ "$wait_secs" -eq 15 ]; then
                echo "  ⚠ PID $pid did not exit after 15s — checking before SIGKILL"
                _signal_release_lock_pid "$pid" -9 || true
                sleep 1
                wait_secs=16
                continue
            fi
            echo "  ✗ Release stop timed out for $target after ${wait_secs}s; refusing bootstrap" >&2
            return 1
        fi
        sleep 1
        wait_secs=$((wait_secs + 1))
    done
}

_capture_deploy_preexisting_reader_alarms() {
    local health_body
    DEPLOY_PREEXISTING_READER_CHANNEL_IDS=""
    DEPLOY_DEGRADED_BEFORE=""
    if health_body=$(curl -s --max-time 5 "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}/api/health" 2>/dev/null); then
        DEPLOY_PREEXISTING_READER_CHANNEL_IDS=$(printf '%s' "$health_body" | python3 -c '
import json
import re
import sys

body = json.load(sys.stdin)
reasons = body.get("degraded_reasons") if isinstance(body, dict) else None
if not isinstance(reasons, list) or not all(isinstance(reason, str) for reason in reasons):
    raise ValueError("invalid degraded_reasons")
ids = []
for reason in reasons:
    match = re.fullmatch(r"tui_o:too_many_readers:([0-9]+)", reason)
    if match and match[1] not in ids:
        ids.append(match[1])
print("|".join(ids))
' 2>/dev/null) || DEPLOY_PREEXISTING_READER_CHANNEL_IDS=""
        # shellcheck disable=SC2034
        DEPLOY_DEGRADED_BEFORE=$(_deploy_degraded_before_blocking "$health_body" || true)
    fi
    echo "▸ Pre-existing reader-count alarms (non-blocking after deploy): ${DEPLOY_PREEXISTING_READER_CHANNEL_IDS:-none}"
}

_rollback_release_binary() {
    local rel_binary="${REL_BINARY:-}"
    local rel_backup="${REL_BINARY_BACKUP:-}"
    local plist="${PLIST_REL:-}"
    local rel_port="${REL_PORT:-${AGENTDESK_REL_PORT:-${ADK_DEFAULT_PORT:-8791}}}"
    local domain rollback_pid=""

    [ -n "$rel_binary" ] && [ -n "$plist" ] || return 0
    if [ ! -f "$rel_backup" ]; then
        echo "⚠ No rollback backup available (${rel_backup:-unset} missing) — cannot auto-rollback"
        return 0
    fi

    if _rollback_would_brick_on_migration; then
        echo ""
        echo "🛑 ROLLBACK REFUSED — schema migrations advanced beyond the rollback target (#4348)"
        echo "   The new binary already applied a Postgres migration to the SHARED database that"
        echo "   the previous binary ($rel_backup) does not embed. Restarting the old binary would"
        echo "   fail with 'migration was previously applied but is missing in the resolved"
        echo "   migrations' and REFUSE TO BOOT. Because the migration row lives in the shared"
        echo "   Postgres, rolling back would ALSO brick every other node on its next restart —"
        echo "   turning a one-node deploy failure into a cluster-wide outage."
        echo ""
        echo "   FAIL-FORWARD: leaving the NEW binary live (it is what is currently running under"
        echo "   launchd). The rollback backup at $rel_backup is kept for manual use."
        echo ""
        echo "   MANUAL INTERVENTION REQUIRED:"
        echo "     1. Check whether the new binary is actually serving:"
        echo "          curl -s http://${ADK_DEFAULT_LOOPBACK}:${rel_port}/api/health"
        echo "        If it reports server_up/db/dashboard true, the deploy likely tripped a"
        echo "        readiness edge case — confirm it is serving and no rollback is needed."
        echo "     2. If the new binary is genuinely broken, FIX FORWARD: patch the code and"
        echo "        redeploy. Do NOT downgrade the binary while the newer migration is applied."
        echo "     3. A manual downgrade is only safe AFTER you revert the migration on the shared"
        echo "        Postgres. To force the classic auto-rollback on a re-run (once the DB is"
        echo "        reverted), set AGENTDESK_DEPLOY_FORCE_ROLLBACK=1."
        echo "     4. Release logs: ${ADK_REL:-}/logs/"
        echo ""
        return 0
    fi

    if _rollback_would_revert_o_writer; then
        echo ""
        echo "🛑 ROLLBACK REFUSED — the rollback target is not an O writer build"
        echo "   Restarting $rel_backup would hand Discord output back to the Legacy relay."
        echo "   FAIL-FORWARD: the NEW binary stays live; $rel_backup is preserved for manual use."
        echo "   Check http://${ADK_DEFAULT_LOOPBACK}:${rel_port}/api/health and fix forward."
        echo "   Release logs: ${ADK_REL:-}/logs/"
        echo ""
        return 0
    fi

    if _rollback_would_revert_o_ledger; then
        echo "🛑 ROLLBACK REFUSED — O ledger floor requires a compatible reader"
        echo "   The new binary stays live; $rel_backup is preserved. Fix forward with a compatible build."
        return 0
    fi

    if _rollback_would_revert_o_child_store; then
        echo "🛑 ROLLBACK REFUSED — O child store floor requires a complete child-output reader"
        echo "   The new binary stays live; $rel_backup is preserved. Fix forward with a compatible build."
        return 0
    fi

    if _rollback_would_revert_o_spool; then
        echo "🛑 ROLLBACK REFUSED — the rollback target must read the current O spool format"
        echo "   The new binary stays live; $rel_backup is preserved. Fix forward with a compatible build."
        return 0
    fi

    if _rollback_would_revert_agy_acp; then
        echo "🛑 ROLLBACK REFUSED — recorded ACP requires compatible relay, O journal and marker readers"
        echo "   The new binary stays live; $rel_backup is preserved. Fix forward with a compatible build."
        return 0
    fi

    echo "↩ Rolling back release binary to previous good version..."
    domain="$(_launchd_domain)" || domain="gui/$(id -u 2>/dev/null)"
    if [ -f "$ADK_REL/runtime/dcserver.lock" ]; then
        rollback_pid=$(cat "$ADK_REL/runtime/dcserver.lock" 2>/dev/null || true)
    fi
    if ! launchctl bootout "$domain/$plist"; then
        echo "⚠ Rollback bootout failed for $domain/$plist — checking whether release stopped" >&2
    fi
    tmux kill-session -t "${AGENTDESK_RELEASE_TMUX_SESSION:-AgentDesk-dcserver-release-manual}" 2>/dev/null || true
    if ! _wait_release_stopped "$domain/$plist" "$rollback_pid"; then
        echo "✗ Rollback stop was not confirmed — backup preserved; manual intervention required" >&2
        return 0
    fi
    local refused=0 record_failed=0
    if _rollback_would_revert_o_child_store; then
        echo "🛑 ROLLBACK REFUSED — an O child store floor appeared before the swap"
        echo "   The new binary restarts unswapped; $rel_backup is preserved. Fix forward with a compatible build."
        refused=1
    elif _rollback_would_revert_agy_acp; then
        echo "🛑 ROLLBACK REFUSED — recorded ACP needs a compatible reader before the swap"
        echo "   The new binary restarts unswapped; $rel_backup is preserved. Fix forward with a compatible build."
        refused=1
    else
        chflags nouchg "$rel_binary" 2>/dev/null || true
        if ! rm -f "$rel_binary.source.json" || ! mv -f "$rel_backup" "$rel_binary"; then
            echo "✗ Failed to restore previous binary from $rel_backup — manual intervention required"
            return 0
        fi
        if [ -f "$rel_backup.source.json" ]; then
            mv -f "$rel_backup.source.json" "$rel_binary.source.json" || true
        fi
        if [ -f "${RELEASE_SOURCE_ROLLBACK_RECORD:-}" ]; then
            mv -f "$RELEASE_SOURCE_ROLLBACK_RECORD" "$ADK_REL/runtime/release-source.json" || record_failed=1
        elif [ "${RELEASE_SOURCE_WRITTEN:-0}" = 1 ]; then
            rm -f "$ADK_REL/runtime/release-source.json" || record_failed=1
        fi
        if [ "$record_failed" = 1 ]; then
            echo "⚠ Rollback could not restore $ADK_REL/runtime/release-source.json — it still describes the new binary" >&2
        fi
        chflags uchg "$rel_binary" 2>/dev/null || true
        echo "↩ Previous binary restored — restarting release..."
    fi
    xattr -d com.apple.quarantine "$HOME/Library/LaunchAgents/$plist.plist" 2>/dev/null || true
    if ! launchctl bootstrap "$domain" "$HOME/Library/LaunchAgents/$plist.plist"; then
        echo "⚠ launchd bootstrap failed during rollback — using tmux fallback"
        start_release_tmux_fallback || true
    fi
    if (unset AGENTDESK_DEPLOY_ALLOW_DEGRADED; wait_for_http_service_health "$plist" "$rel_port" "$DEPLOY_HEALTH_RETRIES" "$DEPLOY_HEALTH_DELAY_SECS" 1 1 1 1); then
        if [ "$refused" = 1 ]; then
            echo "✓ New binary restarted healthy on :${rel_port} — rollback refused"
        else
            echo "✓ Rollback succeeded — release healthy on :${rel_port} with previous binary"
            [ "$record_failed" = 0 ] || echo "⚠ Rollback left a stale release-source record — fix $ADK_REL/runtime/release-source.json by hand"
        fi
    else
        echo "✗ Rollback restart did not reach healthy state — manual intervention required (logs: ${ADK_REL:-}/logs/)"
    fi
}

_migration_floor_artifact_path() {
    local base="$1" path="$1" n=0
    while [ -e "$path" ]; do
        n=$((n + 1))
        path="$base.$n"
    done
    printf '%s' "$path"
}

_preserve_staged_binary_for_recovery() {
    local target
    [ -n "${STAGED_BINARY:-}" ] && [ -e "${STAGED_BINARY:-}" ] || return 1
    target="$(_migration_floor_artifact_path "$ADK_REL/bin/agentdesk.migration-floor-recovery")"
    if mv -f "$STAGED_BINARY" "$target"; then
        if [ -f "$STAGED_BINARY.source.json" ]; then
            mv -f "$STAGED_BINARY.source.json" "$target.source.json" || true
        fi
        STAGED_BINARY=""
        echo "   Migration-capable binary preserved at $target"
        return 0
    fi
    echo "   ⚠ Could not preserve the staged binary at $target; it remains at $STAGED_BINARY" >&2
    STAGED_BINARY=""
    return 1
}

_recover_or_preserve_past_migration_floor() {
    local rel_binary="${REL_BINARY:-$ADK_REL/bin/agentdesk}"
    local keep

    [ -n "${STAGED_BINARY:-}" ] && [ -e "${STAGED_BINARY:-}" ] || return 0

    echo ""
    echo "🛑 DEPLOY ABORTED PAST THE MIGRATION FLOOR"
    echo "   Postgres may already carry a migration that $rel_binary does not embed,"
    echo "   so that binary could refuse to boot and launchd would crash-loop it."

    chflags nouchg "$rel_binary" 2>/dev/null || true
    if [ -e "$rel_binary" ]; then
        keep="$(_migration_floor_artifact_path "$ADK_REL/bin/agentdesk.pre-migration-floor")"
        if ! cp -p "$rel_binary" "$keep" 2>/dev/null; then
            rm -f "$keep" 2>/dev/null || true
            echo "✗ Could not keep a copy of $rel_binary — refusing to overwrite it" >&2
            _preserve_staged_binary_for_recovery || true
            echo "   Free space under $ADK_REL/bin, then redeploy." >&2
            return 0
        fi
        echo "   Replaced binary kept at $keep"
    fi
    if [ -f "$rel_binary.source.json" ] && [ -f "${keep:-}" ]; then
        cp -p "$rel_binary.source.json" "$keep.source.json" || true
    fi
    if ! rm -f "$rel_binary.source.json" || ! mv -f "$STAGED_BINARY" "$rel_binary"; then
        echo "✗ Could not install the staged binary over $rel_binary" >&2
        _preserve_staged_binary_for_recovery || true
        return 0
    fi
    if [ -f "$STAGED_BINARY.source.json" ]; then
        mv -f "$STAGED_BINARY.source.json" "$rel_binary.source.json" || true
    fi
    STAGED_BINARY=""
    echo "✓ Installed the binary that ran the database migration at $rel_binary."
    echo "   The running process keeps its own image; the next restart picks this up."
}

_binary_would_revert_o_child_store() {
    local rel_root="${ADK_REL:-${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}}"
    local floor="$rel_root/o_store/thread_children.floor"
    [ -e "$floor" ] || [ -L "$floor" ] || return 1
    [ "$(_binary_build_flag "$1" o_store_thread_children)" = "true" ] || return 0
    return 1
}

_rollback_would_revert_o_child_store() {
    _binary_would_revert_o_child_store "${REL_BINARY_BACKUP:-}"
}

_backup_release_generation() {
    REL_BINARY="$ADK_REL/bin/agentdesk"
    REL_BINARY_BACKUP="$ADK_REL/bin/agentdesk.prev"
    chflags nouchg "$REL_BINARY" 2>/dev/null || true
    if [ -f "$REL_BINARY_BACKUP" ]; then
        echo "▸ Preserving existing last-known-good backup for rollback (prior deploy left one)..."
        chflags nouchg "$REL_BINARY_BACKUP" 2>/dev/null || true
    elif [ -f "$REL_BINARY" ]; then
        echo "▸ Backing up current release binary for rollback..."
        cp -p "$REL_BINARY" "$REL_BINARY_BACKUP.tmp"
        rm -f "$REL_BINARY_BACKUP.source.json" "$ADK_REL/runtime/release-source.json.prev"
        mv -f "$REL_BINARY_BACKUP.tmp" "$REL_BINARY_BACKUP"
        REL_BINARY_BACKUP_FRESH=1
        if [ -f "$REL_BINARY.source.json" ] \
            && cp -p "$REL_BINARY.source.json" "$REL_BINARY_BACKUP.source.json.tmp"; then
            mv -f "$REL_BINARY_BACKUP.source.json.tmp" "$REL_BINARY_BACKUP.source.json" || true
        fi
        rm -f "$REL_BINARY_BACKUP.source.json.tmp" || true
    fi
# >>> BEGIN release-source backup
    RELEASE_SOURCE_ROLLBACK_RECORD="$ADK_REL/runtime/release-source.json.prev"
    if [ "${REL_BINARY_BACKUP_FRESH:-0}" = 1 ] && [ -f "$ADK_REL/runtime/release-source.json" ]; then
        if ! cp -p "$ADK_REL/runtime/release-source.json" "$RELEASE_SOURCE_ROLLBACK_RECORD.tmp" \
            || ! mv -f "$RELEASE_SOURCE_ROLLBACK_RECORD.tmp" "$RELEASE_SOURCE_ROLLBACK_RECORD"; then
            rm -f "$RELEASE_SOURCE_ROLLBACK_RECORD.tmp"
        fi
    fi
# <<< END release-source backup
}
