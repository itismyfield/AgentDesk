#!/usr/bin/env bash

_stage_release_dashboard() {
    echo "▸ [timing] phase=release-binary seconds=$((SECONDS - BINARY_PHASE_STARTED)) transferred=$PEER_BINARY_ACCEPTED"
    DASHBOARD_PHASE_STARTED="$SECONDS"
    . "$SCRIPT_DIR/lib/dashboard_build_commit.sh"
    KEEP_DEPLOYED_DASHBOARD=0
    if _dashboard_build_commit keep "$REPO" "$ADK_REL/dashboard/dist"; then
        KEEP_DEPLOYED_DASHBOARD=1
        STAGING_PHASE_STARTED="$SECONDS"
    else
        if [ "$PEER_BINARY_ACCEPTED" = 1 ] || [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ]; then _preflight_resource_contention || exit 1; fi
        _ensure_dashboard_dependencies
        echo "▸ Building dashboard..."
        DASHBOARD_BUILD_COMMIT="$(_dashboard_build_commit capture "$REPO")" || DASHBOARD_BUILD_COMMIT=""
        (cd "$REPO/dashboard" && npm run build --silent)
        _dashboard_build_commit write "$DASHBOARD_BUILD_COMMIT" "$REPO/dashboard/dist" 2>/dev/null || echo "⚠ dashboard build commit not recorded"
        echo "▸ [timing] phase=dashboard-build seconds=$((SECONDS - DASHBOARD_PHASE_STARTED))"
        # shellcheck disable=SC2034
        STAGING_PHASE_STARTED="$SECONDS"

        if ! DASHBOARD_SOURCE=$(_resolve_dashboard_source); then
            echo "✗ Dashboard build succeeded but dist not found — aborting"
            exit 1
        fi

        echo "▸ Staging dashboard..."
        mkdir -p "$ADK_REL/dashboard"
        DIST_STAGED="$ADK_REL/dashboard/dist.new"
        rm -rf "$DIST_STAGED"
        cp -r "$DASHBOARD_SOURCE" "$DIST_STAGED"
    fi
}

_stage_release_prompts() {
    OBSIDIAN_DEFAULT_VAULT_ROOT="$HOME/ObsidianVault"
    if [ -d "$ADK_REL/ObsidianVault" ]; then
        OBSIDIAN_DEFAULT_VAULT_ROOT="$ADK_REL/ObsidianVault"
    fi
    OBSIDIAN_AGENTS_SRC="${AGENTDESK_OBSIDIAN_AGENTS_SRC:-${OBSIDIAN_VAULT_ROOT:-$OBSIDIAN_DEFAULT_VAULT_ROOT}/RemoteVault/adk-config/agents}"
    if [ -d "$OBSIDIAN_AGENTS_SRC" ]; then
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
            echo "⚠ Optional connector obsidian_agent_prompts invalid: $OBSIDIAN_AGENTS_SRC"
            echo "  state=missing_path reason=missing_path; core release deploy will continue."
        else
            echo "ℹ Optional connector obsidian_agent_prompts skipped: $OBSIDIAN_AGENTS_SRC"
            echo "  state=missing_config reason=missing_config; core release deploy will continue."
        fi
        echo "  Existing $ADK_REL/config/agents/ will be retained."
    fi
}

_stage_release_assets() {
    echo "▸ Staging managed skills..."
    SKILLS_STAGED="$ADK_REL/skills.new"
    rm -rf "$SKILLS_STAGED"
    mkdir -p "$SKILLS_STAGED"
    rsync -a --delete "$REPO/skills/" "$SKILLS_STAGED/"

    echo "▸ Staging policies..."
    POLICIES_STAGED="$ADK_REL/policies.new"
    rm -rf "$POLICIES_STAGED"
    mkdir -p "$POLICIES_STAGED"
    rsync -a --delete "$REPO/policies/" "$POLICIES_STAGED/"

    . "$SCRIPT_DIR/lib/deploy_routines.sh"
    ROUTINES_STAGED="$(_stage_release_routines "$REPO" "$ADK_REL")"

    if [ -d "$REPO/scripts/launchd-migrated" ]; then
        echo "▸ Staging launchd-migrated entrypoints..."
        LAUNCHD_MIGRATED_STAGED="$ADK_REL/scripts/launchd-migrated.new"
        rm -rf "$LAUNCHD_MIGRATED_STAGED"
        mkdir -p "$LAUNCHD_MIGRATED_STAGED"
        rsync -a --delete "$REPO/scripts/launchd-migrated/" "$LAUNCHD_MIGRATED_STAGED/"
    else
        echo "⚠ Launchd-migrated entrypoint source missing: $REPO/scripts/launchd-migrated"
        echo "  Skipping launchd-migrated entrypoint staging — existing $ADK_REL/scripts/launchd-migrated/ will be retained."
    fi

    if [ -f "$REPO/scripts/queue-stability-batch.sh" ]; then
        echo "▸ Staging release root script entrypoints..."
        RELEASE_ROOT_SCRIPTS_STAGED="$ADK_REL/scripts.root.new"
        rm -rf "$RELEASE_ROOT_SCRIPTS_STAGED"
        mkdir -p "$RELEASE_ROOT_SCRIPTS_STAGED"
        cp "$REPO/scripts/_defaults.sh" "$RELEASE_ROOT_SCRIPTS_STAGED/_defaults.sh"
        cp "$REPO/scripts/queue-stability-batch.sh" "$RELEASE_ROOT_SCRIPTS_STAGED/queue-stability-batch.sh"
        chmod +x "$RELEASE_ROOT_SCRIPTS_STAGED/queue-stability-batch.sh"
    else
        echo "⚠ Queue stability entrypoint source missing: $REPO/scripts/queue-stability-batch.sh"
        echo "  Skipping queue stability entrypoint staging — existing $ADK_REL/scripts/queue-stability-batch.sh will be retained."
    fi
}

_swap_release_dashboard() {
    if [ "$KEEP_DEPLOYED_DASHBOARD" != 1 ]; then
        if [ ! -d "$DIST_STAGED" ]; then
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

_sync_release_policy_directory() {
    AGENTDESK_YAML="$(_release_config_path)"
    if [ -f "$AGENTDESK_YAML" ]; then
        POLICIES_DIR_MIGRATION=$(python3 - "$AGENTDESK_YAML" "$ADK_REL/policies" <<'PYEOF' 2>&1
import os
import re
import shutil
import sys
import tempfile

path, want = sys.argv[1], sys.argv[2]
with open(path) as f:
    lines = f.readlines()

out = []
in_policies = False
changed = False
previous = None
unsupported = None
for line in lines:
    body = line.rstrip("\n")
    if re.match(r"^policies:\s*\{", body):
        # Flow-style mapping (policies: {dir: ...}) — refuse to edit rather
        # than risk a bad rewrite; surfaced as a WARN by the caller.
        unsupported = "inline-map"
        in_policies = False
    elif re.match(r"^policies:\s*(#.*)?$", body):
        in_policies = True
    elif in_policies and body.strip() and not body[:1].isspace():
        in_policies = False
    if in_policies:
        # A '#' starts a comment only after whitespace (YAML); an unquoted
        # value may itself contain '#'. Bare/comment-only dir is healed too.
        empty = re.match(r"^(\s+dir:)((?:\s+#.*)|\s*)$", body)
        value = None if empty else re.match(r"^(\s+dir:\s*)([\"']?)(.+?)\2(\s+#.*)?\s*$", body)
        if empty:
            previous = ""
            comment = empty.group(2) if "#" in empty.group(2) else ""
            line = f"{empty.group(1)} {want}{comment}\n"
            changed = True
        elif value:
            previous = value.group(3)
            if previous != want:
                quote = value.group(2)
                tail = value.group(4) or ""
                line = f"{value.group(1)}{quote}{want}{quote}{tail}\n"
                changed = True
    out.append(line)

if changed:
    shutil.copy2(path, path + ".bak-policies-dir")
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path) or ".", prefix=".agentdesk.yaml.")
    try:
        with os.fdopen(fd, "w") as f:
            f.writelines(out)
        shutil.copymode(path, tmp)
        os.replace(tmp, path)
    except BaseException:
        os.unlink(tmp)
        raise
if unsupported:
    print(f"changed=unsupported style={unsupported} previous={previous}")
else:
    print(f"changed={changed} previous={previous}")
PYEOF
    ) || POLICIES_DIR_MIGRATION="error: python exited $?"
        case "$POLICIES_DIR_MIGRATION" in
            changed=True*)
                echo "▸ Migrated policies.dir → $ADK_REL/policies ($POLICIES_DIR_MIGRATION; backup: $AGENTDESK_YAML.bak-policies-dir) [#3288]"
                ;;
            changed=False*)
                ;;
            *)
                echo "⚠ policies.dir drift check failed (non-fatal): $POLICIES_DIR_MIGRATION"
                echo "  Verify $AGENTDESK_YAML policies.dir points at $ADK_REL/policies [#3288]"
                ;;
        esac
    fi
}

_install_release_assets() {
    if [ -n "${ROUTINES_STAGED:-}" ] && [ -d "$ROUTINES_STAGED" ]; then
        rm -rf "$ADK_REL/routines.old"
        [ -d "$ADK_REL/routines" ] && mv "$ADK_REL/routines" "$ADK_REL/routines.old"
        mv "$ROUTINES_STAGED" "$ADK_REL/routines"
        ROUTINES_STAGED=""
        rm -rf "$ADK_REL/routines.old"
    fi

    if [ -n "${LAUNCHD_MIGRATED_STAGED:-}" ] && [ -d "$LAUNCHD_MIGRATED_STAGED" ]; then
        mkdir -p "$ADK_REL/scripts"
        rm -rf "$ADK_REL/scripts/launchd-migrated.old"
        [ -d "$ADK_REL/scripts/launchd-migrated" ] && mv "$ADK_REL/scripts/launchd-migrated" "$ADK_REL/scripts/launchd-migrated.old"
        mv "$LAUNCHD_MIGRATED_STAGED" "$ADK_REL/scripts/launchd-migrated"
        LAUNCHD_MIGRATED_STAGED=""
        rm -rf "$ADK_REL/scripts/launchd-migrated.old"
    fi

    if [ -n "${RELEASE_ROOT_SCRIPTS_STAGED:-}" ] && [ -d "$RELEASE_ROOT_SCRIPTS_STAGED" ]; then
        mkdir -p "$ADK_REL/scripts"
        mv -f "$RELEASE_ROOT_SCRIPTS_STAGED/_defaults.sh" "$ADK_REL/scripts/_defaults.sh"
        mv -f "$RELEASE_ROOT_SCRIPTS_STAGED/queue-stability-batch.sh" "$ADK_REL/scripts/queue-stability-batch.sh"
        chmod +x "$ADK_REL/scripts/queue-stability-batch.sh"
        rm -rf "$RELEASE_ROOT_SCRIPTS_STAGED"
        RELEASE_ROOT_SCRIPTS_STAGED=""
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
        rm -f "$REL_BINARY_BACKUP.source.json" "$RELEASE_SOURCE_ROLLBACK_RECORD" \
            "$ADK_REL"/runtime/legacy_body_census-test-{evidence,identity}.json.prev 2>/dev/null || true
    fi
    rm -f "$REL_BINARY_BACKUP.tmp" 2>/dev/null || true
    _drop_policy_generation_backup "$ADK_REL" "$REL_BINARY_BACKUP"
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
