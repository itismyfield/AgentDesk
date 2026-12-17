#!/usr/bin/env bash

POST_DEPLOY_SMOKE_LOG_LINES="${AGENTDESK_POST_DEPLOY_SMOKE_LOG_LINES:-500}"
POST_DEPLOY_SMOKE_WARN_LIMIT="${AGENTDESK_POST_DEPLOY_SMOKE_WARN_LIMIT:-5}"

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

# Watermark the stdout log only after the old dcserver has exited. The sampler
# uses the byte offset while inode, size, and the bounded head fingerprint still
# prove append-only growth. Rotation, shrink, or a rewritten head selects the
# entire current file (#4511).
post_deploy_smoke_snapshot_log() {
    local log_stat fingerprint_bytes fingerprint_path
    POST_DEPLOY_SMOKE_LOG_PATH="$ADK_REL/logs/dcserver.stdout.log"
    POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP=4096
    POST_DEPLOY_SMOKE_LOG_OFFSET=""
    POST_DEPLOY_SMOKE_LOG_INODE=""
    POST_DEPLOY_SMOKE_LOG_FINGERPRINT=""
    if [ ! -e "$POST_DEPLOY_SMOKE_LOG_PATH" ]; then
        POST_DEPLOY_SMOKE_LOG_OFFSET=0
        POST_DEPLOY_SMOKE_LOG_INODE=0
    elif log_stat=$(
        _post_deploy_smoke_log_identity_and_size "$POST_DEPLOY_SMOKE_LOG_PATH" 2>/dev/null
    ); then
        read -r POST_DEPLOY_SMOKE_LOG_INODE POST_DEPLOY_SMOKE_LOG_OFFSET \
            <<< "$log_stat"
    fi
    case "$POST_DEPLOY_SMOKE_LOG_OFFSET" in
        ''|*[!0-9]*) ;;
        *)
            fingerprint_bytes="$POST_DEPLOY_SMOKE_LOG_OFFSET"
            if [ "$fingerprint_bytes" -gt "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP" ]; then
                fingerprint_bytes="$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP"
            fi
            fingerprint_path="$POST_DEPLOY_SMOKE_LOG_PATH"
            if [ ! -e "$fingerprint_path" ]; then
                fingerprint_path=/dev/null
            fi
            if ! POST_DEPLOY_SMOKE_LOG_FINGERPRINT=$(
                _post_deploy_smoke_log_head_fingerprint \
                    "$fingerprint_path" \
                    "$fingerprint_bytes"
            ); then
                POST_DEPLOY_SMOKE_LOG_FINGERPRINT=""
            fi
            ;;
    esac
}

_post_deploy_smoke_check_fail_closed_warn_rate() {
    local log_path="$POST_DEPLOY_SMOKE_LOG_PATH"
    local sample_path="$POST_DEPLOY_SMOKE_TMP_DIR/recent-dcserver.log"
    local current_log_stat current_inode current_size current_head_fingerprint
    local fingerprint_bytes sample_start_byte
    local sampled_lines warn_lines fail_closed_warns
    local campaign_log_bound=0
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
        campaign_log_bound=1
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
    # A count threshold over a bounded recent window is the density guard:
    # default 5 / 500 lines (1%). It intentionally does not block on one WARN.
    if [ -n "${CAMPAIGN_LEDGER_OLD_BOOT:-}" ] && [ "$campaign_log_bound" = 1 ] && [ "$sampled_lines" -gt 0 ]; then
        if [ "$fail_closed_warns" -ge "$POST_DEPLOY_SMOKE_WARN_LIMIT" ]; then
            campaign_ledger_record_smoke log failed
        else
            campaign_ledger_record_smoke log passed
        fi
    fi
    if [ "$fail_closed_warns" -ge "$POST_DEPLOY_SMOKE_WARN_LIMIT" ]; then
        _post_deploy_smoke_fail \
            "fail-closed WARN spike: ${fail_closed_warns} in last ${sampled_lines} post-restart log lines (threshold ${POST_DEPLOY_SMOKE_WARN_LIMIT})" \
            || true
        return 1
    fi
}
