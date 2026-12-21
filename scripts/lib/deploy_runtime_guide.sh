#!/usr/bin/env bash
# Release guide dispatch runs under the deploy lock on each node.

RUNTIME_GUIDE_PATHS=(
    prompts/agentdesk-runtime-guide.md
    prompts/tool-output-efficiency.md
    prompts/proactive-memory-guidance.md
    prompts/peer-agent-directory.md
    prompts/base-discord.md
    prompts/context-compression.md
    prompts/shared-agent-rules-index.md
    prompts/adk-api-usage.md
    prompts/review-rules.md
    prompts/review-tuning.md
    prompts/lite-channel-rules.md
    prompts/shared-agent-rules.md
    prompts/channel-role-binding.md
    prompts/longterm-memory.md
    prompts/queued-turn-rules.md
    prompts/secretary-delegation.md
)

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
    _runtime_guide_git fetch --quiet origin +refs/heads/main:refs/remotes/origin/main
}

_runtime_guide_blobs() {
    local path entry mode type oid
    for path in "${RUNTIME_GUIDE_PATHS[@]}"; do
        entry="$(_runtime_guide_git ls-tree "$1" -- "$path")" || return 1
        read -r mode type oid _ <<<"$entry"
        case "$mode:$type" in
            100644:blob|100755:blob|:) printf '%s %s\n' "$path" "$oid" ;;
            *) echo "✗ Runtime guide must be a regular file: $1:$path" >&2; return 1 ;;
        esac
    done
}

_install_runtime_guide_blobs() {
    local path blob hash hashes=""
    while read -r path blob; do
        if [ -z "$blob" ] && [ "${2:-}" = sync ]; then
            continue
        fi
        hash="$(_install_runtime_guide_blob "$path" "$blob")" || return 1
        hashes+="$path $hash"$'\n'
    done <<<"$1"
    python3 -c 'import hashlib, sys; print(hashlib.sha256(sys.stdin.buffer.read()).hexdigest())' <<<"$hashes"
}

_install_runtime_guide_blob() (
    local dest="$ADK_REL/$1" blob="$2" dir staged
    dir="${dest%/*}"
    if [ -L "$dir" ]; then
        echo "✗ Runtime guide directory is a symlink: $dir" >&2
        return 1
    fi
    if [ -z "$blob" ]; then
        # Only the regular binary deployment reconciles a removed default guide.
        rm -f "$dest"
        return
    fi
    mkdir -p "$dir" || return 1
    staged="$(mktemp "$dir/.runtime-guide.XXXXXX")" || return 1
    trap 'rm -f "$staged"' EXIT
    _runtime_guide_git cat-file blob "$blob" >"$staged" || return 1
    chmod 644 "$staged" || return 1
    python3 - "$SCRIPT_DIR" "$staged" "$dest" <<'PY'
import os
from pathlib import Path
import sys

scripts, staged, destination = map(Path, sys.argv[1:])
sys.path.insert(0, str(scripts))
from release_source import digest

expected = digest(staged)
os.replace(staged, destination)
actual = digest(destination)
if actual != expected:
    raise SystemExit("Installed runtime guide does not match its staged bytes")
print(actual)
PY
)

_install_runtime_guide() {
    local REPO="$1" ADK_REL="$2" revision="${3:-HEAD}" blobs
    blobs="$(_runtime_guide_blobs "$revision")" || return 1
    _install_runtime_guide_blobs "$blobs" >/dev/null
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
    local target="$1" blobs hash
    [[ "$target" =~ ^[0-9a-f]{40}$ ]] && [ "$DEPLOY_TEST_MODE" != 1 ] || return 2
    _refresh_runtime_guide_main || return 2
    if ! _runtime_guide_git merge-base --is-ancestor "$target" refs/remotes/origin/main ||
        ! blobs="$(_runtime_guide_blobs "$target")" ||
        ! _runtime_guide_only_since_running_binary "$target"; then
        echo "Runtime guide target $target is incompatible with the deployed peer binary" >&2
        return 3
    fi
    hash="$(_install_runtime_guide_blobs "$blobs" sync)" || return 2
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
    sed -nE 's/^RUNTIME_GUIDE_SHA256 ([a-f0-9]{64})$/\1/p' <<<"$output"
}

_try_sync_release_guides() {
    local target blobs peer
    [ "$DEPLOY_TEST_MODE" != 1 ] && [ "$DEPLOY_PEER_INVOCATION" != 1 ] &&
        [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 3
    [ "${AGENTDESK_DEPLOY_FORCE_FULL:-0}" != 1 ] &&
        [ "${AGENTDESK_DEPLOY_SKIP_REMOTE_FRESHNESS:-0}" != 1 ] &&
        [ "${AGENTDESK_DEPLOY_SKIP_FRESHNESS:-0}" != 1 ] || return 3
    [ "$DEPLOY_ALL_NODES" = 1 ] || [ "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}" = 1 ] || return 3
    target="$(_runtime_guide_git rev-parse --verify 'HEAD^{commit}')" || return 3
    [ -z "$DEPLOY_TARGET_SHA" ] || [ "$target" = "$DEPLOY_TARGET_SHA" ] || return 3
    blobs="$(_runtime_guide_blobs "$target")" || return 3
    _runtime_guide_only_since_running_binary "$target" || return 3

    # Refresh main even if the ordinary build path was asked to skip freshness.
    if ! _refresh_runtime_guide_main ||
        ! _runtime_guide_git merge-base --is-ancestor "$target" refs/remotes/origin/main; then
        echo "✗ Runtime guide target $target could not be verified on origin/main" >&2
        return 1
    fi
    if [ -z "$DEPLOY_TARGET_SHA" ] && [ "$target" != "$(_runtime_guide_git rev-parse refs/remotes/origin/main)" ]; then
        return 3
    fi
    if [ "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}" = 1 ] &&
        ! _runtime_guide_git diff --quiet "$target" refs/remotes/origin/main -- "${RUNTIME_GUIDE_PATHS[@]}"; then
        echo "✗ Runtime guide target $target differs from the current origin/main guide" >&2
        return 1
    fi
    peer="$(_resolve_deploy_peers)" || return 1
    # The file-only operation covers a two-node release.
    [ -n "$peer" ] && [[ "$peer" != *$'\n'* ]] || return 3

    _sync_runtime_guide_on_both_nodes "$target" "$blobs" "$peer"
}

_sync_runtime_guide_on_both_nodes() {
    local target="$1" blobs="$2" peer="$3" peer_hash local_hash status=0
    peer_hash="$(_request_peer_runtime_guide_update "$peer" "$target")" || status=$?
    [ "$status" != 3 ] || return 3  # A peer with a different release requires the usual CI gate.
    if [ "$status" -ne 0 ] || ! [[ "$peer_hash" =~ ^[0-9a-f]{64}$ ]]; then
        echo "✗ [peer:$peer] Runtime guide update failed. Retry with AGENTDESK_DEPLOY_TARGET_SHA=$target" >&2
        return 1
    fi
    if ! local_hash="$(_install_runtime_guide_blobs "$blobs" sync)"; then
        echo "✗ [local] Runtime guide update failed. Retry with AGENTDESK_DEPLOY_TARGET_SHA=$target" >&2
        return 1
    fi
    if [ "$local_hash" != "$peer_hash" ]; then
        echo "✗ [peer:$peer] Runtime guide hash differs from the local commit. Retry with AGENTDESK_DEPLOY_TARGET_SHA=$target" >&2
        return 1
    fi
    echo "✓ Runtime guide updated from $target on both release nodes (SHA-256 $local_hash) without restarting"
}

_sync_deployed_release_guides() {
    local target blobs peer
    # Only the leader of a successful two-node rollout can catch up the guide.
    [ "$DEPLOY_ALL_NODES" = 1 ] && [ "$DEPLOY_PEER_INVOCATION" != 1 ] &&
        [ -n "${DEPLOY_CI_GREEN_SHA:-}" ] &&
        [ "$DEPLOY_CI_GREEN_SHA" = "${STAGED_SOURCE_ID%% *}" ] || return 0
    peer="$(_resolve_deploy_peers)" || return 1
    [ -n "$peer" ] && [[ "$peer" != *$'\n'* ]] || return 0
    if ! _refresh_runtime_guide_main; then
        echo "✗ Could not refresh origin/main for runtime guide catch-up after binary deployment. Retry the guide sync when origin is reachable." >&2
        return 1
    fi
    target="$(_runtime_guide_git rev-parse --verify 'refs/remotes/origin/main^{commit}')" || return 1
    _runtime_guide_only_since_running_binary "$target" || return 0
    blobs="$(_runtime_guide_blobs "$target")" || return 0
    if ! _sync_runtime_guide_on_both_nodes "$target" "$blobs" "$peer"; then
        echo "✗ Runtime guide catch-up to $target did not complete after binary deployment" >&2
        return 1
    fi
}

_prepare_release_runtime_guide() {
    # Publish the guide from the same source as the staged release binary, including pinned rollouts.
    RELEASE_GUIDE_TARGET="${STAGED_SOURCE_ID%% *}"
    RELEASE_GUIDE_TARGET="${RELEASE_GUIDE_TARGET:-${DEPLOY_TARGET_SHA:-HEAD}}"
    RELEASE_GUIDE_BLOBS="$(_runtime_guide_blobs "$RELEASE_GUIDE_TARGET")"
}

_publish_release_runtime_guide() {
    if ! _install_runtime_guide_blobs "$RELEASE_GUIDE_BLOBS" >/dev/null; then
        echo "⚠ [local] Could not install the release runtime guide from $RELEASE_GUIDE_TARGET" >&2
    fi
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
