#!/usr/bin/env bash

_run_post_deploy_functional_smoke() {
    local failed=0 recovery_gap recovery_confirmed=false
    local peer_deploy_failed="${1:-0}"
    _post_deploy_smoke_wedge_reset
    POST_DEPLOY_SMOKE_READY=false
    POST_DEPLOY_SMOKE_FAILURES=()
    # shellcheck disable=SC2034
    POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID=""
    # shellcheck disable=SC2034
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

    bash "$SCRIPT_DIR/e2e/continuous/after_deploy.sh" "$REPO" "$(git -C "$REPO" rev-parse HEAD 2>/dev/null)" \
        "$POST_DEPLOY_SMOKE_STAMP" || true
}
