#!/usr/bin/env bash

_start_wsl_leg() {
    local node
    [ "$DEPLOY_ALL_NODES:$DEPLOY_PEER_INVOCATION:$DEPLOY_OK" = 1:0:1 ] || return 0
    node="$(awk 'NR==1 {sub(/#.*/, ""); print $1}' "$ADK_REL/config/deploy-wsl-node.txt")" || return 0
    [[ "$node" =~ ^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$ && "$DEPLOY_BUILT_SOURCE_SHA" =~ ^[0-9a-f]{40}$ ]] || return 0
    (
        git --no-replace-objects -C "$REPO" cat-file blob "$DEPLOY_BUILT_SOURCE_SHA:scripts/wsl-follow-release.sh" |
        ssh -o BatchMode=yes -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" "$node" '
            set -e
            cd "$HOME/.adk/release"
            script=$(base64 -w0)
            test -n "$script"
            if [ -f scripts/wsl-follow-release.sh ] && [ ! -L scripts/wsl-follow-release.sh ] &&
                    [ "$script" = "$(base64 -w0 scripts/wsl-follow-release.sh)" ]; then
                systemctl --user --no-block start agentdesk-wsl-follow.service
            else
                systemd-run --user --collect --no-block --same-dir -p UMask=0077 \
                    -E AGENTDESK_ROOT_DIR="$PWD" -p "EnvironmentFile=$PWD/config/wsl-follow.env" \
                    -p "StandardInputData=$script" /usr/bin/bash -s -- --refresh-assets
            fi' ||
            echo "⚠ [wsl] unreachable or service start failed"
    ) </dev/null >>"$ADK_REL/logs/deploy-wsl.log" 2>&1 &
}

_windows_ssh() {
    local command encoded
    command="[Console]::OutputEncoding = [Text.Encoding]::UTF8; "
    command+="\$s = [Console]::In.ReadLine(); if (!\$s.EndsWith('.')) { throw 'Incomplete update' }; "
    command+="& ([scriptblock]::Create([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String(\$s.TrimEnd('.'))))) "
    command+="-Commit '$DEPLOY_BUILT_SOURCE_SHA' -Generation $generation $1"
    encoded="$(printf '%s' "$command" | iconv -f UTF-8 -t UTF-16LE | base64)" || return 1
    ssh -o BatchMode=yes -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" \
        -o ServerAliveInterval=15 -o ServerAliveCountMax=4 "$node" \
        "powershell.exe -NoProfile -NonInteractive -EncodedCommand ${encoded//$'\n'/}" \
        <<<"${script//$'\n'/}."
}

_windows_worker() {
    local parent="$1" latest="$2" generation="$3" node="$4" script
    local DEPLOY_BUILT_SOURCE_SHA="$5" DEPLOY_SSH_CONNECT_TIMEOUT="$6"
    script="$(base64)" || return 1
    _windows_ssh "" || return 1
    [ "$(cat "$latest")" = "$generation" ] || { echo superseded; return 1; }
    while [ "$(cat "$latest.activate" 2>/dev/null || :)" != "$generation" ]; do
        kill -0 "$parent" && [ "$(cat "$latest")" = "$generation" ] || return 1
        sleep 1
    done
    [ "$(cat "$latest")" = "$generation" ] || { echo superseded; return 1; }
    _windows_ssh -Activate || return 1
    date +%s >"$latest.$generation.updated"
}

_start_windows_leg() {
    if [ "${1:-}" = -Activate ]; then
        if [[ ${WINDOWS_LEG_PID:-} =~ ^[0-9]+$ ]] && ! echo "$WINDOWS_GENERATION" >"$ADK_REL/runtime/windows-generation.activate"; then
            WINDOWS_LEG_PID=""
            echo "⚠ [windows] cannot signal activation"
        fi
        return 0
    fi
    WINDOWS_LEG_PID=""
    local config="$ADK_REL/config/deploy-windows-node.txt" node generation last=0 now
    [ "$DEPLOY_ALL_NODES:$DEPLOY_PEER_INVOCATION" = 1:0 ] && [ -f "$config" ] || return 0
    [[ "$DEPLOY_BUILT_SOURCE_SHA" =~ ^[0-9a-f]{40}$ ]] || return 0
    node="$(sed -n '1{s/#.*//;s/^[[:space:]]*//;s/[[:space:]]*$//;p;}' "$config")" || return 0
    [[ "$node" =~ ^[a-zA-Z0-9_][a-zA-Z0-9_.-]*$ ]] || return 0
    local latest="$ADK_REL/runtime/windows-generation" previous=0 stamp
    if [ -f "$latest" ]; then read -r previous <"$latest" || previous=0; fi
    [[ "$previous" =~ ^[1-9][0-9]*$ ]] || previous=0
    stamp="$latest.$previous.updated"
    now="$(date +%s)" || return 0
    if [ -f "$stamp" ] && read -r last <"$stamp" && [[ "$last" =~ ^[0-9]+$ ]] &&
        (( now - last < 3 * 3600 )) && ! _migration_floor_may_advance; then
        WINDOWS_LEG_PID=skipped
        return 0
    fi
    generation="$now"
    (( previous < now )) || generation=$((previous + 1))
    WINDOWS_GENERATION="$generation"
    WINDOWS_LOG="$ADK_REL/logs/deploy-windows.$generation.log"
    if ! echo "$generation" >"$latest" || ! rm -f "$stamp"; then
        echo "⚠ [windows] cannot record build request"
        return 0
    fi
    bash -euo pipefail "${BASH_SOURCE[0]}" "$$" "$latest" "$generation" "$node" \
        "$DEPLOY_BUILT_SOURCE_SHA" "$DEPLOY_SSH_CONNECT_TIMEOUT" \
        >"$WINDOWS_LOG" 2>&1 <"$SCRIPT_DIR/update-windows-runtime.ps1" &
    WINDOWS_LEG_PID=$!
}

_finish_windows_leg() {
    local wait_secs="${AGENTDESK_DEPLOY_WINDOWS_WAIT_SECS:-30}"
    case "${WINDOWS_LEG_PID:-}" in
        "") return 0 ;;
        skipped) echo "▸ [windows] skipped (recent successful update)"; return 0 ;;
    esac
    [[ "$wait_secs" =~ ^([0-9]|[12][0-9]|30)$ ]] || wait_secs=30
    local deadline=$((SECONDS + wait_secs))
    while kill -0 "$WINDOWS_LEG_PID" 2>/dev/null; do
        if (( SECONDS >= deadline )); then
            echo "⚠ [windows] still updating; see $WINDOWS_LOG"
            return 0
        fi
        sleep 1
    done
    if wait "$WINDOWS_LEG_PID"; then
        echo "✓ [windows] running $DEPLOY_BUILT_SOURCE_SHA"
    else
        echo "⚠ [windows] update failed: $(LC_ALL=C sed 's/[[:space:]]*$//; /^$/d' "$WINDOWS_LOG" | tail -1)"
    fi
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    _windows_worker "$@"
fi
