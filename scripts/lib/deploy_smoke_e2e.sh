#!/usr/bin/env bash

_post_deploy_smoke_check_relay_round_trip() {
    local cluster_standby gateway channel_id relay_output relay_log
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
    if gateway=$(_post_deploy_smoke_resolve_health_module \
        "$POST_DEPLOY_SMOKE_HEALTH_BODY" gateway 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") \
        && [ "$gateway" = "false" ]; then
        _post_deploy_smoke_note "relay E-1=skipped modules.gateway=false (runner: relay belongs to the gateway)" || return 1
        return 0
    fi
    _post_deploy_smoke_note "relay E-1=round-trip proceeding cluster_standby=false" || return 1

    if [ "${POST_DEPLOY_SMOKE_READY:-false}" != "true" ]; then
        _post_deploy_smoke_note "relay E-1=not evaluated: startup recovery unconfirmed for this smoke run" || return 1
        return 0
    fi

    config_path="$(_release_config_path)" || return 1
    if channel_id=$(python3 - "$REPO" "$config_path" "$POST_DEPLOY_SMOKE_RELAY_CELL" \
        2>> "$POST_DEPLOY_SMOKE_EVIDENCE" <<'PY'
import sys
from pathlib import Path

repo, config, cell = sys.argv[1:]
sys.path.insert(0, str(Path(repo) / "scripts" / "e2e"))
from post_deploy_relay_continuity import SmokeConfigError, load_channel_id_from_config

try:
    channel_id = load_channel_id_from_config(Path(config), cell)
except (FileNotFoundError, SmokeConfigError) as error:
    print(error, file=sys.stderr)
    raise SystemExit(2) from error
except Exception as error:
    print(f"unexpected E2E cell config error: {type(error).__name__}: {error}", file=sys.stderr)
    raise SystemExit(1) from error
print(channel_id)
PY
    ); then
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
    if ! python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" gateway-ready --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$channel_id" --deadline-s "$POST_DEPLOY_SMOKE_GATEWAY_READY_S" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1; then
        _post_deploy_smoke_fail "relay gateway not ready within ${POST_DEPLOY_SMOKE_GATEWAY_READY_S}s; E-1/E-35/E-50/E-51 not run (see gateway-ready lines)" || true
        return 1
    fi

    POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID="$channel_id"
    python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" cell-reset --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --config "$config_path" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --cell "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" --queue-runtime-root "$ADK_REL/runtime" --state-output "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" --health-detail-output "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" --sessions-output "$POST_DEPLOY_SMOKE_SESSIONS_BODY" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1 || { rc=$?; if [ "$rc" -eq 3 ]; then _post_deploy_smoke_note "relay E-1=skipped: foreign active turn on cell" || return 1; return 0; fi; _post_deploy_smoke_fail "relay E-1: cell-reset refused (see smoke evidence)" || true; return 1; }

    if cell_busy=$(python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" cell-guard --health-detail "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY" --sessions "$POST_DEPLOY_SMOKE_SESSIONS_BODY" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$channel_id" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"); then
        _post_deploy_smoke_note "relay E-1=skipped: foreign active turn on cell" || return 1
        _post_deploy_smoke_note "relay E-1 cell-busy evidence=${cell_busy}" || return 1
        return 0
    else
        cell_guard_rc=$?
        if [ "$cell_guard_rc" -ne 1 ]; then
            _post_deploy_smoke_note "relay E-1=skipped: could not verify E2E cell is idle" || return 1
            return 0
        fi
    fi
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
    (
        cd "$REPO" || exit 1
        python3 scripts/e2e/run_tui_relay.py \
            --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" \
            --channel-id "$channel_id" \
            --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
            --filter E-1 --run-id "$run_id" \
            --output "$relay_output" \
            --queue-runtime-root "$ADK_REL/runtime" \
            --required-agent-mode real_live \
            --required-coverage-class live
    ) > "$relay_log" 2>&1 || rc=$?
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
    if [ -z "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" ]; then
        _post_deploy_smoke_note "durable_record_probe=unevaluable: E-35 channel unavailable; probe did not run" || return 1
        return 0
    fi
    if [ "$POST_DEPLOY_SMOKE_RELAY_PATH" = herdr ]; then
        POST_DEPLOY_SMOKE_DURABLE_COVERAGE="not applicable: ${POST_DEPLOY_SMOKE_RELAY_CELL} channel is Herdr-configured; Herdr has no durable receipt/frontier proof"
        _post_deploy_smoke_note "durable_record_probe=${POST_DEPLOY_SMOKE_DURABLE_COVERAGE}" || return 1
        return 0
    fi
    python3 "$REPO/scripts/e2e/post_deploy_turn_smoke.py" reset-status --reset-state "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" --channel-id "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>&1 || { POST_DEPLOY_SMOKE_DURABLE_COVERAGE="unevaluable: cell-reset blocked E-35"; _post_deploy_smoke_note "durable_record_probe=skipped: cell-reset blocked E-35" || return 1; return 0; }
    output="$ADK_REL/logs/post-deploy-smoke-durable-${POST_DEPLOY_SMOKE_STAMP}"
    log="$POST_DEPLOY_SMOKE_TMP_DIR/relay-e35.log"
    (
        cd "$REPO" || exit 1
        python3 scripts/e2e/run_tui_relay.py \
            --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            --cell "$POST_DEPLOY_SMOKE_RELAY_CELL" \
            --channel-id "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" \
            --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
            --filter E-35 --no-reset-before-each \
            --phase-deadline-s "$POST_DEPLOY_SMOKE_E35_DEADLINE_S" \
            --output "$output" --queue-runtime-root "$ADK_REL/runtime" \
            --required-agent-mode real_live --required-coverage-class live
    ) > "$log" 2>&1 || rc=$?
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

_post_deploy_smoke_run_turn_scenario() {
    local scenario="$1" cell="$2" channel_id="$3" deadline_flag="$4" deadline_s="$5"
    local output="$ADK_REL/logs/post-deploy-smoke-turns-${POST_DEPLOY_SMOKE_STAMP}"
    local relay_log="$POST_DEPLOY_SMOKE_TMP_DIR/relay-${scenario}.log"
    local excerpt="$POST_DEPLOY_SMOKE_TMP_DIR/dcserver-${scenario}.log"
    local idle start_stat start_size="" head_bytes=0 start_head=""
    local verdict rc=0 judge_rc=0 streak quota
    local run_id="${POST_DEPLOY_SMOKE_STAMP}-${scenario}-${cell}"
    local streak_cmd=(python3 "$REPO/scripts/e2e/post_deploy_skip_streak.py" --state "$ADK_REL/runtime/post-deploy-smoke-idle-skips.json" --scenario "$scenario" --cell "$cell")
    if quota=$(cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py quota \
        --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --cell "$cell" --channel-id "$channel_id" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE"); then
        _post_deploy_smoke_note "relay ${scenario}=skipped: provider quota exhausted (${quota})" || return 1
        POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=skipped"
        return 0
    fi
    if idle=$(cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py preflight \
        --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" --cell "$cell" \
        --channel-id "$channel_id" --queue-runtime-root "$ADK_REL/runtime" --reset-state "$POST_DEPLOY_SMOKE_TMP_DIR/cell-reset.json" "${@:6}" 2>&1); then :; else
        rc=$?; if [ "$rc" -eq 4 ]; then "${streak_cmd[@]}" evaluated >/dev/null 2>> "$POST_DEPLOY_SMOKE_EVIDENCE" || true; _post_deploy_smoke_fail "relay ${scenario} cell=${cell} result=FAIL ${idle}" || true; POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=FAIL"; return 1; fi
        if [[ "$idle" == "skipped: blocked by E-1 FAIL"* ]]; then
            _post_deploy_smoke_note "relay ${scenario}=${idle}" || return 1
        else
            streak=$("${streak_cmd[@]}" skipped 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || streak=unknown
            _post_deploy_smoke_note "relay ${scenario}=skipped: ${cell} not proven idle (${idle}) consecutive=${streak}" || return 1
            if [[ "$streak" =~ ^[0-9]+$ ]] && [ "$streak" -ge 2 ]; then
                _notify_channel "⚠ 배포 스모크 ${scenario}: ${cell} 셀(채널 ${channel_id})이 배포 ${streak}회 연속 idle 미증명으로 건너뛰어졌습니다. 셀 점검이 필요합니다. 마지막 사유: ${idle//$'\n'/ }"
            fi
        fi
        POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=skipped"
        return 0
    fi
    "${streak_cmd[@]}" evaluated >/dev/null 2>> "$POST_DEPLOY_SMOKE_EVIDENCE" || true
    start_stat=$(_post_deploy_smoke_log_identity_and_size "$POST_DEPLOY_SMOKE_LOG_PATH" 2>/dev/null) || start_stat=""
    read -r _ start_size <<< "$start_stat" || true
    case "${start_size:-x}" in
        *[!0-9]*|x) ;;
        *)
            head_bytes="$start_size"
            [ "$head_bytes" -le "$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP" ] || head_bytes="$POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP"
            start_head=$(_post_deploy_smoke_log_head_fingerprint "$POST_DEPLOY_SMOKE_LOG_PATH" "$head_bytes" 2>/dev/null) || start_head=""
            ;;
    esac
    _post_deploy_smoke_note \
        "relay ${scenario} cell=${cell} channel=${channel_id} ${deadline_flag#--}=${deadline_s} output=${output}" \
        || return 1
    (
        cd "$REPO" || exit 1
        python3 scripts/e2e/run_tui_relay.py \
            --base-url "http://${ADK_DEFAULT_LOOPBACK}:${REL_PORT}" \
            --cell "$cell" --channel-id "$channel_id" \
            --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
            --filter "$scenario" --run-id "$run_id" --no-reset-before-each \
            "$deadline_flag" "$deadline_s" \
            --output "$output" --queue-runtime-root "$ADK_REL/runtime" \
            --required-agent-mode real_live --required-coverage-class live
    ) > "$relay_log" 2>&1 || rc=$?
    tail -n 20 "$relay_log" >> "$POST_DEPLOY_SMOKE_EVIDENCE" 2>/dev/null || true
    if [ -z "$start_head" ] \
        || [ "$(_post_deploy_smoke_log_head_fingerprint "$POST_DEPLOY_SMOKE_LOG_PATH" "$head_bytes" 2>/dev/null)" != "$start_head" ] \
        || ! tail -c "+$((start_size + 1))" "$POST_DEPLOY_SMOKE_LOG_PATH" > "$excerpt"; then
        excerpt=""
    fi
    local config_path
    config_path="$(_release_config_path)" || return 1
    verdict=$(cd "$REPO" && python3 scripts/e2e/post_deploy_turn_smoke.py judge --config "$config_path" --run-id "$run_id" \
        --report "$output/report.${cell}.json" \
        --scenarios "$REPO/tests/e2e/tui_relay/scenarios" \
        --scenario "$scenario" --cell "$cell" --channel-id "$channel_id" \
        --log-excerpt "$excerpt" --driver-rc "$rc" 2>> "$POST_DEPLOY_SMOKE_EVIDENCE") || judge_rc=$?
    if [ "$judge_rc" -eq 0 ] && [ -n "$verdict" ]; then
        _post_deploy_smoke_note "$verdict" || return 1
        POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=pass"
        return 0
    fi
    [ -n "$verdict" ] || verdict="relay ${scenario} cell=${cell} result=FAIL judge produced no verdict (rc=${judge_rc})"
    _post_deploy_smoke_fail "${verdict} (evidence: ${output})" || true
    POST_DEPLOY_SMOKE_TURN_COVERAGE+=" ${scenario}=FAIL"
    return 1
}

_post_deploy_smoke_check_turn_scenarios() {
    local failed=0 codex_channel resolve_rc
    local config_path
    POST_DEPLOY_SMOKE_TURN_COVERAGE=""
    if [ -z "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" ]; then
        POST_DEPLOY_SMOKE_TURN_COVERAGE="E-50=skipped E-51=skipped"
        _post_deploy_smoke_note "relay E-50/E-51=skipped: E-1 resolved no relay channel" || return 1
        return 0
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
    config_path="$(_release_config_path)" || return 1
    if codex_channel=$(python3 - "$REPO" "$config_path" "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" \
        2>> "$POST_DEPLOY_SMOKE_EVIDENCE" <<'PY'
import sys
from pathlib import Path

repo, config, cell = sys.argv[1:]
sys.path.insert(0, str(Path(repo) / "scripts" / "e2e"))
from post_deploy_relay_continuity import SmokeConfigError, load_channel_id_from_config

try:
    print(load_channel_id_from_config(Path(config), cell))
except (FileNotFoundError, SmokeConfigError) as error:
    print(error, file=sys.stderr)
    raise SystemExit(2) from error
PY
    ); then
        _post_deploy_smoke_run_turn_scenario E-51 "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" \
            "$codex_channel" --phase-deadline-s "$POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S" || failed=1
    else
        resolve_rc=$?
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
    POST_DEPLOY_SMOKE_TURN_COVERAGE="${POST_DEPLOY_SMOKE_TURN_COVERAGE# }"
    [ "$failed" -eq 0 ]
}
