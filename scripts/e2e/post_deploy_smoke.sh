#!/usr/bin/env bash

. "$(dirname "${BASH_SOURCE[0]}")/post_deploy_smoke_log.sh"

# ── Post-deploy functional smoke (#4262) ─────────────────────────────────────
# Named and intentionally local to this stage so the dashboard API contract is
# easy to edit. Every path is a confirmed GET route under src/server/routes/;
# /api/claude-accounts is the functional surface whose 502 exposed #4126.
POST_DEPLOY_SMOKE_CORE_API_ENDPOINTS=(
    "/api/health"
    "/api/health/detail"
    "/api/agents"
    "/api/sessions"
    "/api/claude-accounts"
    "/api/docs"
)
# Paths served only by the admin routers (agents, integrations, ops) that
# compose_api_router skips when modules.admin_api=false, as on a runner.
POST_DEPLOY_SMOKE_ADMIN_API_ENDPOINTS=(
    "/api/agents"
    "/api/claude-accounts"
    "/api/docs"
)
POST_DEPLOY_SMOKE_RECOVERY_GATE_S="${AGENTDESK_POST_DEPLOY_SMOKE_RECOVERY_GATE_S:-600}"
# Upper bound on waiting for a connected gateway and a timely Discord read before the first
# scenario message; the wait ends as soon as both hold.
POST_DEPLOY_SMOKE_GATEWAY_READY_S="${AGENTDESK_POST_DEPLOY_SMOKE_GATEWAY_READY_S:-120}"
# The E-35 phase from lease acquisition through scenario execution is capped,
# including its live safety gate, setup/send/fetch HTTP, response wait, record
# poll, refetch, idle check, and teardown. The component timeouts total 1,422
# seconds; 900 seconds is an operational cutoff, not that component sum.
# Reset costs zero because E-35 forbids reset/force-cancel.
POST_DEPLOY_SMOKE_E35_DEADLINE_S="${AGENTDESK_POST_DEPLOY_SMOKE_E35_DEADLINE_S:-900}"
POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S="${AGENTDESK_POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S:-150}"
POST_DEPLOY_SMOKE_CREATE_ISSUE="${AGENTDESK_POST_DEPLOY_SMOKE_CREATE_ISSUE:-off}"
POST_DEPLOY_SMOKE_TMP_DIR=""
POST_DEPLOY_SMOKE_HEALTH_BODY=""
POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY=""
POST_DEPLOY_SMOKE_SESSIONS_BODY=""
POST_DEPLOY_SMOKE_FAILURES=()
POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID=""
POST_DEPLOY_SMOKE_RELAY_PATH=""
POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: E-35 did not run"
POST_DEPLOY_SMOKE_DURABLE_CLEAN_COVERAGE="evaluated"
POST_DEPLOY_SMOKE_TURN_COVERAGE="not run: turn scenarios did not execute"

# >>> BEGIN wedge-check region (#5244) — coverage is report-only and point-in-time
POST_DEPLOY_SMOKE_WEDGE_MARKER_COVERAGE='evaluated: %s stall-state marker(s) observed (point-in-time)'; POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE="${POST_DEPLOY_SMOKE_WEDGE_MARKER_COVERAGE/\%s/0}"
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
    # Account discovery deliberately returns 503/not_installed on nodes that
    # do not have Claude. Only accept that diagnostic when runtime health
    # proves no Claude provider was configured; preserve the #4126 failure gate.
    [ "$1" = "/api/claude-accounts" ] && [ "$2" = "503" ] || return 1
    [ -n "${POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY:-}" ] || return 1
    jq -e '.code == "not_installed"' "$3" >/dev/null 2>&1 || return 1
    jq -e '.providers | (type == "array") and all(.[];
        (type == "object") and (.name | type == "string")
        and (.name | ascii_downcase != "claude"))' \
        "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" >/dev/null 2>&1
}

# Echo /api/health `modules.<name>` as true/false, read as a value (not `jq -e`).
# Non-zero when the body, `modules` object or boolean field is missing, so callers keep full checks.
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

# An admin-router path answering 404 is an unmounted router only when this run's
# /api/health says modules.admin_api=false; any other status or health shape still fails.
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
                POST_DEPLOY_SMOKE_SESSIONS_BODY="$body_path"
            fi
        fi
    done

    [ "$failed" -eq 0 ]
}

_post_deploy_smoke_wedge_scan_from_file() {
    local health_detail_path="$1"
    # Sole wedge-coverage parser; E-1 parses independently. Scan failures are broad; jq absence is separate.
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

# #5026: resolve the `cluster_standby` flag as a *value*, never through `jq -e`.
#
# `jq -e` sets exit status 1 whenever the last output value is `false` or
# `null`, and `false` is exactly the healthy non-standby value. The previous
# `-e` spelling therefore reported "could not prove non-standby" on every
# normal node even though it had extracted the flag correctly. Combined with
# the deliberate skip on `cluster_standby=true`, no input value could ever
# reach the round-trip below — the relay check was unreachable on every
# deploy, which is why it never caught a relay regression.
#
# Echoes `true`/`false` on stdout and returns non-zero only when the flag is
# genuinely unreadable (missing body, malformed JSON, non-boolean field).
# jq stderr is left to the caller's redirect so evidence capture is unchanged.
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

# Wait before snapshots or injection while recovery restores inflight identity (#5462).
# Racing recovery can clear relay ownership; non-arrival is a coverage gap, not a finding.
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
    # Two independent bounds: the elapsed-time deadline is the contract, and the
    # attempt cap keeps the loop finite if the clock behind $SECONDS jumps.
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

post_deploy_smoke_resolve_cell() {
    python3 - "$REPO" "$1" "$2" "$3" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE" <<'PYTHON'
import sys
from pathlib import Path

repo, config, cell, scenario = sys.argv[1:]
sys.path.insert(0, str(Path(repo) / "scripts" / "e2e"))
from post_deploy_relay_continuity import SmokeConfigError, load_channel_id_from_config

try:
    channel_id = load_channel_id_from_config(Path(config), cell)
except (FileNotFoundError, SmokeConfigError) as error:
    print(error, file=sys.stderr)
    raise SystemExit(2) from error
except Exception as error:
    if scenario != "E-1":
        raise
    print(f"unexpected E2E cell config error: {type(error).__name__}: {error}", file=sys.stderr)
    raise SystemExit(1) from error
print(channel_id)
PYTHON
}

post_deploy_smoke_run_driver() (
    local scenario="$1" cell="$2" channel_id="$3" output="$4"
    shift 4
    cd "$REPO" || exit 1
    python3 scripts/e2e/run_tui_relay.py \
        --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
        --cell "$cell" --channel-id "$channel_id" \
        --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
        --filter "$scenario" "$@" \
        --output "$output" --queue-runtime-root "$ADK_REL/runtime" \
        --required-agent-mode real_live --required-coverage-class live
)

_post_deploy_smoke_cell_result() {
    local scenario=$1 cell=$2 channel_id=$3 outcome=$4 reason=${5:-} idle_reason=${6:-} count rc=0
    count=$(python3 "$REPO/scripts/e2e/post_deploy_skip_streak.py" --state "$ADK_REL/runtime/post-deploy-smoke-idle-skips.json" \
        --scenario "$scenario" --cell "$cell" "$outcome" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || rc=$?
    if [ "$rc" -ne 0 ]; then
        if [ "$rc" -ne 3 ]; then reason="skip streak unavailable"; fi
        _post_deploy_smoke_fail "relay $scenario cell=$cell result=FAIL $reason consecutive=${count:-unknown}" || true
        if [[ "$scenario" = E-5[01] ]]; then POST_DEPLOY_SMOKE_TURN_COVERAGE+=" $scenario=FAIL"; fi
        return 1
    fi
    if [ "$outcome" = skipped ]; then
        _post_deploy_smoke_note "relay $scenario=skipped: $reason${idle_reason:+ consecutive=$count}" || return 1
        if [[ "$scenario" = E-5[01] ]]; then POST_DEPLOY_SMOKE_TURN_COVERAGE+=" $scenario=skipped"; fi
        if [ "$count" = 2 ] && [ -n "$idle_reason" ]; then
            _notify_channel "⚠ 배포 스모크 ${scenario}: ${cell} 셀(채널 ${channel_id})이 배포 ${count}회 연속 idle 미증명으로 건너뛰어졌습니다. 셀 점검이 필요합니다. 마지막 사유: ${idle_reason//$'\n'/ }"
        fi
    fi
}

_post_deploy_smoke_check_relay_round_trip() {
    local cluster_standby gateway channel_id relay_output relay_log campaign_relay
    local resolve_rc cell_busy cell_guard_rc rc=0
    local run_id
    local config_path
    if [ -z "$POST_DEPLOY_SMOKE_HEALTH_BODY" ] || [ ! -s "$POST_DEPLOY_SMOKE_HEALTH_BODY" ]; then
        _post_deploy_smoke_fail "relay E-1 NOT VERIFIED: /api/health body unavailable for standby gate; round-trip did not run (smoke coverage gap, not a relay failure)" || true
        return 1
    fi
    if ! cluster_standby=$(_post_deploy_smoke_resolve_cluster_standby \
        "$POST_DEPLOY_SMOKE_HEALTH_BODY" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"); then
        _post_deploy_smoke_fail "relay E-1 NOT VERIFIED: cluster_standby missing or non-boolean in /api/health; round-trip did not run (smoke coverage gap, not a relay failure)" || true
        return 1
    fi
    if [ "$cluster_standby" = "true" ]; then
        _post_deploy_smoke_note "relay E-1=skipped cluster_standby=true (no standby injection)" || return 1
        return 0
    fi
    # A runner (modules.gateway=false) owns no relay; skip before any config read.
    # An unreadable gateway flag falls through to the round-trip.
    if gateway=$(_post_deploy_smoke_resolve_health_module \
        "$POST_DEPLOY_SMOKE_HEALTH_BODY" gateway 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") \
        && [ "$gateway" = "false" ]; then
        _post_deploy_smoke_note "relay E-1=skipped modules.gateway=false (runner: relay belongs to the gateway)" || return 1
        return 0
    fi
    # Positive breadcrumb (#5026): the standby gate passed and the round-trip is
    # actually executing. Absence of this line in a deploy log means the relay
    # check did not run, which is what silently held for every prior deploy.
    _post_deploy_smoke_note "relay E-1=round-trip proceeding cluster_standby=false" || return 1

    # The runner owns the single wait and validates the fresh snapshot.
    if [ "${POST_DEPLOY_SMOKE_READY:-false}" != "true" ]; then
        _post_deploy_smoke_note "relay E-1=not evaluated: startup recovery unconfirmed for this smoke run" || return 1
        return 0
    fi

    config_path="$(_release_config_path)" || return 1
    # Resolve machine-local channel ids through the existing E2E config resolver.
    if channel_id=$(post_deploy_smoke_resolve_cell "$config_path" "$POST_DEPLOY_SMOKE_RELAY_CELL" E-1); then
        :
    else
        resolve_rc=$?
        if [ "$resolve_rc" -eq 2 ]; then
            _post_deploy_smoke_note "relay E-1=skipped: no E2E cell configured" || return 1
            return 0
        fi
        _post_deploy_smoke_fail \
            "relay E-1: could not resolve ${POST_DEPLOY_SMOKE_RELAY_CELL} channel from ${config_path}" \
            || true
        return 1
    fi

    if ! POST_DEPLOY_SMOKE_RELAY_PATH=$(python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" cell-path --config "$config_path" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$channel_id" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"); then
        POST_DEPLOY_SMOKE_RELAY_PATH=""
        _post_deploy_smoke_fail "relay E-1: could not read the session host of ${POST_DEPLOY_SMOKE_RELAY_CELL} channel ${channel_id} from ${config_path}" || true
        return 1
    fi
    _post_deploy_smoke_note "relay cell=${POST_DEPLOY_SMOKE_RELAY_CELL} channel=${channel_id} path=${POST_DEPLOY_SMOKE_RELAY_PATH}" || return 1
    # Right after a restart Discord reads can hang although recovery reports done. Start the
    # scenario clocks only once the gateway is connected and a channel read answers in time.
    if ! python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" gateway-ready --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$channel_id" --deadline-s "$POST_DEPLOY_SMOKE_GATEWAY_READY_S" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1; then
        _post_deploy_smoke_fail "relay gateway not ready within ${POST_DEPLOY_SMOKE_GATEWAY_READY_S}s; E-1/E-35/E-50/E-51 not run (see gateway-ready lines)" || true
        return 1
    fi

    POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID="$channel_id"
    local cell="$POST_DEPLOY_SMOKE_RELAY_CELL" base_url="http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}"
    local smoke="$REPO/scripts/e2e/post_deploy_turn_smoke.py"
    python3 "$smoke" cell-reset --base-url "$base_url" --config "$config_path" --cell "$cell" \
        --cell "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" --queue-runtime-root "$ADK_REL/runtime" \
        --state-output "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" --health-detail-output "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" \
        --sessions-output "$POST_DEPLOY_SMOKE_SESSIONS_BODY" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1 || rc=$?
    if [ "$rc" -eq 3 ]; then
        _post_deploy_smoke_cell_result E-1 "$cell" "$channel_id" skipped "foreign active turn on cell"
        return $?
    elif [ "$rc" -ne 0 ]; then
        _post_deploy_smoke_cell_result E-1 "$cell" "$channel_id" evaluated || return 1
        _post_deploy_smoke_fail "relay E-1: cell-reset refused (see smoke evidence)" || true
        return 1
    fi
    cell_guard_rc=0
    cell_busy=$(python3 "$smoke" cell-guard --base-url "$base_url" --health-detail "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" \
        --sessions "$POST_DEPLOY_SMOKE_SESSIONS_BODY" --cell "$cell" --channel-id "$channel_id" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || cell_guard_rc=$?
    case "$cell_guard_rc" in
        1) ;;
        4) _post_deploy_smoke_cell_result E-1 "$cell" "$channel_id" evaluated || return 1
           _post_deploy_smoke_fail "relay E-1 result=FAIL $cell_busy" || true
           return 1 ;;
        0) _post_deploy_smoke_note "relay E-1 cell-busy evidence=${cell_busy}" || return 1
           _post_deploy_smoke_cell_result E-1 "$cell" "$channel_id" skipped "foreign active turn on cell"
           return $? ;;
        *) _post_deploy_smoke_cell_result E-1 "$cell" "$channel_id" skipped "could not verify E2E cell is idle"
           return $? ;;
    esac
    _post_deploy_smoke_cell_result E-1 "$cell" "$channel_id" evaluated || return 1
    if [ "$POST_DEPLOY_SMOKE_RELAY_PATH" = herdr ]; then
        _post_deploy_smoke_note "relay E-1=not applicable path=herdr: headless turn/start never runs a Herdr-configured channel (executor_not_wired); the cell is idle and its Discord intake is judged by the turn scenarios" || return 1
        return 0
    fi

    run_id="${POST_DEPLOY_SMOKE_STAMP}-E-1-${POST_DEPLOY_SMOKE_RELAY_CELL}"
    relay_output="$ADK_REL/logs/post-deploy-smoke-relay-${POST_DEPLOY_SMOKE_STAMP}"
    relay_log="$POST_DEPLOY_SMOKE_TMP_DIR/relay-e1.log"
    _post_deploy_smoke_note \
        "relay E-1 cell=${POST_DEPLOY_SMOKE_RELAY_CELL} channel=${channel_id} output=${relay_output}" \
        || return 1
    post_deploy_smoke_run_driver E-1 "$POST_DEPLOY_SMOKE_RELAY_CELL" "$channel_id" "$relay_output" \
        --run-id "$run_id" > "$relay_log" 2>&1 || rc=$?
    if [ -n "${CAMPAIGN_LEDGER_OLD_BOOT:-}" ]; then
        campaign_relay="$(jq -er --arg run "$run_id" '
            select(.run_id == $run and (.scenarios | length) == 1)
            | .scenarios[0] | select(.id == "E-1" and .real_provider_contacted == true
                and .agent_mode_actual == "real_live" and .coverage_class_actual == "live")
            | if .status == "pass" then "passed"
              elif .status == "fail" and .failure_attribution.source == "assertion" then "failed"
              else empty end
        ' "$relay_output/report.$POST_DEPLOY_SMOKE_RELAY_CELL.json" 2>/dev/null)" || campaign_relay=""
        campaign_ledger_record_smoke relay "$campaign_relay"
    fi
    if [ "$rc" -ne 0 ]; then
        tail -n 40 "$relay_log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
        _post_deploy_smoke_fail "relay E-1 round-trip failed (evidence: ${relay_output})" || true
        return 1
    fi
    tail -n 20 "$relay_log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
    _post_deploy_smoke_note "relay E-1 round-trip=pass" || return 1
}

_post_deploy_smoke_check_durable_record() {
    local output log report status rc=0
    # #5264 is a hard prerequisite only for default claude-tui live acceptance.
    # claude-pipe is partial coverage and is not S8 TUI-surface evidence.
    if [ -z "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" ]; then
        _post_deploy_smoke_note "durable_record_probe=unevaluable: E-35 channel unavailable; probe did not run" || return 1
        return 0
    fi
    # E-35 declares its durable receipt/frontier proof not applicable on Herdr, and the probe's
    # legacy mailbox gate never finds a Herdr channel ("target mailbox unavailable").
    if [ "$POST_DEPLOY_SMOKE_RELAY_PATH" = herdr ]; then
        POST_DEPLOY_SMOKE_DURABLE_COVERAGE="not applicable: ${POST_DEPLOY_SMOKE_RELAY_CELL} channel is Herdr-configured; Herdr has no durable receipt/frontier proof"
        _post_deploy_smoke_note "durable_record_probe=${POST_DEPLOY_SMOKE_DURABLE_COVERAGE}" || return 1
        return 0
    fi
    local cell="$POST_DEPLOY_SMOKE_RELAY_CELL" channel_id="$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID"
    if ! python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" reset-status --reset-state "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" \
        --cell "$cell" --channel-id "$channel_id" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1; then
        POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: cell-reset blocked E-35"
        _post_deploy_smoke_note "durable_record_probe=skipped: cell-reset blocked E-35" || return 1
        _post_deploy_smoke_cell_result E-35 "$cell" "$channel_id" skipped "cell-reset blocked E-35"
        return $?
    fi
    _post_deploy_smoke_cell_result E-35 "$cell" "$channel_id" evaluated || return 1
    output="$ADK_REL/logs/post-deploy-smoke-durable-${POST_DEPLOY_SMOKE_STAMP}"
    log="$POST_DEPLOY_SMOKE_TMP_DIR/relay-e35.log"
    post_deploy_smoke_run_driver E-35 "$POST_DEPLOY_SMOKE_RELAY_CELL" "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" "$output" \
        --no-reset-before-each --phase-deadline-s "$POST_DEPLOY_SMOKE_E35_DEADLINE_S" \
        > "$log" 2>&1 || rc=$?
    tail -n 40 "$log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
    report="$output/report.${POST_DEPLOY_SMOKE_RELAY_CELL}.json"
    status=$(python3 - "$report" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE" <<'PY' || printf 'unevaluable'
import json, sys
try:
    report = json.load(open(sys.argv[1], encoding="utf-8"))
    probes = [s.get("durable_record_probe", {}) for s in report.get("scenarios", []) if s.get("id") == "E-35"]
    print(probes[-1].get("status", "unevaluable") if probes else "unevaluable")
except Exception:
    print("unevaluable")
PY
    )
    POST_DEPLOY_SMOKE_DURABLE_COVERAGE="$status"
    if [ "$rc" -eq 0 ] && [ "$status" = "evaluated" ]; then
        _post_deploy_smoke_note "durable_record_probe=evaluated: exact durable receipt and covering frontier observed" || return 1
        return 0
    fi
    _post_deploy_smoke_fail "durable_record_probe=${status}: E-35 rc=${rc}; no cleanup attempted; dirty/active residue may remain (evidence: ${output})" || true
    return 1
}

_post_deploy_smoke_turn_excerpt() (
    local start_stat="$1" head_bytes="$2" start_head="$3" end_head end_stat inode size end_inode end_size fd
    [ -n "$start_head" ] || return 1
    set -o pipefail
    exec 3<"$POST_DEPLOY_SMOKE_LOG_PATH" 4<"$POST_DEPLOY_SMOKE_LOG_PATH" || return 1
    [ /dev/fd/3 -ef /dev/fd/4 ] || return 1
    read -r inode size <<< "$start_stat"
    for fd in 3 4; do
        end_head=$(_post_deploy_smoke_log_head_fingerprint "/dev/fd/$fd" "$head_bytes") && [ -n "$end_head" ] || return 1
        [ "$start_head" = "$end_head" ] || return 5
        if [ "$fd" = 3 ]; then tail -c "+$((size + 1))" /dev/fd/3 || return 1; fi
    done
    end_stat=$(_post_deploy_smoke_log_identity_and_size "$POST_DEPLOY_SMOKE_LOG_PATH") || return 1
    read -r end_inode end_size <<< "$end_stat"
    exec 4<"$POST_DEPLOY_SMOKE_LOG_PATH" || return 1
    [ /dev/fd/3 -ef /dev/fd/4 ] && [ "$inode" = "$end_inode" ] && [ "$end_size" -ge "$size" ]
)

_post_deploy_smoke_turn_failed() {
    _post_deploy_smoke_fail "$2" || true
    POST_DEPLOY_SMOKE_TURN_COVERAGE+=" $1=FAIL"
    return 1
}

_post_deploy_smoke_run_turn_scenario() {
    local rc=0
    _post_deploy_smoke_turn_attempt "" "$@" || rc=$?
    [ "$rc" -eq 5 ] || return "$rc"
    _post_deploy_smoke_turn_attempt "-retry" "$@"
}

_post_deploy_smoke_turn_attempt() {
    local suffix="$1"
    shift
    local scenario="$1" cell="$2" channel_id="$3" deadline_flag="$4" deadline_s="$5"
    local output="$ADK_REL/logs/post-deploy-smoke-turns-${POST_DEPLOY_SMOKE_STAMP}${suffix}"
    local relay_log="$POST_DEPLOY_SMOKE_TMP_DIR/relay-${scenario}${suffix}.log"
    local excerpt="$POST_DEPLOY_SMOKE_TMP_DIR/dcserver-${scenario}${suffix}.log"
    local idle start_stat start_size="" head_bytes=0 start_head=""
    local verdict rc=0 judge_rc=0 quota quota_rc=0 log_attempt=""
    local run_id="${POST_DEPLOY_SMOKE_STAMP}-${scenario}-${cell}${suffix}"
    local result=(_post_deploy_smoke_cell_result "$scenario" "$cell" "$channel_id")
    quota=$(cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py quota \
        --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --cell "$cell" --channel-id "$channel_id" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || quota_rc=$?
    if [ -n "$suffix" ] && [ "$quota_rc" -ne 1 ]; then
        _post_deploy_smoke_turn_failed "$scenario" "relay $scenario cell=$cell result=FAIL retry quota gate: $quota (rc=$quota_rc)"
        return 1
    fi
    idle=$(cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py preflight \
        --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --cell "$cell" \
        --channel-id "$channel_id" --queue-runtime-root "$ADK_REL/runtime" --reset-state "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" "${@:6}" 2>&1) || rc=$?
    if [ "$rc" -eq 4 ] || { [ "$rc" -ne 0 ] && [ -n "$suffix" ]; }; then
        "${result[@]}" evaluated || return 1
        _post_deploy_smoke_turn_failed "$scenario" "relay $scenario cell=$cell result=FAIL ${suffix:+retry preflight: }$idle"
        return 1
    fi
    if [ "$quota_rc" -eq 0 ]; then
        local reason="provider quota exhausted (${quota})"
        POST_DEPLOY_SMOKE_TURN_COVERAGE+=" $scenario=skipped"
        quota_skips+=" $scenario: $reason"
        _post_deploy_smoke_note "relay $scenario=skipped: $reason"
        return $?
    fi
    if [ "$rc" -ne 0 ]; then
        if [[ "$idle" == "skipped: blocked by E-1 FAIL"* ]]; then
            "${result[@]}" skipped "${idle#skipped: }"
        else
            "${result[@]}" skipped "${cell} not proven idle (${idle})" "$idle"
        fi
        return $?
    fi
    "${result[@]}" evaluated || return 1
    local config_path
    if [ -n "$suffix" ] && ! {
        config_path=$(_release_config_path) && [ -n "$config_path" ] &&
            (cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py cell-path --config "$config_path" --cell "$cell" --channel-id "$channel_id")
    } >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1; then
        _post_deploy_smoke_turn_failed "$scenario" "relay $scenario cell=$cell result=FAIL retry cell binding unproven"
        return 1
    fi
    start_stat=$(_post_deploy_smoke_log_identity_and_size "$POST_DEPLOY_SMOKE_LOG_PATH" 2>/dev/null) || start_stat=""
    read -r _ start_size <<< "$start_stat" || true
    case "${start_size:-x}" in
        *[!0-9]*|x) ;;
        *)
            head_bytes="$start_size"
            [ "$head_bytes" -le "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP" ] || head_bytes="$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP"
            start_head=$(set -o pipefail; _post_deploy_smoke_log_head_fingerprint "$POST_DEPLOY_SMOKE_LOG_PATH" "$head_bytes" 2>/dev/null) || start_head=""
            ;;
    esac
    _post_deploy_smoke_note \
        "relay ${scenario} cell=${cell} channel=${channel_id} ${deadline_flag#--}=${deadline_s} output=${output}" \
        || return 1
    post_deploy_smoke_run_driver "$scenario" "$cell" "$channel_id" "$output" \
        --run-id "$run_id" --no-reset-before-each "$deadline_flag" "$deadline_s" \
        > "$relay_log" 2>&1 || rc=$?
    tail -n 20 "$relay_log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
    [ -z "$suffix" ] || log_attempt=retry
    _post_deploy_smoke_turn_excerpt "$start_stat" "$head_bytes" "$start_head" > "$excerpt" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE" || {
        if [ "$?" -eq 5 ] && [ -z "$suffix" ]; then log_attempt=rotated; fi
        : 2>/dev/null > "$excerpt" || true
        excerpt=""
    }
    if ! config_path=$(_release_config_path) || [ -z "$config_path" ]; then
        _post_deploy_smoke_turn_failed "$scenario" "relay $scenario cell=$cell result=FAIL release config unavailable (evidence: $output)"
        return 1
    fi
    verdict=$(cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py judge --config "$config_path" --run-id "$run_id" \
        --report "$output/report.${cell}.json" \
        --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
        --scenario "$scenario" --cell "$cell" --channel-id "$channel_id" \
        --log-excerpt "$excerpt" ${log_attempt:+--log-attempt "$log_attempt"} --driver-rc "$rc" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || judge_rc=$?
    if [ "$judge_rc" -eq 5 ] && [ "$log_attempt" = rotated ] && [ -n "$verdict" ]; then
        _post_deploy_smoke_note "$verdict (run_id=$run_id evidence: $output)" || return 1
        return 5
    fi
    if [ "$judge_rc" -eq 0 ] && [ -n "$verdict" ]; then
        _post_deploy_smoke_note "$verdict" || return 1
        POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=pass"
        return 0
    fi
    [ -n "$verdict" ] || verdict="relay ${scenario} cell=${cell} result=FAIL judge produced no verdict (rc=${judge_rc})"
    _post_deploy_smoke_turn_failed "$scenario" "$verdict (evidence: $output)"
}

_post_deploy_smoke_capture_turn() {
    local path="$1" rc=0
    shift
    local POST_DEPLOY_SMOKE_EVIDENCE="$path.evidence" POST_DEPLOY_SMOKE_TURN_COVERAGE="" quota_skips=""
    local POST_DEPLOY_SMOKE_FAILURES=()
    : > "$POST_DEPLOY_SMOKE_EVIDENCE" || return 1
    _post_deploy_smoke_run_turn_scenario "$@" || rc=$?
    if [ -z "$POST_DEPLOY_SMOKE_TURN_COVERAGE" ]; then
        _post_deploy_smoke_turn_failed "$1" "relay $1 result=FAIL missing worker coverage (rc=$rc)" || true
        rc=1
    fi
    printf '%s\0' "$POST_DEPLOY_SMOKE_TURN_COVERAGE" "$quota_skips" ${POST_DEPLOY_SMOKE_FAILURES[@]+"${POST_DEPLOY_SMOKE_FAILURES[@]}"} > "$path.state" || return 1
    return "$rc"
}

_post_deploy_smoke_parallel_turns() {
    local codex_channel="$1" prefix="$POST_DEPLOY_SMOKE_TMP_DIR/turn" claude_pid codex_pid
    local failed=0 scenario coverage skipped finding
    (
        _post_deploy_smoke_capture_turn "$prefix.E-50" E-50 "$POST_DEPLOY_SMOKE_RELAY_CELL" \
            "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" --phase-deadline-per-turn-s 60 --require-writer-ready > "$prefix.E-50.stdout" 2>&1 &
        claude_pid=$!
        _post_deploy_smoke_capture_turn "$prefix.E-51" E-51 "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" \
            "$codex_channel" --phase-deadline-s "$POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S" > "$prefix.E-51.stdout" 2>&1 &
        codex_pid=$!
        wait "$claude_pid" || failed=1
        wait "$codex_pid" || failed=1
        exit "$failed"
    ) || failed=1
    for scenario in E-50 E-51; do
        if [ "$scenario" = E-51 ]; then cat "$prefix.E-51.resolve" >> "$POST_DEPLOY_SMOKE_EVIDENCE" || failed=1; fi
        cat "$prefix.$scenario.stdout" || failed=1
        cat "$prefix.$scenario.evidence" >> "$POST_DEPLOY_SMOKE_EVIDENCE" || failed=1
        if ! {
            IFS= read -r -d '' coverage && IFS= read -r -d '' skipped && {
                POST_DEPLOY_SMOKE_TURN_COVERAGE+="$coverage"
                quota_skips+="$skipped"
                while IFS= read -r -d '' finding; do POST_DEPLOY_SMOKE_FAILURES+=("$finding"); done
            }
        } < "$prefix.$scenario.state"; then
            _post_deploy_smoke_turn_failed "$scenario" "relay $scenario result=FAIL missing worker result" || true
            failed=1
        fi
    done
    return "$failed"
}

_post_deploy_smoke_check_turn_scenarios() {
    local failed=0 codex_channel="" resolve_rc=0 config_rc=0 quota_skips=""
    local config_path resolve_log="$POST_DEPLOY_SMOKE_TMP_DIR/turn.E-51.resolve"
    POST_DEPLOY_SMOKE_TURN_COVERAGE=""
    # Ride E-1's gates: an empty channel means standby, unconfigured or unproven.
    if [ -z "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" ]; then
        POST_DEPLOY_SMOKE_TURN_COVERAGE="E-50=skipped E-51=skipped"
        _post_deploy_smoke_note "relay E-50/E-51=skipped: E-1 resolved no relay channel" || return 1
        return 0
    fi
    config_path="$(_release_config_path)" || config_rc=$?
    if [ "$config_rc" -eq 0 ]; then
        codex_channel=$(POST_DEPLOY_SMOKE_EVIDENCE="$resolve_log" post_deploy_smoke_resolve_cell "$config_path" "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" E-51) || resolve_rc=$?
    fi
    if [[ "$POST_DEPLOY_SMOKE_RELAY_CELL" = claude-* && "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" = codex-* ]] &&
        [ "$config_rc" -eq 0 ] && [ "$resolve_rc" -eq 0 ] &&
        [[ "$codex_channel" =~ ^[1-9][0-9]*$ && "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" =~ ^[1-9][0-9]*$ ]] &&
        [ "$codex_channel" != "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" ]; then
        _post_deploy_smoke_parallel_turns "$codex_channel" || failed=1
        POST_DEPLOY_SMOKE_TURN_COVERAGE="${POST_DEPLOY_SMOKE_TURN_COVERAGE# }${quota_skips}"
        return "$failed"
    fi
    case "$POST_DEPLOY_SMOKE_RELAY_CELL" in
        claude-*)
            _post_deploy_smoke_run_turn_scenario E-50 "$POST_DEPLOY_SMOKE_RELAY_CELL" \
                "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" --phase-deadline-per-turn-s 60 --require-writer-ready \
                || failed=1
            ;;
        *)
            POST_DEPLOY_SMOKE_TURN_COVERAGE+=" E-50=skipped"
            _post_deploy_smoke_note "relay E-50=skipped: relay cell ${POST_DEPLOY_SMOKE_RELAY_CELL} is not a Claude cell" || return 1
            ;;
    esac
    [ "$config_rc" -eq 0 ] || return 1
    cat "$resolve_log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" || failed=1
    # Same machine-local resolver as E-1: channel ids are never hard-coded.
    if [ "$resolve_rc" -eq 0 ]; then
        _post_deploy_smoke_run_turn_scenario E-51 "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" \
            "$codex_channel" --phase-deadline-s "$POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S" || failed=1
    else
        if [ "$resolve_rc" -eq 2 ]; then
            POST_DEPLOY_SMOKE_TURN_COVERAGE+=" E-51=skipped"
            _post_deploy_smoke_note "relay E-51=skipped: no ${POST_DEPLOY_SMOKE_CODEX_TURNS_CELL} E2E cell configured" || return 1
        else
            POST_DEPLOY_SMOKE_TURN_COVERAGE+=" E-51=FAIL"
            _post_deploy_smoke_fail \
                "relay E-51: could not resolve ${POST_DEPLOY_SMOKE_CODEX_TURNS_CELL} channel from ${config_path}" \
                || true
            failed=1
        fi
    fi
    POST_DEPLOY_SMOKE_TURN_COVERAGE="${POST_DEPLOY_SMOKE_TURN_COVERAGE# }${quota_skips}"
    [ "$failed" -eq 0 ]
}

_run_post_deploy_functional_smoke() {
    local failed=0 recovery_gap recovery_confirmed=false campaign_boot
    local peer_deploy_failed="${1:-0}"
    _post_deploy_smoke_wedge_reset
    POST_DEPLOY_SMOKE_READY=false
    POST_DEPLOY_SMOKE_FAILURES=()
    POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID=""
    POST_DEPLOY_SMOKE_RELAY_PATH=""
    POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: E-35 did not run"
    POST_DEPLOY_SMOKE_TURN_COVERAGE="not run: turn scenarios did not execute"
    if [ "$peer_deploy_failed" = 1 ]; then
        POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: E-35 skipped because peer deployment failed"
        POST_DEPLOY_SMOKE_TURN_COVERAGE="E-1=skipped E-35=skipped E-50=skipped E-51=skipped: peer deployment failed"
    fi
    mkdir -p "$ADK_REL/logs" || return 1
    : > "$POST_DEPLOY_SMOKE_EVIDENCE" || return 1
    POST_DEPLOY_SMOKE_TMP_DIR=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-post-deploy-smoke.XXXXXX") || return 1
    _post_deploy_smoke_note "post-deploy functional smoke start stamp=${POST_DEPLOY_SMOKE_STAMP} port=${REL_PORT}" || return 1

    if recovery_gap=$(_post_deploy_smoke_wait_for_startup_recovery); then
        recovery_confirmed=true
    fi
    if ! _post_deploy_smoke_probe_apis; then
        failed=1
    fi
    if [ -n "${CAMPAIGN_LEDGER_OLD_BOOT:-}" ]; then
        campaign_boot="$(jq -er '.boot_incarnation | strings' "${POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY:-}" 2>/dev/null)" || campaign_boot=""
        campaign_ledger_record_smoke boot "$campaign_boot"
    fi
    if [ "$recovery_confirmed" = "true" ]; then
        if ! _post_deploy_smoke_check_wedges; then
            failed=1
        fi
    else
        _post_deploy_smoke_wedge_not_ready "$recovery_gap" || failed=1
    fi
    if ! _post_deploy_smoke_check_fail_closed_warn_rate; then
        failed=1
    fi
    if [ "$peer_deploy_failed" = 1 ]; then
        _post_deploy_smoke_note "relay ${POST_DEPLOY_SMOKE_TURN_COVERAGE}" || failed=1
    elif [ "${POST_DEPLOY_SMOKE_SCOPE:-full}" = "api" ]; then
        POST_DEPLOY_SMOKE_DURABLE_COVERAGE="not evaluated: operator selected API smoke scope"
        POST_DEPLOY_SMOKE_TURN_COVERAGE="not evaluated: operator selected API smoke scope"
        _post_deploy_smoke_note "relay E-1/E-35/E-50/E-51=not evaluated: API smoke scope; no provider turns or Discord test messages" || failed=1
    elif [ "$POST_DEPLOY_SMOKE_READY" = "true" ]; then
        if ! _post_deploy_smoke_check_relay_round_trip; then
            failed=1
        fi
        if ! _post_deploy_smoke_check_durable_record; then
            failed=1
        fi
        if ! _post_deploy_smoke_check_turn_scenarios; then
            failed=1
        fi
    else
        _post_deploy_smoke_note "relay E-1/E-35/E-50/E-51=not evaluated: startup recovery unconfirmed for this smoke run" || failed=1
    fi
    rm -rf "$POST_DEPLOY_SMOKE_TMP_DIR" 2>/dev/null || true
    POST_DEPLOY_SMOKE_TMP_DIR=""
    [ "$failed" -eq 0 ]
}

_report_post_deploy_smoke_failure() {
    local draft_path="$ADK_REL/logs/post-deploy-smoke-issue-draft-${POST_DEPLOY_SMOKE_STAMP}.md"
    local commit_sha node_name issue_url finding alert_text
    local issue_stderr tmp_issue_stdout tmp_issue_stderr rc issue_capture_limit=4096 LC_ALL=C
    commit_sha=$(git -C "$REPO" rev-parse HEAD 2>/dev/null || printf 'unknown')
    node_name=$(hostname 2>/dev/null || printf 'unknown')

    if ! {
        printf '# Post-deploy functional smoke regression\n\n'
        printf -- '- Detected: `%s`\n' "$POST_DEPLOY_SMOKE_STAMP"
        printf -- '- Node: `%s`\n' "$node_name"
        printf -- '- Commit: `%s`\n' "$commit_sha"
        printf -- '- Port: `%s`\n' "$REL_PORT"
        printf -- '- Evidence: `%s`\n\n' "$POST_DEPLOY_SMOKE_EVIDENCE"
        printf -- '- Relay wedge coverage: `%s`\n\n' "${POST_DEPLOY_SMOKE_WEDGE_COVERAGE:-not run: wedge check did not execute}"
        printf -- "- Durable record coverage: \`%s\`\n\n" "${POST_DEPLOY_SMOKE_DURABLE_COVERAGE:-unevaluable: E-35 did not run}"
        printf -- "- Turn scenarios: \`%s\`\n\n" "${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
        printf '## Findings\n\n'
        for finding in ${POST_DEPLOY_SMOKE_FAILURES[@]+"${POST_DEPLOY_SMOKE_FAILURES[@]}"}; do
            printf -- '- %s\n' "$finding"
        done
        printf '\n## Deploy disposition\n\n'
        printf 'Fail-open: the health-confirmed release was not rolled back and peer propagation/source-manifest work continued.\n'
    } > "$draft_path"; then
        echo "⚠ Post-deploy smoke issue draft write FAILED: $draft_path"
        draft_path="unavailable"
    fi

    alert_text="⚠ post-deploy functional smoke FAILED (fail-open; release remains serving)
node: ${node_name}
commit: ${commit_sha}
draft: ${draft_path}
evidence: ${POST_DEPLOY_SMOKE_EVIDENCE}"
    alert_text="${alert_text}
relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE:-not run: wedge check did not execute}"
    alert_text="${alert_text}
durable record coverage: ${POST_DEPLOY_SMOKE_DURABLE_COVERAGE:-unevaluable: E-35 did not run}"
    alert_text="${alert_text}
turn scenarios: ${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
    for finding in ${POST_DEPLOY_SMOKE_FAILURES[@]+"${POST_DEPLOY_SMOKE_FAILURES[@]}"}; do
        alert_text="${alert_text}
- ${finding}"
    done
    _notify_channel "$alert_text"

    # Default OFF; only literal `confirmed` (a real regression, not relay/API flake) may file.
    # Byte-count guarantees cover NUL-free text only; command substitution drops NULs and can undercount.
    if [ "$POST_DEPLOY_SMOKE_CREATE_ISSUE" = "confirmed" ] && [ -f "$draft_path" ]; then
        if command -v gh >/dev/null 2>&1; then
            if tmp_issue_stdout=$(mktemp "${TMPDIR:-/tmp}/agentdesk-issue-stdout.XXXXXX") \
                && tmp_issue_stderr=$(mktemp "${TMPDIR:-/tmp}/agentdesk-issue-stderr.XXXXXX"); then
                if python3 "$SCRIPT_DIR/ci-timeout.py" 10 gh issue create \
                    --repo itismyfield/AgentDesk \
                    --title "ops: post-deploy functional smoke regression (${node_name})" \
                    --body-file "$draft_path" > "$tmp_issue_stdout" 2> "$tmp_issue_stderr"; then
                    rc=0
                else
                    rc=$?
                fi
                issue_stderr=$(head -c "$((issue_capture_limit + 1))" "$tmp_issue_stderr" 2>/dev/null; printf x); issue_stderr=${issue_stderr%x}
                printf '%s' "${issue_stderr:0:issue_capture_limit}" >> "$POST_DEPLOY_SMOKE_EVIDENCE"
                [ "${#issue_stderr}" -le "$issue_capture_limit" ] || printf '\n[gh stderr truncated at %s bytes]\n' "$issue_capture_limit" >> "$POST_DEPLOY_SMOKE_EVIDENCE"
                if [ "$rc" -eq 0 ]; then
                    issue_url=$(head -c "$((issue_capture_limit + 1))" "$tmp_issue_stdout" 2>/dev/null; printf x)
                    issue_url=${issue_url%x}
                    if [ "${#issue_url}" -gt "$issue_capture_limit" ]; then
                        echo "⚠ Post-deploy smoke issue creation returned truncated stdout; draft retained: $draft_path"
                    elif issue_url=${issue_url%$'\n'}; [ -z "$issue_url" ]; then
                        echo "⚠ Post-deploy smoke issue creation returned empty stdout; draft retained: $draft_path"
                    elif [[ "$issue_url" =~ ^https://github\.com/itismyfield/AgentDesk/issues/[0-9]+$ ]]; then
                        echo "⚠ Post-deploy smoke issue created (confirmed mode): $issue_url"
                    else
                        echo "⚠ Post-deploy smoke issue creation returned invalid stdout; draft retained: $draft_path"
                    fi
                else
                    echo "⚠ Post-deploy smoke issue creation FAILED; draft retained: $draft_path"
                fi
                rm -f "$tmp_issue_stdout" "$tmp_issue_stderr"
            else
                rm -f "${tmp_issue_stdout:-}" "${tmp_issue_stderr:-}"
                echo "⚠ Post-deploy smoke issue creation FAILED: could not allocate output files; draft retained: $draft_path"
            fi
        else
            echo "⚠ Post-deploy smoke issue creation requested but gh is unavailable; draft retained: $draft_path"
        fi
    elif [ "$POST_DEPLOY_SMOKE_CREATE_ISSUE" != "off" ]; then
        echo "⚠ Ignoring AGENTDESK_POST_DEPLOY_SMOKE_CREATE_ISSUE=${POST_DEPLOY_SMOKE_CREATE_ISSUE}; use literal 'confirmed' or 'off'"
    fi
    return 0
}

_run_post_deploy_smoke_stage() {
    local smoke_peer_failed="$1" smoke_phase_started="$SECONDS"
    POST_DEPLOY_SMOKE_STAMP="$(date -u '+%Y%m%dT%H%M%SZ' 2>/dev/null || printf 'unknown')-$$"
    POST_DEPLOY_SMOKE_EVIDENCE="$ADK_REL/logs/post-deploy-smoke-${POST_DEPLOY_SMOKE_STAMP}.log"
# >>> BEGIN smoke-disposition region (#5244)
    echo "▸ Running post-deploy functional smoke (#4262)..."
    # INVARIANT: the ENTIRE smoke block is fail-open. We are past DEPLOY_OK, so a
    # functional failure must degrade to a loud warning + channel alert + local
    # issue draft and let the script continue. It must NEVER roll back, exit 1,
    # poison the healthy deploy's exit code, or skip watchdog/PG-tunnel install
    # or peer verdict handling.
    #
    # The smoke function runs from an `if` guard, suspending `set -e` within it;
    # each fallible step is nevertheless explicitly guarded or carries `|| return`.
    if _run_post_deploy_functional_smoke "${smoke_peer_failed:-0}"; then
        if case "$POST_DEPLOY_SMOKE_WEDGE_COVERAGE:$POST_DEPLOY_SMOKE_DURABLE_COVERAGE" in
            "$POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE:$POST_DEPLOY_SMOKE_DURABLE_CLEAN_COVERAGE") true ;;
            *) false ;;
        esac
        then
            case "$POST_DEPLOY_SMOKE_WEDGE_COVERAGE" in
                "$POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE")
                    echo "✓ Post-deploy functional smoke passed (relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}; evidence: $POST_DEPLOY_SMOKE_EVIDENCE)"
                    ;;
                *)
                    echo "△ Post-deploy functional smoke completed with coverage gap (relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}; evidence: $POST_DEPLOY_SMOKE_EVIDENCE)"
                    ;;
            esac
            echo "  durable record coverage: ${POST_DEPLOY_SMOKE_DURABLE_COVERAGE}"
            echo "  turn scenarios: ${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
        else
            echo "△ Post-deploy functional smoke completed with coverage gap (relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}; durable record coverage: ${POST_DEPLOY_SMOKE_DURABLE_COVERAGE}; evidence: $POST_DEPLOY_SMOKE_EVIDENCE)"
            echo "  turn scenarios: ${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
        fi
    else
        echo "⚠ POST-DEPLOY FUNCTIONAL SMOKE FAILED — deploy remains healthy (fail-open)"
        echo "  relay wedge coverage: ${POST_DEPLOY_SMOKE_WEDGE_COVERAGE}"
        echo "  turn scenarios: ${POST_DEPLOY_SMOKE_TURN_COVERAGE:-not run: turn scenarios did not execute}"
        echo "  evidence: $POST_DEPLOY_SMOKE_EVIDENCE"
        if [ -n "$POST_DEPLOY_SMOKE_TMP_DIR" ]; then
            rm -rf "$POST_DEPLOY_SMOKE_TMP_DIR" 2>/dev/null || true
            POST_DEPLOY_SMOKE_TMP_DIR=""
        fi
        if [ "${#POST_DEPLOY_SMOKE_FAILURES[@]}" -eq 0 ]; then
            POST_DEPLOY_SMOKE_FAILURES+=("smoke harness failed before recording a functional finding")
        fi
        _report_post_deploy_smoke_failure || true
    fi
# <<< END smoke-disposition region (#5244)
    echo "▸ [timing] phase=smoke seconds=$((SECONDS - smoke_phase_started))"

    # Continuous E2E companion: dormant without its machine-local config, and never a deploy failure.
    bash "$SCRIPT_DIR/e2e/continuous/after_deploy.sh" "$REPO" "$(git -C "$REPO" rev-parse HEAD 2>/dev/null)" \
        "$POST_DEPLOY_SMOKE_STAMP" || true
}
