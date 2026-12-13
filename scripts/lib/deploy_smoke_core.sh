#!/usr/bin/env bash

_post_deploy_smoke_log_identity_and_size() {
    local log_path="$1"
    if [ "$(uname -s)" = "Darwin" ]; then
        stat -f '%i %z' "$log_path"
    else
        stat -c '%i %s' "$log_path"
    fi
}

_post_deploy_smoke_log_head_fingerprint() {
    local log_path="$1"
    local byte_count="$2"
    case "$byte_count" in
        ''|*[!0-9]*) return 1 ;;
    esac
    if [ "$byte_count" -eq 0 ]; then
        if command -v shasum >/dev/null 2>&1; then
            shasum -a 256 < /dev/null \
                | awk 'NF { print "sha256:" $1; found = 1 } END { if (!found) exit 1 }'
        elif command -v sha256sum >/dev/null 2>&1; then
            sha256sum < /dev/null \
                | awk 'NF { print "sha256:" $1; found = 1 } END { if (!found) exit 1 }'
        elif command -v cksum >/dev/null 2>&1; then
            cksum < /dev/null \
                | awk 'NF >= 2 { print "cksum:" $1 ":" $2; found = 1 } END { if (!found) exit 1 }'
        else
            return 1
        fi
        return
    fi
    if command -v shasum >/dev/null 2>&1; then
        head -c "$byte_count" "$log_path" \
            | shasum -a 256 \
            | awk 'NF { print "sha256:" $1; found = 1 } END { if (!found) exit 1 }'
    elif command -v sha256sum >/dev/null 2>&1; then
        head -c "$byte_count" "$log_path" \
            | sha256sum \
            | awk 'NF { print "sha256:" $1; found = 1 } END { if (!found) exit 1 }'
    elif command -v cksum >/dev/null 2>&1; then
        head -c "$byte_count" "$log_path" \
            | cksum \
            | awk 'NF >= 2 { print "cksum:" $1 ":" $2; found = 1 } END { if (!found) exit 1 }'
    else
        return 1
    fi
}

_capture_release_log_watermark() {
    POST_DEPLOY_SMOKE_LOG_PATH="$ADK_REL/logs/dcserver.stdout.log"
    POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP=4096
    POST_DEPLOY_SMOKE_LOG_OFFSET=""
    POST_DEPLOY_SMOKE_LOG_INODE=""
    POST_DEPLOY_SMOKE_LOG_FINGERPRINT=""
    if [ ! -e "$POST_DEPLOY_SMOKE_LOG_PATH" ]; then
        POST_DEPLOY_SMOKE_LOG_OFFSET=0
        POST_DEPLOY_SMOKE_LOG_INODE=0
    elif POST_DEPLOY_SMOKE_LOG_STAT=$(
        _post_deploy_smoke_log_identity_and_size "$POST_DEPLOY_SMOKE_LOG_PATH" 2>/dev/null
    ); then
        read -r POST_DEPLOY_SMOKE_LOG_INODE POST_DEPLOY_SMOKE_LOG_OFFSET \
            <<< "$POST_DEPLOY_SMOKE_LOG_STAT"
    fi
    case "$POST_DEPLOY_SMOKE_LOG_OFFSET" in
        ''|*[!0-9]*) ;;
        *)
            POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES="$POST_DEPLOY_SMOKE_LOG_OFFSET"
            if [ "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES" -gt "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP" ]; then
                POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES="$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP"
            fi
            POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH="$POST_DEPLOY_SMOKE_LOG_PATH"
            if [ ! -e "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH" ]; then
                POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH=/dev/null
            fi
            if ! POST_DEPLOY_SMOKE_LOG_FINGERPRINT=$(
                _post_deploy_smoke_log_head_fingerprint \
                    "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH" \
                    "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES"
            ); then
                POST_DEPLOY_SMOKE_LOG_FINGERPRINT=""
            fi
            ;;
    esac
    unset POST_DEPLOY_SMOKE_LOG_STAT
    unset POST_DEPLOY_SMOKE_LOG_FINGERPRINT_BYTES POST_DEPLOY_SMOKE_LOG_FINGERPRINT_PATH
}

# >>> BEGIN wedge-check region (#5244) — coverage is report-only and point-in-time

_post_deploy_smoke_note() {
    local message="$1"
    printf '%s\n' "$message"
    printf '%s\n' "$message" >> "$POST_DEPLOY_SMOKE_EVIDENCE" || return 1
}

_post_deploy_smoke_fail() {
    local finding="$1"
    POST_DEPLOY_SMOKE_FAILURES+=("$finding")
    _post_deploy_smoke_note "FAIL: $finding" || return 1
    return 1
}

_post_deploy_smoke_optional_accounts_absent() {
    [ "$1" = "/api/claude-accounts" ] && [ "$2" = "503" ] || return 1
    [ -n "${POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY:-}" ] || return 1
    jq -e '.code == "not_installed"' "$3" >/dev/null 2>&1 || return 1
    jq -e '.providers | (type == "array") and all(.[];
        (type == "object") and (.name | type == "string")
        and (.name | ascii_downcase != "claude"))' \
        "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" >/dev/null 2>&1
}

_post_deploy_smoke_resolve_health_module() {
    local health_body="$1" module="$2" value
    if [ -z "$health_body" ] || [ ! -s "$health_body" ]; then
        return 1
    fi
    if ! value=$(jq -r --arg module "$module" '
        if (type == "object") and ((.modules | type) == "object")
            and ((.modules[$module] | type) == "boolean") then
            .modules[$module]
        else
            error("modules.\($module) is not boolean")
        end
    ' "$health_body"); then
        return 1
    fi
    case "$value" in
        true | false) printf '%s\n' "$value" ;;
        *) return 1 ;;
    esac
}

_post_deploy_smoke_profile_unmounted() {
    local endpoint="$1" http_code="$2" admin_path admin_api
    [ "$http_code" = "404" ] || return 1
    for admin_path in "${POST_DEPLOY_SMOKE_ADMIN_API_ENDPOINTS[@]}"; do
        [ "$admin_path" = "$endpoint" ] || continue
        admin_api=$(_post_deploy_smoke_resolve_health_module \
            "${POST_DEPLOY_SMOKE_HEALTH_BODY:-}" admin_api 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || return 1
        [ "$admin_api" = "false" ]
        return
    done
    return 1
}

_post_deploy_smoke_probe_apis() {
    local endpoint body_path http_code
    local failed=0
    POST_DEPLOY_SMOKE_HEALTH_BODY=""
    POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY=""
    POST_DEPLOY_SMOKE_SESSIONS_BODY=""

    for endpoint in "${POST_DEPLOY_SMOKE_CORE_API_ENDPOINTS[@]}"; do
        body_path="$POST_DEPLOY_SMOKE_TMP_DIR/${endpoint//\//_}.json"
        if http_code=$(curl -sS --connect-timeout 2 --max-time 15 \
            -H "Origin: http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            -o "$body_path" -w '%{http_code}' \
            "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}${endpoint}"); then
            _post_deploy_smoke_note "api endpoint=${endpoint} status=${http_code}" || return 1
        else
            _post_deploy_smoke_fail "core API ${endpoint}: curl failed" || true
            failed=1
            continue
        fi
        if [ "$http_code" != "200" ]; then
            if _post_deploy_smoke_optional_accounts_absent "$endpoint" "$http_code" "$body_path"; then
                _post_deploy_smoke_note "api endpoint=${endpoint} optional=not_installed; no Claude runtime configured" || return 1
                continue
            fi
            if _post_deploy_smoke_profile_unmounted "$endpoint" "$http_code"; then
                _post_deploy_smoke_note "api endpoint=${endpoint} skipped=profile(admin_api=false)" || return 1
                continue
            fi
            _post_deploy_smoke_fail "core API ${endpoint}: expected HTTP 200, got ${http_code}" || true
            failed=1
        elif [ ! -s "$body_path" ]; then
            _post_deploy_smoke_fail "core API ${endpoint}: HTTP 200 body was empty" || true
            failed=1
        else
            if [ "$endpoint" = "/api/health" ]; then
                POST_DEPLOY_SMOKE_HEALTH_BODY="$body_path"
            elif [ "$endpoint" = "/api/health/detail" ]; then
                POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY="$body_path"
            elif [ "$endpoint" = "/api/sessions" ]; then
                # shellcheck disable=SC2034
                POST_DEPLOY_SMOKE_SESSIONS_BODY="$body_path"
            fi
        fi
    done

    [ "$failed" -eq 0 ]
}

_post_deploy_smoke_wedge_scan_from_file() {
    local health_detail_path="$1"
    jq -r '
        def die($message): error("wedge-schema: " + $message);
        if (type != "object") then die("root is not an object")
        elif ((.fully_recovered | type) != "boolean") then die("fully_recovered is not boolean")
        elif ((.mailboxes | type) != "array") then die(".mailboxes is not an array")
        else
          ([ .mailboxes[]
             | if (type != "object") then die("mailbox entry is not an object")
               elif ((.relay_stall_state | type) != "string") then die("mailbox relay_stall_state is not a string")
               else { ch: ((.channel_id // "?") | tostring),
                      pv: ((.provider // "?") | tostring),
                      s: (.relay_stall_state | ascii_downcase) }
               end ]) as $mailboxes
          | ([ $mailboxes[]
               | select(.s == "tmux_alive_relay_dead"
                       or .s == "stale_thread_proof"
                       or .s == "orphan_pending_token")
               | "marker=stall-state provider=\(.pv) channel=\(.ch) state=\(.s)" ]) as $markers
          | ([ $mailboxes[] | select(.s == "queue_blocked")
               | "obs=queue_blocked provider=\(.pv) channel=\(.ch)" ]) as $queue_observations
          | ([ $mailboxes[] | select(.s == "unpaired_active_token")
               | "obs=unpaired_active_token provider=\(.pv) channel=\(.ch)" ]) as $unpaired_active_token_observations
          | ([ $mailboxes[]
               | select(.s | IN("healthy", "active_foreground_stream", "explicit_background_work",
                               "queue_blocked", "tmux_alive_relay_dead", "stale_thread_proof",
                               "orphan_pending_token", "unpaired_active_token") | not)
               | "obs=unknown_stall_state provider=\(.pv) channel=\(.ch) stall=\(.s)" ]) as $unknown_observations
          | ([ "recovered=\(.fully_recovered)",
               "count=\($markers | length)" ] + $markers
             + $queue_observations + $unpaired_active_token_observations + $unknown_observations)
          | .[]
        end
    ' "$health_detail_path" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"
}

_post_deploy_smoke_wedge_unevaluable() {
    POST_DEPLOY_SMOKE_WEDGE_COVERAGE="unevaluable: $1"
    _post_deploy_smoke_fail "relay wedge check ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}" || true
    return 1
}

_post_deploy_smoke_wedge_reset() {
    POST_DEPLOY_SMOKE_WEDGE_COVERAGE="not run: wedge check did not execute"
}

_post_deploy_smoke_wedge_not_ready() {
    POST_DEPLOY_SMOKE_WEDGE_COVERAGE="not evaluated: $1"
    _post_deploy_smoke_note "relay wedge=${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}"
}

_post_deploy_smoke_check_wedges() {
    local scan_out recovered marker_count markers line
    if [ -z "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" ] \
      || [ ! -s "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" ]; then
        _post_deploy_smoke_wedge_unevaluable "/api/health/detail body unavailable"
        return 1
    fi
    if ! command -v jq >/dev/null 2>&1; then
        _post_deploy_smoke_wedge_unevaluable "jq unavailable"
        return 1
    fi
    if ! scan_out=$(_post_deploy_smoke_wedge_scan_from_file \
        "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY"); then
        _post_deploy_smoke_wedge_unevaluable "health/detail scan failed"
        return 1
    fi
    while IFS= read -r line; do
        case "$line" in
            recovered=*|count=*|marker=*|obs=*) : ;;
            '') : ;;
            *)
                _post_deploy_smoke_wedge_unevaluable "wedge scan output contract violated"
                return 1
                ;;
        esac
    done <<< "$scan_out"
    recovered=$(printf '%s\n' "$scan_out" | sed -n 's/^recovered=//p')
    marker_count=$(printf '%s\n' "$scan_out" | sed -n 's/^count=//p')
    markers=$(printf '%s\n' "$scan_out" | grep '^marker=' || true)
    case "$recovered" in
        true|false) : ;;
        *)
            _post_deploy_smoke_wedge_unevaluable "wedge scan output contract violated"
            return 1
            ;;
    esac
    case "$marker_count" in
        0) : ;;
        ''|*[!0-9]*|0*)
            _post_deploy_smoke_wedge_unevaluable "wedge scan output contract violated"
            return 1
            ;;
        *) : ;;
    esac
    if { [ "$marker_count" = "0" ] && [ -n "$markers" ]; } \
      || { [ "$marker_count" != "0" ] && [ -z "$markers" ]; }; then
        _post_deploy_smoke_wedge_unevaluable "wedge scan output contract violated"
        return 1
    fi
    case "$recovered:$marker_count" in
        false:*) POST_DEPLOY_SMOKE_WEDGE_COVERAGE="not evaluated: startup recovery in progress" ;;
        true:0) POST_DEPLOY_SMOKE_WEDGE_COVERAGE="$POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE" ;;
        *) POST_DEPLOY_SMOKE_WEDGE_COVERAGE="${POST_DEPLOY_SMOKE_WEDGE_MARKER_COVERAGE/\%s/$marker_count}" ;;
    esac
    while IFS= read -r line; do
        case "$line" in
            obs=*) _post_deploy_smoke_note "relay wedge observation: ${line#obs=}" || return 1 ;;
            marker=*) [ "$recovered" = "false" ] && { _post_deploy_smoke_note "relay wedge observation: ${line#marker=}" || return 1; } ;;
        esac
    done <<< "$scan_out"
    if [ "$recovered" = "false" ]; then
        _post_deploy_smoke_note "relay wedge=${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}" || return 1
        return 0
    fi
    # shellcheck disable=SC2034
    POST_DEPLOY_SMOKE_READY=true
    if [ "$marker_count" = "0" ]; then
        _post_deploy_smoke_note "relay wedge=${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}" || return 1
        return 0
    fi
    _post_deploy_smoke_fail \
        "relay stall-state marker(s) observed (point-in-time): ${markers//$'\n'/; }" \
        || true
    return 1
}

# <<< END wedge-check region (#5244)

_post_deploy_smoke_check_fail_closed_warn_rate() {
    local log_path="$POST_DEPLOY_SMOKE_LOG_PATH"
    local sample_path="$POST_DEPLOY_SMOKE_TMP_DIR/recent-dcserver.log"
    local current_log_stat current_inode current_size current_head_fingerprint
    local fingerprint_bytes sample_start_byte
    local sampled_lines warn_lines fail_closed_warns
    case "$POST_DEPLOY_SMOKE_LOG_LINES" in
        ''|*[!0-9]*)
            _post_deploy_smoke_fail "fail-closed WARN sample: invalid line count ${POST_DEPLOY_SMOKE_LOG_LINES}" || true
            return 1
            ;;
    esac
    case "$POST_DEPLOY_SMOKE_WARN_LIMIT" in
        ''|*[!0-9]*)
            _post_deploy_smoke_fail "fail-closed WARN sample: invalid threshold ${POST_DEPLOY_SMOKE_WARN_LIMIT}" || true
            return 1
            ;;
    esac
    if [ "$POST_DEPLOY_SMOKE_LOG_LINES" -eq 0 ] || [ "$POST_DEPLOY_SMOKE_WARN_LIMIT" -lt 2 ]; then
        _post_deploy_smoke_fail "fail-closed WARN sample: require lines > 0 and threshold >= 2" || true
        return 1
    fi
    if [ ! -r "$log_path" ]; then
        _post_deploy_smoke_fail "fail-closed WARN sample: unreadable log ${log_path}" || true
        return 1
    fi
    case "$POST_DEPLOY_SMOKE_LOG_OFFSET" in
        ''|*[!0-9]*)
            _post_deploy_smoke_fail "fail-closed WARN sample: restart log watermark unavailable" || true
            return 1
            ;;
    esac
    case "$POST_DEPLOY_SMOKE_LOG_INODE" in
        ''|*[!0-9]*)
            _post_deploy_smoke_fail "fail-closed WARN sample: restart log identity unavailable" || true
            return 1
            ;;
    esac
    if [ -z "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT" ]; then
        _post_deploy_smoke_fail "fail-closed WARN sample: restart log fingerprint unavailable" || true
        return 1
    fi
    if ! current_log_stat=$(
        _post_deploy_smoke_log_identity_and_size "$log_path" 2>/dev/null
    ); then
        _post_deploy_smoke_fail "fail-closed WARN sample: could not stat current log ${log_path}" || true
        return 1
    fi
    read -r current_inode current_size <<< "$current_log_stat"
    case "$current_inode:$current_size" in
        *[!0-9:]*|:*|*:)
            _post_deploy_smoke_fail "fail-closed WARN sample: invalid current log identity or size" || true
            return 1
            ;;
    esac
    fingerprint_bytes="$POST_DEPLOY_SMOKE_LOG_OFFSET"
    if [ "$fingerprint_bytes" -gt "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP" ]; then
        fingerprint_bytes="$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP"
    fi
    if ! current_head_fingerprint=$(
        _post_deploy_smoke_log_head_fingerprint "$log_path" "$fingerprint_bytes"
    ); then
        _post_deploy_smoke_fail "fail-closed WARN sample: could not fingerprint current log ${log_path}" || true
        return 1
    fi
    if [ "$current_inode" != "$POST_DEPLOY_SMOKE_LOG_INODE" ] \
      || [ "$current_size" -lt "$POST_DEPLOY_SMOKE_LOG_OFFSET" ] \
      || [ "$current_head_fingerprint" != "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT" ]; then
        sample_start_byte=1
    else
        sample_start_byte=$((POST_DEPLOY_SMOKE_LOG_OFFSET + 1))
    fi
    if ! tail -c "+${sample_start_byte}" "$log_path" \
      | tail -n "$POST_DEPLOY_SMOKE_LOG_LINES" > "$sample_path"; then
        _post_deploy_smoke_fail "fail-closed WARN sample: could not read post-restart log lines" || true
        return 1
    fi
    sampled_lines=$(wc -l < "$sample_path" | tr -d ' ') || return 1
    warn_lines=$(awk 'tolower($0) ~ /warn/ { count++ } END { print count + 0 }' "$sample_path") || return 1
    fail_closed_warns=$(awk '
        {
            line = tolower($0)
            if (line ~ /warn/ && line ~ /fail[-_ ]closed/) count++
        }
        END { print count + 0 }
    ' "$sample_path") || return 1
    _post_deploy_smoke_note \
        "fail-closed WARN sample=${sampled_lines} warn_lines=${warn_lines} fail_closed_warns=${fail_closed_warns} threshold=${POST_DEPLOY_SMOKE_WARN_LIMIT}" \
        || return 1
    if [ "$fail_closed_warns" -ge "$POST_DEPLOY_SMOKE_WARN_LIMIT" ]; then
        _post_deploy_smoke_fail \
            "fail-closed WARN spike: ${fail_closed_warns} in last ${sampled_lines} post-restart log lines (threshold ${POST_DEPLOY_SMOKE_WARN_LIMIT})" \
            || true
        return 1
    fi
}

_post_deploy_smoke_resolve_cluster_standby() {
    local health_body="$1" value
    if [ -z "$health_body" ] || [ ! -s "$health_body" ]; then
        return 1
    fi
    if ! value=$(jq -r '
        if (.cluster_standby | type) == "boolean" then
            .cluster_standby
        else
            error("cluster_standby is not boolean")
        end
    ' "$health_body"); then
        return 1
    fi
    case "$value" in
        true | false)
            printf '%s\n' "$value"
            ;;
        *)
            return 1
            ;;
    esac
}

_post_deploy_smoke_wait_for_startup_recovery() {
    local budget="$POST_DEPLOY_SMOKE_RECOVERY_GATE_S"
    local body="$POST_DEPLOY_SMOKE_TMP_DIR/recovery-health-detail.json"
    local interval=5 attempts attempt=0 started="$SECONDS" observation recovered remaining request_budget http_code
    case "$budget" in
        ''|*[!0-9]*|0)
            printf 'startup recovery wait budget is invalid: %s\n' "${budget:-<empty>}"
            return 1
            ;;
    esac
    if ! command -v jq >/dev/null 2>&1; then
        printf 'startup recovery state unreadable: jq unavailable\n'
        return 1
    fi
    attempts=$((budget / interval + 1))
    observation="no /api/health/detail read"
    while [ "$attempt" -lt "$attempts" ]; do
        remaining=$((budget - (SECONDS - started)))
        [ "$remaining" -gt 0 ] || break
        attempt=$((attempt + 1))
        request_budget="$remaining"
        [ "$request_budget" -le 15 ] || request_budget=15
        if http_code=$(curl -sS --connect-timeout "$request_budget" --max-time "$request_budget" \
            -H "Origin: http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            -o "$body" -w '%{http_code}' \
            "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}/api/health/detail" \
            2>> "$POST_DEPLOY_SMOKE_EVIDENCE") && [ "$http_code" = "200" ]; then
            recovered=$(jq -r '
                if (.fully_recovered | type) == "boolean" then .fully_recovered
                else "unreadable" end
            ' "$body" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE")
            case "$recovered" in
                true)
                    observation="fully_recovered=true arrived after recovery deadline"
                    [ "$((SECONDS - started))" -lt "$budget" ] || break
                    return 0
                    ;;
                false) observation="recovery still in progress" ;;
                *) observation="fully_recovered missing or non-boolean" ;;
            esac
        else
            observation="/api/health/detail request failed"
        fi
        remaining=$((budget - (SECONDS - started)))
        [ "$remaining" -gt 0 ] || break
        [ "$remaining" -le "$interval" ] || remaining="$interval"
        sleep "$remaining"
    done
    printf 'startup recovery did not finish within %ss (%s)\n' "$budget" "$observation"
    return 1
}
