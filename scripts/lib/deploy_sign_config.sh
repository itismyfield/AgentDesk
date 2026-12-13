#!/usr/bin/env bash

_unlock_codesign_keychain_if_configured() {
    if security show-keychain-info "$CODESIGN_KEYCHAIN_NAME" >/dev/null 2>&1; then
        return 0
    fi
    if [ -z "$CODESIGN_KEYCHAIN_OP_REF" ] || ! command -v agent-op >/dev/null 2>&1; then
        echo "⚠ Codesign keychain unlock unavailable (host-local OP_REF or agent-op missing) — codesign may fail in non-GUI sessions"
        return 0
    fi
    if (
        set +x
        set -o pipefail
        agent-op read "$CODESIGN_KEYCHAIN_OP_REF" |
            python3 -c 'import os, sys; os.setsid(); os.execvp(sys.argv[1], sys.argv[1:])' \
                security unlock-keychain "$CODESIGN_KEYCHAIN_NAME"
    ) >/dev/null 2>&1; then
        echo "▸ Unlocked codesign keychain: $CODESIGN_KEYCHAIN_NAME"
    else
        echo "⚠ Failed to unlock codesign keychain $CODESIGN_KEYCHAIN_NAME — codesign may fail in non-GUI sessions"
    fi
}

sign_binary_with_fallback() {
    local target="$1"
    local identity="${CODESIGN_IDENTITY:--}"
    local signature_details=""
    local current_authority=""

    if [ -z "$identity" ]; then
        if [ "$ALLOW_ADHOC_RELEASE_SIGN" = "1" ]; then
            echo "⚠ No signing identity configured; using explicit ad-hoc release signature override"
            identity="-"
        else
            echo "✗ No release signing identity configured"
            echo "  Set AGENTDESK_CODESIGN_IDENTITY to a valid Developer ID Application certificate"
            echo "  or set AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=1 for an explicit local override"
            exit 1
        fi
    fi

    if [ "$identity" = "-" ] && [ "$ALLOW_ADHOC_RELEASE_SIGN" != "1" ]; then
        echo "✗ Refusing ad-hoc release signing without AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=1"
        exit 1
    fi

    if [ -n "$identity" ] && [ "$identity" != "-" ] && command -v security >/dev/null 2>&1; then
        if ! security find-identity -v -p codesigning 2>/dev/null | grep -Fq "$identity"; then
            if [ "$ALLOW_ADHOC_RELEASE_SIGN" = "1" ]; then
                echo "⚠ Signing identity not found locally; using explicit ad-hoc release signature override"
                identity="-"
            else
                echo "✗ Signing identity not found locally: $identity"
                echo "  Refusing release promotion without a valid Developer ID Application certificate"
                echo "  Set AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=1 only for an explicit local override"
                exit 1
            fi
        fi
    fi

    if [ "$identity" != "-" ] && codesign -v "$target" 2>/dev/null; then
        signature_details=$(codesign -dvv "$target" 2>&1 || true)
        if printf '%s\n' "$signature_details" | grep -Eq '(^Signature=adhoc$|flags=.*\badhoc\b)'; then
            echo "▸ Existing ad-hoc signature detected — re-signing with Developer ID"
        else
            current_authority=$(printf '%s\n' "$signature_details" | grep "^Authority=" | head -1 || true)
            current_identifier=$(printf '%s\n' "$signature_details" | grep "^Identifier=" | head -1 || true)
            identifier_matches=0
            if [ -n "$current_identifier" ] && printf '%s\n' "$current_identifier" | grep -qF "=$BUNDLE_ID" 2>/dev/null; then
                identifier_matches=1
            fi
            if printf '%s\n' "$current_authority" | grep -qF "$identity" 2>/dev/null && [ "$identifier_matches" = "1" ]; then
                RESOLVED_RELEASE_SIGNING_MODE="developer-id"
                echo "✓ Already signed with matching identity and identifier — skipping re-sign (TCC preserved)"
                return 0
            fi
        fi
    fi

    if [ "$identity" = "-" ]; then
        RESOLVED_RELEASE_SIGNING_MODE="adhoc"
        codesign -f -s "$identity" --identifier "$BUNDLE_ID" "$target"
    else
        # shellcheck disable=SC2034
        RESOLVED_RELEASE_SIGNING_MODE="developer-id"
        _unlock_codesign_keychain_if_configured
        codesign -f -s "$identity" --options runtime --identifier "$BUNDLE_ID" "$target"
    fi

    if ! codesign -v "$target" 2>/dev/null; then
        echo "✗ Codesign verification failed — aborting"
        exit 1
    fi

    if [ "$identity" != "-" ]; then
        signature_details=$(codesign -dvv "$target" 2>&1 || true)
        current_authority=$(printf '%s\n' "$signature_details" | grep "^Authority=" | head -1 || true)
        if ! printf '%s\n' "$current_authority" | grep -qF "$identity" 2>/dev/null; then
            echo "✗ Developer ID signature missing after codesign"
            printf '%s\n' "$signature_details" | grep -E '^(Authority=|Signature=|flags=)' || true
            exit 1
        fi
    fi
}

start_release_tmux_fallback() {
    local session="${AGENTDESK_RELEASE_TMUX_SESSION:-AgentDesk-dcserver-release-manual}"
    echo "▸ Starting release via tmux fallback: $session"
    tmux kill-session -t "$session" 2>/dev/null || true
    tmux new-session -d -s "$session" -c "$ADK_REL" \
        "ulimit -n 4096; set -a; [ -f '$REL_LAUNCHD_ENV_FILE' ] && . '$REL_LAUNCHD_ENV_FILE'; set +a; export AGENTDESK_ROOT_DIR='$ADK_REL'; echo '[agentdesk-tmux-fallback] ulimit -n='\"\$(ulimit -n)\" >&2; exec '$ADK_REL/bin/agentdesk' dcserver"
}

_staged_deploy_binary_path() {
    mktemp "$ADK_REL/bin/agentdesk.deploy.XXXXXX"
}

_extract_yaml_server_port_shell() {
    local path="$1"
    [ -f "$path" ] || return 1
    awk -v sq="'" '
        function trim(s) { sub(/^[ \t]+/, "", s); sub(/[ \t]+$/, "", s); return s }
        # Top-level key line (column 0, non-comment) delimits the server block.
        /^[^[:space:]#]/ { in_server = ($0 ~ /^server:[[:space:]]*(#.*)?$/); child_indent = -1; next }
        in_server {
            if ($0 ~ /^[[:space:]]*$/) next          # blank line
            if ($0 ~ /^[[:space:]]*#/) next          # comment line
            match($0, /^ */); ind = RLENGTH          # leading-space count (YAML forbids tabs)
            if (child_indent == -1) child_indent = ind   # first child fixes the direct-child level
            if (ind != child_indent) next            # deeper (grandchild) or shallower — not server.port
            if ($1 != "port:") next
            v = $0
            sub(/#.*/, "", v)                        # strip inline comment
            sub(/^[[:space:]]*port:[[:space:]]*/, "", v)  # strip the key
            v = trim(v)
            # strip a single matching surrounding quote pair (double or single)
            if (v ~ /^".*"$/) v = substr(v, 2, length(v) - 2)
            else if (length(v) >= 2 && substr(v, 1, 1) == sq && substr(v, length(v), 1) == sq) v = substr(v, 2, length(v) - 2)
            v = trim(v)
            if (v ~ /^[0-9]+$/) print v              # clean integer only — else reject
            exit                                     # exactly one server.port; valid or not, stop
        }
    ' "$path"
}

_release_config_path() {
    bash "$SCRIPT_DIR/resolve-config-path.sh" "$ADK_REL"
}

_resolve_release_server_port() {
    local fallback_port="${AGENTDESK_REL_PORT:-$ADK_DEFAULT_PORT}"
    local config_path=""
    local configured_port

    config_path="$(_release_config_path)" || return 1
    if [ ! -f "$config_path" ]; then
        printf '%s\n' "$fallback_port"
        return 0
    fi

    if python3 -c 'import yaml' >/dev/null 2>&1; then
        if configured_port=$(python3 - "$config_path" "$fallback_port" <<'PY'
import sys

import yaml

path, fallback = sys.argv[1:]
with open(path, encoding="utf-8") as handle:
    config = yaml.safe_load(handle)
server = config.get("server") if isinstance(config, dict) else None
port = server.get("port", fallback) if isinstance(server, dict) else fallback
if isinstance(port, bool) or not isinstance(port, (int, str)):
    raise ValueError("server.port must be an integer")
port = int(port)
if not 1 <= port <= 65535:
    raise ValueError("server.port must be between 1 and 65535")
print(port)
PY
        ); then
            printf '%s\n' "$configured_port"
            return 0
        fi

        echo "✗ Cannot resolve server.port from $config_path: invalid or unreadable configuration; aborting deploy" >&2
        return 1
    fi

    if configured_port=$(_extract_yaml_server_port_shell "$config_path") \
        && [ -n "$configured_port" ] \
        && [ "$configured_port" -ge 1 ] 2>/dev/null \
        && [ "$configured_port" -le 65535 ] 2>/dev/null; then
        echo "▸ Resolved server.port=$configured_port from $config_path via shell fallback (python3 PyYAML unavailable)" >&2
        printf '%s\n' "$configured_port"
        return 0
    fi

    echo "✗ Cannot resolve server.port from $config_path: python3 PyYAML unavailable and shell fallback could not read server.port; aborting deploy" >&2
    return 1
}

_notify_channel() {
    local content="$1"
    [ -n "$REPORT_CHANNEL_ID" ] || return 0

    local payload
    payload=$(printf '%s' "$content" | jq -Rs --arg source "project-agentdesk" --arg target "channel:$REPORT_CHANNEL_ID" '{target:$target, content: ., source:$source, bot:"notify"}')

    local rel_port
    rel_port="${REL_PORT:-$(_resolve_release_server_port)}"
    curl -sf --connect-timeout 2 --max-time 15 -X POST "http://${ADK_DEFAULT_LOOPBACK}:${rel_port}/api/discord/send" \
        -H "Origin: http://${ADK_DEFAULT_LOOPBACK}:${rel_port}" \
        -H 'Content-Type: application/json' \
        --data-binary "$payload" >/dev/null 2>&1 \
        || true
}

_tail_for_summary() {
    local log_path="$1"
    [ -f "$log_path" ] || return 0
    tail -n 12 "$log_path" 2>/dev/null || true
}
