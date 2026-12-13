#!/usr/bin/env bash

_resolve_dashboard_source() {
    local candidate="$REPO/dashboard/dist"
    if [ -d "$candidate" ]; then
        local resolved
        resolved="$(cd "$candidate" && pwd -P)"
        if [ -f "$resolved/index.html" ]; then
            printf '%s\n' "$resolved"
            return 0
        fi
    fi
    return 1
}

_ensure_dashboard_dependencies() {
    local dashboard_dir="$REPO/dashboard"
    [ -d "$dashboard_dir" ] || return 0

    bash "$SCRIPT_DIR/check-dashboard-toolchain.sh" "$REPO"
    if [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" = "1" ]; then
        echo "▸ Offline/emergency deploy: validating cached dashboard dependencies..."
        if node "$SCRIPT_DIR/check-dashboard-install-state.mjs" "$dashboard_dir"; then
            echo "✓ Reusing dashboard dependencies that exactly match package-lock.json"
            return 0
        fi
        echo "✗ Offline/emergency deploy cannot prove cached dashboard dependencies match package-lock.json" >&2
        echo "  Existing node_modules was preserved. Run npm ci while online, then retry." >&2
        return 1
    fi
    echo "▸ Installing dashboard dependencies from package-lock.json..."
    bash "$SCRIPT_DIR/install-dashboard-dependencies.sh" "$dashboard_dir"
    node "$SCRIPT_DIR/check-dashboard-install-state.mjs" "$dashboard_dir"
}

_resolve_default_release_binary() {
    local profile_dir="${1:-release}"
    local target_dir
    target_dir="$(cd "$REPO" && cargo metadata --format-version 1 --no-deps 2>/dev/null | jq -r '.target_directory // empty' 2>/dev/null || true)"
    if [ -z "$target_dir" ]; then
        target_dir="${CARGO_TARGET_DIR:-$REPO/target}"
    fi
    case "$target_dir" in
        /*) ;;
        *) target_dir="$REPO/$target_dir" ;;
    esac
    printf '%s/%s/agentdesk\n' "$target_dir" "$profile_dir"
}

_latest_postgres_migration_path() {
    local migrations_dir="$REPO/migrations/postgres"
    if [ ! -d "$migrations_dir" ]; then
        return 0
    fi
    find "$migrations_dir" -maxdepth 1 -type f -name '[0-9][0-9][0-9][0-9]_*.sql' 2>/dev/null \
        | sort \
        | tail -n 1
}

_sha256_file() {
    local path="$1"
    if [ -z "$path" ] || [ ! -f "$path" ]; then
        return 0
    fi
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$path" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$path" | awk '{print $1}'
    fi
}

_write_release_source_manifest() {
    mkdir -p "$ADK_REL/runtime"

    local manifest_tmp="$ADK_REL/runtime/release-source.json.new"
    local manifest_path="$ADK_REL/runtime/release-source.json"
    local generated_at repo_head repo_branch repo_upstream repo_upstream_sha repo_dirty repo_status latest_migration latest_migration_name latest_migration_sha

    generated_at="$(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    repo_head="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    repo_branch="$(git -C "$REPO" rev-parse --abbrev-ref HEAD 2>/dev/null || true)"
    repo_upstream="$(git -C "$REPO" rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>/dev/null || true)"
    repo_upstream_sha=""
    if [ -n "$repo_upstream" ]; then
        repo_upstream_sha="$(git -C "$REPO" rev-parse "$repo_upstream" 2>/dev/null || true)"
    fi
    repo_dirty="unknown"
    if repo_status="$(git -C "$REPO" status --porcelain --untracked-files=normal 2>/dev/null)"; then
        repo_dirty="false"
        [ -z "$repo_status" ] || repo_dirty="true"
    fi

    latest_migration="$(_latest_postgres_migration_path)"
    latest_migration_name=""
    latest_migration_sha=""
    if [ -n "$latest_migration" ]; then
        latest_migration_name="$(basename "$latest_migration")"
        latest_migration_sha="$(_sha256_file "$latest_migration")"
    fi

    AGENTDESK_MANIFEST_GENERATED_AT="$generated_at" \
    AGENTDESK_MANIFEST_REPO="$REPO" \
    AGENTDESK_MANIFEST_REPO_BRANCH="$repo_branch" \
    AGENTDESK_MANIFEST_REPO_HEAD="$repo_head" \
    AGENTDESK_MANIFEST_REPO_UPSTREAM="$repo_upstream" \
    AGENTDESK_MANIFEST_REPO_UPSTREAM_SHA="$repo_upstream_sha" \
    AGENTDESK_MANIFEST_REPO_DIRTY="$repo_dirty" \
    AGENTDESK_MANIFEST_SOURCE_BINARY="${SOURCE_BINARY:-}" \
    AGENTDESK_MANIFEST_BUILD_PROFILE="$DEPLOY_BUILD_PROFILE" \
    AGENTDESK_MANIFEST_LATEST_MIGRATION="$latest_migration_name" \
    AGENTDESK_MANIFEST_LATEST_MIGRATION_SHA="$latest_migration_sha" \
    AGENTDESK_MANIFEST_SIGNING_MODE="${RESOLVED_RELEASE_SIGNING_MODE:-unknown}" \
    AGENTDESK_MANIFEST_CODESIGN_IDENTITY="$CODESIGN_IDENTITY" \
    AGENTDESK_MANIFEST_ALLOW_ADHOC_RELEASE_SIGN="$ALLOW_ADHOC_RELEASE_SIGN" \
    AGENTDESK_MANIFEST_SKIP_TURN_DRAIN="${AGENTDESK_SKIP_TURN_DRAIN:-1}" \
    AGENTDESK_MANIFEST_SKIP_FRESHNESS="${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" \
    AGENTDESK_MANIFEST_SKIP_REMOTE_FRESHNESS="${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" \
    AGENTDESK_MANIFEST_O_TUI_WRITER="$(_binary_build_flag "${REL_BINARY:-}" o_tui_writer)" \
    AGENTDESK_MANIFEST_O_LEDGER_OPERATOR_RESUME="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_operator_resume)" \
    AGENTDESK_MANIFEST_O_LEDGER_INPUT_NOTICE="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_input_notice)" \
    AGENTDESK_MANIFEST_O_LEDGER_SCHEDULED_INPUT_NOTICE="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_scheduled_input_notice)" \
    python3 -B - "$manifest_tmp" "$REL_BINARY" "$SCRIPT_DIR" "${STAGED_SOURCE_ID:-}" \
        "${RELEASE_SOURCE_ROLLBACK_RECORD:-}" <<'PY'
import json
import os
from pathlib import Path
import sys

path = sys.argv[1]
payload = {
    "generated_at": os.environ.get("AGENTDESK_MANIFEST_GENERATED_AT", ""),
    "repo_path": os.environ.get("AGENTDESK_MANIFEST_REPO", ""),
    "repo_branch": os.environ.get("AGENTDESK_MANIFEST_REPO_BRANCH", ""),
    "repo_head": os.environ.get("AGENTDESK_MANIFEST_REPO_HEAD", ""),
    "repo_upstream": os.environ.get("AGENTDESK_MANIFEST_REPO_UPSTREAM", ""),
    "repo_upstream_sha": os.environ.get("AGENTDESK_MANIFEST_REPO_UPSTREAM_SHA", ""),
    "repo_dirty": os.environ.get("AGENTDESK_MANIFEST_REPO_DIRTY", "unknown"),
    "source_binary": os.environ.get("AGENTDESK_MANIFEST_SOURCE_BINARY", ""),
    "build_profile": os.environ.get("AGENTDESK_MANIFEST_BUILD_PROFILE", ""),
    "latest_postgres_migration": os.environ.get("AGENTDESK_MANIFEST_LATEST_MIGRATION", ""),
    "latest_postgres_migration_sha256": os.environ.get("AGENTDESK_MANIFEST_LATEST_MIGRATION_SHA", ""),
    "signing_mode": os.environ.get("AGENTDESK_MANIFEST_SIGNING_MODE", ""),
    "codesign_identity": os.environ.get("AGENTDESK_MANIFEST_CODESIGN_IDENTITY", ""),
    "allow_adhoc_release_sign": os.environ.get("AGENTDESK_MANIFEST_ALLOW_ADHOC_RELEASE_SIGN", ""),
    "skip_turn_drain": os.environ.get("AGENTDESK_MANIFEST_SKIP_TURN_DRAIN", "1"),
    "skip_freshness": os.environ.get("AGENTDESK_MANIFEST_SKIP_FRESHNESS", "0"),
    "skip_remote_freshness": os.environ.get("AGENTDESK_MANIFEST_SKIP_REMOTE_FRESHNESS", "0"),
    "o_tui_writer": os.environ.get("AGENTDESK_MANIFEST_O_TUI_WRITER", "unknown"),
    "o_ledger_operator_resume": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_OPERATOR_RESUME") == "true",
    "o_ledger_input_notice": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_INPUT_NOTICE") == "true",
    "o_ledger_scheduled_input_notice": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_SCHEDULED_INPUT_NOTICE") == "true",
}
if os.environ.get("AGENTDESK_CENSUS_EVIDENCE_DIR"):
    source_sha = sys.argv[4].partition(" ")[0]
    rollback_record = sys.argv[5]
    if not source_sha or source_sha != payload["repo_head"]:
        print("▸ Census attestation skipped: installed binary source is unknown or differs from checkout HEAD",
              file=sys.stderr)
    else:
        sys.path.insert(0, sys.argv[3])
        from package_release import census_bundle

        bundle = census_bundle(Path(payload["repo_path"]), Path(path).parent.parent, source_sha,
                               payload["repo_dirty"] != "false", Path(sys.argv[2]), log_unavailable=True,
                               rollback_manifest=Path(rollback_record) if rollback_record else None)
        if bundle["available"]:
            payload["legacy_body_census"] = bundle
with open(path, "w", encoding="utf-8") as handle:
    json.dump(payload, handle, ensure_ascii=False, indent=2, sort_keys=True)
    handle.write("\n")
PY
    mv -f "$manifest_tmp" "$manifest_path"
    echo "▸ Release source manifest: $manifest_path"
}

_verify_deploy_target_sha() {
    local head_sha
    head_sha="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    if [ "$head_sha" != "$DEPLOY_TARGET_SHA" ]; then
        echo "✗ Refusing release deploy: HEAD (${head_sha}) does not match AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA})"
        echo "  Check out the target commit first (for example: git reset --hard ${DEPLOY_TARGET_SHA} on main)."
        exit 1
    fi
    if ! git -C "$REPO" merge-base --is-ancestor "$DEPLOY_TARGET_SHA" origin/main 2>/dev/null; then
        echo "✗ Refusing release deploy: AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA}) is not an ancestor of origin/main"
        echo "  Only commits already merged to origin/main may be deployed as a pinned target."
        exit 1
    fi
    echo "▸ Deploy target pinned: ${DEPLOY_TARGET_SHA} (ancestor of origin/main)"
}

_verify_deploy_target_ci_green() {
    local conclusions
    if ! conclusions="$(cd "$REPO" && gh run list --workflow ci-main.yml --commit "$DEPLOY_TARGET_SHA" \
        --status success --limit 1 --json conclusion --jq '.[].conclusion' 2>&1)"; then
        echo "✗ Refusing release deploy: could not query CI Main for ${DEPLOY_TARGET_SHA}: ${conclusions}"
        exit 1
    fi
    if ! grep -qx 'success' <<<"$conclusions"; then
        echo "✗ Refusing release deploy: AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA}) has no successful CI Main run (got: ${conclusions:-none})"
        exit 1
    fi
    # shellcheck disable=SC2034
    DEPLOY_CI_GREEN_SHA="$DEPLOY_TARGET_SHA"
    echo "▸ Deploy target CI Main: success"
}

_check_repo_remote_freshness() {
    [ "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" != "1" ] || return 0
    [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != "1" ] || return 0
    [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 0
    git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1 || return 0

    if [ -n "${DEPLOY_TARGET_SHA:-}" ]; then
        echo "▸ Checking git freshness against origin/main (pinned target)..."
        if ! git -C "$REPO" fetch --quiet origin main; then
            echo "✗ Could not refresh origin/main; refusing release deploy from unverifiable source"
            echo "  Set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only for an intentional offline deploy."
            exit 1
        fi
        _verify_deploy_target_sha
        [ "$DEPLOY_PEER_INVOCATION" = "1" ] || _verify_deploy_target_ci_green
        return 0
    fi

    local upstream_ref remote_name remote_branch head_sha upstream_sha behind_count
    upstream_ref="$(git -C "$REPO" rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>/dev/null || true)"
    if [ -z "$upstream_ref" ]; then
        echo "⚠ No git upstream configured for $(git -C "$REPO" branch --show-current 2>/dev/null || echo HEAD); skipping remote freshness check"
        return 0
    fi

    remote_name="${upstream_ref%%/*}"
    remote_branch="${upstream_ref#*/}"
    echo "▸ Checking git freshness against ${upstream_ref}..."
    if ! git -C "$REPO" fetch --quiet "$remote_name" "$remote_branch"; then
        echo "✗ Could not refresh ${upstream_ref}; refusing release deploy from unverifiable source"
        echo "  Set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only for an intentional offline deploy."
        exit 1
    fi

    head_sha="$(git -C "$REPO" rev-parse HEAD)"
    upstream_sha="$(git -C "$REPO" rev-parse "$upstream_ref")"
    [ "$head_sha" != "$upstream_sha" ] || return 0

    behind_count="$(git -C "$REPO" rev-list --count "HEAD..$upstream_ref" 2>/dev/null || echo 0)"
    if [ "$behind_count" != "0" ]; then
        echo "✗ Repo HEAD is behind ${upstream_ref} by ${behind_count} commit(s); refusing stale release deploy"
        echo "  Pull/rebase before deploy, or set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only when intentional."
        exit 1
    fi
}

_check_repo_source_identity() {
    if [ -n "${DEPLOY_TARGET_SHA:-}" ]; then
        _verify_deploy_target_sha
        [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != "1" ] || return 0
    fi
    [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != "1" ] || return 0
    [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 0
    git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1 || return 0

    local branch head_sha head_short main_sha main_short dirty_status dirty_flag
    branch="$(git -C "$REPO" rev-parse --abbrev-ref HEAD 2>/dev/null || echo HEAD)"
    head_sha="$(git -C "$REPO" rev-parse HEAD)"
    head_short="$(git -C "$REPO" rev-parse --short=12 HEAD)"
    dirty_status="$(git -C "$REPO" status --porcelain)"
    if [ -n "$dirty_status" ]; then
        dirty_flag=true
    else
        dirty_flag=false
    fi

    if [ "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" != "1" ]; then
        if ! git -C "$REPO" fetch --quiet origin main; then
            echo "✗ Could not refresh origin/main; refusing release deploy from unverifiable source"
            echo "  Set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only for an intentional offline deploy."
            exit 1
        fi
    fi
    main_sha="$(git -C "$REPO" rev-parse origin/main 2>/dev/null || true)"
    main_short=""
    if [ -n "$main_sha" ]; then
        main_short="$(git -C "$REPO" rev-parse --short=12 origin/main 2>/dev/null || true)"
    fi

    echo "▸ Build source: branch=${branch} head=${head_short} origin/main=${main_short:-unknown} dirty=${dirty_flag}"

    if [ -z "${DEPLOY_TARGET_SHA:-}" ] && [ "${AGENTDESK_DEPLOY_ALLOW_NON_MAIN:-0}" != "1" ]; then
        if [ "$branch" != "main" ]; then
            echo "✗ Refusing release deploy from non-main branch: ${branch}"
            echo "  Switch to main and fast-forward, or set AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1 for an intentional branch deploy."
            exit 1
        fi
        if [ -n "$main_sha" ] && [ "$head_sha" != "$main_sha" ]; then
            echo "✗ Refusing release deploy: HEAD (${head_short}) does not match origin/main (${main_short})"
            echo "  Fast-forward to origin/main, or set AGENTDESK_DEPLOY_ALLOW_NON_MAIN=1 for an intentional local-source deploy."
            exit 1
        fi
    fi

    if [ "$dirty_flag" = true ] && [ "${AGENTDESK_DEPLOY_ALLOW_DIRTY:-0}" != "1" ]; then
        echo "✗ Refusing release deploy from a dirty worktree:"
        printf '%s\n' "$dirty_status" | sed 's/^/  /'
        echo "  Commit/stash local changes, or set AGENTDESK_DEPLOY_ALLOW_DIRTY=1 for an intentional dirty deploy."
        exit 1
    fi
}

_assert_release_binary_runtime_surface() {
    [ -f "$REPO/src/services/routines/runtime.rs" ] || return 0
    [ -f "$REPO/src/server/routes/routines.rs" ] || return 0
    command -v strings >/dev/null 2>&1 || {
        echo "✗ 'strings' is required for release binary surface validation"
        exit 1
    }

    local surface_dump
    surface_dump="$(mktemp "${TMPDIR:-/tmp}/agentdesk-binary-surface.XXXXXX")"
    strings "$SOURCE_BINARY" >"$surface_dump"
    if ! grep -Fq "routine-runtime" "$surface_dump"; then
        rm -f "$surface_dump"
        echo "✗ Source binary is missing the routine-runtime worker surface: $SOURCE_BINARY"
        echo "  Rebuild from a routines-enabled checkout before deploying release."
        exit 1
    fi
    if ! grep -Fq "/api/routines" "$surface_dump"; then
        rm -f "$surface_dump"
        echo "✗ Source binary is missing the /api/routines API surface: $SOURCE_BINARY"
        echo "  Rebuild from a routines-enabled checkout before deploying release."
        exit 1
    fi
    rm -f "$surface_dump"
}

_preflight_release() {
    REL_PORT="$(_resolve_release_server_port)"
    if [ "$DEPLOY_PEER_INVOCATION" = "1" ]; then
        _peer_boot_rc=0
        wait_for_release_runtime_boot "release" "$REL_PORT" "$PLIST_REL" \
            "$DEPLOY_PEER_BOOT_WAIT_SECS" || _peer_boot_rc=$?
        [ "$_peer_boot_rc" != "1" ] || exit 1
    fi
    if ! curl -sf --max-time 3 "http://127.0.0.1:${REL_PORT}/api/health" > /dev/null 2>&1; then
        echo "▸ [gate] Release API not reachable on :${REL_PORT} — skipping zero-inflight check"
    else
        gate_pending=$(curl -s --max-time 3 "http://127.0.0.1:${REL_PORT}/api/dispatches?status=pending" \
            | jq '[.dispatches[] | select(.dispatch_type=="create-pr")] | length' 2>/dev/null || echo 0)
        gate_dispatched=$(curl -s --max-time 3 "http://127.0.0.1:${REL_PORT}/api/dispatches?status=dispatched" \
            | jq '[.dispatches[] | select(.dispatch_type=="create-pr")] | length' 2>/dev/null || echo 0)
        if [ "${gate_pending:-0}" -gt 0 ] || [ "${gate_dispatched:-0}" -gt 0 ]; then
            echo "✗ [gate] ${gate_pending} pending + ${gate_dispatched} dispatched create-pr dispatches inflight on release."
            echo "  Wait for completion or cancel via API, then retry deploy."
            exit 1
        fi
        echo "▸ [gate] Zero create-pr dispatches inflight on release — proceeding."
    fi

    if DASHBOARD_SOURCE=$(_resolve_dashboard_source); then
        echo "▸ Dashboard source: $DASHBOARD_SOURCE"
    else
        echo "▸ Dashboard source missing — will build before staging"
        echo "  looked for: $REPO/dashboard/dist/index.html"
    fi
    if [ ! -d "$REPO/skills" ]; then
        echo "✗ Managed skills not found in workspace — aborting deploy"
        echo "  expected: $REPO/skills"
        exit 1
    fi
    if [ ! -d "$REPO/policies" ]; then
        echo "✗ Policies not found in workspace — aborting deploy"
        echo "  expected: $REPO/policies"
        exit 1
    fi

    _check_repo_source_identity

    if [ "$DEPLOY_TEST_MODE" = "1" ]; then
        echo "▸ TEST MODE: skipping release bootout/copy/bootstrap"
        echo "✓ Detached helper dry run complete"
        exit 0
    fi

    _schema_order_guard_before_build || exit 1

    mkdir -p "$ADK_REL"/{bin,config,data,logs}
}

_select_release_source() {
    _check_repo_remote_freshness
    if _external_artifact_would_skip_o_writer; then
        exit 1
    elif [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ]; then
        SOURCE_BINARY="$AGENTDESK_DEPLOY_BINARY"
    fi
    if [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && [ -n "$(_schema_order_peers)" ]; then
        # shellcheck disable=SC2034
        DEPLOY_BUILT_SOURCE_SHA="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    fi
    echo "▸ [timing] phase=release-preflight seconds=$((SECONDS - DEPLOY_RUN_STARTED))"
    # shellcheck disable=SC2034
    BINARY_PHASE_STARTED="$SECONDS"
    # shellcheck disable=SC2034
    DEPLOY_BINARY_PLATFORM="$(_peer_binary_platform)" || DEPLOY_BINARY_PLATFORM=""
    _select_peer_binary || exit 1
}
