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
trap 'rm -rf "$TMP_ROOT"' EXIT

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
             "--required-coverage-class", "--run-id"):
    parser.add_argument(flag)
parser.add_argument("--no-reset-before-each", action="store_true")
args = parser.parse_args()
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
if mode.startswith("rotate_then_"):
    mode = "rotated_once" if first else mode.removeprefix("rotate_then_")
output = Path(args.output)
output.mkdir(parents=True, exist_ok=True)
run_id = args.run_id or output.name
scenario = next(
    data for path in sorted(Path(args.scenarios).glob("*.yaml"))
    if (data := yaml.safe_load(path.read_text(encoding="utf-8"))).get("id") == args.filter
)
counts = {expand_markers(m, run_id): 1 for m in scenario.get("report_marker_counts", [])}
status, reason = "pass", None
if mode in {"withheld", "rotated_withheld"}:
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
if mode == "rotated_dirty":
    row["dirty_active_residue"] = True
row["assertions"] = []
if args.filter in {"E-50", "E-51"} and status == "pass":
    idle = {"channel_id": args.channel_id, "provider": args.cell.split("-")[0], "status": "idle", "queue_files_clear": True}
    row["post_scenario_idle"] = idle
    plan = clear_fresh_session.plan(scenario, cell=args.cell)
    row["assertions"] = [{"spec": spec, "passed": True} for spec in expand_markers(plan["assertions"], run_id)]
    row["assertions"].append({"spec": {"post_scenario_cell_idle": True}, "passed": True, "details": idle})
if mode == "rotated_unbound":
    row["run_id"] = run_id + "-stale"
if mode in {"rotated_no_cleanup", "no_cleanup"}:
    row.pop("post_scenario_idle")
if mode == "rotated_missing_assertion":
    row["assertions"].pop(0)
if mode == "rotated_bad_assertion":
    row["assertions"].append({"passed": False})
if status == "fail":
    row["failure_attribution"] = {"source": "exception" if args.filter == "E-1" else "assertion",
                                  "raw_reason": row["reason"].removeprefix("assertion: ")}
report = {"coverage_class_violations": [], "cell": args.cell, "channel_id": args.channel_id, "run_id": run_id, "scenarios": [row], "totals": {"pass": int(status == "pass")}}
(output / f"report.{args.cell}.json").write_text(json.dumps(report), encoding="utf-8")
log = Path(os.environ["FAKE_SERVER_LOG"])
fixture = Path(os.environ["FIXTURES"]) / (
    "codex-warm-followup-kill.dcserver.log" if mode == "warm_kill" else "turns-clean.dcserver.log"
)
if first and os.environ.get("FAKE_SHARED_ROTATION") and args.filter == "E-51":
    signal.alarm(4)
    assert (attempted.parent / "rotated-ready").read_text() == "rotated"
    signal.alarm(0)
if mode in {"rotated", "rewritten", "rotated_withheld", "rotated_dirty", "rotated_unbound", "rotated_no_cleanup", "rotated_bad_assertion", "rotated_missing_assertion"} or (mode == "rotated_once" and first):
    if mode != "rewritten":
        log.unlink()
    log.write_text(run_id + "\n", encoding="utf-8")
if mode == "same_prefix":
    old_log = log.rename(log.with_suffix(".previous"))
    log.write_bytes(old_log.read_bytes())
if mode != "empty":
    text = fixture.read_text(encoding="utf-8")
    if args.filter in {"E-50", "E-51"} and not os.environ.get("FAKE_SERIAL_ROTATION"):
        provider = args.cell.split("-")[0]
        text = "".join(line for line in text.splitlines(keepends=True)
                       if f"AgentDesk-{provider}-" in line or f"provider={provider}" in line or f"provider {provider}" in line)
    with log.open("a", encoding="utf-8") as handle:
        handle.write(text)
if first and os.environ.get("FAKE_SHARED_ROTATION") and args.filter == "E-50":
    signal.alarm(4)
    (attempted.parent / "rotated-ready").write_text("rotated")
    signal.alarm(0)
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
        [ "$name" != parallel_rotate ] || mkfifo "$root/rotated-ready"
    fi
    (
        for assignment in "$@"; do export "${assignment?}"; done
        export FAKE_ARGV_LOG="$root/argv" FAKE_SERVER_LOG="$root/release/logs/dcserver.stdout.log" FIXTURES
        ADK_REL="$root/release"; REPO="$REPO_ROOT"; ADK_DEFAULT_LOOPBACK=127.0.0.1; REL_PORT="${FAKE_REL_PORT:-1}"
        POST_DEPLOY_SMOKE_STAMP=fixture; POST_DEPLOY_SMOKE_EVIDENCE="$root/evidence"
        POST_DEPLOY_SMOKE_TMP_DIR="$root/tmp"; POST_DEPLOY_SMOKE_LOG_PATH="$ADK_REL/logs/dcserver.stdout.log"
        POST_DEPLOY_SMOKE_LOG_FINGERPRINT_CAP=4096
        POST_DEPLOY_SMOKE_RELAY_CELL=claude-tui; POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID="$relay_channel"
        POST_DEPLOY_SMOKE_CODEX_TURNS_CELL="codex-tui"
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
                    if [[ "$*" == *"--cell claude-tui"* && -f "$root/argv.E-50" && "${2:-}" = "${DENY_RETRY_GATE:-}" ]]; then
                        if [ "$2" = quota ]; then echo "exhausted"; return 0; fi
                        echo "writer not ready"; return 1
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
        if [ "${FAKE_SERIAL_ROTATION:-0}" = 1 ]; then
            _post_deploy_smoke_parallel_turns() {
                local failed=0
                _post_deploy_smoke_run_turn_scenario E-50 "$POST_DEPLOY_SMOKE_RELAY_CELL" "$POST_DEPLOY_SMOKE_RELAY_CHANNEL_ID" --phase-deadline-per-turn-s 60 --require-writer-ready || failed=1
                _post_deploy_smoke_run_turn_scenario E-51 "$POST_DEPLOY_SMOKE_CODEX_TURNS_CELL" "$1" --phase-deadline-s "$POST_DEPLOY_SMOKE_CODEX_TURNS_DEADLINE_S" || failed=1
                return "$failed"
            }
        elif [ "$name" = same_channel ]; then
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

# claude-tui runs on its own tmux agent; adk-claude-tui-e2e is the claude-herdr worker.
two_cells='agents:
  - id: adk-claude-tui-e2e
    channels: {claude: {id: "900000000000084764"}}
  - id: adk-claude-tui-2-e2e
    channels: {claude: {id: "1000000000000047611"}}
  - id: adk-codex-tui-e2e
    channels: {codex: {id: "1000000000000084751"}}'
claude_only='agents:
  - id: adk-claude-tui-2-e2e
    channels: {claude: {id: "1000000000000047611"}}'
export FIXTURES

# 1. Healthy deploy: both scenarios run, each reports a pass line.
root=$(run_case clean 1000000000000047611 "$two_cells" 0)
grep -q '^RC=0$' "$root/out" || fail_test "clean: rc $(cat "$root/out")"
grep -q '^COVERAGE=E-50=pass E-51=pass$' "$root/out" || fail_test "clean: coverage $(cat "$root/out")"
grep -q '^relay E-50 cell=claude-tui result=pass path=tui deliveries T1=1 T2=1 AFTER_CLEAR=1 composer_not_detected=0 warm_followup_kill=0 cold_resume=0 steps: unrecorded$' "$root/evidence" \
    || fail_test "clean: E-50 pass line missing"
grep -q '^relay E-51 cell=codex-tui result=pass ' "$root/evidence" || fail_test "clean: E-51 pass line missing"
grep -q -- '--cell claude-tui --channel-id 1000000000000047611 .*--filter E-50 --run-id fixture-E-50-claude-tui --no-reset-before-each --phase-deadline-per-turn-s 60 ' "$root/argv" \
    || fail_test "clean: E-50 driver args $(cat "$root/argv")"
grep -q -- '--cell codex-tui --channel-id 1000000000000084751 .*--filter E-51 --run-id fixture-E-51-codex-tui --no-reset-before-each --phase-deadline-s 150 ' "$root/argv" \
    || fail_test "clean: E-51 driver args"
! grep -q '^FAIL:' "$root/evidence" || fail_test "clean: unexpected FAIL"

for name in parallel_pass parallel_fail; do
    if [ "$name" = parallel_pass ]; then
        root=$(run_case "$name" 1000000000000047611 "$two_cells" 0 FAKE_OVERLAP=1)
        grep -qx 'RC=0' "$root/out" || fail_test "$name: rc"
        grep -qx 'COVERAGE=E-50=pass E-51=pass' "$root/out" || fail_test "$name: coverage"
    else
        root=$(run_case "$name" 1000000000000047611 "$two_cells" 0 FAKE_OVERLAP=1 FAKE_MODE_E_50=withheld FAKE_MODE_E_51=withheld)
        grep -qx 'RC=1' "$root/out" || fail_test "$name: rc"
        grep -qx 'COVERAGE=E-50=FAIL E-51=FAIL' "$root/out" || fail_test "$name: coverage"
        for scenario in E-50 E-51; do
            grep -q "relay $scenario cell=.* result=FAIL" "$root/alert" || fail_test "$name: $scenario missing from failure summary"
        done
    fi
    [ -e "$root/overlap-E-50" ] && [ -e "$root/overlap-E-51" ] || fail_test "$name: drivers did not overlap"
    awk '/^(FAIL: )?relay E-51/{codex=1} /^(FAIL: )?relay E-50/ && codex{exit 1}' "$root/evidence" || fail_test "$name: evidence ordering"
done

root=$(run_case parallel_rotate 1000000000000047611 "$two_cells" 0 FAKE_OVERLAP=1 FAKE_SHARED_ROTATION=1 FAKE_MODE_E_50=rotated_once)
grep -qx 'RC=0' "$root/out" || fail_test "parallel_rotate: rc $(cat "$root/out")"
grep -qx 'COVERAGE=E-50=pass E-51=pass' "$root/out" || fail_test "parallel_rotate: coverage"
for scenario in E-50 E-51; do
    [ -e "$root/overlap-$scenario" ] || fail_test "parallel_rotate: $scenario overlap"
    [ "$(grep -c -- "--filter $scenario " "$root/argv")" -eq 2 ] || fail_test "parallel_rotate: $scenario attempts"
    grep -q "^relay $scenario .*result=RETRY " "$root/evidence" || fail_test "parallel_rotate: $scenario retry proof"
done

root=$(run_case same_channel 1000000000000047611 "${two_cells/1000000000000084751/1000000000000047611}" 0)
grep -qx 'RC=0' "$root/out" || fail_test "same_channel: shared channel was run in parallel"
grep -qx 'COVERAGE=E-50=pass E-51=pass' "$root/out" || fail_test "same_channel: coverage"

# 2. Codex warm follow-up kill: bodies arrived, the run log decides FAIL.
root=$(run_case warm_kill 1000000000000047611 "$two_cells" 0 FAKE_MODE_E_51=warm_kill)
grep -q '^RC=1$' "$root/out" || fail_test "warm_kill: rc"
grep -q '^COVERAGE=E-50=pass E-51=FAIL$' "$root/out" || fail_test "warm_kill: coverage $(cat "$root/out")"
grep -q '^FAIL: relay E-51 cell=codex-tui result=FAIL path=tui deliveries T1=1 T2=1 AFTER_CLEAR=1 composer_not_detected=2 warm_followup_kill=2 cold_resume=2;' "$root/evidence" \
    || fail_test "warm_kill: FAIL line missing $(cat "$root/evidence")"
grep -q 'relay E-51 cell=codex-tui result=FAIL' "$root/alert" || fail_test "warm_kill: alert lacks the scenario line"
grep -q 'turn scenarios: E-50=pass E-51=FAIL' "$root/alert" || fail_test "warm_kill: alert lacks turn coverage"
grep -q 'Turn scenarios: `E-50=pass E-51=FAIL`' "$root/release/logs/post-deploy-smoke-issue-draft-fixture.md" \
    || fail_test "warm_kill: issue draft lacks turn coverage"

# 3. Claude body withheld after !clear.
root=$(run_case withheld 1000000000000047611 "$two_cells" 0 FAKE_MODE_E_50=withheld)
grep -q '^COVERAGE=E-50=FAIL E-51=pass$' "$root/out" || fail_test "withheld: coverage"
grep -q '^FAIL: relay E-50 cell=claude-tui result=FAIL path=tui deliveries T1=1 T2=1 AFTER_CLEAR=0 .*AFTER_CLEAR body withheld after !clear (0 deliveries)' "$root/evidence" \
    || fail_test "withheld: FAIL line missing"

test_rotation_retry() {
    local mode root scenario runs expected_rc result alerts gate
    for mode in rotated_once rotated rewritten log_absent no_fingerprint end_unreadable tail_failed same_prefix rewrite_during_tail \
        rotated_withheld rotated_dirty rotated_unbound rotated_no_cleanup rotated_bad_assertion rotated_missing_assertion bad_config \
        retry_quota retry_busy retry_binding rotate_then_empty rotate_then_no_cleanup rotate_then_withheld; do
        result=FAIL; expected_rc=1; alerts=1; runs=1; gate=""
        case "$mode" in
            rotated_once|rewrite_during_tail) result=pass; expected_rc=0; alerts=0; runs=2 ;;
            rotated|rewritten|rotate_then_*) runs=2 ;;
            retry_quota) gate=quota ;;
            retry_busy) gate=preflight ;;
            retry_binding) gate=cell-path ;;
        esac
        local first_mode="$mode" second_mode=clean config="$two_cells"
        if [ "$mode" = bad_config ]; then
            config="${two_cells/1000000000000047611/1000000000000047612}"
            first_mode=rotated_once
        fi
        [ -z "$gate" ] || first_mode=rotated_once
        if [ "$mode" = rotated_once ]; then
            second_mode=rotated_once
            config="$two_cells
session_hosts: {herdr: {channels: {1000000000000047611: local}}}"
        fi
        root=$(run_case "$mode" 1000000000000047611 "$config" 0 FAKE_SERIAL_ROTATION=1 "FAKE_MODE_E_50=$first_mode" "FAKE_MODE_E_51=$second_mode" "DENY_RETRY_GATE=$gate")
        grep -qx "RC=$expected_rc" "$root/out" || fail_test "$mode: rc"
        local codex=pass
        case "$mode" in no_fingerprint|end_unreadable|tail_failed) codex=FAIL ;; esac
        grep -qx "COVERAGE=E-50=$result E-51=$codex" "$root/out" || fail_test "$mode: coverage"
        [ "$(grep -c -- '--filter E-50 ' "$root/argv")" -eq "$runs" ] || fail_test "$mode: E-50 attempts"
        local notices=0
        [ ! -e "$root/notices" ] || notices=$(wc -l < "$root/notices")
        [ "$notices" -eq "$alerts" ] || fail_test "$mode: failure notifications"
        if [ -n "$gate" ]; then grep -q "^FAIL: .*retry" "$root/evidence" || fail_test "$mode: retry denial"; fi
        if [ "$mode" = rotated_once ]; then
            [ "$(grep -c -- '--filter E-51 ' "$root/argv")" -eq 2 ] || fail_test "$mode: E-51 attempts"
            ! grep -q '^FAIL:' "$root/evidence" || fail_test "$mode: premature failure"
            grep -q '^relay E-50 .*result=RETRY path=herdr .*log fingerprint changed' "$root/evidence" || fail_test "$mode: missing first evidence"
            cmp -s "$root/tmp/dcserver-E-50-retry.log" "$FIXTURES/turns-clean.dcserver.log" || fail_test "$mode: mixed log generations"
            for scenario in E-50 E-51; do
                [ "$(grep -c "^relay $scenario .*result=pass " "$root/evidence")" -eq 1 ] || fail_test "$mode: final $scenario verdict"
                python3 - "$root/argv" "$scenario" <<'PYTEST' || fail_test "$mode: independent $scenario reports"
import json, sys
from pathlib import Path
calls = [line.split() for line in Path(sys.argv[1]).read_text().splitlines()]
rows = []
for call in calls:
    if call[call.index("--filter")+1] == sys.argv[2]:
        cell, run, out = (call[call.index(flag)+1] for flag in ("--cell", "--run-id", "--output"))
        assert json.loads((Path(out) / f"report.{cell}.json").read_text())["run_id"] == run
        rows.append((run, out))
assert len(rows) == 2 and all(len(set(column)) == 2 for column in zip(*rows))
PYTEST
            done
        fi
        case "$mode" in
            rotated|rewritten|log_absent|no_fingerprint|end_unreadable|tail_failed|same_prefix)
                grep -q '^FAIL: relay E-50 .*dcserver log excerpt unavailable' "$root/evidence" || fail_test "$mode: not fail-closed" ;;
        esac
    done
}
test_rotation_retry

# 5. No Codex cell configured: E-51 is a skip note, not a failure.
root=$(run_case codex_absent 1000000000000047611 "$claude_only" 0)
grep -q '^RC=0$' "$root/out" || fail_test "codex_absent: rc"
grep -q '^COVERAGE=E-50=pass E-51=skipped$' "$root/out" || fail_test "codex_absent: coverage"
grep -q '^relay E-51=skipped: no codex-tui E2E cell configured$' "$root/evidence" || fail_test "codex_absent: note"

# 6. E-1 resolved no channel (standby/unconfigured) or the cell is busy: nothing is sent.
root=$(run_case standby "" "$two_cells" 0)
grep -q '^COVERAGE=E-50=skipped E-51=skipped$' "$root/out" || fail_test "standby: coverage"
[ ! -s "$root/argv" ] || fail_test "standby: driver ran"
root=$(run_case busy 1000000000000047611 "$two_cells" 1)
grep -q '^COVERAGE=E-50=skipped E-51=skipped$' "$root/out" || fail_test "busy: coverage $(cat "$root/out")"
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
trap 'kill "$QUOTA_SERVER_PID" 2>/dev/null; rm -rf "$TMP_ROOT"' EXIT
read -r quota_port < "$QUOTA_ROOT/port"
root=$(run_case quota_exhausted 1000000000000047611 "$two_cells" 0 "FAKE_REL_PORT=$quota_port" FAKE_MODE_E_51=withheld)
grep -q '^RC=0$' "$root/out" || fail_test "quota_exhausted: rc $(cat "$root/out")"
quota_note=$(grep -E '^relay E-51=skipped: provider quota exhausted \(codex 7d reset=[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2} KST\)$' "$root/evidence") \
    || fail_test "quota_exhausted: note $(cat "$root/evidence")"
grep -Fxq "$quota_note" "$root/out" || fail_test "quota_exhausted: skip reason missing from output"
grep -Fxq "COVERAGE=E-50=pass E-51=skipped E-51: ${quota_note#relay E-51=skipped: }" "$root/out" \
    || fail_test "quota_exhausted: coverage $(cat "$root/out")"
! grep -q -- '--filter E-51 ' "$root/argv" || fail_test "quota_exhausted: E-51 driver ran"
! grep -q '^FAIL:' "$root/evidence" || fail_test "quota_exhausted: FAIL recorded"
[ ! -f "$root/alert" ] || fail_test "quota_exhausted: false alarm"

touch "$QUOTA_ROOT/stale"
root=$(run_case quota_stale 1000000000000047611 "$two_cells" 0 "FAKE_REL_PORT=$quota_port")
[ -f "$QUOTA_ROOT/served-stale" ] || fail_test "quota_stale: response not served"
grep -q '^COVERAGE=E-50=pass E-51=pass$' "$root/out" || fail_test "quota_stale: coverage $(cat "$root/out")"
grep -q -- '--filter E-51 ' "$root/argv" || fail_test "quota_stale: E-51 did not run"

herdr_cells="$two_cells
session_hosts:
  herdr:
    channels: {1000000000000047611: local}"
# A visible !clear refusal on a Herdr channel is what the user saw: FAIL, quoting the reply.
root=$(run_case rotation 1000000000000047611 "$herdr_cells" 0 FAKE_MODE_E_50=rotation)
grep -q '^RC=1$' "$root/out" || fail_test "rotation: rc"
grep -q '^COVERAGE=E-50=FAIL E-51=pass$' "$root/out" || fail_test "rotation: coverage"
grep -q '^FAIL: relay E-50 cell=claude-tui result=FAIL path=herdr .*세션을 초기화하지 못했어요: herdr clear refused: rotation_unsettled(59)' "$root/evidence" \
    || fail_test "rotation: refusal not reported as FAIL $(cat "$root/evidence")"
grep -q 'relay E-50 cell=claude-tui result=FAIL' "$root/alert" || fail_test "rotation: no alert"
# Every body delivered on a Herdr channel is a plain pass.
root=$(run_case herdr_pass 1000000000000047611 "$herdr_cells" 0)
grep -q '^COVERAGE=E-50=pass E-51=pass$' "$root/out" || fail_test "herdr_pass: coverage $(cat "$root/out")"
grep -q '^relay E-50 cell=claude-tui result=pass path=herdr deliveries T1=1 T2=1 AFTER_CLEAR=1 ' "$root/evidence" \
    || fail_test "herdr_pass: pass line"
# Headless turn/start never runs a Herdr channel: E-1 is not sent there; a 422 elsewhere is a FAIL.
root=$(run_case e1_herdr 1000000000000047611 "$herdr_cells" 0 FAKE_MODE_E_1=e1_gap)
grep -q '^RC=0$' "$root/out" || fail_test "e1_herdr: rc $(cat "$root/out")"
grep -q '^relay cell=claude-tui channel=1000000000000047611 path=herdr$' "$root/evidence" || fail_test "e1_herdr: path line"
grep -q '^relay E-1=not applicable path=herdr: ' "$root/evidence" || fail_test "e1_herdr: note"
! grep -q -- '--filter E-1 ' "$root/argv" 2>/dev/null || fail_test "e1_herdr: E-1 sent to a Herdr channel"
root=$(run_case e1_tmux_422 1000000000000047611 "$two_cells" 0 FAKE_MODE_E_1=e1_gap)
grep -q '^RC=1$' "$root/out" || fail_test "e1_tmux_422: rc"
grep -q '^FAIL: relay E-1 round-trip failed' "$root/evidence" || fail_test "e1_tmux_422: FAIL"
! grep -q 'KNOWN_GAP' "$root/evidence" || fail_test "e1_tmux_422: classified as a known gap"

# The live layout maps only the Herdr worker's channel: claude-tui is a plain tmux PASS whose
# channel, tmux session and workspace tag all come from adk-claude-tui-2-e2e.
split_cells="$two_cells
session_hosts:
  herdr:
    channels: {900000000000084764: local}"
herdr_agent_busy='[{"status":"turn_active","channel_id":"900000000000084764","session_key":"claude/h/n:AgentDesk-claude-adk-claude-tui-e2e"}]'
root=$(run_case e1_turns_split "" "$split_cells" 0 "FAKE_SESSIONS=$herdr_agent_busy")
grep -q '^RC=0$' "$root/out" || fail_test "split: rc $(cat "$root/out")"
grep -q '^relay E-1 round-trip=pass$' "$root/evidence" || fail_test "split: the Herdr agent's session must not hold claude-tui's E-1"
grep -q -- '--cell claude-tui --channel-id 1000000000000047611 .*--filter E-1 ' "$root/argv" || fail_test "split: E-1 channel $(cat "$root/argv")"
grep -q -- '--cell claude-tui --channel-id 1000000000000047611 .*--filter E-50 ' "$root/argv" || fail_test "split: E-50 channel"
grep -q '^COVERAGE=E-50=pass E-51=pass$' "$root/out" || fail_test "split: coverage $(cat "$root/out")"
grep -q '^relay E-50 cell=claude-tui result=pass .* warm_followup_kill=0 ' "$root/evidence" \
    || fail_test "split: the Herdr agent's tmux kill counted against claude-tui"
root=$(run_case e1_tmux_agent_busy "" "$split_cells" 0 \
    'FAKE_SESSIONS=[{"status":"turn_active","channel_id":"999","session_key":"claude/h/n:AgentDesk-claude-adk-claude-tui-2-e2e-t999"}]')
grep -q '^relay E-1=skipped: foreign active turn on cell$' "$root/evidence" || fail_test "tmux agent busy: not detected"
[ ! -s "$root/argv" ] || fail_test "tmux agent busy: driver ran"
# Without its own agent, claude-tui fails instead of falling back to the Herdr worker's channel.
old_agent_only='agents:
  - id: adk-claude-tui-e2e
    channels: {claude: {id: "900000000000084764"}}
  - id: adk-codex-tui-e2e
    channels: {codex: {id: "1000000000000084751"}}'
root=$(run_case e1_old_agent_only "" "$old_agent_only" 0)
grep -q '^RC=1$' "$root/out" || fail_test "old agent only: rc $(cat "$root/out")"
grep -q '^FAIL: relay E-1: could not resolve claude-tui channel' "$root/evidence" || fail_test "old agent only: not a FAIL"
grep -q "'adk-claude-tui-2-e2e' not found" "$root/evidence" || fail_test "old agent only: missing agent unnamed"
[ ! -s "$root/argv" ] || fail_test "old agent only: driver ran $(cat "$root/argv")"

# Full smoke on the live layout (relay channel owned by Herdr): E-1 and E-35 are each reported once
# as not applicable, E-50/E-51 are judged, and nothing is a known gap or unexpected pass.
root=$(run_case full_herdr "" "$herdr_cells" 0 FAKE_MODE_E_1=e1_gap)
grep -q '^RC=0$' "$root/out" || fail_test "full_herdr: rc $(cat "$root/out")"
[ "$(grep -c 'not applicable' "$root/evidence")" -eq 2 ] || fail_test "full_herdr: not-applicable notes $(cat "$root/evidence")"
grep -q '^durable_record_probe=not applicable: claude-tui channel is Herdr-configured' "$root/evidence" || fail_test "full_herdr: E-35 note"
! grep -q -- '--filter E-35 ' "$root/argv" || fail_test "full_herdr: E-35 ran on a Herdr channel"
grep -q '^relay E-50 cell=claude-tui result=pass path=herdr ' "$root/evidence" || fail_test "full_herdr: E-50"
grep -q '^△ Post-deploy functional smoke completed with coverage gap (relay wedge coverage: clean; durable record coverage: not applicable: ' "$root/out" \
    || fail_test "full_herdr: summary $(cat "$root/out")"
! grep -q 'KNOWN_GAP\|UNEXPECTED_PASS\|^FAIL:' "$root/evidence" || fail_test "full_herdr: classified or failed"
[ ! -f "$root/alert" ] || fail_test "full_herdr: false alarm"
# On a tmux relay channel E-35 still runs and its evaluated probe keeps the clean summary.
root=$(run_case full_tmux "" "$split_cells" 0)
grep -q '^RC=0$' "$root/out" || fail_test "full_tmux: rc $(cat "$root/out")"
grep -q -- '--filter E-35 ' "$root/argv" || fail_test "full_tmux: E-35 did not run"
grep -q '^durable_record_probe=evaluated' "$root/evidence" || fail_test "full_tmux: E-35 not evaluated"
grep -q '^✓ Post-deploy functional smoke passed ' "$root/out" || fail_test "full_tmux: summary $(cat "$root/out")"
# A gateway that never becomes ready is one FAIL, and no Discord message or reset is sent.
root=$(run_case full_gateway "" "$herdr_cells" 0 FAKE_GATEWAY_RC=1)
grep -q '^RC=1$' "$root/out" || fail_test "full_gateway: rc"
[ "$(grep -c '^FAIL:' "$root/evidence")" -eq 1 ] || fail_test "full_gateway: FAIL lines $(cat "$root/evidence")"
grep -q '^FAIL: relay gateway not ready within 120s; E-1/E-35/E-50/E-51 not run' "$root/evidence" || fail_test "full_gateway: FAIL"
[ "$(cat "$root/calls")" = gateway-ready ] || fail_test "full_gateway: calls after the wait $(cat "$root/calls")"
[ ! -s "$root/argv" ] || fail_test "full_gateway: driver ran"
grep -q 'relay gateway not ready' "$root/alert" || fail_test "full_gateway: no alert"

if [ "$failures" -ne 0 ]; then
    printf 'test_deploy_smoke_turn_scenarios_6561: %s assertion(s) failed\n' "$failures" >&2
    exit 1
fi
printf 'test_deploy_smoke_turn_scenarios_6561: all assertions passed\n'
