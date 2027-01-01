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
    find "$migrations_dir" -maxdepth 1 -type f -name '[0-9]*_*.sql' 2>/dev/null \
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

_prepare_release_source_provenance() {
    [ -z "${SOURCE_PROVENANCE_PENDING:-}" ] || return 0
    if [ "${DEPLOY_ALL_NODES:-0}:${DEPLOY_PEER_INVOCATION:-0}" = 1:0 ]; then
        exec 6</dev/null
        SOURCE_PROVENANCE_PENDING=1
        exec 6< <(proof="$(_release_source_provenance_json)" && printf '%s' "$proof")
    else
        RELEASE_SOURCE_PROVENANCE="$(_release_source_provenance_json)" || RELEASE_SOURCE_PROVENANCE=""
    fi
}

_release_source_provenance_json() {
    local source_id="${STAGED_SOURCE_ID:-}"
    python3 -B - "$SCRIPT_DIR" "$REPO" "${source_id%% *}" <<'PY'
import json
import sys
from pathlib import Path

sys.path.insert(0, sys.argv[1])
from package_release import ci_main_run, source_provenance

root, source = Path(sys.argv[2]), sys.argv[3]
print(json.dumps({"repo_head": source, **source_provenance(root, source, ci_main_run(root, source))}))
PY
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
    AGENTDESK_MANIFEST_SKIP_FRESHNESS="${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" \
    AGENTDESK_MANIFEST_SKIP_REMOTE_FRESHNESS="${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" \
    AGENTDESK_MANIFEST_O_TUI_WRITER="$(_binary_build_flag "${REL_BINARY:-}" o_tui_writer)" \
    AGENTDESK_MANIFEST_O_LEDGER_OPERATOR_RESUME="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_operator_resume)" \
    AGENTDESK_MANIFEST_O_LEDGER_INPUT_NOTICE="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_input_notice)" \
    AGENTDESK_MANIFEST_O_LEDGER_SCHEDULED_INPUT_NOTICE="$(_binary_build_flag "${REL_BINARY:-}" o_ledger_scheduled_input_notice)" \
    AGENTDESK_MANIFEST_SOURCE_PROVENANCE="${RELEASE_SOURCE_PROVENANCE:-}" \
    python3 -B - "$manifest_tmp" <<'PY'
import json
import os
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
    "skip_freshness": os.environ.get("AGENTDESK_MANIFEST_SKIP_FRESHNESS", "0"),
    "skip_remote_freshness": os.environ.get("AGENTDESK_MANIFEST_SKIP_REMOTE_FRESHNESS", "0"),
    "o_tui_writer": os.environ.get("AGENTDESK_MANIFEST_O_TUI_WRITER", "unknown"),
    "o_ledger_operator_resume": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_OPERATOR_RESUME") == "true",
    "o_ledger_input_notice": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_INPUT_NOTICE") == "true",
    "o_ledger_scheduled_input_notice": os.environ.get("AGENTDESK_MANIFEST_O_LEDGER_SCHEDULED_INPUT_NOTICE") == "true",
}
provenance = json.loads(os.environ.get("AGENTDESK_MANIFEST_SOURCE_PROVENANCE") or "{}")
if provenance.get("repo_head") != payload["repo_head"] or payload["repo_dirty"] != "false":
    provenance = {}
payload.update({key: provenance.get(key) for key in ("ci_run_id", "ci_run_attempt", "cargo_lock_sha256")})
with open(path, "w", encoding="utf-8") as handle:
    json.dump(payload, handle, ensure_ascii=False, indent=2, sort_keys=True)
    handle.write("\n")
PY
    mv -f "$manifest_tmp" "$manifest_path"
    echo "▸ Release source manifest: $manifest_path"
}

_remote_freshness_required() {
    [ "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" != "1" ] \
        && [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != "1" ] \
        && [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] \
        && git -C "$REPO" rev-parse --is-inside-work-tree >/dev/null 2>&1
}

_fetch_deploy_source_sha() {
    local remote_name="$1" remote_branch="$2" deploy_ref=refs/agentdesk-deploy/source
    if ! git -C "$REPO" fetch --quiet --no-tags --no-write-fetch-head --refmap= \
        "$remote_name" "+refs/heads/${remote_branch}:${deploy_ref}"; then
        echo "✗ Could not refresh ${remote_name}/${remote_branch}; refusing release deploy from unverifiable source"
        echo "  Set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only for an intentional offline deploy."
        exit 1
    fi
    DEPLOY_FETCHED_SHA="$(git -C "$REPO" rev-parse --verify "$deploy_ref")"
}

_verify_deploy_target_sha() {
    local main_ref="$1" head_sha
    head_sha="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    if [ "$head_sha" != "$DEPLOY_TARGET_SHA" ]; then
        echo "✗ Refusing release deploy: HEAD (${head_sha}) does not match AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA})"
        echo "  Check out the target commit first (for example: git reset --hard ${DEPLOY_TARGET_SHA} on main)."
        exit 1
    fi
    if ! git -C "$REPO" merge-base --is-ancestor "$DEPLOY_TARGET_SHA" "$main_ref" 2>/dev/null; then
        echo "✗ Refusing release deploy: AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA}) is not an ancestor of origin/main"
        echo "  Only commits already merged to origin/main may be deployed as a pinned target."
        exit 1
    fi
    echo "▸ Deploy target pinned: ${DEPLOY_TARGET_SHA} (ancestor of origin/main)"
}

_verify_deploy_target_ci_green() {
    local conclusions
    if ! conclusions="$(cd "$REPO" && gh run list --workflow ci-main.yml --commit "$DEPLOY_TARGET_SHA" --branch main \
        --limit 20 --json conclusion --jq '.[].conclusion' 2>&1)"; then
        echo "✗ Refusing release deploy: could not query CI Main for ${DEPLOY_TARGET_SHA}: ${conclusions}"
        exit 1
    fi
    if ! grep -qx 'success' <<<"$conclusions"; then
        echo "✗ Refusing release deploy: AGENTDESK_DEPLOY_TARGET_SHA (${DEPLOY_TARGET_SHA}) has no successful CI Main run (got: ${conclusions:-none})"
        exit 1
    fi
    # shellcheck disable=SC2034
    echo "▸ Deploy target CI Main: success"
}

_check_repo_remote_freshness() {
    _remote_freshness_required || return 0

    if [ -n "${DEPLOY_TARGET_SHA:-}" ]; then
        echo "▸ Checking git freshness against origin/main (pinned target)..."
        _fetch_deploy_source_sha origin main
        _verify_deploy_target_sha "$DEPLOY_FETCHED_SHA"
        [ "$DEPLOY_PEER_INVOCATION" = "1" ] || _verify_deploy_target_ci_green
        return 0
    fi

    local upstream_ref remote_name remote_branch head_sha behind_count
    upstream_ref="$(git -C "$REPO" rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>/dev/null || true)"
    if [ -z "$upstream_ref" ]; then
        echo "⚠ No git upstream configured for $(git -C "$REPO" branch --show-current 2>/dev/null || echo HEAD); skipping remote freshness check"
        return 0
    fi

    remote_name="${upstream_ref%%/*}"
    remote_branch="${upstream_ref#*/}"
    echo "▸ Checking git freshness against ${upstream_ref}..."
    _fetch_deploy_source_sha "$remote_name" "$remote_branch"

    head_sha="$(git -C "$REPO" rev-parse HEAD)"
    [ "$head_sha" != "$DEPLOY_FETCHED_SHA" ] || return 0

    behind_count="$(git -C "$REPO" rev-list --count "HEAD..$DEPLOY_FETCHED_SHA" 2>/dev/null || echo 0)"
    if [ "$behind_count" != "0" ]; then
        echo "✗ Repo HEAD is behind ${upstream_ref} by ${behind_count} commit(s); refusing stale release deploy"
        echo "  Pull/rebase before deploy, or set AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS=1 only when intentional."
        exit 1
    fi
}

_check_repo_source_identity() {
    local main_ref=origin/main
    if _remote_freshness_required; then
        _fetch_deploy_source_sha origin main
        main_ref="$DEPLOY_FETCHED_SHA"
    elif [ "${DEPLOY_PEER_INVOCATION:-0}" = 1 ]; then
        main_ref=refs/agentdesk-deploy/peer-sync
    fi
    [ -z "${DEPLOY_TARGET_SHA:-}" ] || _verify_deploy_target_sha "$main_ref"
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

    main_sha="$(git -C "$REPO" rev-parse "$main_ref" 2>/dev/null || true)"
    main_short=""
    if [ -n "$main_sha" ]; then
        main_short="$(git -C "$REPO" rev-parse --short=12 "$main_ref" 2>/dev/null || true)"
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

    _check_repo_source_identity

    if [ "$DEPLOY_TEST_MODE" = "1" ]; then
        echo "▸ TEST MODE: skipping release bootout/copy/bootstrap"
        echo "✓ Detached helper dry run complete"
        exit 0
    fi

    _schema_order_guard_before_build || exit 1

    mkdir -p "$ADK_REL"/{bin,config,data,logs}
}

_build_release_locally() {
    [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && [ "${PEER_BINARY_ACCEPTED:-0}" != 1 ] && [ -z "${RUNNER_SOURCE_ID:-}" ]
}

_select_runner_binary() {
    _build_release_locally && [ "${DEPLOY_PEER_INVOCATION:-0}" = 0 ] && [ "$DEPLOY_BUILD_PROFILE" = release ] || return 0
    [ "$(uname -s):$(uname -m)" = Darwin:arm64 ] && [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != 1 ] || return 0
    local sha why dirty
    if ! command -v gh >/dev/null 2>&1; then why="gh unavailable"
    elif ! sha="$(git -C "$REPO" rev-parse --verify HEAD)" || ! [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || [ "$sha" != "${DEPLOY_TARGET_SHA:-$sha}" ]; then
        why="checkout does not match target"
    elif ! dirty="$(git -C "$REPO" status --porcelain)" || [ -n "$dirty" ]; then why="checkout is not clean"
    elif ! RUNNER_ARTIFACT_DIR="$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-runner.XXXXXX")"; then why="temporary directory unavailable"
    elif why="$(python3 -IB - "$SCRIPT_DIR" "$sha" "$RUNNER_ARTIFACT_DIR" <<'PYRUN'
import json
import stat
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, sys.argv[1])
from release_source import sidecar, verified

sha, directory = sys.argv[2], Path(sys.argv[3])
repo = "github.com/itismyfield/AgentDesk"
target = "aarch64-apple-darwin"
deadline = time.monotonic() + 120

def gh(*args):
    return subprocess.run(["gh", *args, "--repo", repo], check=True, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          timeout=max(0, deadline - time.monotonic())).stdout

phase = "run lookup"
try:
    runs = json.loads(gh("run", "list", "--workflow", "release.yml", "--commit", sha,
                         "--branch", "main", "--event", "workflow_dispatch", "--limit", "100",
                         "--json", "databaseId,headSha,headBranch,event,status,conclusion,displayTitle"))
    eligible = [r for r in runs if (r["headSha"], r["headBranch"], r["event"], r["displayTitle"]) ==
                (sha, "main", "workflow_dispatch", "Deploy macOS arm64")]
    run = next((r["databaseId"] for r in eligible if r["status"] == "completed" and r["conclusion"] == "success"), None)
    if type(run) is not int or run <= 0:
        raise ValueError("no matching run" if not eligible else
                         "run not finished" if eligible[0]["status"] != "completed" else "run was unsuccessful")
    phase = "artifact download"
    gh("run", "download", str(run), "--name", "deploy-" + target, "--dir", str(directory))
    phase = "artifact verification"
    image = directory / "agentdesk"
    manifest = directory / "release-source.json"
    symbols = directory / "agentdesk.dSYM"
    if set(directory.iterdir()) != {image, sidecar(image), manifest, symbols} or not symbols.is_dir() or any(
            not stat.S_ISDIR(p.lstat().st_mode) and (not stat.S_ISREG(p.lstat().st_mode) or p.lstat().st_nlink != 1)
            for p in directory.rglob("*")):
        raise ValueError("unexpected or linked artifact files")
    if manifest.stat().st_size > 8192:
        raise ValueError("invalid build manifest")
    data = json.loads(manifest.read_bytes())
    if (data["repo_head"], data["build_profile"], data["repo_dirty"]) != (sha, "release", "false"):
        raise ValueError("wrong build commit or profile")
    record = verified(sidecar(image), image)
    if not record or (record["source_sha"], record["target"]) != (sha, target):
        raise ValueError("source commit, target or SHA256 did not match")
    phase = "build-info"
    image.chmod(0o700)
    subprocess.run([str(image), "build-info"], check=True, timeout=15,
                   stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
except (OSError, KeyError, TypeError, ValueError, RecursionError, subprocess.SubprocessError) as error:
    print(f"{phase}: {error}" if type(error) is ValueError else f"{phase} failed ({type(error).__name__})")
    sys.exit(1)
PYRUN
)"; then
        SOURCE_RECORD="$RUNNER_ARTIFACT_DIR/agentdesk.source.json"
        SOURCE_BINARY="${SOURCE_RECORD%.source.json}"
        RUNNER_SOURCE_ID="$sha aarch64-apple-darwin"
        echo "▸ Using verified macOS runner binary for $sha"
        return 0
    fi
    echo "▸ macOS runner binary unavailable: $why; building locally"
}

_select_release_source() {
    _check_repo_remote_freshness
    if _external_artifact_would_skip_o_writer; then
        exit 1
    elif [ -n "${AGENTDESK_DEPLOY_BINARY:-}" ]; then
        SOURCE_BINARY="$AGENTDESK_DEPLOY_BINARY"
    fi
    if [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] && { [ -n "$(_schema_order_peers)" ] ||
        [ "${DEPLOY_ALL_NODES:-0}:${DEPLOY_PEER_INVOCATION:-0}" = 1:0 ]; }; then
        # shellcheck disable=SC2034
        DEPLOY_BUILT_SOURCE_SHA="$(git -C "$REPO" rev-parse HEAD 2>/dev/null || true)"
    fi
    echo "▸ [timing] phase=release-preflight seconds=$((SECONDS - DEPLOY_RUN_STARTED))"
    # shellcheck disable=SC2034
    BINARY_PHASE_STARTED="$SECONDS"
    # shellcheck disable=SC2034
    DEPLOY_BINARY_PLATFORM="$(_peer_binary_platform)" || DEPLOY_BINARY_PLATFORM=""
    _select_peer_binary || exit 1
    _select_runner_binary
}

snapshot_route_calls() {
    campaign_ledger_detail 3 | jq -cse 'select(length == 1) | .[0] | select(.route_calls | type == "object")
        | select(.running_binary.source_sha | . == null or (strings | test("^[0-9a-f]{40}$")))
        | {at:(now | todateiso8601),sha:.running_binary.source_sha,calls:.route_calls}'
}
