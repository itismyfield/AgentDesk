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

_check_release_signing_identifier() {
    local installed="$1" details installed_id installed_signer
    BUNDLE_ID="${AGENTDESK_BUNDLE_ID:-}"
    CODESIGN_IDENTITY="${AGENTDESK_CODESIGN_IDENTITY:-}"
    if [ -f "$installed" ]; then
        if [ -z "$BUNDLE_ID" ]; then
            echo "✗ Set AGENTDESK_BUNDLE_ID to the existing signing identifier before upgrading" >&2
            return 1
        fi
        if [ -z "$CODESIGN_IDENTITY" ]; then
            echo "✗ Set AGENTDESK_CODESIGN_IDENTITY explicitly before upgrading" >&2
            return 1
        fi
        if ! codesign -v --strict "$installed" 2>/dev/null || ! details=$(codesign -dvv "$installed" 2>&1); then
            echo "✗ Cannot verify the installed binary's signing identity" >&2
            return 1
        fi
        installed_id=$(printf '%s\n' "$details" | sed -n 's/^Identifier=//p')
        installed_signer=$(printf '%s\n' "$details" | sed -n 's/^Authority=//p' | head -1)
        if [ "$BUNDLE_ID" != "$installed_id" ]; then
            echo "✗ AGENTDESK_BUNDLE_ID does not match the installed binary" >&2
            return 1
        fi
        if [ -n "$installed_signer" ]; then
            if [ "$CODESIGN_IDENTITY" != "$installed_signer" ]; then
                echo "✗ Set AGENTDESK_CODESIGN_IDENTITY to the installed signing identity" >&2
                return 1
            fi
            ALLOW_ADHOC_RELEASE_SIGN=0
        elif ! grep -qxF 'Signature=adhoc' <<< "$details"; then
            echo "✗ Cannot classify the installed binary's signature" >&2
            return 1
        fi
    else
        BUNDLE_ID="${BUNDLE_ID:-org.agentdesk.cli}"
    fi
    if ! [[ "$BUNDLE_ID" =~ ^[A-Za-z0-9][A-Za-z0-9.-]*$ ]]; then
        echo "✗ Invalid AGENTDESK_BUNDLE_ID" >&2
        return 1
    fi
}

verify_release_developer_signature() {
    local target="$1" details="$2"
    grep -Eq 'flags=0x[[:xdigit:]]+\(([^)]*,)?runtime[,)]' <<< "$details" &&
        codesign -v --strict -R "=identifier \"$BUNDLE_ID\" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists" "$target" 2>/dev/null
}

sign_binary_with_fallback() {
    local target="$1"
    local identity="$CODESIGN_IDENTITY" signature_details current_authority current_identifier
    signature_details=$(codesign -dvv "$target" 2>&1) || signature_details=""
    current_authority=$(printf '%s\n' "$signature_details" | sed -n 's/^Authority=//p' | head -1)
    current_identifier=$(printf '%s\n' "$signature_details" | sed -n 's/^Identifier=//p')
    if [ "$current_identifier" = "$BUNDLE_ID" ] &&
        [[ "$current_authority" == "Developer ID Application: "* ]] &&
        { [ -z "$identity" ] || [ "$identity" = "$current_authority" ]; } &&
        verify_release_developer_signature "$target" "$signature_details"; then
        RESOLVED_RELEASE_SIGNING_MODE="developer-id"
        echo "✓ Already signed with matching identity and identifier — skipping re-sign (TCC preserved)"
        return 0
    fi

    if [ -z "$identity" ]; then
        if [ "$ALLOW_ADHOC_RELEASE_SIGN" = "1" ]; then
            echo "⚠ No signing identity configured; using explicit ad-hoc release signature override"
            identity="-"
        else
            echo "✗ No release signing identity configured"
            echo "  Set AGENTDESK_CODESIGN_IDENTITY to a valid Developer ID Application certificate"
            echo "  or set AGENTDESK_ALLOW_ADHOC_RELEASE_SIGN=1 for an explicit local override"
            return 1
        fi
    fi

    if [ "$identity" = "-" ]; then
        if [ "$ALLOW_ADHOC_RELEASE_SIGN" != "1" ] || [ -n "$current_authority" ]; then
            echo "✗ Refusing ad-hoc release signing without an explicit override or over a certificate signature" >&2
            return 1
        fi
        codesign -f -s - --identifier "$BUNDLE_ID" "$target" || return 1
    else
        if ! [[ "$identity" == "Developer ID Application: "* ]]; then
            echo "✗ Set AGENTDESK_CODESIGN_IDENTITY to the exact Developer ID Application identity" >&2
            return 1
        fi
        _unlock_codesign_keychain_if_configured
        if ! codesign -f -s "$identity" --options runtime --identifier "$BUNDLE_ID" "$target"; then
            echo "✗ Configured Developer ID signing failed; existing release not replaced" >&2
            return 1
        fi
    fi

    signature_details=$(codesign -dvv "$target" 2>&1) || return 1
    current_identifier=$(printf '%s\n' "$signature_details" | sed -n 's/^Identifier=//p')
    current_authority=$(printf '%s\n' "$signature_details" | sed -n 's/^Authority=//p' | head -1)
    if [ "$current_identifier" != "$BUNDLE_ID" ]; then
        echo "✗ New signature identifier does not match AGENTDESK_BUNDLE_ID" >&2
        return 1
    fi
    if [ "$identity" = "-" ]; then
        if [ -n "$current_authority" ] || ! grep -qxF 'Signature=adhoc' <<< "$signature_details" ||
            ! codesign -v --strict "$target" 2>/dev/null; then
            echo "✗ Ad-hoc signature verification failed" >&2
            return 1
        fi
        RESOLVED_RELEASE_SIGNING_MODE="adhoc"
    else
        if [ "$current_authority" != "$identity" ] ||
            ! verify_release_developer_signature "$target" "$signature_details"; then
            echo "✗ Developer ID signature verification failed" >&2
            return 1
        fi
        # shellcheck disable=SC2034
        RESOLVED_RELEASE_SIGNING_MODE="developer-id"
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
    payload=$(printf '%s' "$content" | jq -Rs --arg source "${AGENTDESK_DEPLOY_REPORT_SOURCE:-lifecycle_notifier}" --arg target "channel:$REPORT_CHANNEL_ID" '{target:$target, content: ., source:$source, bot:"notify"}')

    local rel_port
    rel_port="${REL_PORT:-$(_resolve_release_server_port)}"
    local status
    status=$(curl -s -o /dev/null -w '%{http_code}' --connect-timeout 2 --max-time 15 -X POST "http://${ADK_DEFAULT_LOOPBACK}:${rel_port}/api/discord/send" \
        -H "Origin: http://${ADK_DEFAULT_LOOPBACK}:${rel_port}" \
        -H 'Content-Type: application/json' \
        --data-binary "$payload" 2>/dev/null) || true
    [[ "$status" == 2* ]] || echo "⚠ Deploy notice was not sent (HTTP ${status:-000})" >&2
}

_tail_for_summary() {
    local log_path="$1"
    [ -f "$log_path" ] || return 0
    tail -n 12 "$log_path" 2>/dev/null || true
}
