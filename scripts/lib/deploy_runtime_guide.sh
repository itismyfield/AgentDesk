#!/usr/bin/env bash
# Release guide dispatch runs under the deploy lock on each node.

RUNTIME_GUIDE_PATHS=()
while IFS= read -r path; do
    [[ "$path" != prompts/* ]] || RUNTIME_GUIDE_PATHS+=("$path")
done <"$SCRIPT_DIR/runtime-assets.txt"

_runtime_guide_changes_only() {
    local change path matched
    while IFS= read -r change; do
        matched=0
        for path in "${RUNTIME_GUIDE_PATHS[@]}"; do
            if [[ "$change" == [AM]$'\t'"$path" ]]; then
                matched=1
                break
            fi
        done
        [ "$matched" = 1 ] || return 1
    done <<<"$1"
}

_runtime_guide_git() {
    GIT_NO_REPLACE_OBJECTS=1 git -C "$REPO" "$@"
}

_refresh_runtime_guide_main() {
    _runtime_guide_git fetch --quiet --no-tags --no-write-fetch-head --refmap= \
        origin +refs/heads/main:refs/agentdesk-deploy/guide || return 1
    _runtime_guide_git rev-parse --verify 'refs/agentdesk-deploy/guide^{commit}'
}

_install_release_revision() {
    python3 "$SCRIPT_DIR/install_runtime_assets.py" "$REPO" "$ADK_REL" --revision "$@"
}

_runtime_guide_only_since_running_binary() {
    local target="$1" binary="$ADK_REL/bin/agentdesk" source changed
    [ -f "$binary.source.json" ] || return 1
    source="$(python3 "$SCRIPT_DIR/release_source.py" inspect "$binary.source.json" "$binary")" || return 1
    source="${source%% *}"
    [ -n "$source" ] || return 1
    _runtime_guide_git merge-base --is-ancestor "$source" "$target" 2>/dev/null || return 1
    # A guide-only push may follow code that neither node has deployed yet.
    changed="$(_runtime_guide_git diff-tree --no-commit-id -r --name-status --no-renames \
        --ignore-submodules=none "$source" "$target")" || return 1
    _runtime_guide_changes_only "$changed"
}

_update_runtime_guide_on_peer() {
    local target="$1" hash main_sha
    [[ "$target" =~ ^[0-9a-f]{40}$ ]] && [ "$DEPLOY_TEST_MODE" != 1 ] || return 2
    main_sha="$(_refresh_runtime_guide_main)" || return 2
    if ! _runtime_guide_git merge-base --is-ancestor "$target" "$main_sha" ||
        ! _runtime_guide_only_since_running_binary "$target"; then
        echo "Runtime guide target $target is incompatible with the deployed peer binary" >&2
        return 3
    fi
    hash="$(_install_release_revision "$target" --guides-only)" || return 2
    printf 'RUNTIME_GUIDE_SHA256 %s\n' "$hash"
}

_request_peer_runtime_guide_update() {
    local peer="$1" target="$2" command output status=0
    # Match _deploy_to_one_peer's checkout resolution and keep the peer's own release root.
    if [ -n "${AGENTDESK_PEER_REPO_DIR:-}" ]; then
        command="cd $(printf '%q' "$AGENTDESK_PEER_REPO_DIR")"
    else
        command='remote_root="${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}"; cd "${AGENTDESK_REPO_DIR:-$remote_root/workspaces/agentdesk}"'
    fi
    command="set -e
$command
grep -qF 'RUNTIME_GUIDE_SHA256' scripts/lib/deploy_runtime_guide.sh
unset AGENTDESK_DEPLOY_LOCK_HELD AGENTDESK_DEPLOY_TARGET_SHA TMUX
AGENTDESK_REPO_DIR=\"\$PWD\" AGENTDESK_DEPLOY_NO_DETACH=1 AGENTDESK_DEPLOY_RUNTIME_GUIDE_PEER_TARGET=$target exec ./scripts/deploy-release.sh"
    output="$(ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$command")" 2>&1)" || status=$?
    if [ "$status" -ne 0 ]; then
        printf '%s\n' "$output" | sed 's/^/  /' >&2
        return "$status"
    fi
    sed -n '/^Preserved operator asset:/p' <<<"$output" >&2
    sed -nE 's/^RUNTIME_GUIDE_SHA256 ([a-f0-9]{64})$/\1/p' <<<"$output"
}

_try_sync_release_guides() {
    local target peer main_sha
    [ "$DEPLOY_TEST_MODE" != 1 ] && [ "$DEPLOY_PEER_INVOCATION" != 1 ] &&
        [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 3
    [ "${AGENTDESK_DEPLOY_FORCE_FULL:-0}" != 1 ] &&
        [ "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" != 1 ] &&
        [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != 1 ] || return 3
    [ "$DEPLOY_ALL_NODES" = 1 ] || [ "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}" = 1 ] || return 3
    target="$(_runtime_guide_git rev-parse --verify 'HEAD^{commit}')" || return 3
    [ -z "$DEPLOY_TARGET_SHA" ] || [ "$target" = "$DEPLOY_TARGET_SHA" ] || return 3
    _runtime_guide_only_since_running_binary "$target" || return 3

    # Refresh main even if the ordinary build path was asked to skip freshness.
    if ! main_sha="$(_refresh_runtime_guide_main)" ||
        ! _runtime_guide_git merge-base --is-ancestor "$target" "$main_sha"; then
        echo "✗ Runtime guide target $target could not be verified on origin/main" >&2
        return 1
    fi
    if [ -z "$DEPLOY_TARGET_SHA" ] && [ "$target" != "$main_sha" ]; then
        return 3
    fi
    if [ "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}" = 1 ] &&
        ! _runtime_guide_git diff --quiet "$target" "$main_sha" -- "${RUNTIME_GUIDE_PATHS[@]}"; then
        echo "✗ Runtime guide target $target differs from the current origin/main guide" >&2
        return 1
    fi
    peer="$(_resolve_deploy_peers)" || return 1
    # The file-only operation covers a two-node release.
    [ -n "$peer" ] && [[ "$peer" != *$'\n'* ]] || return 3

    _sync_runtime_guide_on_both_nodes "$target" "$peer"
}

_sync_runtime_guide_on_both_nodes() {
    local target="$1" peer="$2" peer_hash local_hash status=0
    peer_hash="$(_request_peer_runtime_guide_update "$peer" "$target")" || status=$?
    [ "$status" != 3 ] || return 3  # A peer with a different release requires the usual CI gate.
    if [ "$status" -ne 0 ] || ! [[ "$peer_hash" =~ ^[0-9a-f]{64}$ ]]; then
        echo "✗ [peer:$peer] Runtime guide update failed. Retry with AGENTDESK_DEPLOY_TARGET_SHA=$target" >&2
        return 1
    fi
    if ! local_hash="$(_install_release_revision "$target" --guides-only)"; then
        echo "✗ [local] Runtime guide update failed. Retry with AGENTDESK_DEPLOY_TARGET_SHA=$target" >&2
        return 1
    fi
    if [ "$local_hash" != "$peer_hash" ]; then
        echo "✗ [peer:$peer] Runtime guide hash differs from the local commit. Retry with AGENTDESK_DEPLOY_TARGET_SHA=$target" >&2
        return 1
    fi
    echo "✓ Runtime guide updated from $target on both release nodes (SHA-256 $local_hash) without restarting"
}

_prepare_release_runtime_guide() {
    # Publish the guide from the same source as the staged release binary, including pinned rollouts.
    RELEASE_GUIDE_TARGET="${STAGED_SOURCE_ID%% *}"
    RELEASE_GUIDE_TARGET="$(_runtime_guide_git rev-parse --verify "${RELEASE_GUIDE_TARGET:-${DEPLOY_TARGET_SHA:-HEAD}}^{commit}")"
}

_publish_release_runtime_guide() {
    _install_release_revision "$RELEASE_GUIDE_TARGET" >/dev/null
}

_dispatch_runtime_guide_deploy() {
    local status=0
    if [ -n "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_PEER_TARGET:-}" ]; then
        _update_runtime_guide_on_peer "$AGENTDESK_DEPLOY_RUNTIME_GUIDE_PEER_TARGET" || exit "$?"
        exit 0
    fi
    # 3 means no guide update was attempted. A failed update never falls back.
    _try_sync_release_guides || status=$?
    case "$status" in
        0) echo "═══ Deploy Complete ═══"; exit 0 ;;
        3) [ "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}" = 1 ] || return 0
           echo "✗ Guide-only target is incompatible with the two-node release. The guide will be applied by a regular deployment of that source." >&2
           exit 1 ;;
        *) exit "$status" ;;
    esac
}
