#!/usr/bin/env bash
# Collect and judge the release evidence for one peer.

_probe_peer_deploy_state() {
    local peer="$1"
    local peer_log_path="$2"
    local peer_manifest_path="$3"
    local peer_health_port="$4"
    local remote_probe_command

    remote_probe_command="$(cat <<EOF
python3 - $(printf '%q' "$peer_log_path") $(printf '%q' "$peer_manifest_path") $(printf '%q' "$peer_health_port") <<'PY'
import json
import re
import sys
import urllib.request

log_path, manifest_path, health_port = sys.argv[1:]


def clean(value):
    return re.sub(r"[\\x00\\t\\r\\n\\x1f]", " ", str(value))[:240]


marker_status = "missing"
marker_detail = "no terminal marker"
peer_binary_failure = ""
# The port and both exemption lists belong to the log that carries the marker.
# The config pre-read can name a port serving a different release (#5071).
health_port_from_log = ""
peer_baseline = "none"
peer_readers = ""
peer_smoke = ""
ids_pattern = r"[0-9]+(?:[|][0-9]+)*"
try:
    with open(log_path, encoding="utf-8", errors="replace") as handle:
        for raw_line in handle:
            line = raw_line.rstrip("\\r\\n")
            if line == "═══ Deploy Complete ═══":
                marker_status = "success"
                marker_detail = line
            elif re.fullmatch(r"═══ DEPLOY FAILED \\(exit=[0-9]+\\) ═══", line):
                marker_status = "failure"
                marker_detail = peer_binary_failure or line
            elif line.startswith("✗ DEPLOY_FAILED_PEER: "):
                peer_binary_failure = line[len("✗ "):]
            elif line.startswith("▸ [deploy-baseline] "):
                before = re.fullmatch(r"▸ \\[deploy-baseline\\] blocking=<([A-Za-z0-9_:.,%~|-]+)>", line)
                peer_baseline = before[1] if before and all(before[1].split(",")) else "none"
            elif line.startswith("▸ [rollback-verdict] rollback "):
                peer_baseline = "none"
            elif line.startswith("▸ Pre-existing reader-count alarms (non-blocking after deploy): "):
                ids = line.partition(": ")[2]
                peer_readers = ids if re.fullmatch(ids_pattern, ids) else ""
            elif line.startswith("▸ Smoke E2E channels whose reader-count or held-start alarm does not block health: "):
                ids = line.partition(": ")[2]
                peer_smoke = ids if re.fullmatch(ids_pattern, ids) else ""
            else:
                port_match = re.fullmatch(
                    r"▸ Waiting for release health on :([0-9]+)\\.\\.\\.", line
                )
                if port_match:
                    # Last one wins, matching how the marker scan above keeps the
                    # last marker it sees.
                    health_port_from_log = port_match.group(1)
except OSError as exc:
    marker_detail = f"log unavailable: {exc.strerror or type(exc).__name__}"

repo_head = "unavailable"
repo_detail = "manifest unavailable"
try:
    with open(manifest_path, encoding="utf-8") as handle:
        manifest = json.load(handle)
    value = manifest.get("repo_head") if isinstance(manifest, dict) else None
    if isinstance(value, str) and value:
        repo_head = value
        repo_detail = "read"
    else:
        repo_detail = "repo_head missing"
except (OSError, ValueError) as exc:
    repo_detail = f"manifest unreadable: {type(exc).__name__}"

health_status = "false"
health_detail = "request not completed"
health_body = ""
# With no logged port the caller can try again on its next probe.
if not health_port_from_log:
    health_detail = "health port not named in the peer deploy log"
else:
    # The pre-read port stays in the report as a drift signal only. It is never
    # what gets requested.
    port_note = f"port={health_port_from_log}"
    if health_port_from_log != health_port:
        port_note = f"port={health_port_from_log} (config pre-read said {health_port})"
    try:
        with urllib.request.urlopen(
            f"http://127.0.0.1:{health_port_from_log}/api/health", timeout=5
        ) as response:
            health = json.load(response)
        health_ok = isinstance(health, dict) and health.get("ok") is True
        health_status = "true" if health_ok else "false"
        status = health.get("status", "missing") if isinstance(health, dict) else "invalid body"
        health_detail = f"ok={health_status}, status={status}, {port_note}"
        if isinstance(health, dict):
            # Compact JSON escapes delimiters and preserves the full health value.
            health_body = json.dumps(health, separators=(",", ":"))
    except Exception as exc:
        health_detail = f"request failed: {type(exc).__name__}, {port_note}"

fields = [
    clean(value)
    for value in (
        marker_status,
        marker_detail,
        repo_head,
        repo_detail,
        health_status,
        health_detail,
    )
]
fields.append(health_body)
fields.append(peer_baseline)
fields.append(f"readers:{peer_readers}")
fields.append(f"smoke:{peer_smoke}")
print("\\t".join(fields))
PY
EOF
)"

    ssh \
        -o ConnectTimeout="$DEPLOY_SSH_CONNECT_TIMEOUT" \
        -o ServerAliveInterval=5 \
        -o ServerAliveCountMax=1 \
        "$peer" "bash -lc $(printf '%q' "$remote_probe_command")"
}

_report_peer_verdict_failure() {
    local peer="$1"
    local reason="$2"
    local marker_status="$3"
    local marker_detail="$4"
    local expected_repo_head="$5"
    local observed_repo_head="$6"
    local repo_detail="$7"
    local health_status="$8"
    local health_ready="$9"
    local health_detail="${10}"
    local peer_health_port="${11:-}"

    echo "✗ [peer:$peer] verdict failed: $reason"
    echo "  terminal marker: $marker_status ($marker_detail)"
    echo "  repo head: expected=$expected_repo_head observed=$observed_repo_head ($repo_detail)"
    # Both axes: the raw `ok` the body reported AND the deploy-readiness verdict
    # derived from it. They legitimately disagree on a standby node, so printing
    # only one of them leaves the operator unable to tell "the peer is not ready"
    # from "the peer is ready and simply not the gateway".
    echo "  health: ok=$health_status ready=$health_ready ($health_detail)"
    if [ -n "$peer_health_port" ]; then
        # The config pre-read, shown for drift only. The port actually requested is
        # the one the peer deploy log names, and it is reported inside
        # health_detail above (#5071 S0b r2 F2).
        echo "  health check port: $peer_health_port (config pre-read; the probe requests the port named in the peer deploy log)"
    fi
}

_apply_peer_deploy_health_policy() {
    # These variables are local to the verdict wait and shared by all the health
    # predicates it calls. Reset them even when the current probe returned no list.
    local readers="${1#readers:}" smoke="${2#smoke:}" ids_re='^[0-9]+([|][0-9]+)*$'
    DEPLOY_PREEXISTING_READER_CHANNEL_IDS=""
    DEPLOY_E2E_SMOKE_CHANNEL_IDS=""
    if [[ "$1" == readers:* && "$readers" =~ $ids_re ]]; then
        DEPLOY_PREEXISTING_READER_CHANNEL_IDS="$readers"
    fi
    if [[ "$2" == smoke:* && "$smoke" =~ $ids_re ]]; then
        DEPLOY_E2E_SMOKE_CHANNEL_IDS="$smoke"
    fi
}

_wait_for_peer_deploy_verdict() {
    local peer="$1"
    local peer_log_path="$2"
    local peer_manifest_path="$3"
    local peer_health_port="$4"
    local expected_repo_head="$5"
    local timeout_secs="$DEPLOY_PEER_VERDICT_TIMEOUT_SECS"
    local poll_interval_secs="$DEPLOY_PEER_VERDICT_POLL_INTERVAL_SECS"
    # shellcheck disable=SC2034 # Read by the shared health predicates.
    local DEPLOY_PREEXISTING_READER_CHANNEL_IDS="" DEPLOY_E2E_SMOKE_CHANNEL_IDS=""

    case "$timeout_secs" in
        ''|*[!0-9]*)
            echo "✗ [peer:$peer] invalid verdict timeout: $timeout_secs"
            return 1
            ;;
    esac
    case "$poll_interval_secs" in
        ''|*[!0-9]*|0)
            echo "✗ [peer:$peer] invalid verdict poll interval: $poll_interval_secs"
            return 1
            ;;
    esac

    local deadline=$((SECONDS + timeout_secs))
    local marker_status="unknown"
    local marker_detail="not probed"
    local observed_repo_head="unavailable"
    local repo_detail="not probed"
    local health_status="false"
    local health_detail="not probed"
    local health_body=""
    local health_ready="false"
    local probe_output peer_baseline peer_readers peer_smoke

    while :; do
        health_body="" peer_baseline="" peer_readers="" peer_smoke=""
        if probe_output="$(_probe_peer_deploy_state \
            "$peer" "$peer_log_path" "$peer_manifest_path" "$peer_health_port")"; then
            # Bash collapses consecutive IFS whitespace. Use a non-whitespace
            # delimiter here to retain empty slots before the baseline and lists.
            IFS=$'\x1f' read -r \
                marker_status marker_detail observed_repo_head repo_detail health_status health_detail \
                health_body peer_baseline peer_readers peer_smoke \
                <<<"${probe_output//$'\t'/$'\x1f'}"
            # shellcheck disable=SC2034 # Used by the schema-first failure classifier.
            PEER_VERDICT_MARKER="$marker_status"
        else
            marker_status="unknown"
            marker_detail="peer probe failed"
            observed_repo_head="unavailable"
            repo_detail="peer probe failed"
            health_status="false"
            health_detail="peer probe failed"
        fi

        _apply_peer_deploy_health_policy "$peer_readers" "$peer_smoke"
        # Use the release readiness predicate and flags, including standby
        # handling. Each health decision below uses this probe's policy and body.
        health_ready="false"
        if [ -n "$health_body" ] \
            && health_json_is_ready "$health_body" 1 1 1 1 >/dev/null 2>&1; then
            health_ready="true"
        elif [ -n "$health_body" ] && [ -n "$peer_baseline" ] && [ "$peer_baseline" != none ] \
            && _deploy_keep_new_on_preexisting_degraded "$health_body" "$peer_baseline" >/dev/null; then
            health_ready="true"
        fi

        if [ "$marker_status" = "success" ] \
            && [ "$observed_repo_head" = "$expected_repo_head" ] \
            && [ "$health_ready" = "true" ]; then
            echo "✓ [peer:$peer] deploy verified: terminal marker, repo head, health ready=true (ok=$health_status)"
            if [ "$health_status" != "true" ]; then
                echo "  [peer:$peer] NODE HEALTH: degraded ($(_health_json_reasons "$health_body")) — not caused by this deploy and not cleared by one"
            fi
            return 0
        fi

        if [ "$marker_status" = "failure" ]; then
            _report_peer_verdict_failure "$peer" "peer log ended in failure" \
                "$marker_status" "$marker_detail" "$expected_repo_head" \
                "$observed_repo_head" "$repo_detail" "$health_status" "$health_ready" "$health_detail" "$peer_health_port"
            return 1
        fi

        if [ "$marker_status" = "success" ] \
            && [ "$observed_repo_head" != "unavailable" ] \
            && [ "$observed_repo_head" != "$expected_repo_head" ]; then
            _report_peer_verdict_failure "$peer" "repo head does not match the deploy target" \
                "$marker_status" "$marker_detail" "$expected_repo_head" \
                "$observed_repo_head" "$repo_detail" "$health_status" "$health_ready" "$health_detail" "$peer_health_port"
            return 1
        fi

        if [ "$SECONDS" -ge "$deadline" ]; then
            # Only explain the health axis when it is what refused, and only a
            # degraded body has reasons to explain. A marker or head timeout
            # must not name reasons the health axis accepted.
            local blocking=""
            if [ "$health_ready" != "true" ] && [ -n "$health_body" ] \
                && [ "$(_health_json_status "$health_body")" = "degraded" ]; then
                blocking=$(_health_json_deploy_blocking_reasons "$health_body" \
                    "$(_health_json_deploy_nonblocking_ere_for_body "$health_body" 1 1)")
            fi
            _report_peer_verdict_failure "$peer" \
                "timed out after ${timeout_secs}s${blocking:+ (deploy-blocking: $blocking)}" \
                "$marker_status" "$marker_detail" "$expected_repo_head" \
                "$observed_repo_head" "$repo_detail" "$health_status" "$health_ready" "$health_detail" "$peer_health_port"
            return 1
        fi

        local remaining_secs=$((deadline - SECONDS))
        local sleep_secs="$poll_interval_secs"
        if [ "$sleep_secs" -gt "$remaining_secs" ]; then
            sleep_secs="$remaining_secs"
        fi
        sleep "$sleep_secs"
    done
}
