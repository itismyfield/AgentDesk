#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
NOTIFY_SH="$REPO_ROOT/scripts/lib/deploy_sign_config.sh"
SMOKE_SH="$REPO_ROOT/scripts/e2e/post_deploy_smoke.sh"
RELAY_PY="$REPO_ROOT/scripts/e2e/run_tui_relay.py"
MATRIX_PY="$REPO_ROOT/scripts/e2e/run_multi_provider_matrix.py"
TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-bounded-calls-5274.XXXXXX")
LISTENER_PIDS=()
FAILURES=0
SKIPPED_CASES=0
ISSUE_CAPTURE_LIMIT=4096
ISSUE_CAPTURE_READ_LIMIT=$((ISSUE_CAPTURE_LIMIT + 1))

release_listeners() {
    local listener_pid ready_path
    for ready_path in "$TMP_ROOT"/*.port; do touch "${ready_path%.port}.release"; done
    for listener_pid in "${LISTENER_PIDS[@]-}"; do
        [ -n "$listener_pid" ] || continue
        wait "$listener_pid" 2>/dev/null || true
    done
}

cleanup() {
    release_listeners
    rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

extract_function() {
    local source_path="$1"
    local function_name="$2"
    awk -v start="^${function_name}[(][)] [{]$" '
        $0 ~ start { printing = 1 }
        printing { print }
        printing && /^}$/ { exit }
    ' "$source_path"
}

TEST_SOURCES="$TMP_ROOT/deploy-and-smoke-functions.sh"
{
    extract_function "$NOTIFY_SH" _notify_channel
    extract_function "$SMOKE_SH" _report_post_deploy_smoke_failure
} > "$TEST_SOURCES"

record_skipped_cases() {
    local count="$1"
    SKIPPED_CASES=$((SKIPPED_CASES + count))
}

start_hanging_listener() {
    local ready_path="$1"
    python3 "$SCRIPT_DIR/fixtures/deploy_bounded_wait.py" listen "$ready_path" &
    LISTENER_PIDS+=("$!")
    for _ in {1..3000}; do
        [ -s "$ready_path" ] && return 0
        sleep 0.01
    done
    echo "NOTE: hanging listener did not publish an ephemeral port" >&2
    return 1
}

measure_case() {
    local case_path="$1"
    local label="$2"
    local output_path="$TMP_ROOT/${label}.measure.log"
    local rc=0
    python3 "$SCRIPT_DIR/fixtures/deploy_bounded_wait.py" measure "$case_path" >"$output_path" 2>&1 || rc=$?
    cat "$output_path"
    return "$rc"
}

notify_source=$(extract_function "$NOTIFY_SH" _notify_channel | sed -n 's/.*AGENTDESK_DEPLOY_REPORT_SOURCE:-\([^}]*\)}.*/\1/p')
if grep -qF "(\"$notify_source\", LOOPBACK" "$REPO_ROOT/src/domain/outbound/outbox/source.rs"; then
    echo "deploy notice source accepted by the server: ok ($notify_source)"
else
    echo "FAIL: the server refuses the deploy notice source '$notify_source'" >&2
    FAILURES=$((FAILURES + 1))
fi

write_notify_case() {
    local source_path="$1"
    local port="$2"
    local case_path="$3"
    {
        printf '%s\n' 'set -euo pipefail'
        extract_function "$source_path" _notify_channel
        printf '%s\n' \
            'REPORT_CHANNEL_ID=bounded-test' \
            'ADK_DEFAULT_LOOPBACK=127.0.0.1' \
            "REL_PORT=$port" \
            '_notify_channel "bounded notification fixture"'
    } > "$case_path"
    chmod +x "$case_path"
}

write_issue_case() {
    local source_path="$1"
    local port="$2"
    local case_path="$3"
    mkdir -p "$TMP_ROOT/release/logs" "$TMP_ROOT/bin"
    cat > "$TMP_ROOT/bin/gh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
curl -sS -X POST "http://127.0.0.1:${port}/issue" --data-binary 'issue fixture' >/dev/null
printf '%s\\n' 'https://example.invalid/issues/5274'
EOF
    chmod +x "$TMP_ROOT/bin/gh"
    {
        printf '%s\n' 'set -euo pipefail'
        extract_function "$source_path" _notify_channel
        extract_function "$source_path" _report_post_deploy_smoke_failure
        printf '%s\n' \
            "PATH=$TMP_ROOT/bin:\$PATH" \
            "SCRIPT_DIR=$REPO_ROOT/scripts" \
            "REPO=$REPO_ROOT" \
            "ADK_REL=$TMP_ROOT/release" \
            "REL_PORT=$port" \
            'REPORT_CHANNEL_ID=' \
            'POST_DEPLOY_SMOKE_CREATE_ISSUE=confirmed' \
            'POST_DEPLOY_SMOKE_STAMP=bounded-5274' \
            "POST_DEPLOY_SMOKE_EVIDENCE=$TMP_ROOT/evidence.log" \
            'POST_DEPLOY_SMOKE_FAILURES=("fixture listener did not answer")' \
            '_report_post_deploy_smoke_failure'
    } > "$case_path"
    chmod +x "$case_path"
}

write_issue_output_case() {
    local source_path="$1"
    local output_mode="$2"
    local label="$3"
    local case_path="$TMP_ROOT/${label}.sh"
    local bin="$TMP_ROOT/${label}-bin"
    mkdir -p "$TMP_ROOT/release/logs" "$bin"
    cat > "$bin/gh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
case "$output_mode" in
    truncated)
        python3 -c 'import sys; p="https://github.com/itismyfield/AgentDesk/issues/"; sys.stdout.write(p + "7" * (8192 - len(p)))'
        ;;
    exact)
        python3 -c 'import sys; p="https://github.com/itismyfield/AgentDesk/issues/"; sys.stdout.write(p + "7" * (4096 - len(p)))'
        ;;
    nul)
        python3 -c 'import sys; from pathlib import Path; out=b"https://github.com/itismyfield/AgentDesk/issues/5274\n"+b"\0"*5000; err=b"\0"*5000; Path(sys.argv[1]).write_text(f"{len(out)} {len(err)}\n"); sys.stdout.buffer.write(out); sys.stderr.buffer.write(err)' "$TMP_ROOT/${label}-nul-counts"
        exit 0
        ;;
    empty) : ;;
    failure)
        printf '%s\\n' 'https://github.com/itismyfield/AgentDesk/issues/5274'
        exit 1
        ;;
    partial) printf '%s' 'https://github.com/itismyfield/AgentDesk/issu' ;;
    *) printf '%s\\n' 'https://github.com/itismyfield/AgentDesk/issues/5274' ;;
esac
printf '%s\\n' 'https://stderr.example.invalid/first' >&2
EOF
    chmod +x "$bin/gh"
    {
        printf '%s\n' 'set -euo pipefail'
        extract_function "$source_path" _notify_channel
        extract_function "$source_path" _report_post_deploy_smoke_failure
        printf '%s\n' \
            "PATH=$bin:\$PATH" \
            "SCRIPT_DIR=$REPO_ROOT/scripts" \
            "REPO=$REPO_ROOT" \
            "ADK_REL=$TMP_ROOT/release" \
            'REL_PORT=0' \
            'REPORT_CHANNEL_ID=' \
            'POST_DEPLOY_SMOKE_CREATE_ISSUE=confirmed' \
            "POST_DEPLOY_SMOKE_STAMP=bounded-5274-$label" \
            "POST_DEPLOY_SMOKE_EVIDENCE=$TMP_ROOT/$label-evidence.log" \
            'POST_DEPLOY_SMOKE_FAILURES=("fixture output")' \
            '_report_post_deploy_smoke_failure'
    } > "$case_path"
    chmod +x "$case_path"
}

write_issue_stderr_case() {
    local source_path="$1"
    local label="$2"
    local stderr_bytes="$3"
    local case_path="$TMP_ROOT/${label}.sh"
    local bin="$TMP_ROOT/${label}-bin"
    mkdir -p "$TMP_ROOT/release/logs" "$bin"
    cat > "$bin/gh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
python3 -c 'import sys; sys.stderr.write("e" * $stderr_bytes)'
exit 1
EOF
    chmod +x "$bin/gh"
    {
        printf '%s\n' 'set -euo pipefail'
        extract_function "$source_path" _notify_channel
        extract_function "$source_path" _report_post_deploy_smoke_failure
        printf '%s\n' \
            "PATH=$bin:\$PATH" \
            "SCRIPT_DIR=$REPO_ROOT/scripts" \
            "REPO=$REPO_ROOT" \
            "ADK_REL=$TMP_ROOT/release" \
            'REL_PORT=0' \
            'REPORT_CHANNEL_ID=' \
            'POST_DEPLOY_SMOKE_CREATE_ISSUE=confirmed' \
            "POST_DEPLOY_SMOKE_STAMP=bounded-5274-$label" \
            "POST_DEPLOY_SMOKE_EVIDENCE=$TMP_ROOT/$label-evidence.log" \
            'POST_DEPLOY_SMOKE_FAILURES=("fixture stderr")' \
            '_report_post_deploy_smoke_failure'
    } > "$case_path"
    chmod +x "$case_path"
}

run_issue_output_variant() {
    local label="$1"
    local source_path="$2"
    local output_mode="$3"
    local expected="$4"
    local case_path="$TMP_ROOT/${label}.sh"
    local output_path="$TMP_ROOT/${label}.out"
    local evidence_path="$TMP_ROOT/${label}-evidence.log"
    local nul_counts_path="$TMP_ROOT/${label}-nul-counts"
    local rc=0
    write_issue_output_case "$source_path" "$output_mode" "$label" "$case_path"
    bash "$case_path" > "$output_path" 2>&1 || rc=$?
    cat "$output_path"
    if [ "$expected" = value ] && [ "$rc" -eq 0 ] \
        && grep -qF 'Post-deploy smoke issue created (confirmed mode): https://github.com/itismyfield/AgentDesk/issues/5274' "$output_path" \
        && ! grep -qF 'https://stderr.example.invalid/first' "$output_path"; then
        echo "issue_url value restored: ok (stdout URL survived stderr noise)"
    elif [ "$expected" = truncation ] && [ "$rc" -eq 0 ] \
        && grep -qF 'returned truncated stdout' "$output_path" \
        && ! grep -qF 'Post-deploy smoke issue created (confirmed mode):' "$output_path"; then
        echo "stdout truncation detection restored: ok (no URL reported)"
    elif [ "$expected" = exact ] && [ "$rc" -eq 0 ] \
        && grep -qF 'Post-deploy smoke issue created (confirmed mode): https://github.com/itismyfield/AgentDesk/issues/' "$output_path" \
        && ! grep -qF 'returned truncated stdout' "$output_path"; then
        echo "exact-cap stdout restored: ok (4096 bytes not reported as truncated)"
    elif [ "$expected" = nul_unsupported ] && [ "$rc" -eq 0 ] \
        && [ "$(tr -d '\n' < "$nul_counts_path")" = '5053 5000' ] \
        && grep -qF 'Post-deploy smoke issue created (confirmed mode): https://github.com/itismyfield/AgentDesk/issues/5274' "$output_path" \
        && ! grep -qF 'returned truncated stdout' "$output_path" \
        && ! grep -aFq '[gh stderr truncated at 4096 bytes]' "$evidence_path" \
        && [ ! -s "$evidence_path" ]; then
        echo "NUL-output non-guarantee pinned: ok (5053-byte stdout accepted; 5000-byte stderr marker absent)"
    elif [ "$expected" = empty ] && [ "$rc" -eq 0 ] \
        && grep -qF 'returned empty stdout' "$output_path" \
        && ! grep -qF 'Post-deploy smoke issue created (confirmed mode):' "$output_path"; then
        echo "empty stdout guard restored: ok"
    elif [ "$expected" = invalid ] && [ "$rc" -eq 0 ] \
        && grep -qF 'returned invalid stdout' "$output_path" \
        && ! grep -qF 'Post-deploy smoke issue created (confirmed mode):' "$output_path"; then
        echo "partial stdout guard restored: ok (malformed URL rejected)"
    elif [ "$expected" = failure ] && [ "$rc" -eq 0 ] \
        && grep -qF 'issue creation FAILED' "$output_path" \
        && ! grep -qF 'returned empty stdout' "$output_path" \
        && ! grep -qF 'returned invalid stdout' "$output_path"; then
        echo "gh failure gate restored: ok"
    else
        echo "FAIL: issue output assertion failed for $label (rc=$rc)" >&2
        FAILURES=$((FAILURES + 1))
    fi
}

run_issue_stderr_variant() {
    local label="$1"
    local source_path="$2"
    local expected="$3"
    local stderr_bytes="$4"
    local case_path="$TMP_ROOT/${label}.sh"
    local output_path="$TMP_ROOT/${label}.out"
    local evidence_path="$TMP_ROOT/${label}-evidence.log"
    local marker='[gh stderr truncated at 4096 bytes]'
    local max_bytes=$((ISSUE_CAPTURE_LIMIT + ${#marker} + 2))
    local actual_bytes=0 rc=0
    write_issue_stderr_case "$source_path" "$label" "$stderr_bytes"
    bash "$case_path" > "$output_path" 2>&1 || rc=$?
    actual_bytes=$(stat -f%z "$evidence_path" 2>/dev/null || stat -c%s "$evidence_path")
    if [ "$expected" = ok ] && [ "$rc" -eq 0 ] \
        && grep -aFq "$marker" "$evidence_path" \
        && [ "$actual_bytes" -le "$max_bytes" ]; then
        echo "stderr evidence cap restored: ok (bytes=$actual_bytes <= $max_bytes)"
    elif [ "$expected" = exact ] && [ "$rc" -eq 0 ] \
        && ! grep -aFq "$marker" "$evidence_path" \
        && [ "$actual_bytes" -eq "$ISSUE_CAPTURE_LIMIT" ]; then
        echo "exact-cap stderr restored: ok (4096 bytes without false truncation marker)"
    else
        echo "FAIL: stderr evidence cap assertion failed for $label (rc=$rc bytes=$actual_bytes)" >&2
        FAILURES=$((FAILURES + 1))
    fi
}

write_issue_writer_case() {
    local source_path="$1"
    local mode="$2"
    local linger_s="$3"
    local label="$4"
    local case_path="$5"
    local observation_path="$6"
    local install_capture_wrappers="$7"
    local bin="$TMP_ROOT/${label}-bin"
    local ready_path="$TMP_ROOT/${label}.ready"
    local trigger_path="$TMP_ROOT/${label}.trigger"
    local grown_path="$TMP_ROOT/${label}.grown"
    local real_head real_cat real_wc
    real_head="$(command -v head)"
    real_cat="$(command -v cat)"
    real_wc="$(command -v wc)"
    mkdir -p "$TMP_ROOT/release/logs" "$bin"
    cat > "$bin/gh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
# The gh leader exits after its child has written the initial payload. The child
# therefore keeps gh's stdout descriptor open after the leader is gone.
(
    python3 - "$ready_path" "$mode" "$linger_s" "$trigger_path" "$grown_path" <<'PY'
import sys
import time
from pathlib import Path

ready_path = Path(sys.argv[1])
mode = sys.argv[2]
linger_s = float(sys.argv[3])
trigger_path = Path(sys.argv[4])
grown_path = Path(sys.argv[5])
prefix = b"https://github.com/itismyfield/AgentDesk/issues/"
payload = prefix + (b"7" if mode == "race" else b"5274\\n" + (b"f" * 8192))
sys.stdout.buffer.write(payload)
sys.stdout.buffer.flush()
ready_path.write_text("ready", encoding="ascii")
if mode == "race":
    deadline = time.monotonic() + 60
    while not trigger_path.exists() and time.monotonic() < deadline:
        time.sleep(0.005)
    if trigger_path.exists():
        sys.stdout.buffer.write(b"7" * 8192)
        sys.stdout.buffer.flush()
        grown_path.write_text("grown", encoding="ascii")
elif mode == "finite":
    time.sleep(linger_s)
else:
    deadline = time.monotonic() + (linger_s or 180)
    while time.monotonic() < deadline and not ready_path.with_suffix(".release").exists():
        sys.stdout.buffer.write(b"p" * 1024)
        sys.stdout.buffer.flush()
        time.sleep(0.01)
PY
) &
for _ in {1..3000}; do
    [ -f "$ready_path" ] && break
    sleep 0.01
done
[ -f "$ready_path" ]
exit 0
EOF
    chmod +x "$bin/gh"
    if [ "$install_capture_wrappers" -eq 1 ]; then
        cat > "$bin/head" <<EOF
#!/usr/bin/env bash
set -euo pipefail
target="\${@: -1}"
if [[ "\$target" == *agentdesk-issue-stdout* ]]; then
    if [ "$mode" = race ]; then
        : > "$trigger_path"
        for _ in {1..6000}; do
            [ -f "$grown_path" ] && break
            sleep 0.005
        done
        [ -f "$grown_path" ]
    fi
    "$real_head" "\$@" > "$TMP_ROOT/${label}.capture"
    "$real_wc" -c < "$TMP_ROOT/${label}.capture" > "$observation_path"
    "$real_cat" "$TMP_ROOT/${label}.capture"
else
    exec "$real_head" "\$@"
fi
EOF
        chmod +x "$bin/head"
    fi
    {
        printf '%s\n' 'set -euo pipefail'
        extract_function "$source_path" _notify_channel
        extract_function "$source_path" _report_post_deploy_smoke_failure
        printf '%s\n' \
            "PATH=$bin:\$PATH" \
            "SCRIPT_DIR=$REPO_ROOT/scripts" \
            "REPO=$REPO_ROOT" \
            "ADK_REL=$TMP_ROOT/release" \
            'REL_PORT=0' \
            'REPORT_CHANNEL_ID=' \
            'POST_DEPLOY_SMOKE_CREATE_ISSUE=confirmed' \
            "POST_DEPLOY_SMOKE_STAMP=bounded-5274-$label" \
            "POST_DEPLOY_SMOKE_EVIDENCE=$TMP_ROOT/$label-evidence.log" \
            "POST_DEPLOY_SMOKE_FAILURES=(\"$mode writer kept stdout open after leader exit\")" \
            '_report_post_deploy_smoke_failure'
    } > "$case_path"
    chmod +x "$case_path"
}

run_notify_variant() {
    local label="$1"
    local source_path="$2"
    local ready_path="$TMP_ROOT/${label}.port"
    local case_path="$TMP_ROOT/${label}.sh"
    start_hanging_listener "$ready_path"
    local port
    port="$(<"$ready_path")"
    write_notify_case "$source_path" "$port" "$case_path"
    local rc=0
    measure_case "$case_path" "$label" || rc=$?
    wait "${LISTENER_PIDS[${#LISTENER_PIDS[@]}-1]}" 2>/dev/null || true
    if [ "$rc" -ne 0 ]; then
        echo "FAIL: restored _notify_channel guard exceeded its 15s bound" >&2
        FAILURES=$((FAILURES + 1))
    else
        echo "_notify_channel restored: ok"
    fi
}

run_issue_variant() {
    local label="$1"
    local source_path="$2"
    local ready_path="$TMP_ROOT/${label}.port"
    local case_path="$TMP_ROOT/${label}.sh"
    start_hanging_listener "$ready_path"
    local port
    port="$(<"$ready_path")"
    write_issue_case "$source_path" "$port" "$case_path"
    local rc=0
    measure_case "$case_path" "$label" || rc=$?
    wait "${LISTENER_PIDS[${#LISTENER_PIDS[@]}-1]}" 2>/dev/null || true
    if [ "$rc" -ne 0 ]; then
        echo "FAIL: restored gh issue-create guard did not complete before the fixture watchdog" >&2
        FAILURES=$((FAILURES + 1))
    else
        echo "gh issue create restored: ok"
    fi
}

run_listener_cases() {
    local group pid rc
    local -a pids=()
    for group in notify issue; do
        (
            TMP_ROOT="$TMP_ROOT/$group"
            mkdir -p "$TMP_ROOT"
            LISTENER_PIDS=()
            FAILURES=0
            trap release_listeners EXIT
            "run_${group}_variant" "$group" "$TEST_SOURCES"
            exit "$FAILURES"
        ) > "$TMP_ROOT/$group.out" 2>&1 &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do
        rc=0
        wait "$pid" || rc=$?
        FAILURES=$((FAILURES + rc))
    done
    cat "$TMP_ROOT/notify.out" "$TMP_ROOT/issue.out"
}

run_issue_leader_exit_variant() {
    local label="$1"
    local source_path="$2"
    local case_path="$TMP_ROOT/${label}.sh"
    write_issue_writer_case "$source_path" persistent 0 "$label" "$case_path" \
        "$TMP_ROOT/${label}.captured-bytes" 0
    local measure_output="$TMP_ROOT/${label}.measure.out"
    local rc=0
    measure_case "$case_path" "$label" > "$measure_output" 2>&1 || rc=$?
    tail -n 1 "$measure_output"
    if [ "$rc" -ne 0 ]; then
        echo "FAIL: restored issue-create call waited for a leader's inherited stdout" >&2
        FAILURES=$((FAILURES + 1))
    else
        echo "gh issue create leader-exit restored: ok"
    fi
}

run_issue_writer_variant() {
    local label="$1"
    local source_path="$2"
    local mode="$3"
    local case_path="$TMP_ROOT/${label}.sh"
    local observation_path="$TMP_ROOT/${label}.captured-bytes"
    local measure_output="$TMP_ROOT/${label}.measure.out"
    local rc=0 assertion_rc=0 value_assertion_rc=0 observed=""
    write_issue_writer_case "$source_path" "$mode" 2 "$label" "$case_path" \
        "$observation_path" 1
    measure_case "$case_path" "$label" > "$measure_output" 2>&1 || rc=$?
    tail -n 1 "$measure_output"
    if [ -s "$observation_path" ]; then
        observed="$(tr -d '[:space:]' < "$observation_path")"
    fi
    if [ -z "$observed" ] || ! [[ "$observed" =~ ^[0-9]+$ ]] \
        || [ "$observed" -gt "$ISSUE_CAPTURE_READ_LIMIT" ]; then
        assertion_rc=1
    fi
    if ! grep -qF 'returned truncated stdout' "$measure_output" \
        || grep -qF 'Post-deploy smoke issue created (confirmed mode):' "$measure_output"; then
        value_assertion_rc=1
    fi
    if [ "$rc" -ne 0 ] || [ "$assertion_rc" -ne 0 ] || [ "$value_assertion_rc" -ne 0 ]; then
        echo "FAIL: $mode writer exceeded the capture lookahead or reported its capped value" >&2
        FAILURES=$((FAILURES + 1))
    else
        echo "$mode writer restored: ok (read_bytes=$observed <= $ISSUE_CAPTURE_READ_LIMIT; capped value rejected)"
    fi
}

bash -n "$TEST_SOURCES"

run_issue_output_variant restored_value "$TEST_SOURCES" valid value
run_issue_output_variant restored_exact "$TEST_SOURCES" exact exact
run_issue_output_variant restored_truncation "$TEST_SOURCES" truncated truncation
run_issue_output_variant restored_nul_unsupported "$TEST_SOURCES" nul nul_unsupported
run_issue_output_variant restored_empty "$TEST_SOURCES" empty empty
run_issue_output_variant restored_partial "$TEST_SOURCES" partial invalid
run_issue_output_variant restored_failure "$TEST_SOURCES" failure failure
run_issue_stderr_variant restored_stderr "$TEST_SOURCES" ok 8192
run_issue_stderr_variant restored_exact_stderr "$TEST_SOURCES" exact 4096

TCP_LISTENER_AVAILABLE=1
TCP_PROBE_READY="$TMP_ROOT/tcp-probe.port"
if ! start_hanging_listener "$TCP_PROBE_READY"; then
    TCP_LISTENER_AVAILABLE=0
    record_skipped_cases 2
    echo "SKIP: loopback TCP bind is unavailable in this restricted runner; " \
        "the listener cases are exercised when local sockets are permitted"
fi
if [ "$TCP_LISTENER_AVAILABLE" -eq 1 ]; then
    touch "${TCP_PROBE_READY%.port}.release"
    wait "${LISTENER_PIDS[${#LISTENER_PIDS[@]}-1]}" 2>/dev/null || true
    run_listener_cases
fi
run_issue_leader_exit_variant restored_leader_exit "$TEST_SOURCES"
run_issue_writer_variant restored_finite "$TEST_SOURCES" finite
run_issue_writer_variant restored_persistent "$TEST_SOURCES" persistent
run_issue_writer_variant restored_growth_window "$TEST_SOURCES" race

python3 - "$RELAY_PY" "$MATRIX_PY" <<'PY'
import contextlib
import importlib.util
import io
import os
import sys
from pathlib import Path

source_path = Path(sys.argv[1])
matrix_path = Path(sys.argv[2])


def load(path: Path, name: str):
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    # dataclasses resolve string annotations through sys.modules[cls.__module__].
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def probe(module, matrix_module) -> None:
    names = (
        "AGENTDESK_E2E_TURN_START_TIMEOUT_S",
        "AGENTDESK_E2E_FINAL_REFETCH_INTERVAL_S",
        "AGENTDESK_E2E_FINAL_REFETCHES",
    )
    old_env = {name: os.environ.get(name) for name in names}
    old_argv = sys.argv
    try:
        for name in names:
            os.environ[name] = "1e12"
        sys.argv = [
            str(source_path),
            "--cell",
            "claude-hc",
            "--channel-id",
            "bounded-5274",
        ]
        with contextlib.redirect_stderr(io.StringIO()) as warnings:
            args = module.parse_args()
        assert args.turn_start_timeout_s == 180.0, args.turn_start_timeout_s
        assert args.final_refetches == 3, args.final_refetches
        assert args.final_refetch_interval_s == 60.0, args.final_refetch_interval_s
        warning_text = warnings.getvalue()
        assert warning_text.count("WARNING:") == 3, warning_text
        for name in names:
            assert name in warning_text, (name, warning_text)

        sys.argv = ["matrix"]
        with contextlib.redirect_stderr(io.StringIO()) as matrix_warnings:
            matrix_args = matrix_module.parse_args()
        assert matrix_args.turn_start_timeout_s == 180.0, matrix_args.turn_start_timeout_s
        assert matrix_args.final_refetches == 3, matrix_args.final_refetches
        assert matrix_args.final_refetch_interval_s == 60.0, matrix_args.final_refetch_interval_s
        matrix_warning_text = matrix_warnings.getvalue()
        assert matrix_warning_text.count("WARNING:") == 3, matrix_warning_text
        for name in names:
            assert name in matrix_warning_text, (name, matrix_warning_text)
    finally:
        sys.argv = old_argv
        for name, value in old_env.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value


def probe_nonfinite(module) -> None:
    for raw in ("nan", "inf"):
        with contextlib.redirect_stderr(io.StringIO()) as warning:
            bounded = module._bounded_value(
                raw,
                source="nonfinite-probe",
                default=180.0,
                minimum=1.0,
                maximum=180.0,
            )
        assert bounded == 180.0, (raw, bounded)
        assert "is invalid; clamped to 180.0" in warning.getvalue(), warning.getvalue()


def probe_cli(module, matrix_module=None) -> None:
    """A huge explicit CLI value must be clamped independently of env defaults."""

    names = (
        "AGENTDESK_E2E_TURN_START_TIMEOUT_S",
        "AGENTDESK_E2E_FINAL_REFETCH_INTERVAL_S",
        "AGENTDESK_E2E_FINAL_REFETCHES",
    )
    old_env = {name: os.environ.get(name) for name in names}
    old_argv = sys.argv
    try:
        os.environ.update(
            {
                "AGENTDESK_E2E_TURN_START_TIMEOUT_S": "180",
                "AGENTDESK_E2E_FINAL_REFETCH_INTERVAL_S": "1",
                "AGENTDESK_E2E_FINAL_REFETCHES": "2",
            }
        )
        sys.argv = [
            str(source_path),
            "--cell",
            "claude-hc",
            "--channel-id",
            "bounded-5274",
            "--turn-start-timeout-s",
            "1e12",
        ]
        args = module.parse_args()
        assert args.turn_start_timeout_s == 180.0, args.turn_start_timeout_s
        if matrix_module is not None:
            sys.argv = ["matrix", "--turn-start-timeout-s", "1e12"]
            matrix_args = matrix_module.parse_args()
            assert matrix_args.turn_start_timeout_s == 180.0, matrix_args.turn_start_timeout_s
    finally:
        sys.argv = old_argv
        for name, value in old_env.items():
            if value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = value


cell = load(source_path, "run_tui_relay")
matrix = load(matrix_path, "matrix_5274")
probe(cell, matrix)
probe_nonfinite(cell)
probe_cli(cell, matrix)
print("E-1/matrix guards: ok (1e12/nan/inf inputs clamped; warnings observed)")

PY

if [ "$FAILURES" -ne 0 ]; then
    echo "test_deploy_bounded_calls_5274: $FAILURES assertion(s) failed" >&2
    exit 1
fi
if [ "$SKIPPED_CASES" -gt 0 ]; then
    echo "test_deploy_bounded_calls_5274: incomplete with skipped=$SKIPPED_CASES (not evaluated); remaining assertions passed" >&2
    exit 2
fi
echo "test_deploy_bounded_calls_5274: all assertions passed; skipped=0"
