#!/usr/bin/env bash

_receive_peer_dashboard() {
    python3 - "$AGENTDESK_DEPLOY_PEER_ARTIFACT_DIR" "$1" <<'PY'
import hashlib
import io
import json
import sys
import zipfile
from pathlib import Path

root = Path(sys.argv[1])
try:
    manifest = json.loads((root / "manifest.json").read_text())
    data = (root / "dashboard.zip").read_bytes()
    if hashlib.sha256(data).hexdigest() != manifest["dashboard_sha256"]:
        raise ValueError("SHA256 mismatch")
    with zipfile.ZipFile(io.BytesIO(data)) as bundle:
        bundle.getinfo("index.html")
        if sys.argv[2]:
            bundle.extractall(sys.argv[2])
except (OSError, KeyError, ValueError, TypeError, zipfile.BadZipFile) as error:
    sys.exit(f"DEPLOY_FAILED_PEER: dashboard verification failed: {error}")
PY
}

_stage_release_dashboard() {
    echo "▸ [timing] phase=release-binary seconds=$((SECONDS - BINARY_PHASE_STARTED)) transferred=$PEER_BINARY_ACCEPTED"
    DASHBOARD_PHASE_STARTED="$SECONDS"
    . "$SCRIPT_DIR/lib/dashboard_build_commit.sh"
    KEEP_DEPLOYED_DASHBOARD=0
    if _dashboard_build_commit keep "$REPO" "$ADK_REL/dashboard/dist"; then
        KEEP_DEPLOYED_DASHBOARD=1
        DASHBOARD_SOURCE="$ADK_REL/dashboard/dist"
        STAGING_PHASE_STARTED="$SECONDS"
        if [ "$PEER_BINARY_ACCEPTED" = 1 ]; then _receive_peer_dashboard "" || exit 1; fi
        return 0
    fi
    if [ "$PEER_BINARY_ACCEPTED" != 1 ]; then
        if [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ]; then _preflight_resource_contention || exit 1; fi
        _ensure_dashboard_dependencies
        echo "▸ Building dashboard..."
        DASHBOARD_BUILD_COMMIT="$(_dashboard_build_commit capture "$REPO")" || DASHBOARD_BUILD_COMMIT=""
        (cd "$REPO/dashboard" && npm run lint --silent && npm run build --silent)
        _dashboard_build_commit write "$DASHBOARD_BUILD_COMMIT" "$REPO/dashboard/dist" 2>/dev/null || echo "⚠ dashboard build commit not recorded"
        echo "▸ [timing] phase=dashboard-build seconds=$((SECONDS - DASHBOARD_PHASE_STARTED))"
        if ! DASHBOARD_SOURCE=$(_resolve_dashboard_source); then
            echo "✗ Dashboard build succeeded but dist not found — aborting"
            exit 1
        fi
    fi
    # shellcheck disable=SC2034
    STAGING_PHASE_STARTED="$SECONDS"
    echo "▸ Staging dashboard..."
    mkdir -p "$ADK_REL/dashboard"
    DIST_STAGED="$ADK_REL/dashboard/dist.new"
    rm -rf "$DIST_STAGED"
    if [ "$PEER_BINARY_ACCEPTED" = 1 ]; then
        _receive_peer_dashboard "$DIST_STAGED" || exit 1
    else
        cp -r "$DASHBOARD_SOURCE" "$DIST_STAGED"
    fi
}

_stage_release_prompts() {
    if [ -f "$REL_LAUNCHD_ENV_FILE" ] && [ "${AGENTDESK_OBSIDIAN_AGENTS_SRC+x}" != x ]; then
        _apply_launchd_env_file_to_shell "$REL_LAUNCHD_ENV_FILE" --only AGENTDESK_OBSIDIAN_AGENTS_SRC
    fi
    OBSIDIAN_AGENTS_SRC="${AGENTDESK_OBSIDIAN_AGENTS_SRC:-}"
    if [ -n "$OBSIDIAN_AGENTS_SRC" ] && [ -d "$OBSIDIAN_AGENTS_SRC" ]; then
        echo "▸ Staging agent prompts from Obsidian vault..."
        PROMPTS_STAGED="$ADK_REL/config/agents.new"
        rm -rf "$PROMPTS_STAGED"
        mkdir -p "$PROMPTS_STAGED"
        rsync -a "$OBSIDIAN_AGENTS_SRC/" "$PROMPTS_STAGED/"
        prompt_check_rc=0
        python3 "$REPO/scripts/check_prompt_api_routes.py" --repo "$REPO" --prompts "$PROMPTS_STAGED" || prompt_check_rc=$?
        if [ "$prompt_check_rc" -ne 0 ]; then
            if [ "$DEPLOY_STRICT_PROMPTS" = "1" ]; then
                case "$prompt_check_rc" in
                    1) echo "✗ Prompt API route check failed: unknown paths (exit=1); --strict-prompts stops release deploy." ;;
                    *) echo "✗ Prompt API route inspection unavailable (exit=$prompt_check_rc); --strict-prompts stops release deploy." ;;
                esac
                exit "$prompt_check_rc"
            fi
            echo "⚠ Prompt API route inspection warning; core release deploy will continue."
        fi
    else
        if [ -n "${AGENTDESK_OBSIDIAN_AGENTS_SRC:-}" ]; then
            echo "⚠ Optional connector obsidian_agent_prompts has an invalid configured source"
            echo "  state=missing_path reason=missing_path; core release deploy will continue."
        else
            echo "ℹ Optional connector obsidian_agent_prompts skipped"
            echo "  state=missing_config reason=missing_config; core release deploy will continue."
        fi
        echo "  Existing $ADK_REL/config/agents/ will be retained."
    fi
}

_stage_release_acp_agents() {
    local source="$REPO/sidecars/acp-agents" sets="$ADK_REL/acp-agents/sets" staged
    local digest cached
    digest="$(_sha256_file "$source/package-lock.json")"
    [ -n "$digest" ] || return 1
    ACP_AGENTS_SET="$sets/$digest"
    for cached in "$sets/$digest".* "$sets/$digest"; do
        [ -d "$cached" ] || continue
        if [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" = 1 ] || node "$source/verify.mjs" "$cached"; then
            ACP_AGENTS_SET="$cached"
            return 0
        fi
    done
    if [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" = 1 ]; then
        echo "⚠ Offline/emergency deploy keeps the linked ACP adapters"
        ACP_AGENTS_SET=""
        return 0
    fi
    echo "▸ Installing pinned ACP adapters..."
    mkdir -p "$sets"
    staged="$(mktemp -d "$sets/new.XXXXXX")"
    cp "$source/package.json" "$source/package-lock.json" "$source/.npmrc" "$staged/"
    if ! (cd "$staged" && npm ci --omit=dev --omit=optional --ignore-scripts --no-audit --no-fund) ||
        ! node "$source/verify.mjs" "$staged"; then
        rm -rf "$staged"
        echo "✗ ACP adapters did not initialize; the linked adapters are unchanged" >&2
        return 1
    fi
    if [ -e "$ACP_AGENTS_SET" ] || [ -L "$ACP_AGENTS_SET" ]; then
        ACP_AGENTS_SET="$sets/$digest.${staged##*.}"
    fi
    mv "$staged" "$ACP_AGENTS_SET"
}

_link_release_acp_agents() {
    local link="$ADK_REL/acp-agents/node_modules" previous old
    [ -n "${ACP_AGENTS_SET:-}" ] || return 0
    previous="$(readlink "$link" || true)"
    [ "$previous" != "$ACP_AGENTS_SET/node_modules" ] || return 0
    ln -sfn "$ACP_AGENTS_SET/node_modules" "$link"
    for old in "$ADK_REL/acp-agents/sets"/*; do
        case "$old/node_modules" in
            "$ACP_AGENTS_SET/node_modules"|"$previous") ;;
            *) rm -rf "$old" ;;
        esac
    done
}

_stage_release_assets() {
    _stage_release_acp_agents

    echo "▸ Staging managed skills..."
    SKILLS_STAGED="$ADK_REL/skills.new"
    rm -rf "$SKILLS_STAGED"
    mkdir -p "$SKILLS_STAGED"
    rsync -a --delete "$REPO/skills/" "$SKILLS_STAGED/"

    . "$SCRIPT_DIR/lib/deploy_routines.sh"
    ROUTINES_STAGED="$(_stage_release_routines "$REPO" "$ADK_REL")"
}

_swap_release_dashboard() {
    if [ "$KEEP_DEPLOYED_DASHBOARD" != 1 ]; then
        if [ ! -d "$DIST_STAGED" ]; then
            if [ "$PEER_BINARY_ACCEPTED" = 1 ]; then
                echo "✗ Verified dashboard staging directory missing: $DIST_STAGED" >&2
                exit 1
            fi
            echo "⚠ Dashboard staging dir missing ($DIST_STAGED) — re-staging from source"
            cp -r "$DASHBOARD_SOURCE" "$DIST_STAGED"
        fi
        rm -rf "$ADK_REL/dashboard/dist.old"
        if [ -d "$ADK_REL/dashboard/dist" ]; then
            mv "$ADK_REL/dashboard/dist" "$ADK_REL/dashboard/dist.old"
        fi
        if ! mv "$DIST_STAGED" "$ADK_REL/dashboard/dist"; then
            echo "✗ Dashboard swap failed — restoring from backup"
            [ -d "$ADK_REL/dashboard/dist.old" ] && mv "$ADK_REL/dashboard/dist.old" "$ADK_REL/dashboard/dist"
        fi
        rm -rf "$ADK_REL/dashboard/dist.old"
    fi
}

_install_release_skills() {
    rm -rf "$ADK_REL/skills.old"
    [ -d "$ADK_REL/skills" ] && mv "$ADK_REL/skills" "$ADK_REL/skills.old"
    mv "$SKILLS_STAGED" "$ADK_REL/skills"
    rm -rf "$ADK_REL/skills.old"
}

_install_release_assets() {
    _link_release_acp_agents

    if [ -n "${ROUTINES_STAGED:-}" ] && [ -d "$ROUTINES_STAGED" ]; then
        rm -rf "$ADK_REL/routines.old"
        [ -d "$ADK_REL/routines" ] && mv "$ADK_REL/routines" "$ADK_REL/routines.old"
        mv "$ROUTINES_STAGED" "$ADK_REL/routines"
        ROUTINES_STAGED=""
        rm -rf "$ADK_REL/routines.old"
    fi

    if [ -n "${PROMPTS_STAGED:-}" ] && [ -d "$PROMPTS_STAGED" ]; then
        rm -rf "$ADK_REL/config/agents.old"
        [ -d "$ADK_REL/config/agents" ] && mv "$ADK_REL/config/agents" "$ADK_REL/config/agents.old"
        mv "$PROMPTS_STAGED" "$ADK_REL/config/agents"
        rm -rf "$ADK_REL/config/agents.old"
        [ ! -e "$ADK_REL/config/agents/_shared.md" ] && ln -s _shared.prompt.md "$ADK_REL/config/agents/_shared.md" 2>/dev/null || true
    fi

    echo "▸ Ensuring global agentdesk CLI..."
    "$SCRIPT_DIR/ensure-agentdesk-cli.sh"

    if [ -f "$REL_LAUNCHD_ENV_FILE" ]; then
        echo "▸ Syncing release launchd env..."
        sync_launchd_plist_environment_from_file "$HOME/Library/LaunchAgents/$PLIST_REL.plist" "$REL_LAUNCHD_ENV_FILE"
    fi
}

_ship_release_dsym() {
    src_dsym="$SOURCE_BINARY.dSYM"
    [ -d "$src_dsym" ] || return 0
    dest_dsym="$REL_BINARY.dSYM"
    rm -rf "$dest_dsym.tmp" "$dest_dsym.old" 2>/dev/null || true
    cp -RL "$src_dsym" "$dest_dsym.tmp" || return 0
    if [ -d "$dest_dsym" ]; then
        mv -f "$dest_dsym" "$dest_dsym.old" 2>/dev/null || true
    fi
    if mv -f "$dest_dsym.tmp" "$dest_dsym" 2>/dev/null; then
        rm -rf "$dest_dsym.old" 2>/dev/null || true
    elif [ -d "$dest_dsym.old" ]; then
        mv -f "$dest_dsym.old" "$dest_dsym" 2>/dev/null || true
        rm -rf "$dest_dsym.tmp" 2>/dev/null || true
    fi
    return 0
}

_finish_release_assets() {
    _ship_release_dsym || true
    if [ -d "$REL_BINARY.dSYM" ]; then
        echo "▸ Shipped debug symbols: $REL_BINARY.dSYM"
    else
        echo "⚠ No .dSYM alongside $SOURCE_BINARY — hang dumps will show function"
        echo "  names but no file:line. Check [profile.release] split-debuginfo."
    fi
    chflags uchg "$REL_BINARY" 2>/dev/null || true
    chflags nouchg "$REL_BINARY_BACKUP" 2>/dev/null || true
    rm -f "$REL_BINARY_BACKUP" 2>/dev/null || true
    if [ ! -e "$REL_BINARY_BACKUP" ]; then
        rm -f "$REL_BINARY_BACKUP.source.json" "$RELEASE_SOURCE_ROLLBACK_RECORD" 2>/dev/null || true
    fi
    rm -f "$REL_BINARY_BACKUP.tmp" 2>/dev/null || true
}

_report_release_health() {
    if _health_json_unhealthy_only_no_provider_runtimes "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}"; then
        echo "✓ Release is serving on :${REL_PORT} (deploy-ready: no provider runtimes registered —"
        echo "  leader-only / no-agent-session node; runtime /api/health stays unhealthy for"
        echo "  monitoring, but the server, DB, and dashboard are up [#4348])"
    elif [ "${DEPLOY_KEPT_PREEXISTING_DEGRADED:-0}" = 1 ]; then
        echo "⚠ Release is serving on :${REL_PORT} degraded only by causes present before the deploy (#8496)"
    elif _health_json_field_exists "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}" "fully_recovered" \
      && ! _health_json_field_is_true "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}" "fully_recovered"; then
        echo "✓ Release is serving on :${REL_PORT} (startup recovery still in progress)"
    elif _health_json_reconcile_only "${WAIT_FOR_HTTP_SERVICE_LAST_HEALTH_JSON:-}"; then
        echo "✓ Release is serving on :${REL_PORT} (provider reconcile in progress)"
    else
        echo "✓ Release is healthy on :${REL_PORT}"
    fi
}
