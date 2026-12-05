#!/usr/bin/env bash
# Shared by the release deploy and the standalone installer.
RUNTIME_GUIDE_PATH="prompts/agentdesk-runtime-guide.md"

_install_runtime_guide() (
    local repo="$1" root="$2" revision="${3:-}" entry staged
    local dest="$root/$RUNTIME_GUIDE_PATH"
    if [ -n "$revision" ]; then
        entry="$(git -C "$repo" ls-tree "$revision" -- "$RUNTIME_GUIDE_PATH")" || return 1
        case "$entry" in
            "") rm -f "$dest"; return ;;
            "100644 blob "*|"100755 blob "*) ;;
            *) echo "✗ Runtime guide must be a regular file: $revision:$RUNTIME_GUIDE_PATH" >&2; return 1 ;;
        esac
    elif [ -L "$repo/$RUNTIME_GUIDE_PATH" ]; then
        return 1
    elif [ ! -e "$repo/$RUNTIME_GUIDE_PATH" ]; then
        rm -f "$dest"
        return
    elif [ ! -f "$repo/$RUNTIME_GUIDE_PATH" ]; then
        return 1
    fi

    [ ! -d "$dest" ] || return 1
    mkdir -p "${dest%/*}" || return 1
    staged="$(mktemp "${dest%/*}/.runtime-guide.XXXXXX")" || return 1
    trap 'rm -f "$staged"' EXIT
    if [ -n "$revision" ]; then
        git -C "$repo" cat-file blob "$revision:$RUNTIME_GUIDE_PATH" >"$staged" || return 1
    else
        cat "$repo/$RUNTIME_GUIDE_PATH" >"$staged" || return 1
    fi
    chmod 644 "$staged" && mv -f "$staged" "$dest"
)

_runtime_guide_changes() {
    local target="$1" binary="$ADK_REL/bin/agentdesk" installed base
    [ -f "$binary.source.json" ] || return 1
    installed="$(python3 "$SCRIPT_DIR/release_source.py" inspect "$binary.source.json" "$binary")" || return 1
    installed="${installed%% *}"
    [ -n "$installed" ] || return 1
    git -C "$REPO" merge-base --is-ancestor "$installed" "$target" || return 1
    # A binary built before guide support cannot use a just-installed copy.
    git -C "$REPO" cat-file -e "$installed:scripts/lib/deploy_runtime_guide.sh" || return 1
    base="$installed"
    if [ "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}" = 1 ] ||
        [ -n "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_PEER_TARGET:-}" ]; then
        base="${AGENTDESK_DEPLOY_RUNTIME_GUIDE_BASE_SHA:-$installed}"
    fi
    [[ "$base" =~ ^[0-9a-f]{40}$ ]] && git -C "$REPO" merge-base --is-ancestor "$base" "$target" || return 1
    git -C "$REPO" diff --no-ext-diff --no-renames --ignore-submodules=none --name-only "$base" "$target" --
}

_install_release_runtime_guide() {
    local target="${DEPLOY_TARGET_SHA:-$DEPLOY_BUILT_SOURCE_SHA}" changes
    if [ -n "$target" ] && git -C "$REPO" merge-base --is-ancestor "$target" origin/main &&
        changes="$(git -C "$REPO" diff --no-renames --name-only "$target" origin/main --)" &&
        [ "$changes" = "$RUNTIME_GUIDE_PATH" ]; then
        target=origin/main
    fi
    _install_runtime_guide "$REPO" "$ADK_REL" "$target" || {
        echo "✗ Could not install the release runtime guide" >&2
        return 1
    }
}

_runtime_guide_matches_target() {
    local target="$1" dest="$ADK_REL/$RUNTIME_GUIDE_PATH" entry
    entry="$(git -C "$REPO" ls-tree "$target" -- "$RUNTIME_GUIDE_PATH")" || return 1
    if [ -z "$entry" ]; then
        [ ! -e "$dest" ] && [ ! -L "$dest" ]
    else
        [ -f "$dest" ] && git -C "$REPO" cat-file blob "$target:$RUNTIME_GUIDE_PATH" | cmp -s "$dest" -
    fi
}

_deploy_runtime_guide_to_peer() {
    local peer="$1" target="$2" base="${AGENTDESK_DEPLOY_RUNTIME_GUIDE_BASE_SHA:-}" command output status=0
    if [ -n "${AGENTDESK_PEER_REPO_DIR:-}" ]; then
        command="cd $(printf '%q' "$AGENTDESK_PEER_REPO_DIR")"
    else
        command='remote_root="${AGENTDESK_ROOT_DIR:-$HOME/.adk/release}"; cd "${AGENTDESK_REPO_DIR:-$remote_root/workspaces/agentdesk}"'
    fi
    # A peer with an older checkout must fail before invoking a deploy script
    # that would ignore the guide request and start its normal release path.
    command="set -e
$command
test -f scripts/lib/deploy_runtime_guide.sh
unset AGENTDESK_DEPLOY_LOCK_HELD
AGENTDESK_REPO_DIR=\"\$PWD\" AGENTDESK_DEPLOY_NO_DETACH=1 AGENTDESK_DEPLOY_RUNTIME_GUIDE_BASE_SHA=$(printf '%q' "$base") AGENTDESK_DEPLOY_RUNTIME_GUIDE_PEER_TARGET=$target ./scripts/deploy-release.sh"
    output="$(ssh -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$peer" "bash -lc $(printf '%q' "$command")" 2>&1)" || status=$?
    # The leader prints its terminal marker after its own file is published.
    printf '%s\n' "$output" | sed 's/^/  /'
    return "$status"
}

_try_deploy_runtime_guide() {
    # Status 1 means the normal deployment path applies. Any other failure
    # after selecting the guide path must end the deploy.
    local target="${AGENTDESK_DEPLOY_RUNTIME_GUIDE_PEER_TARGET:-}" changes peers peer
    if [ -n "$target" ]; then
        [[ "$target" =~ ^[0-9a-f]{40}$ ]] &&
            git -C "$REPO" fetch --quiet origin main &&
            git -C "$REPO" merge-base --is-ancestor "$target" origin/main &&
            changes="$(_runtime_guide_changes "$target")" &&
            { [ -z "$changes" ] || [ "$changes" = "$RUNTIME_GUIDE_PATH" ]; } || {
                echo "✗ Refusing runtime guide on peer: target $target is incompatible with its deployed release" >&2
                return 2
            }
    else
        [ "$DEPLOY_PEER_INVOCATION" != 1 ] && [ -z "${AGENTDESK_DEPLOY_BINARY:-}" ] || return 1
        target="$(git -C "$REPO" rev-parse HEAD)" || return 1
        [ -z "$DEPLOY_TARGET_SHA" ] || [ "$target" = "$DEPLOY_TARGET_SHA" ] || return 1
        changes="$(_runtime_guide_changes "$target")" || return 1
        case "$changes" in
            "$RUNTIME_GUIDE_PATH") ;;
            "") if _runtime_guide_matches_target "$target"; then return 1; fi ;;
            *) return 1 ;;
        esac
        if ! git -C "$REPO" fetch --quiet origin main ||
            ! git -C "$REPO" merge-base --is-ancestor "$target" origin/main; then
            echo "✗ Runtime guide target $target could not be verified on origin/main" >&2
            return 2
        fi
        if [ "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}" = 1 ] &&
            ! git -C "$REPO" diff --quiet "$target" origin/main -- "$RUNTIME_GUIDE_PATH"; then
            echo "✓ Runtime guide target was superseded on origin/main"
            return 0
        fi
        if [ -z "$DEPLOY_TARGET_SHA" ] && [ "$target" != "$(git -C "$REPO" rev-parse origin/main)" ]; then
            echo "✗ Runtime guide target $target is behind origin/main" >&2
            return 2
        fi
        peers="$(_resolve_deploy_peers)" || return 2
        if [ -z "$peers" ]; then
            echo "✗ Runtime guide deployment requires a configured peer" >&2
            return 2
        fi
        while IFS= read -r peer; do
            _deploy_runtime_guide_to_peer "$peer" "$target" || {
                echo "✗ [peer:$peer] Runtime guide update failed" >&2
                return 2
            }
        done <<<"$peers"
    fi

    if ! _install_runtime_guide "$REPO" "$ADK_REL" "$target"; then
        echo "✗ Could not install runtime guide from $target" >&2
        return 2
    fi
    echo "✓ Runtime guide updated from $target without restarting the release"
}

_dispatch_runtime_guide_deploy() {
    local status=0 only="${AGENTDESK_DEPLOY_RUNTIME_GUIDE_ONLY:-0}"
    if [ "$DEPLOY_TEST_MODE" = 1 ]; then
        if [ "$only" = 1 ] || [ -n "${AGENTDESK_DEPLOY_RUNTIME_GUIDE_PEER_TARGET:-}" ]; then
            echo "✗ Cannot update a runtime guide in test mode" >&2
            exit 2
        fi
        return
    fi
    _try_deploy_runtime_guide || status=$?
    case "$status" in
        0) echo "═══ Deploy Complete ═══"; exit 0 ;;
        1) if [ "$only" != 1 ]; then return 0; fi
           echo "✗ Guide-only target is incompatible with the deployed release" >&2
           exit 2 ;;
        *) exit "$status" ;;
    esac
}
