#!/usr/bin/env bash

_emit_terminal_deploy_marker() {
    local status="${1:-0}"
    [ "$status" -ne 0 ] || return 0
    echo "═══ DEPLOY FAILED (exit=${status}) ═══"
}

_finalize_detached_helper() {
    local status="${1:-0}"
    [ "$DEPLOY_DETACHED_CHILD" = "1" ] || return 0
    [ -n "$REPORT_CHANNEL_ID" ] || return 0

    local content
    if [ "$status" -eq 0 ]; then
        content="✅ release deploy complete
relay wedge: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE:-not run: wedge check did not execute}"
    else
        content="❌ release deploy failed (exit ${status})
log: ${DEPLOY_LOG_PATH:-n/a}"
        local summary
        summary=$(_tail_for_summary "$DEPLOY_LOG_PATH")
        if [ -n "$summary" ]; then
            content="${content}
${summary}"
        fi
    fi

    _notify_channel "$content"
}

_self_hosted_release_session() {
    [ "$DEPLOY_DETACHED_CHILD" != "1" ] || return 1
    [ -n "${TMUX:-}" ] || return 1
    [ -n "$REPORT_CHANNEL_ID" ] || return 1
    [ -n "$REPORT_PROVIDER" ] || return 1
    return 0
}

_acquire_release_deploy_lock() {
    if [ "${AGENTDESK_DEPLOY_LOCK_HELD:-0}" = "1" ]; then
        echo "▸ [gate] Release deploy lock acquired"
        return 0
    fi

    mkdir -p "$(dirname "$DEPLOY_LOCK_FILE")"
    echo "▸ [gate] Waiting for release deploy lock: $DEPLOY_LOCK_FILE"

    if command -v lockf >/dev/null 2>&1; then
        exec env AGENTDESK_DEPLOY_LOCK_HELD=1 \
            lockf -k -t "$DEPLOY_LOCK_TIMEOUT_SECS" "$DEPLOY_LOCK_FILE" "$0" "$@"
    fi

    if command -v flock >/dev/null 2>&1; then
        exec env AGENTDESK_DEPLOY_LOCK_HELD=1 \
            flock -w "$DEPLOY_LOCK_TIMEOUT_SECS" "$DEPLOY_LOCK_FILE" "$0" "$@"
    fi

    local lock_dir="${DEPLOY_LOCK_FILE}.d"
    local waited=0
    while ! mkdir "$lock_dir" 2>/dev/null; do
        if [ "$waited" -ge "$DEPLOY_LOCK_TIMEOUT_SECS" ]; then
            echo "✗ [gate] Timed out waiting for release deploy lock after ${DEPLOY_LOCK_TIMEOUT_SECS}s"
            if [ -f "$lock_dir/pid" ]; then
                echo "  holder pid: $(cat "$lock_dir/pid" 2>/dev/null || echo "?")"
            fi
            exit 1
        fi
        sleep 2
        waited=$((waited + 2))
    done
    # shellcheck disable=SC2034
    DEPLOY_MKDIR_LOCK_DIR="$lock_dir"
    printf '%s\n' "$$" > "$lock_dir/pid" 2>/dev/null || true
    echo "▸ [gate] Release deploy lock acquired"
}

_spawn_detached_helper() {
    local tasks_dir="$ADK_REL/runtime/self_hosted_deploy"
    mkdir -p "$tasks_dir"

    local stamp
    stamp=$(date '+%Y%m%d-%H%M%S')
    local helper_session="ADK-deploy-${REPORT_CHANNEL_ID}-${stamp}"
    local log_path="$tasks_dir/deploy-release-${REPORT_PROVIDER}-${REPORT_CHANNEL_ID}-${stamp}.log"
    local helper_script="$tasks_dir/deploy-release-${REPORT_PROVIDER}-${REPORT_CHANNEL_ID}-${stamp}.sh"
    local quoted_args=""
    if [ "$#" -gt 0 ]; then
        quoted_args=$(printf ' %q' "$@")
    fi

    cat > "$helper_script" <<EOF
#!/usr/bin/env bash
set -euo pipefail
exec >>$(printf '%q' "$log_path") 2>&1
sleep $(printf '%q' "$DEPLOY_DELAY_SECS")
export AGENTDESK_REPORT_CHANNEL_ID=$(printf '%q' "$REPORT_CHANNEL_ID")
export AGENTDESK_REPORT_PROVIDER=$(printf '%q' "$REPORT_PROVIDER")
export AGENTDESK_RESTART_REPORT_ORIGIN=$(printf '%q' "$AGENTDESK_RESTART_REPORT_ORIGIN")
export AGENTDESK_REPO_DIR=$(printf '%q' "$REPO")
export AGENTDESK_ROOT_DIR=$(printf '%q' "$ADK_REL")
export AGENTDESK_DEPLOY_DETACHED_CHILD=1
export AGENTDESK_CAMPAIGN_LEDGER_ID=$(printf '%q' "${CAMPAIGN_LEDGER_SELECTED_ID:-}")
export AGENTDESK_DEPLOY_LOG_PATH=$(printf '%q' "$log_path")
export AGENTDESK_DEPLOY_TEST_MODE=$(printf '%q' "$DEPLOY_TEST_MODE")
export AGENTDESK_RESTART_PERSISTENCE_NOT_REQUIRED=$(printf '%q' "${AGENTDESK_RESTART_PERSISTENCE_NOT_REQUIRED:-0}")
export AGENTDESK_POST_DEPLOY_SMOKE_SCOPE=$(printf '%q' "$POST_DEPLOY_SMOKE_SCOPE")
export AGENTDESK_CODESIGN_IDENTITY=$(printf '%q' "${AGENTDESK_CODESIGN_IDENTITY:-}")
export AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=$(printf '%q' "${AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN:-}")
export AGENTDESK_CODESIGN_KEYCHAIN_OP_REF=$(printf '%q' "${AGENTDESK_CODESIGN_KEYCHAIN_OP_REF:-}")
export AGENTDESK_CODESIGN_KEYCHAIN_NAME=$(printf '%q' "${AGENTDESK_CODESIGN_KEYCHAIN_NAME:-}")
export AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR=$(printf '%q' "${AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR:-}")
export AGENTDESK_DEPLOY_SHARED_CONFIG=$(printf '%q' "${AGENTDESK_DEPLOY_SHARED_CONFIG:-}")
export AGENTDESK_DEPLOY_BINARY=$(printf '%q' "${AGENTDESK_DEPLOY_BINARY:-}")
export AGENTDESK_DEPLOY_FAST=$(printf '%q' "${AGENTDESK_DEPLOY_FAST:-0}")
export AGENTDESK_DEPLOY_SKIP_FRESHNESS=$(printf '%q' "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}")
export AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=$(printf '%q' "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}")
export AGENTDESK_DEPLOY_TARGET_SHA=$(printf '%q' "${AGENTDESK_DEPLOY_TARGET_SHA:-}")
export AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY=$(printf '%q' "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}")
export AGENTDESK_DEPLOY_FORCE_FULL=$(printf '%q' "${AGENTDESK_DEPLOY_FORCE_FULL:-0}")
export AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS=$(printf '%q' "${AGENTDESK_DEPLOY_ALLOW_SCHEMA_AHEAD_OF_PEERS:-0}")
export AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK=$(printf '%q' "${AGENTDESK_DEPLOY_PEER_BUILD_FALLBACK:-0}")
export AGENTDESK_DEPLOY_BUILD_ANYWHERE=$(printf '%q' "${AGENTDESK_DEPLOY_BUILD_ANYWHERE:-0}")
export AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT=$(printf '%q' "${AGENTDESK_DEPLOY_FORCE_RESOURCE_PREFLIGHT:-0}")
$(if [ "${AGENTDESK_DEPLOY_ALLOW_DEGRADED+x}" = x ]; then printf 'export AGENTDESK_DEPLOY_ALLOW_DEGRADED=%q' "$AGENTDESK_DEPLOY_ALLOW_DEGRADED"; fi)
export AGENTDESK_DEPLOY_MAX_LOADAVG=$(printf '%q' "${AGENTDESK_DEPLOY_MAX_LOADAVG:-}")
export AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL=$(printf '%q' "${AGENTDESK_DEPLOY_MAX_MEM_PRESSURE_LEVEL:-}")
export AGENTDESK_DEPLOY_HIGH_CPU_PCT=$(printf '%q' "${AGENTDESK_DEPLOY_HIGH_CPU_PCT:-}")
export AGENTDESK_DEPLOY_RUNAWAY_CPU_RATIO=$(printf '%q' "${AGENTDESK_DEPLOY_RUNAWAY_CPU_RATIO:-}")
export AGENTDESK_DEPLOY_RUNAWAY_MIN_ELAPSED=$(printf '%q' "${AGENTDESK_DEPLOY_RUNAWAY_MIN_ELAPSED:-}")
export AGENTDESK_DEPLOY_ALLOW_NON_MAIN=$(printf '%q' "${AGENTDESK_DEPLOY_ALLOW_NON_MAIN:-0}")
export AGENTDESK_DEPLOY_ALLOW_DIRTY=$(printf '%q' "${AGENTDESK_DEPLOY_ALLOW_DIRTY:-0}")
export AGENTDESK_DEPLOY_LOCK_FILE=$(printf '%q' "$DEPLOY_LOCK_FILE")
export AGENTDESK_DEPLOY_LOCK_TIMEOUT_SECS=$(printf '%q' "$DEPLOY_LOCK_TIMEOUT_SECS")
export AGENTDESK_DEPLOY_PEER_VERDICT_TIMEOUT_SECS=$(printf '%q' "$DEPLOY_PEER_VERDICT_TIMEOUT_SECS")
export AGENTDESK_DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS=$(printf '%q' "$DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS")
export AGENTDESK_DEPLOY_ALL_NODES=$(printf '%q' "${DEPLOY_ALL_NODES:-0}")
export AGENTDESK_DEPLOY_PEERS=$(printf '%q' "${AGENTDESK_DEPLOY_PEERS:-}")
export AGENTDESK_DEPLOY_PEERS_FILE=$(printf '%q' "${AGENTDESK_DEPLOY_PEERS_FILE:-}")
export AGENTDESK_DEPLOY_PEER_INVOCATION=$(printf '%q' "${AGENTDESK_DEPLOY_PEER_INVOCATION:-0}")
export AGENTDESK_BUNDLE_ID=$(printf '%q' "${AGENTDESK_BUNDLE_ID:-}")
export AGENTDESK_DCSERVER_LABEL=$(printf '%q' "$PLIST_REL")
export AGENTDESK_PLIST_REL=$(printf '%q' "${AGENTDESK_PLIST_REL:-}")
export AGENTDESK_DEPLOY_REPORT_SOURCE=$(printf '%q' "${AGENTDESK_DEPLOY_REPORT_SOURCE:-}")
$(if [ "${AGENTDESK_OBSIDIAN_AGENTS_SRC+x}" = x ]; then printf 'export AGENTDESK_OBSIDIAN_AGENTS_SRC=%q' "$AGENTDESK_OBSIDIAN_AGENTS_SRC"; else printf 'unset AGENTDESK_OBSIDIAN_AGENTS_SRC'; fi)
unset AGENTDESK_DEPLOY_LOCK_HELD
cd $(printf '%q' "$REPO")
exec $(printf '%q' "$SCRIPT_DIR/deploy-release.sh")${quoted_args}
EOF
    chmod +x "$helper_script"
    tmux new-session -d -s "$helper_session" "$helper_script"

    echo "▸ Self-hosted release deploy detected — using detached helper"
    echo "  helper tmux: $helper_session"
    echo "  helper log: $log_path"
    echo ""
    echo "  ⚠ DO NOT end the turn yet."
    echo "    The deploy runs detached so this operator turn is not killed mid-restart,"
    echo "    but the success/failure outcome must be verified BEFORE you reply."
    echo ""
    echo "    Poll the helper log in this turn until one terminal line appears:"
    echo "      success: ═══ Deploy Complete ═══"
    echo "      failure: ═══ DEPLOY FAILED (exit=N) ═══"
    echo "    With --all-nodes these are printed only AFTER every peer leg has finished,"
    echo "    so the wait below covers the cluster verdict too (#5189)."
    echo ""
    echo "    One-shot wait command (polling loop — self-terminates after match):"
    echo "      LOG=$log_path; until [ -f \"\$LOG\" ] && grep -qm1 -E '^═══ Deploy Complete ═══|^═══ DEPLOY FAILED' \"\$LOG\"; do sleep 3; done; grep -E '^═══ Deploy Complete ═══|^═══ DEPLOY FAILED' \"\$LOG\" | tail -1"
    echo ""
    echo "    ⚠ DO NOT use 'tail -F | grep -m1' — grep -m1 exits on match but tail -F stays alive"
    echo "      on inotify wait, leaving the bash task hung past helper completion."
    echo ""
    echo "    On failure: read the log tail, diagnose the root cause (e.g. freshness gate,"
    echo "    codesign, health timeout), fix it in this same turn, and re-run deploy-release.sh."
}
