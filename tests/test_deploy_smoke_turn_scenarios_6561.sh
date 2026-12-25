#!/usr/bin/env bash
# The sourced smoke functions read the globals each case assigns.
# shellcheck disable=SC2034
# Post-deploy smoke wiring for the E-50/E-51 `!clear` + continuous-turn runs.
# The production functions run against a fake driver and fake dcserver log; the
# preflight is the only other stub. The judge and config resolver are real.
set -euo pipefail
unset AGENTDESK_CONFIG

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
SCRIPT_DIR="$REPO_ROOT/scripts"
TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-smoke-turns-test.XXXXXX")
cleanup_test_dir() { command python3 -c 'import shutil, sys; shutil.rmtree(sys.argv[1])' "$TMP_ROOT"; }
trap cleanup_test_dir EXIT

bash "$REPO_ROOT/tests/fixtures/copy_deploy_smoke.sh" "$TMP_ROOT" "${SMOKE_SH_OVERRIDE:-}"
. "$TMP_ROOT/e2e/post_deploy_smoke.sh"
_release_config_path() { printf '%s\n' "$ADK_REL/config/agentdesk.yaml"; }

DISPOSITION=$(sed -n '/^# >>> BEGIN smoke-disposition region/,/^# <<< END smoke-disposition region/p' "$TMP_ROOT/e2e/post_deploy_smoke.sh")

FIXTURES="$REPO_ROOT/tests/e2e/tui_relay/fixtures/turn_smoke"
FAKE_DRIVER="$TMP_ROOT/fake_driver.py"
cat > "$FAKE_DRIVER" <<'PY'
"""Writes the report run_tui_relay would write and appends server log lines."""
import argparse, json, os, shutil, signal, sys
from pathlib import Path

import yaml

parser = argparse.ArgumentParser()
for flag in ("--base-url", "--cell", "--channel-id", "--scenarios", "--filter", "--output",
             "--queue-runtime-root", "--phase-deadline-s", "--phase-deadline-per-turn-s", "--required-agent-mode",
             "--required-coverage-class", "--run-id", "--herdr-endpoint", "--herdr-status-bin"):
    parser.add_argument(flag)
parser.add_argument("--no-reset-before-each", action="store_true")
args = parser.parse_args()
if args.cell == "antigravity-acp":
    if args.herdr_endpoint:
        raise SystemExit("the ACP cell has no Herdr endpoint")
elif args.cell not in {"claude-herdr", "codex-herdr"} or args.herdr_endpoint != "local" or not args.herdr_status_bin:
    raise SystemExit("expected the configured Herdr cell and its local CLI")
sys.path.insert(0, str(Path(args.scenarios).resolve().parents[3] / "scripts/e2e"))
from tui_relay import clear_fresh_session
from tui_relay.wait_timeout import expand_markers
attempted = Path(os.environ["FAKE_ARGV_LOG"]).with_suffix(f".{args.filter}")
first = not attempted.exists()
attempted.touch()
with open(os.environ["FAKE_ARGV_LOG"], "a", encoding="utf-8") as handle:
    handle.write(" ".join(sys.argv[1:]) + "\n")
if first and os.environ.get("FAKE_OVERLAP") and args.filter in {"E-50", "E-51"}:
    rendezvous = attempted.parent
    signal.alarm(4)
    if args.filter == "E-50":
        (rendezvous / "claude-ready").write_text("ready")
        assert (rendezvous / "codex-ready").read_text() == "ready"
    else:
        assert (rendezvous / "claude-ready").read_text() == "ready"
        (rendezvous / "codex-ready").write_text("ready")
    signal.alarm(0)
    (rendezvous / f"overlap-{args.filter}").touch()
mode = os.environ.get(f"FAKE_MODE_{args.filter.replace('-', '_')}", "clean")
output = Path(args.output)
output.mkdir(parents=True, exist_ok=True)
run_id = args.run_id or output.name
scenario = next(
    data for path in sorted(Path(args.scenarios).glob("*.yaml"))
    if (data := yaml.safe_load(path.read_text(encoding="utf-8"))).get("id") == args.filter
)
counts = {expand_markers(m, run_id): 1 for m in scenario.get("report_marker_counts", [])}
status, reason = "pass", None
if mode == "withheld":
    counts = {m: (0 if m.endswith(":AFTER_CLEAR]") else 1) for m in counts}
    status, reason = "fail", "assertion: timeout waiting for Discord text"
row = {"cell": args.cell, "channel_id": args.channel_id, "run_id": run_id, "id": args.filter, "status": status, "reason": reason, "marker_counts": counts}
if args.filter == "E-35":
    row["durable_record_probe"] = {"status": "evaluated"}
if mode == "rotation":
    content = "세션을 초기화하지 못했어요: herdr clear refused: rotation_unsettled(59)"
    row.update(status="fail", reason="assertion: text !clear refused by the server: " + content,
               marker_counts={m: (0 if m.endswith(":AFTER_CLEAR]") else 1) for m in counts},
               clear_refusal={"stage": "clear_ack", "after_id": "100", "reply": {
                   "id": "101", "channel_id": args.channel_id, "author": {"bot": True}, "content": content}})
    status = "fail"
if mode in {"e1_gap", "e1_other"}:
    row.update(status="fail", reason="RuntimeError: turn/start HTTP 422: " + json.dumps({
        "status": "invalid_target", "error": "herdr turn refused: " + (
            "executor_not_wired" if mode == "e1_gap" else "other")}))
    status = "fail"
row["assertions"] = []
if args.filter in {"E-50", "E-51"} and status == "pass":
    idle = {"channel_id": args.channel_id, "provider": args.cell.split("-")[0], "status": "idle", "queue_files_clear": True}
    row["post_scenario_idle"] = idle
    def observation(pane, nonce):
        return {"surface": "GET /api/health/detail", "status_surface": "agentdesk herdr status",
                "http_status": 200, "validated": True, "current_input_holds": 0,
                "herdr": {"admission": "open", "configured_channels": [args.channel_id],
                          "channel_endpoints": {args.channel_id: args.herdr_endpoint},
                          "endpoints": {args.herdr_endpoint: {"local": True}}},
                "row": {"channel": args.channel_id, "provider": args.cell.split("-")[0], "state": "bound",
                        "nonce": nonce, "pane": "provider_running", "pane_id": pane,
                        "launch_evidence": "recorded", "input_hold": None}}
    first, followup, fresh = observation("warm", "first"), observation("warm", "first"), observation("new", "second")
    if mode == "warm_replaced":
        followup = observation("different", "first")
    row["herdr_observations"] = [first, fresh]
    row["herdr_turn_lineage"] = {"T1": first, "T2": followup, "AFTER_CLEAR": fresh}
    plan = clear_fresh_session.plan(scenario, cell=args.cell)
    row["assertions"] = [{"spec": spec, "passed": True} for spec in expand_markers(plan["assertions"], run_id)]
    row["assertions"].append({"spec": {"post_scenario_cell_idle": True}, "passed": True, "details": idle})
if status == "fail":
    row["failure_attribution"] = {"source": "exception" if args.filter == "E-1" else "assertion",
                                  "raw_reason": row["reason"].removeprefix("assertion: ")}
report = {"coverage_class_violations": [], "cell": args.cell, "channel_id": args.channel_id, "run_id": run_id, "scenarios": [row], "totals": {"pass": int(status == "pass")}}
(output / f"report.{args.cell}.json").write_text(json.dumps(report), encoding="utf-8")
log = Path(os.environ["FAKE_SERVER_LOG"])
fixture = Path(os.environ["FIXTURES"]) / "turns-clean.dcserver.log"
if mode == "rotated_once" and first:
    log.unlink()
    log.write_text(run_id + "\n", encoding="utf-8")
if mode == "same_prefix":
    old_log = log.rename(log.with_suffix(".previous"))
    log.write_bytes(old_log.read_bytes())
with log.open("a", encoding="utf-8") as handle:
    handle.write(fixture.read_text(encoding="utf-8"))
sys.exit(0 if status == "pass" else 1)
PY

failures=0
fail_test() { printf 'FAIL: %s\n' "$1" >&2; failures=$((failures + 1)); }

# One isolated smoke run; prints evidence, coverage and the function rc.
run_case() {
    local name="$1" relay_channel="$2" config="$3" preflight_rc="$4"
    shift 4
    local root="$TMP_ROOT/$name"
    mkdir -p "$root/release/config" "$root/release/logs" "$root/tmp"
    printf '%s\n' "$config" > "$root/release/config/agentdesk.yaml"
    [ "$name" = log_absent ] || printf 'boot line\n' > "$root/release/logs/dcserver.stdout.log"
    if [[ "$name" = parallel_* ]]; then
        mkfifo "$root/claude-ready" "$root/codex-ready"
    fi
    (
        for assignment in "$@"; do export "${assignment?}"; done
        export FAKE_ARGV_LOG="$root/argv" FAKE_SERVER_LOG="$root/release/logs/dcserver.stdout.log" FIXTURES
        ADK_REL="$root/release"; REPO="$REPO_ROOT"; ADK_DEFAULT_LOOPBACK=127.0.0.1; REL_PORT="${FAKE_REL_PORT:-1}"
        POST_DEPLOY_SMOKE_STAMP=fixture; POST_DEPLOY_SMOKE_EVIDENCE="$root/evidence"
        POST_DEPLOY_SMOKE_TMP_DIR="$root/tmp"; POST_DEPLOY_SMOKE_LOG_PATH="$ADK_REL/logs/dcserver.stdout.log"
        POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP=4096
        POST_DEPLOY_SMOKE_RELAY_CELL=claude-herdr; POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID="$relay_channel"
        POST_DEPLOY_SMOKE_CODEX_TURNS_CELL="codex-herdr"; POST_DEPLOY_SMOKE_AGY_TURNS_CELL="antigravity-acp"
        POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S=150
        POST_DEPLOY_SMOKE_FAILURES=()
        POST_DEPLOY_SMOKE_TURN_COVERAGE='not run'
        POST_DEPLOY_SMOKE_CREATE_ISSUE=off
        POST_DEPLOY_SMOKE_WEDGE_COVERAGE=clean; POST_DEPLOY_SMOKE_DURABLE_COVERAGE=evaluated
        POST_DEPLOY_SMOKE_WEDGE_CLEAN_COVERAGE=clean; POST_DEPLOY_SMOKE_DURABLE_CLEAN_COVERAGE=evaluated
        POST_DEPLOY_SMOKE_E35_DEADLINE_S=900; POST_DEPLOY_SMOKE_GATEWAY_READY_S=120; POST_DEPLOY_SMOKE_RELAY_PATH=''
        : > "$POST_DEPLOY_SMOKE_EVIDENCE"
        python3() {
            case "${1:-}" in
                scripts/e2e/post_deploy_turn_smoke.py|*/scripts/e2e/post_deploy_turn_smoke.py)
                    if [ "${2:-}" = cell-reset ]; then echo cell-reset >> "$root/calls"; return 0; fi
                    if [ "${2:-}" = reset-status ]; then return 0; fi
                    if [ "${2:-}" = gateway-ready ]; then
                        echo gateway-ready >> "$root/calls"
                        echo "gateway-ready fixture rc=${FAKE_GATEWAY_RC:-0}"; return "${FAKE_GATEWAY_RC:-0}"
                    fi
                    if [ "${2:-}" = quota ] && [ -z "${FAKE_REL_PORT:-}" ]; then return 1; fi
                    if [ "${2:-}" = preflight ]; then
                        [ "$preflight_rc" -eq 0 ] && { echo idle; return 0; }
                        echo "busy: mailbox fixture active_turn"; return 1
                    fi ;;
                scripts/e2e/run_tui_relay.py) shift; command python3 "$FAKE_DRIVER" "$@"; return ;;
            esac
            if [ "${1:-}" = - ] && [[ "${2:-}" == http* ]]; then return 1; fi
            command python3 "$@"
        }
        if [ "$name" = no_fingerprint ]; then
            _post_deploy_smoke_log_head_fingerprint() { return 1; }
        fi
        if [ "$name" = end_unreadable ]; then
            head() { [ ! -f "$root/argv.E-50" ] || return 1; command head "$@"; }
        elif [ "$name" = tail_failed ]; then
            tail() { [ "$1" != -c ] || return 1; command tail "$@"; }
        elif [ "$name" = rewrite_during_tail ]; then
            tail() {
                if [ "$1" = -c ] && [ ! -f "$root/tail-rewritten" ]; then
                    : > "$root/tail-rewritten"
                    printf 'rewrite inside pinned file\n' > "$FAKE_SERVER_LOG"
                    cat "$FIXTURES/turns-clean.dcserver.log" >> "$FAKE_SERVER_LOG"
                fi
                command tail "$@"
            }
        fi
        if [ "$name" = same_channel ]; then
            _post_deploy_smoke_parallel_turns() { return 1; }
        fi
        _notify_channel() { echo notify >> "$root/notices"; printf '%s\n' "$1" > "$root/alert"; }
        hostname() { echo fixture-node; }
        rc=0
        if [[ "$name" == e1_* || "$name" == full_* ]]; then
            POST_DEPLOY_SMOKE_READY=true
            POST_DEPLOY_SMOKE_HEALTH_BODY="$root/health"
            POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY="$root/detail"
            POST_DEPLOY_SMOKE_SESSIONS_BODY="$root/sessions"
            printf '{"mailboxes": []}' > "$POST_DEPLOY_SMOKE_HEALTH_DETAIL_BODY"
            printf '%s' "${FAKE_SESSIONS:-[]}" > "$POST_DEPLOY_SMOKE_SESSIONS_BODY"
            printf '{}' > "$POST_DEPLOY_SMOKE_HEALTH_BODY"
            _post_deploy_smoke_resolve_cluster_standby() { echo false; }
            _post_deploy_smoke_check_relay_round_trip || rc=$?
        else
            _post_deploy_smoke_check_turn_scenarios || rc=$?
        fi
        if [[ "$name" == full_* ]]; then
            _post_deploy_smoke_check_durable_record || rc=$?
            _post_deploy_smoke_check_turn_scenarios || rc=$?
            _run_post_deploy_functional_smoke() { return "$rc"; }
            eval "$DISPOSITION"
        elif [[ "$name" == e1_turns_* ]]; then
            _post_deploy_smoke_check_turn_scenarios || rc=$?
        fi
        if [ "${#POST_DEPLOY_SMOKE_FAILURES[@]}" -gt 0 ]; then
            _report_post_deploy_smoke_failure > /dev/null
        fi
        printf 'RC=%s\nCOVERAGE=%s\n' "$rc" "$POST_DEPLOY_SMOKE_TURN_COVERAGE"
    ) > "$root/out" 2>&1 || true
    printf '%s' "$root"
}

two_cells='agents:
  - id: adk-claude-tui-e2e
    channels: {claude: {id: "1000000000000047611"}}
  - id: adk-codex-tui-e2e
    channels: {codex: {id: "1000000000000084751"}}
session_hosts:
  herdr:
    channels: {1000000000000047611: local, 1000000000000084751: local}'
claude_only='agents:
  - id: adk-claude-tui-e2e
    channels: {claude: {id: "1000000000000047611"}}
session_hosts:
  herdr:
    channels: {1000000000000047611: local}'
agy_cells="${two_cells/session_hosts:/  - id: adk-agy-e2e
    channels: {antigravity: {id: \"1000000000000099001\"\}\}
session_hosts:}"
export FIXTURES

# 1. Healthy deploy: both scenarios run, each reports a pass line.
root=$(run_case clean 1000000000000047611 "$two_cells" 0)
grep -q '^RC=0$' "$root/out" || fail_test "clean: rc $(cat "$root/out")"
grep -q '^COVERAGE=E-50=pass E-51=pass E-65=skipped$' "$root/out" || fail_test "clean: coverage $(cat "$root/out")"
grep -q '^relay E-50 cell=claude-herdr result=pass path=herdr deliveries T1=1 T2=1 AFTER_CLEAR=1 herdr=detail+CLI steps: unrecorded$' "$root/evidence" \
    || fail_test "clean: E-50 pass line missing"
grep -q '^relay E-51 cell=codex-herdr result=pass ' "$root/evidence" || fail_test "clean: E-51 pass line missing"
grep -q -- '--cell claude-herdr --channel-id 1000000000000047611 .*--filter E-50 --run-id fixture-E-50-claude-herdr --no-reset-before-each --phase-deadline-per-turn-s 60 ' "$root/argv" \
    || fail_test "clean: E-50 driver args $(cat "$root/argv")"
grep -q -- '--cell codex-herdr --channel-id 1000000000000084751 .*--filter E-51 --run-id fixture-E-51-codex-herdr --no-reset-before-each --phase-deadline-s 150 ' "$root/argv" \
    || fail_test "clean: E-51 driver args"
! grep -q '^FAIL:' "$root/evidence" || fail_test "clean: unexpected FAIL"

for name in parallel_pass parallel_fail; do
    if [ "$name" = parallel_pass ]; then
        root=$(run_case "$name" 1000000000000047611 "$two_cells" 0 FAKE_OVERLAP=1)
        grep -qx 'RC=0' "$root/out" || fail_test "$name: rc"
        grep -qx 'COVERAGE=E-50=pass E-51=pass E-65=skipped' "$root/out" || fail_test "$name: coverage"
    else
        root=$(run_case "$name" 1000000000000047611 "$two_cells" 0 FAKE_OVERLAP=1 FAKE_MODE_E_50=withheld FAKE_MODE_E_51=withheld)
        grep -qx 'RC=1' "$root/out" || fail_test "$name: rc"
        grep -qx 'COVERAGE=E-50=FAIL E-51=FAIL E-65=skipped' "$root/out" || fail_test "$name: coverage"
        for scenario in E-50 E-51; do
            grep -q "relay $scenario cell=.* result=FAIL" "$root/alert" || fail_test "$name: $scenario missing from failure summary"
        done
    fi
    [ -e "$root/overlap-E-50" ] && [ -e "$root/overlap-E-51" ] || fail_test "$name: drivers did not overlap"
    awk '/^(FAIL: )?relay E-51/{codex=1} /^(FAIL: )?relay E-50/ && codex{exit 1}' "$root/evidence" || fail_test "$name: evidence ordering"
done

root=$(run_case agy_pass 1000000000000047611 "$agy_cells" 0)
grep -qx 'RC=0' "$root/out" || fail_test "agy_pass: rc $(cat "$root/out")"
grep -qx 'COVERAGE=E-50=pass E-51=pass E-65=pass' "$root/out" || fail_test "agy_pass: coverage $(cat "$root/out")"
grep -q '^relay E-65 cell=antigravity-acp result=pass path=acp deliveries T1=1 T2=1 AFTER_CLEAR=1 ' "$root/evidence" \
    || fail_test "agy_pass: pass line $(cat "$root/evidence")"
grep -q -- '--cell antigravity-acp --channel-id 1000000000000099001 .*--filter E-65 --run-id fixture-E-65-antigravity-acp --no-reset-before-each --phase-deadline-per-turn-s 60' "$root/argv" \
    || fail_test "agy_pass: driver args"

root=$(run_case agy_fail 1000000000000047611 "$agy_cells" 0 FAKE_MODE_E_65=withheld)
grep -qx 'RC=1' "$root/out" || fail_test "agy_fail: rc"
grep -qx 'COVERAGE=E-50=pass E-51=pass E-65=FAIL' "$root/out" || fail_test "agy_fail: coverage $(cat "$root/out")"
grep -q '^FAIL: relay E-65 cell=antigravity-acp result=FAIL .*AFTER_CLEAR=0' "$root/evidence" || fail_test "agy_fail: evidence"
grep -q 'turn scenarios: E-50=pass E-51=pass E-65=FAIL' "$root/alert" || fail_test "agy_fail: alert"

agy_only_codex_absent="${claude_only/session_hosts:/  - id: adk-agy-e2e
    channels: {antigravity: {id: \"1000000000000099001\"\}\}
session_hosts:}"
root=$(run_case agy_without_codex 1000000000000047611 "$agy_only_codex_absent" 0)
grep -qx 'RC=0' "$root/out" || fail_test "agy_without_codex: rc $(cat "$root/out")"
grep -qx 'COVERAGE=E-50=pass E-51=skipped E-65=pass' "$root/out" || fail_test "agy_without_codex: coverage $(cat "$root/out")"

root=$(run_case same_channel 1000000000000047611 "${two_cells/id: \"1000000000000084751\"/id: \"1000000000000047611\"}" 0)
grep -qx 'RC=0' "$root/out" || fail_test "same_channel: shared channel was run in parallel"
grep -qx 'COVERAGE=E-50=pass E-51=pass E-65=skipped' "$root/out" || fail_test "same_channel: coverage"

root=$(run_case warm_replaced 1000000000000047611 "$two_cells" 0 FAKE_MODE_E_51=warm_replaced)
grep -q '^RC=1$' "$root/out" || fail_test "warm_replaced: rc"
grep -q '^COVERAGE=E-50=pass E-51=FAIL E-65=skipped$' "$root/out" || fail_test "warm_replaced: coverage $(cat "$root/out")"
grep -q '^FAIL: relay E-51 cell=codex-herdr result=FAIL path=herdr deliveries T1=1 T2=1 AFTER_CLEAR=1 herdr=detail+CLI; .*warm follow-up replaced the Herdr pane' "$root/evidence" \
    || fail_test "warm_replaced: FAIL line missing $(cat "$root/evidence")"
grep -q 'relay E-51 cell=codex-herdr result=FAIL' "$root/alert" || fail_test "warm_replaced: alert lacks the scenario line"
grep -q 'turn scenarios: E-50=pass E-51=FAIL E-65=skipped' "$root/alert" || fail_test "warm_replaced: alert lacks turn coverage"
grep -q 'Turn scenarios: `E-50=pass E-51=FAIL E-65=skipped`' "$root/release/logs/post-deploy-smoke-issue-draft-fixture.md" \
    || fail_test "warm_replaced: issue draft lacks turn coverage"

# 3. Claude body withheld after !clear.
root=$(run_case withheld 1000000000000047611 "$two_cells" 0 FAKE_MODE_E_50=withheld)
grep -q '^COVERAGE=E-50=FAIL E-51=pass E-65=skipped$' "$root/out" || fail_test "withheld: coverage"
grep -q '^FAIL: relay E-50 cell=claude-herdr result=FAIL path=herdr deliveries T1=1 T2=1 AFTER_CLEAR=0 .*AFTER_CLEAR body withheld after !clear (0 deliveries)' "$root/evidence" \
    || fail_test "withheld: FAIL line missing"

for mode in rotated_once log_absent no_fingerprint end_unreadable tail_failed same_prefix rewrite_during_tail; do
    root=$(run_case "$mode" 1000000000000047611 "$two_cells" 0 "FAKE_MODE_E_50=$mode")
    grep -qx 'RC=0' "$root/out" || fail_test "$mode: log continuity cannot substitute for the Herdr witness"
    for scenario in E-50 E-51; do
        [ "$(grep -c -- "--filter $scenario " "$root/argv")" -eq 1 ] || fail_test "$mode: duplicate real $scenario turn"
    done
    ! grep -q '^FAIL:' "$root/evidence" || fail_test "$mode: false alarm"
done

# 5. No Codex cell configured: E-51 is a skip note, not a failure.
root=$(run_case codex_absent 1000000000000047611 "$claude_only" 0)
grep -q '^RC=0$' "$root/out" || fail_test "codex_absent: rc"
grep -q '^COVERAGE=E-50=pass E-51=skipped E-65=skipped$' "$root/out" || fail_test "codex_absent: coverage"
grep -q '^relay E-51=skipped: no codex-herdr E2E cell configured$' "$root/evidence" || fail_test "codex_absent: note"

# 6. E-1 resolved no channel (standby/unconfigured) or the cell is busy: nothing is sent.
root=$(run_case standby "" "$two_cells" 0)
grep -q '^COVERAGE=E-50=skipped E-51=skipped E-65=skipped$' "$root/out" || fail_test "standby: coverage"
[ ! -s "$root/argv" ] || fail_test "standby: driver ran"
root=$(run_case busy 1000000000000047611 "$two_cells" 1)
grep -q '^COVERAGE=E-50=skipped E-51=skipped E-65=skipped$' "$root/out" || fail_test "busy: coverage $(cat "$root/out")"
[ ! -s "$root/argv" ] || fail_test "busy: driver ran"

QUOTA_ROOT="$TMP_ROOT/quota-server"
mkdir -p "$QUOTA_ROOT"
mkfifo "$QUOTA_ROOT/port"
python3 - "$QUOTA_ROOT" <<'PY' &
import http.server, json, pathlib, sys, time
root = pathlib.Path(sys.argv[1])

class Quota(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.headers.get("Origin") != f"http://127.0.0.1:{self.server.server_port}":
            return self.send_error(401)
        if self.path != "/api/rate-limits?channel_id=1000000000000084751":
            return self.send_error(404)
        payload = {"channel_profiles": {"codex": ["default"]}, "providers": [
            {"provider": "codex", "profile_id": "default", "stale": (root / "stale").exists(),
             "buckets": [{"name": "7d", "remaining": 0, "reset": int(time.time()) + 3600}]}]}
        self.send_response(200)
        self.end_headers()
        self.wfile.write(json.dumps(payload).encode())
        if payload["providers"][0]["stale"]:
            (root / "served-stale").touch()

server = http.server.HTTPServer(("127.0.0.1", 0), Quota)
(root / "port").write_text(f"{server.server_port}\n")
server.serve_forever()
PY
QUOTA_SERVER_PID=$!
trap 'kill "$QUOTA_SERVER_PID" 2>/dev/null; cleanup_test_dir' EXIT
read -r quota_port < "$QUOTA_ROOT/port"
root=$(run_case quota_exhausted 1000000000000047611 "$two_cells" 0 "FAKE_REL_PORT=$quota_port" FAKE_MODE_E_51=withheld)
grep -q '^RC=0$' "$root/out" || fail_test "quota_exhausted: rc $(cat "$root/out")"
quota_note=$(grep -E '^relay E-51=skipped: provider quota exhausted \(codex 7d reset=[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2} KST\)$' "$root/evidence") \
    || fail_test "quota_exhausted: note $(cat "$root/evidence")"
grep -Fxq "$quota_note" "$root/out" || fail_test "quota_exhausted: skip reason missing from output"
grep -Fxq "COVERAGE=E-50=pass E-51=skipped E-65=skipped E-51: ${quota_note#relay E-51=skipped: }" "$root/out" \
    || fail_test "quota_exhausted: coverage $(cat "$root/out")"
! grep -q -- '--filter E-51 ' "$root/argv" || fail_test "quota_exhausted: E-51 driver ran"
! grep -q '^FAIL:' "$root/evidence" || fail_test "quota_exhausted: FAIL recorded"
[ ! -f "$root/alert" ] || fail_test "quota_exhausted: false alarm"

touch "$QUOTA_ROOT/stale"
root=$(run_case quota_stale 1000000000000047611 "$two_cells" 0 "FAKE_REL_PORT=$quota_port")
[ -f "$QUOTA_ROOT/served-stale" ] || fail_test "quota_stale: response not served"
grep -q '^COVERAGE=E-50=pass E-51=pass E-65=skipped$' "$root/out" || fail_test "quota_stale: coverage $(cat "$root/out")"
grep -q -- '--filter E-51 ' "$root/argv" || fail_test "quota_stale: E-51 did not run"

herdr_cells="$two_cells"
# A visible !clear refusal on a Herdr channel is what the user saw: FAIL, quoting the reply.
root=$(run_case rotation 1000000000000047611 "$herdr_cells" 0 FAKE_MODE_E_50=rotation)
grep -q '^RC=1$' "$root/out" || fail_test "rotation: rc"
grep -q '^COVERAGE=E-50=FAIL E-51=pass E-65=skipped$' "$root/out" || fail_test "rotation: coverage"
grep -q '^FAIL: relay E-50 cell=claude-herdr result=FAIL path=herdr .*세션을 초기화하지 못했어요: herdr clear refused: rotation_unsettled(59)' "$root/evidence" \
    || fail_test "rotation: refusal not reported as FAIL $(cat "$root/evidence")"
grep -q 'relay E-50 cell=claude-herdr result=FAIL' "$root/alert" || fail_test "rotation: no alert"
# Every body delivered on a Herdr channel is a plain pass.
root=$(run_case herdr_pass 1000000000000047611 "$herdr_cells" 0)
grep -q '^COVERAGE=E-50=pass E-51=pass E-65=skipped$' "$root/out" || fail_test "herdr_pass: coverage $(cat "$root/out")"
grep -q '^relay E-50 cell=claude-herdr result=pass path=herdr deliveries T1=1 T2=1 AFTER_CLEAR=1 ' "$root/evidence" \
    || fail_test "herdr_pass: pass line"
root=$(run_case e1_herdr 1000000000000047611 "$herdr_cells" 0)
grep -q '^RC=0$' "$root/out" || fail_test "e1_herdr: rc $(cat "$root/out")"
grep -q '^relay cell=claude-herdr channel=1000000000000047611 path=herdr$' "$root/evidence" || fail_test "e1_herdr: path line"
grep -q '^relay E-1 round-trip=pass$' "$root/evidence" || fail_test "e1_herdr: relay did not pass"
grep -q -- '--herdr-endpoint local .*--filter E-1 ' "$root/argv" || fail_test "e1_herdr: no guarded Herdr call"
root=$(run_case e1_herdr_422 1000000000000047611 "$two_cells" 0 FAKE_MODE_E_1=e1_gap)
grep -q '^RC=1$' "$root/out" || fail_test "e1_herdr_422: rc"
grep -q '^FAIL: relay E-1 round-trip failed' "$root/evidence" || fail_test "e1_herdr_422: FAIL"
! grep -q 'KNOWN_GAP' "$root/evidence" || fail_test "e1_herdr_422: classified as a known gap"

root=$(run_case e1_wrong_host "" "${two_cells/1000000000000047611: local/900000000000084764: local}" 0)
grep -q '^RC=1$' "$root/out" || fail_test "wrong host: rc"
grep -q '^FAIL: relay E-1: could not read the session host' "$root/evidence" || fail_test "wrong host: no failure"
[ ! -s "$root/argv" ] || fail_test "wrong host: driver ran"

root=$(run_case full_herdr "" "$herdr_cells" 0)
grep -q '^RC=0$' "$root/out" || fail_test "full_herdr: rc $(cat "$root/out")"
grep -q '^relay E-1 round-trip=pass$' "$root/evidence" || fail_test "full_herdr: E-1"
grep -q '^durable_record_probe=not applicable: claude-herdr channel is Herdr-configured' "$root/evidence" || fail_test "full_herdr: E-35 note"
! grep -q -- '--filter E-35 ' "$root/argv" || fail_test "full_herdr: legacy E-35 probe was run"
grep -q '^relay E-50 cell=claude-herdr result=pass path=herdr ' "$root/evidence" || fail_test "full_herdr: E-50"
grep -q '^△ Post-deploy functional smoke completed with coverage gap (relay wedge coverage: clean; durable record coverage: not applicable: ' "$root/out" \
    || fail_test "full_herdr: summary $(cat "$root/out")"
! grep -q 'KNOWN_GAP\|UNEXPECTED_PASS\|^FAIL:' "$root/evidence" || fail_test "full_herdr: classified or failed"
[ ! -f "$root/alert" ] || fail_test "full_herdr: false alarm"
# A gateway that never becomes ready is one FAIL, and no Discord message or reset is sent.
root=$(run_case full_gateway "" "$herdr_cells" 0 FAKE_GATEWAY_RC=1)
grep -q '^RC=1$' "$root/out" || fail_test "full_gateway: rc"
[ "$(grep -c '^FAIL:' "$root/evidence")" -eq 1 ] || fail_test "full_gateway: FAIL lines $(cat "$root/evidence")"
grep -q '^FAIL: relay gateway not ready within 120s; E-1/E-35/E-50/E-51/E-65 not run' "$root/evidence" || fail_test "full_gateway: FAIL"
[ "$(cat "$root/calls")" = gateway-ready ] || fail_test "full_gateway: calls after the wait $(cat "$root/calls")"
[ ! -s "$root/argv" ] || fail_test "full_gateway: driver ran"
grep -q 'relay gateway not ready' "$root/alert" || fail_test "full_gateway: no alert"

if [ "$failures" -ne 0 ]; then
    printf 'test_deploy_smoke_turn_scenarios_6561: %s assertion(s) failed\n' "$failures" >&2
    exit 1
fi
printf 'test_deploy_smoke_turn_scenarios_6561: all assertions passed\n'
