#!/usr/bin/env bash
set -euo pipefail

report_failed_tests() {
  local failed
  failed=$(awk '
    { gsub(/\033\[[0-9;]*m/, "") }
    length(previous) == 70 && previous !~ /[^=]/ &&
    /^(FAIL|ERROR): [[:alnum:]_]+ \([[:alnum:]_]+(\.[[:alnum:]_]+)*\)( \(|$)/ {
      id = $3
      gsub(/[()]/, "", id)
      if ($2 ~ /^(setUp|tearDown)(Class|Module)$/) id = id "." $2
      if (id ~ /\./ && !seen[id]++) ids = ids (ids ? " " : "") id
    }
    { previous = $0 }
    END { if (ids) print "FAILED_TESTS: " ids }
  ' "$1") || return 0
  if [ -n "$failed" ]; then
    printf '%s\n' "$failed" || true
    if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
      printf '%s\n' "$failed" >> "$GITHUB_STEP_SUMMARY" || true
    fi
  fi
}

# Keep the unittest command lines intact for callers that extract their modules.
# The child keeps its original traps and stdout; wait for tee before reading the log.
capture_script_check_stderr() {
  script_check_stderr=$(mktemp "${TMPDIR:-/tmp}/agentdesk-script-checks.XXXXXX")
  trap 'rm -f -- "$script_check_stderr"' EXIT
  local -a stages
  if SCRIPT_CHECK_CAPTURE_PARENT=$$ "$BASH" "${BASH_SOURCE[0]}" "$@" 2>&1 >&3 3>&- |
      tee "$script_check_stderr" >&2 3>&-; then
    return 0
  else
    stages=("${PIPESTATUS[@]}")
  fi
  if [ "${stages[0]}" -ne 0 ]; then
    report_failed_tests "$script_check_stderr"
    return "${stages[0]}"
  fi
  return "${stages[1]}"
}

if [ "${SCRIPT_CHECK_CAPTURE_PARENT:-}" != "$PPID" ]; then
  capture_script_check_stderr "$@" 3>&1
  exit
fi
unset SCRIPT_CHECK_CAPTURE_PARENT

PYTHON="${PYTHON:-python3}"

python_probe_error() {
  local invocation="$1"
  local expected="$2"
  local actual="$3"

  printf "ERROR: '%s' failed the Python interpreter identity check for the %s invocation.\n" \
    "$PYTHON" "$invocation" >&2
  printf "Expected exact stdout marker '%s'; received %q.\n" "$expected" "$actual" >&2
  echo "AgentDesk script checks require a real Python 3.11+ interpreter for stdin, file, and -m invocations." >&2
  echo "Set PYTHON=/path/to/python3.11+ or put python3.11+ first on PATH." >&2
}

require_python_probe_marker() {
  local invocation="$1"
  local expected="$2"
  local actual="$3"

  if [ "$actual" != "$expected" ]; then
    python_probe_error "$invocation" "$expected" "$actual"
    return 1
  fi
}

if ! command -v "$PYTHON" >/dev/null 2>&1; then
  echo "ERROR: AgentDesk script checks require Python 3.11+, but '$PYTHON' was not found." >&2
  echo "Set PYTHON=/path/to/python3.11+ or put python3.11+ first on PATH." >&2
  exit 1
fi

stdin_probe_marker="agentdesk-python-probe:stdin"
if ! stdin_probe_output="$("$PYTHON" - <<'PY'
import platform
import sys

if sys.version_info < (3, 11):
    print(
        "ERROR: AgentDesk script checks require Python 3.11+; "
        f"{sys.executable} is Python {platform.python_version()}.",
        file=sys.stderr,
    )
    print(
        "Set PYTHON=/path/to/python3.11+ or put python3.11+ first on PATH.",
        file=sys.stderr,
    )
    raise SystemExit(1)
print("agentdesk-python-probe:stdin")
PY
)"; then
  python_probe_error "stdin (-)" "$stdin_probe_marker" "<process exited non-zero>"
  exit 1
fi
require_python_probe_marker "stdin (-)" "$stdin_probe_marker" "$stdin_probe_output"

# The aggregate uses both file and `-m` Python entry points. Verify each shape
# emits a marker from executed Python code. This catches rc-only no-op stubs and
# wrappers that do not preserve every invocation shape; the protected workflow
# execution contract separately prevents injecting a more elaborate wrapper.
python_probe_dir=""
cleanup_python_probe() {
  if [ -n "$python_probe_dir" ]; then
    rm -rf -- "$python_probe_dir"
    python_probe_dir=""
  fi
}
trap cleanup_python_probe EXIT
python_probe_dir="$(mktemp -d "${TMPDIR:-/tmp}/agentdesk-python-probe.XXXXXX")"
cat > "$python_probe_dir/agentdesk_python_probe.py" <<'PY'
import sys

if sys.version_info < (3, 11):
    raise SystemExit(1)
if len(sys.argv) != 2 or sys.argv[1] not in {"file", "module"}:
    raise SystemExit(1)
print(f"agentdesk-python-probe:{sys.argv[1]}")
PY

file_probe_marker="agentdesk-python-probe:file"
if ! file_probe_output="$("$PYTHON" "$python_probe_dir/agentdesk_python_probe.py" file)"; then
  python_probe_error "file" "$file_probe_marker" "<process exited non-zero>"
  exit 1
fi
require_python_probe_marker "file" "$file_probe_marker" "$file_probe_output"

module_probe_marker="agentdesk-python-probe:module"
if ! module_probe_output="$(
  cd "$python_probe_dir"
  "$PYTHON" -m agentdesk_python_probe module
)"; then
  python_probe_error "-m module" "$module_probe_marker" "<process exited non-zero>"
  exit 1
fi
require_python_probe_marker "-m module" "$module_probe_marker" "$module_probe_output"
cleanup_python_probe
trap - EXIT

CURRENT_CHECK=""
# PR and main CI run one shard per job; an unset SCRIPT_CHECK_SHARD runs every check.
SCRIPT_CHECK_SHARDS=(guards census contracts contracts2 cargo)
SCRIPT_CHECK_SHARD="${SCRIPT_CHECK_SHARD:-}"
if [ "$#" -gt 0 ]; then
  if [ "$#" -ne 2 ] || [ "$1" != --shard ] || [ -z "$2" ]; then
    echo "Usage: $0 [--shard <guards|census|contracts|contracts2|cargo>]" >&2
    exit 2
  fi
  SCRIPT_CHECK_SHARD="$2"
fi
SCRIPT_CHECK_LIST="${SCRIPT_CHECK_LIST:-}"
script_check_self_tests_only="${SCRIPT_CHECK_SELF_TESTS_ONLY:-}"
unset SCRIPT_CHECK_SELF_TESTS_ONLY
script_check_skips=""
script_check_self_tests=""
script_check_inputs_loaded=""
load_script_check_inputs() {
  [ -z "$script_check_inputs_loaded" ] || return 0
  script_check_inputs_loaded=1
  if ! script_check_skips="$("$PYTHON" scripts/ci/script_check_inputs.py)"; then
    echo "::warning::Script check inputs unavailable; running every check"
    script_check_skips=""
  fi
  if [ -n "$script_check_self_tests_only" ]; then
    if [ "$script_check_self_tests_only" != 1 ]; then
      echo "ERROR: SCRIPT_CHECK_SELF_TESTS_ONLY must be 1 or unset" >&2
      exit 1
    fi
    if ! script_check_self_tests="$("$PYTHON" scripts/ci/script_check_inputs.py --list-self-tests)"; then
      echo "ERROR: self-test inventory unavailable" >&2
      exit 1
    fi
    if [ -z "$script_check_self_tests" ]; then
      echo "ERROR: no self-tests registered for the nightly run" >&2
      exit 1
    fi
  fi
}
script_check_selected=""
banner() {
  # Sharded and list runs accept only checks opened by run_check.
  if [ -n "$SCRIPT_CHECK_SHARD$SCRIPT_CHECK_LIST$script_check_self_tests_only" ] && [ -z "$script_check_selected" ]; then
    CURRENT_CHECK="$1"
    echo "ERROR: check '$1' has no shard; open it with run_check <shard> \"$1\"" >&2
    exit 1
  fi
  script_check_selected=""
  CURRENT_CHECK="$1"
  printf '=== %s ===\n' "$1"
}

is_script_check_shard() {
  local shard
  for shard in "${SCRIPT_CHECK_SHARDS[@]}"; do
    [ "$shard" = "$1" ] && return 0
  done
  return 1
}

# Succeeds when this run owns the check; list mode prints "shard<TAB>title".
run_check() {
  if ! is_script_check_shard "$1"; then
    CURRENT_CHECK="$2"
    echo "ERROR: check '$2' names unknown shard '$1' (known: ${SCRIPT_CHECK_SHARDS[*]})" >&2
    exit 1
  fi
  script_check_active=""
  if [ -n "$SCRIPT_CHECK_SHARD" ] && [ "$SCRIPT_CHECK_SHARD" != "$1" ]; then
    return 1
  fi
  if [ -n "$SCRIPT_CHECK_LIST" ]; then
    printf '%s\t%s\n' "$1" "$2"
    return 1
  fi
  load_script_check_inputs
  local title inputs is_self_test=""
  if [ -n "$script_check_self_tests_only" ]; then
    while IFS= read -r title; do
      [ "$title" != "$2" ] || is_self_test=1
    done <<< "$script_check_self_tests"
    if [ -z "$is_self_test" ]; then
      printf 'skipped: current-source check in self-test-only run (%s)\n' "$2"
      return 1
    fi
  fi
  while IFS=$'\t' read -r title inputs; do
    if [ "$title" = "$2" ]; then
      script_check_selected=1
      banner "$2"
      printf 'skipped: 입력 변경 없음 (%s)\n' "$inputs"
      return 1
    fi
  done <<< "$script_check_skips"
  script_check_selected=1
  script_check_active=1
  banner "$2"
}

# DEBUG trap for sharded and list runs: an unregistered top-level command fails every run
# except the shard owning the block just before it, so required Script checks goes red.
script_check_active=""
script_check_last_command=""
script_check_guard() {
  local registration='^run_check [a-z][a-z0-9]* "[^"$`\\]*"$' previous="$script_check_last_command"
  script_check_last_command="$BASH_COMMAND"
  # Inside the ERR/EXIT trap, BASH_COMMAND still names the command that was
  # interrupted, which this guard already admitted on its previous event.
  if [ -n "$script_check_active" ] || [ "${FUNCNAME[1]:-main}" != main ] ||
     [[ "$BASH_COMMAND" =~ $registration ]] || [ "$BASH_COMMAND" = "$previous" ]; then
    return 0
  fi
  echo "ERROR: '$BASH_COMMAND' runs outside a run_check block; open it with run_check <shard> \"<title>\"" >&2
  CURRENT_CHECK="unregistered command"
  # A subshell cannot fail the run through its own exit status alone.
  [ "$BASH_SUBSHELL" -eq 0 ] || kill -s TERM "$$"
  exit 1
}

report_script_check_failure() {
  local status="$1"
  # The parent reports failed pipelines/subshells once. Expected negatives in
  # conditionals and || lists keep Bash's normal ERR/errexit suppression.
  if [ "$status" -eq 0 ] || [ "$BASH_SUBSHELL" -ne 0 ]; then
    return "$status"
  fi
  trap - ERR EXIT
  local check="${CURRENT_CHECK:-unknown}" message title summary
  # GitHub workflow command data escapes %, CR, LF; properties also escape : ,.
  message="${check//%/%25}"
  message="${message//$'\r'/%0D}"
  message="${message//$'\n'/%0A}"
  title="${message//:/%3A}"
  title="${title//,/%2C}"
  printf '::error title=%s::FAIL: %s\n' "$title" "$message" || true
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    summary="${check//$'\r'/ }"
    summary="${summary//$'\n'/ }"
    printf 'FAIL: %s\n' "$summary" >> "$GITHUB_STEP_SUMMARY" || true
  fi
  exit "$status"
}

# ERR covers commands; EXIT also covers function failures and explicit exits.
# Install after Python preflight so its temporary-directory cleanup stays intact.
trap 'report_script_check_failure "$?"' ERR EXIT

if [ -n "$SCRIPT_CHECK_SHARD" ] && ! is_script_check_shard "$SCRIPT_CHECK_SHARD"; then
  echo "ERROR: SCRIPT_CHECK_SHARD='$SCRIPT_CHECK_SHARD' is not one of: ${SCRIPT_CHECK_SHARDS[*]}" >&2
  exit 1
fi
if [ -n "$SCRIPT_CHECK_SHARD$SCRIPT_CHECK_LIST$script_check_self_tests_only" ]; then
  # -T carries the guard into subshells and command substitutions.
  set -T
  trap script_check_guard DEBUG
fi

if run_check guards "shellcheck scripts"; then
if command -v shellcheck >/dev/null 2>&1; then
  FAILED=0
  while IFS= read -r f; do
    shellcheck -S warning "$f" || FAILED=1
  done < <(find . -name '*.sh' -not -path './target/*' -not -path './.git/*')
  if [ "$FAILED" -ne 0 ]; then
    exit "$FAILED"
  fi
else
  echo "::warning::shellcheck not found; skipping shell script lint"
fi
fi

if run_check guards "User feature map static check"; then
"$PYTHON" -m unittest tests.test_user_feature_map_static
fi

if run_check guards "Rust dependency advisories"; then
bash scripts/ci/check-rust-advisories.sh --pr
fi

if run_check guards "Isolated instance declaration tests"; then
"$PYTHON" -m unittest tests.test_dev_instance
"$PYTHON" -m unittest tests.test_dev_instance_files
fi

if run_check guards "Claude login binding tests"; then
"$PYTHON" -m unittest tests.test_dev_instance_claude_login
fi

if run_check guards "MCP credential watch scope"; then
"$PYTHON" -m unittest tests.test_mcp_credential_watch_scope
fi

if run_check cargo "Isolated instance credential binary tests"; then
cargo build --bin agentdesk
instance_test_bin="$(cd "${CARGO_TARGET_DIR:-$PWD/target}/debug" && pwd -P)"
export PATH="$instance_test_bin:$PATH"
"$PYTHON" -m unittest tests.test_dev_instance_credential
"$PYTHON" -m unittest -v tests.test_dev_instance_identity
"$PYTHON" -m unittest tests.test_dev_instance_lifecycle
"$PYTHON" -m unittest tests.test_dev_instance_completion tests.test_dev_instance_down
"$PYTHON" -m unittest tests.test_dev_instance_driver
"$PYTHON" -m unittest tests.test_dev_instance_runtime
fi

if run_check guards "PG audit guard"; then
./scripts/pg-audit.sh
fi

if run_check guards "Writer namespace Windows exact-target runner fixtures (#5670)"; then
"$PYTHON" -m unittest tests.test_writer_namespace_windows_targets
fi

if run_check guards "Test wait cap source check"; then
"$PYTHON" -m unittest tests.test_rust_test_wait_caps
"$PYTHON" -m unittest scripts.crate_split.tests.test_vistool
"$PYTHON" -m unittest scripts.crate_split.tests.test_test_support
fi

if run_check guards "CI setup-node reads .nvmrc"; then
"$PYTHON" -m unittest tests.test_ci_node_version_file
fi

if run_check guards "Postgres migration checksum guard"; then
"$PYTHON" scripts/check_postgres_migration_checksums.py --require-base
"$PYTHON" -m unittest tests.test_postgres_migration_checksum_guard
fi

if run_check guards "message_outbox validated-insert guard (#4424)"; then
"$PYTHON" scripts/check_message_outbox_inserts.py
"$PYTHON" -m unittest tests.test_message_outbox_inserts
fi

if run_check guards "Directory fsync single-path guard"; then
"$PYTHON" scripts/check_dir_fsync_single_path.py
"$PYTHON" -m unittest tests.test_dir_fsync_single_path
fi

if run_check guards "TUI output shadow write-zero census"; then
"$PYTHON" scripts/check_o_shadow_write_zero.py
fi

if run_check guards "hrot transition sender surface"; then
"$PYTHON" scripts/check_hrot_sender_surface.py
"$PYTHON" -m unittest tests.test_hrot_sender_surface
fi

if run_check guards "Alert dedupe/authority/routing wiring contract (#4448/#4449)"; then
"$PYTHON" -m unittest tests.test_alert_dedupe_4448 tests.test_auto_queue_monitor tests.test_actionable_ops_alert_routing
fi

if run_check guards "State/lint hardening guard"; then
"$PYTHON" scripts/audit_state_lint_hardening.py
"$PYTHON" -m unittest tests.test_audit_state_lint_hardening
fi

if run_check guards "Policy DB capability manifest guard (#3734)"; then
"$PYTHON" scripts/check_policy_db_capabilities.py --no-silent-growth \
  --require-manifest policies/timeouts/active-monitor.cap.yaml \
  --require-manifest policies/review-automation.cap.yaml
"$PYTHON" -m unittest tests.test_policy_db_capabilities
fi

if run_check census "Destructive call-site per-file ratchet (#5071 T3-A4)"; then
"$PYTHON" scripts/check_destructive_call_site_ratchet.py --check
git diff --exit-code HEAD -- scripts/destructive_call_site_baseline.json
"$PYTHON" -m unittest tests.test_destructive_call_site_ratchet
fi

if run_check guards "Reachability row-independence + change-surface gate (#5071 T4-B1)"; then
# 4987 §-1.5 withdrew the claim that I14 ("obligation production is independent
# of the inflight row") is compiler-enforced: InflightTurnState is
# pub(in crate::services::discord), so the compiler accepts an import from
# health/reachability/** without complaint. This is the source gate that
# replaces it, and it is a LINT, NOT A TYPE PROOF -- real enforcement needs a
# crate boundary, which is out of this series' scope. The second half enforces
# the relay_reachability change surface of 4987 §9.4, so a tree with no owner
# entry cannot grow a file nobody reviews as part of this surface. The unittest
# below is the gate's own mutation proof: it reproduces each violation shape,
# and each false-positive shape, against a synthetic repo root.
"$PYTHON" scripts/check_reachability_row_independence.py
"$PYTHON" -m unittest tests.test_reachability_row_independence
fi

if run_check guards "Reachability judgment-authority source lint"; then
# Keep consumer and threshold ownership independent of the retired Python input.
"$PYTHON" scripts/check_reachability_canonical_equivalence.py
"$PYTHON" -m unittest tests.test_reachability_canonical_equivalence
fi

if run_check guards "Idle-kill owner and timeout policy regressions (#5714)"; then
node --test policies/__tests__/idle-kill-owners.test.js policies/__tests__/timeouts.test.js
fi

if run_check guards "Operator routine scripts must stay out of git (docs/source-of-truth.md)"; then
"$PYTHON" scripts/check_operator_private_paths.py
"$PYTHON" -m unittest tests.test_operator_private_paths
fi

if run_check guards "Instruction inventory and evidence budget"; then
"$PYTHON" scripts/instruction_audit.py --policy audit/instructions/inventory-policy.json
"$PYTHON" scripts/instruction_audit.py --ref 8f50b06144e202db7fade1df166b9819059748ed --inventory-only --check
"$PYTHON" -m unittest tests.test_instruction_audit
fi

if run_check guards "Instruction ablation protocol validity"; then
"$PYTHON" -m unittest tests.test_instruction_eval_protocol tests.test_instruction_eval_observer
fi

if run_check guards "External toolchain draft/approval/smoke tests (#4555)"; then
"$PYTHON" -m unittest tests.test_toolchain_update
fi

# Crate-split slices use equiv_check.py as their gate; its fixtures run git only, no cargo.
if run_check guards "Crate split equivalence check tests"; then
"$PYTHON" -m unittest tests.test_crate_split_equiv_check
fi

if run_check guards "await_holding_lock ratchet guard"; then
"$PYTHON" scripts/check_await_holding_lock_ratchet.py
"$PYTHON" -m unittest tests.test_await_holding_lock_ratchet
fi

if run_check guards "DeliveryJournal raw-writer allowlist"; then
"$PYTHON" scripts/check_delivery_journal_raw_writer.py
"$PYTHON" -m unittest tests.test_delivery_journal_raw_writer
fi

if run_check census "Durable frontier writer per-file call-site allowlist (#5071)"; then
# Built for #5071 T1 S7, which changes the recovery path's durable behaviour.
# Nothing in the repo pinned WHERE these writer symbols are called from, so this
# fixes an exact per-file count for each of them over all of src/ before that
# behaviour moves. It changes no production behaviour itself. Lexical scan: it
# does not see `use .. as` aliases, renamed re-exports, or name-constructing
# macros -- the script's docstring declares those holes and the unittest module
# measures each one.
"$PYTHON" scripts/check_durable_frontier_writer_call_sites.py
"$PYTHON" -m unittest tests.test_durable_frontier_writer_call_sites
"$PYTHON" -m unittest tests.test_durable_frontier_writer_cfg_carriers
fi

if run_check guards "Input thread mapping census"; then
"$PYTHON" scripts/test_input_mapping_census.py
fi

if run_check census "Dependency crate test-only cfg ratchet"; then
"$PYTHON" scripts/check_crate_cfg_test.py --base-ref HEAD^1
"$PYTHON" -m unittest tests.test_crate_cfg_test
fi

if run_check census "TUI O writer census: Legacy send sites and cutover gates"; then
# Pins every Discord send site's census row and every O cutover gate by exact
# per-file count; the script docstring declares its lexical limits.
"$PYTHON" scripts/check_tui_o_writer_census.py
"$PYTHON" -m unittest tests.test_check_tui_o_writer_census
"$PYTHON" -m unittest tests.test_tui_o_body_probes_7651
"$PYTHON" -m unittest tests.test_terminal_notice_census
"$PYTHON" -m unittest tests.test_retired_panel_boot_wiring
"$PYTHON" -m unittest tests.test_legacy_body_gate_check
fi

if run_check guards "Config snapshot disk-reader zero guard"; then
"$PYTHON" scripts/check_config_snapshot_readers.py
"$PYTHON" -m unittest tests.test_config_snapshot_readers
fi

if run_check census "Dormant boot retirement census"; then
"$PYTHON" scripts/check_legacy_supervision_census.py
"$PYTHON" -m unittest tests.test_check_legacy_supervision_census
"$PYTHON" -m unittest tests.test_registration_fragments tests.test_skip_pin_fragments
fi

if run_check guards "Intake-outbox done writer per-file call-site allowlist (#5071 T2)"; then
# Pins the pre-T2 `mark_done` owner by exact per-file textual count over src/;
# the script docstring declares the lexical forms and semantic facts it cannot see.
"$PYTHON" scripts/check_intake_outbox_done_writer_call_sites.py
"$PYTHON" -m unittest tests.test_intake_outbox_done_writer_call_sites
"$PYTHON" -m unittest tests.test_rust_lex
fi

if run_check guards "Run-owner raw owner-write allowlist"; then
# Flags raw owner writes outside the run-owner guard's write module; the PG
# contention tests, not this lexical scan, prove the guard serializes with cancel.
"$PYTHON" scripts/check_run_owner_raw_writer_call_sites.py
"$PYTHON" -m unittest tests.test_check_run_owner_raw_writer_call_sites
fi

if run_check guards "Comment-only change checker self-tests"; then
# scripts/check_comment_only_change.py decides whether a diff may skip human
# review, so a false "comment-only" verdict ships unread code. These tests are
# what stops that. ci-pr.yml's changes job also runs it, through
# scripts/ci/comment_only_gate.py, to skip the heavy test jobs.
"$PYTHON" -m unittest tests.test_comment_only_change
"$PYTHON" -m unittest tests.test_comment_only_ci_gate tests.test_ci_metadata_rust_gate tests.test_rust_include_reads tests.test_rust_runtime_reads
fi

if run_check guards "Hotfile LOC ratchet guard (#3565)"; then
"$PYTHON" scripts/check_hotfile_ratchet.py
"$PYTHON" -m unittest scripts.test_ratchet_admission
"$PYTHON" -m unittest scripts.test_pr_cap_check
"$PYTHON" -m unittest tests.test_pr_cap_ci_wiring tests.test_clippy_warning_count tests.test_rust_quality_gates
"$PYTHON" -m unittest scripts.test_intervention_log
fi

if run_check guards "Dead-code suppression ratchet"; then
"$PYTHON" scripts/check_dead_code_allow_ratchet.py
"$PYTHON" -m unittest tests.test_dead_code_allow_ratchet
fi

if run_check guards "Const bool switch ratchet"; then
"$PYTHON" scripts/check_const_bool_switch_ratchet.py
"$PYTHON" -m unittest tests.test_const_bool_switch_ratchet
fi

if run_check guards "Environment bool single parser"; then
"$PYTHON" scripts/check_env_flag.py
"$PYTHON" -m unittest tests.test_check_env_flag
fi

if run_check guards "Discord log field-key drift guard (#4218)"; then
"$PYTHON" scripts/check_log_key_drift.py
"$PYTHON" -m unittest tests.test_log_key_drift
fi

if run_check guards "Inflight blind-save ratchet guard (#4259)"; then
"$PYTHON" scripts/check_inflight_blind_save_ratchet.py
"$PYTHON" -m unittest tests.test_inflight_blind_save_ratchet

"$PYTHON" -m unittest tests.test_refresh_release_launchd_plist
"$PYTHON" -m unittest tests.test_manage_dawn_launchdaemons
fi

if run_check guards "CI runner hardening guard"; then
./scripts/check-ci-runner-hardening.sh
"$PYTHON" -m unittest tests.test_discord_thread_create_ci_wiring
# Nightly #6006 profiles, tmux and executable selection contracts.
"$PYTHON" -m unittest tests.test_nightly_repair
"$PYTHON" -m unittest tests.test_pg_boundary_diagnostics
fi

if run_check guards "PR infrastructure failure rerun classifier (#4392/#5207)"; then
# These self-tests also enforce the #5207 sibling-regex sync contract: the
# classifier's INFRA_TERMINATION_REGEX must stay byte-identical to
# log_has_infra_termination in scripts/main-ci-triage.sh, and drift fails here.
# tests/test_infra_failure_classifier_5207.sh (tests/*.sh loop below) carries
# the discriminating matrix and proves drift detection actually discriminates.
./scripts/ci/infra-failure-rerun.sh --self-test
"$PYTHON" -m unittest tests.test_known_flaky_retry
"$PYTHON" -m unittest tests.test_nextest_ci tests.test_nextest_required tests.test_nextest_timings \
  tests.test_nextest_scope tests.test_pr_scope_core tests.test_pr_nextest tests.test_aggregate_pr_scope
"$PYTHON" -m unittest tests.test_rust_test_failure_history
bash scripts/main-ci-triage.sh --self-test

# Nightly notification contract (#6006).
"$PYTHON" -m unittest tests.test_nightly_ci_triage
# End nightly notification contract.
fi

if run_check guards "Lib test build and clippy swap + memory probe contract"; then
"$PYTHON" -m unittest tests.test_ensure_swap_ci_wiring tests.test_ci_runner_memory tests.test_runner_memory_wiring
fi

if run_check guards "CI timeout wrapper tests (#4413)"; then
"$PYTHON" -m unittest tests.test_ci_timeout
fi

if run_check guards "Relay-authority fixed mutation gate (#5071)"; then
"$PYTHON" scripts/check_relay_mutation_sources.py
"$PYTHON" -m unittest tests.test_relay_authority_mutations \
  tests.test_relay_authority_mutation_coupling
fi

if run_check guards "Relay-authority mutation wiring digest (#5997)"; then
"$PYTHON" -m unittest tests.test_relay_mutation_wiring_digest
fi

if run_check guards "Relay recovery targeted-lane wiring contract (#4423)"; then
"$PYTHON" -m unittest tests.test_relay_recovery_ci_wiring
fi

if run_check guards "TUI relay e2e harness unit tests (#5065/#5997)"; then
# #5997: only test_assertions was wired here, so eight sibling modules covering
# the same scenario machinery compiled in review and executed nowhere.
"$PYTHON" -m unittest \
  scripts.e2e.tui_relay.test_assertions \
  scripts.e2e.tui_relay.test_bulk_assertions \
  scripts.e2e.tui_relay.test_source_compare \
  scripts.e2e.tui_relay.test_cell_resolution \
  scripts.e2e.tui_relay.test_channel_reset \
  scripts.e2e.tui_relay.test_discord_client \
  scripts.e2e.tui_relay.test_driver_health \
  scripts.e2e.tui_relay.test_herdr_observe \
  scripts.e2e.tui_relay.test_presence_health \
  scripts.e2e.tui_relay.test_durable_delivery \
  scripts.e2e.tui_relay.test_durable_delivery_tool_cards \
  scripts.e2e.tui_relay.test_tool_cards \
  scripts.e2e.tui_relay.test_turn_summary \
  scripts.e2e.tui_relay.test_footer_retirement \
  scripts.e2e.tui_relay.test_fixtures \
  scripts.e2e.tui_relay.test_known_gap \
  scripts.e2e.tui_relay.test_matrix_runner \
  scripts.e2e.tui_relay.test_post_deploy_relay_continuity \
  scripts.e2e.tui_relay.test_post_deploy_turn_smoke \
  scripts.e2e.tests.test_smoke_replay \
  scripts.e2e.tests.test_continuous_catalog \
  scripts.e2e.tests.test_continuous_runner \
  scripts.e2e.tests.test_continuous_release_host \
  scripts.e2e.tests.test_agy_cell \
  tests.test_e2e_continuous_manifest \
  scripts.e2e.tui_relay.test_retained_queue_idle \
  scripts.e2e.tui_relay.test_restart_queued_inputs \
  scripts.e2e.tui_relay.test_cleared_queued_bind_idle \
  scripts.e2e.tui_relay.test_midturn_kill \
  scripts.e2e.tui_relay.test_surface_assertions
"$PYTHON" -m unittest tests.test_e2e_scenario_lane_wiring
fi

if run_check guards "Relay-authority named-target floor contract (#5071)"; then
"$PYTHON" scripts/check_relay_authority_contract.py --check-manifest
"$PYTHON" -m unittest tests.test_check_relay_authority_contract
fi

if run_check contracts "User feature map source contract"; then
feature_map_base="${TEST_LANE_BASELINE_REF:-${GFP_BASE_SHA:-}}"
if [ -z "$feature_map_base" ]; then
  if [ -n "${CI:-}${GITHUB_ACTIONS:-}${GFP_EVENT_NAME:-}${GITHUB_EVENT_NAME:-}" ]; then
    echo "ERROR: CI feature map check requires TEST_LANE_BASELINE_REF or GFP_BASE_SHA" >&2
    exit 1
  fi
  feature_map_base=origin/main
fi
if [ "${GITHUB_ACTIONS:-}" = true ] || [ -n "${GENERATED_ARTIFACT_REPORT_DIR:-}" ]; then
  "$PYTHON" -m scripts.ci.user_feature_map_report --base-ref "$feature_map_base" \
    --output-dir "${GENERATED_ARTIFACT_REPORT_DIR:?}/user-feature-map"
else
  "$PYTHON" scripts/generate_user_feature_map.py --validate --base-ref "$feature_map_base"
fi
fi

if run_check contracts "User feature map generation contract"; then
"$PYTHON" -m unittest tests.test_generate_user_feature_map
fi

if run_check contracts2 "Fast compile check PR/main/nightly split contract (#4747)"; then
"$PYTHON" -m unittest tests.test_fast_check_ci_wiring
fi

if run_check contracts "Script checks shard ownership + result mirror contract"; then
"$PYTHON" -m unittest tests.test_ci_script_check_shards
fi

if run_check contracts "Union list merge guard and required CI contract"; then
"$PYTHON" scripts/ci/list_merge_guard.py --ci
"$PYTHON" -m unittest tests.test_list_merge_guard
"$PYTHON" -m unittest scripts.ci.test_list_merge
fi

if run_check contracts "Script checks input selection contract"; then
"$PYTHON" -m unittest tests.test_script_check_inputs
fi

if run_check contracts "Statechart index source contract"; then
"$PYTHON" scripts/ci/statechart_index.py --check
if [ "${GITHUB_ACTIONS:-}" = true ] || [ -n "${GENERATED_ARTIFACT_REPORT_DIR:-}" ]; then
  "$PYTHON" -m scripts.ci.statechart_index_report "${GENERATED_ARTIFACT_REPORT_DIR:?}/statechart-index"
fi
fi

if run_check contracts "Statechart index generator tests"; then
"$PYTHON" -m unittest tests.test_statechart_index
fi

if run_check contracts "Giant deadline warning reporter contract"; then
# Verbose output lets the shard contract confirm every acceptance test ran unskipped.
"$PYTHON" -m unittest -v tests.test_report_giant_deadlines
fi

if run_check contracts "Nested libtest declarations"; then
"$PYTHON" -m unittest tests.test_nested_libtest
fi

if run_check contracts "Unfiltered cargo test in main, nightly and Windows warm"; then
"$PYTHON" -m unittest tests.test_cargo_test_filters
fi

# The PostgreSQL 15 owner proof runs its exact ids through lib-test-artifact.py and run_test_lane.py.
if run_check cargo "Shared lib test artifact and PG15 lane gate"; then
"$PYTHON" -m unittest tests.test_lib_test_artifact tests.test_run_test_lane
fi

if run_check contracts "Rust test source wiring and PG classification"; then
# Every reached test is in the single nextest run; an unlinked test file, unknown cfg or unreadable include fails.
"$PYTHON" scripts/ci/rust_test_sources.py check
# The native-OS split needs every PG test classified; an unanalyzable test fails instead of running as non-PG.
"$PYTHON" scripts/ci/pg_test_classifier.py classify --json-out "$(mktemp)"
fi

if run_check contracts "D4-B acceptance manifest (#5340)"; then
"$PYTHON" scripts/check_herdr_s3_d4b_manifest.py --structure-only
"$PYTHON" -m unittest tests.test_herdr_s3_d4b_manifest
fi

if run_check contracts "New production file comment-ratio gate"; then
# Diff comment growth blocks; the stricter new-file ratio is advisory.
"$PYTHON" scripts/check_new_file_comment_ratio.py --base-ref "$TEST_LANE_BASELINE_REF"
"$PYTHON" -m unittest tests.test_new_file_comment_ratio
fi

if run_check contracts "Process-global Mutex<()> poison-recovery gate (#5185)"; then
# The rule this enforces was documented in src/config.rs and recurred anyway:
# one real failure reported itself as 11, was repaired at one mutex, and then a
# different process-global Mutex<()> turned one real failure into 68 (67 of 73
# panics were PoisonError). A rule that only exists as prose is #5003.
"$PYTHON" scripts/check_test_mutex_poison_recovery.py
"$PYTHON" -m unittest tests.test_check_test_mutex_poison_recovery
fi

if run_check contracts "Test ROOT file-reference policy"; then
# Require canonical shared-lock references in discovered ROOT-mutating files.
"$PYTHON" scripts/check_test_env_lock_references.py
"$PYTHON" -m unittest tests.test_test_env_lock_references
fi

if run_check contracts "Scheduled-message PG path-filter wiring contract"; then
"$PYTHON" -m unittest tests.test_scheduled_messages_ci_wiring
fi

if run_check contracts "High-risk recovery path-filter selection contract (#5232)"; then
"$PYTHON" -m unittest tests.test_high_risk_recovery_path_filter
fi

if run_check contracts "Scratch file guard"; then
FAIL=0
for scratch_file in plan.md scratch.md scratch.txt scratch.sh scratchpad.md scratchpad.txt scratchpad.sh sql_test.rs test_scratch.rs plan.txt pr-body.md pr_body.md test.sh test.sql verify.sh prs.json scratch.json scratchpad.json cargo_out.txt npm_output.log bun_output.txt; do
  if [ -f "$scratch_file" ]; then
    echo "ERROR: Scratch file detected in repository root: $scratch_file"
    FAIL=1
  fi
done
while IFS= read -r -d '' tracked_file; do
  scratch_basename=${tracked_file##*/}
  case "$scratch_basename" in
    pr-body.md|pr_body.md|prs.json|scratch.json|scratchpad.json|cargo_out.txt|npm_output.log|bun_output.txt)
      case "$tracked_file" in
        */*)
          echo "ERROR: Scratch file detected below repository root: $tracked_file"
          FAIL=1
          ;;
      esac
      ;;
  esac
done < <(git ls-files -z)
for scratch_file in scratch.sql scratchpad.sql scratch[._-]*.sql scratchpad[._-]*.sql test_scratch[._-]*.sql; do
  if [ -f "$scratch_file" ]; then
    echo "ERROR: Scratch SQL file detected in repository root: $scratch_file"
    FAIL=1
  fi
done
for scratch_file in scratch[._-]*.sh scratchpad[._-]*.sh test_scratch[._-]*.sh; do
  if [ -f "$scratch_file" ]; then
    echo "ERROR: Scratch shell file detected in repository root: $scratch_file"
    FAIL=1
  fi
done
for scratch_file in scratch[._-]*.md scratchpad[._-]*.md test_scratch[._-]*.md scratch[._-]*.txt scratchpad[._-]*.txt test_scratch[._-]*.txt scratch[._-]*.rs scratchpad[._-]*.rs test_scratch[._-]*.rs test_*.rs test_*.py test_*.js test_*.json; do
  if [ -f "$scratch_file" ]; then
    echo "ERROR: Scratch file detected in repository root: $scratch_file"
    FAIL=1
  fi
done
if [ "$FAIL" -ne 0 ]; then
  exit "$FAIL"
fi
fi

if run_check contracts "Path integrity check"; then
FAIL=0
if grep -n '/Users/\|/home/' Cargo.toml 2>/dev/null; then
  echo "ERROR: Absolute paths found in Cargo.toml"
  FAIL=1
fi

for f in policies/default-pipeline.yaml policies/kanban-rules.js policies/timeouts.js policies/auto-queue.js policies/review-automation.js; do
  if [ ! -f "$f" ]; then
    echo "ERROR: Required policy file missing: $f"
    FAIL=1
  fi
done
if [ "$FAIL" -ne 0 ]; then
  exit "$FAIL"
fi
fi

if run_check contracts "Portable deployable path lint"; then
"$PYTHON" scripts/check-portable-paths.py
"$PYTHON" -m unittest \
  tests.test_portable_path_lint \
  tests.test_install_bootstrap_portable \
  tests.test_script_python_policy \
  tests.test_analyze_prs \
  tests.test_portable_docs_examples \
  tests.test_operator_init_portable \
  tests.test_portable_operator_migration
fi

if run_check contracts "Legacy restart replay activation validator (#5925)"; then
"$PYTHON" -m unittest tests.test_check_p5925_activation
fi

if run_check contracts "PG tunnel supervisor and retired relay cleanup tests"; then
"$PYTHON" -m unittest tests.test_pg_tunnel
bash tests/test_deploy_retired_relay_watchdog_6597.sh
fi

if run_check contracts "Session anchor CLI tests"; then
"$PYTHON" -m unittest scripts.__tests__.test_session_anchor
"$PYTHON" -m unittest scripts.__tests__.test_token_daily_report
fi

if run_check contracts2 "Build token serialization tests (#5663)"; then
# The pinned toolchain is installed on first cargo use; on this shard that would be inside the build-token
# test and its "syncing channel updates" stderr would replace the token message it asserts on.
cargo --version >/dev/null
"$PYTHON" -m unittest tests.test_package_release
# Observe executed Cargo calls; the older scanner remains a repository inventory.
"$PYTHON" scripts/check_release_token_wiring.py
"$PYTHON" -m unittest tests.test_release_token_wiring
"$PYTHON" -m unittest tests.test_build_token_serialization_5663
fi

if run_check contracts "Build token fairness tests (#5968)"; then
# The token is handed out first-come-first-served; before #5968 it was not, and
# a lane that released and re-entered starved a waiter for 49 minutes. Same
# reason as above -- Python, so only this unittest run gates it.
"$PYTHON" -m unittest tests.test_build_token_fairness_5968
fi

if run_check cargo "vistool end-to-end on a cargo fixture"; then
AGENTDESK_VISTOOL_E2E=1 "$PYTHON" -m unittest scripts.crate_split.tests.test_vistool.EndToEnd
fi

if run_check cargo "Release Cargo witness cache parity"; then
"$PYTHON" -m unittest tests.test_release_cargo_freshness
fi

if run_check cargo "Generate inventory docs (refresh workspace; gate source-of-truth invariants, #3036)"; then
# Report giant raw growth and planning metadata warnings before refreshing snapshots.
GFP_REFRESH_DOCS=1 "$PYTHON" scripts/giant_file_progress.py
"$PYTHON" -m unittest tests.test_refresh_giant_file_issue_metadata
fi

if run_check cargo "Generate env + CLI reference docs (README source-of-truth tables)"; then
# Generation errors fail; drift in the five reproducible docs warns.
"$PYTHON" scripts/generate_env_reference.py
"$PYTHON" scripts/generate_cli_reference.py
"$PYTHON" -m unittest tests.test_generate_env_reference tests.test_generate_cli_reference
"$PYTHON" scripts/check_generated_doc_drift.py
"$PYTHON" -m unittest tests.test_gate_review_wiring tests.test_prepare_gate_review
fi

if run_check cargo "Inventory prod/test split regression tests (#4394)"; then
"$PYTHON" -m unittest tests.test_giant_file_progress tests.test_inventory_giant_split tests.test_giant_deadline_entrypoints
fi

if run_check contracts "Structural Clippy allow occurrence ratchet (#4519)"; then
"$PYTHON" scripts/check_clippy_allow_ratchet.py
"$PYTHON" -m unittest tests.test_clippy_allow_ratchet
fi

if run_check contracts "API docs coverage gate (#3719)"; then
"$PYTHON" scripts/check_api_docs_coverage.py
"$PYTHON" -m unittest tests.test_api_docs_coverage
fi

if run_check cargo "Contract symbol-ref doc<->code sync gate (#4268)"; then
# Documentation references warn; unavailable inputs fail, and compilation verifies symbols.
"$PYTHON" scripts/check_contract_symbol_refs.py
"$PYTHON" -m unittest tests.test_contract_symbol_refs
fi

if run_check cargo "Agent maintenance freshness gate (warn, #1432; targeted hard gates)"; then
# Freshness and frozen descriptions warn; migration recovery content blocks.
"$PYTHON" scripts/check_agent_maintenance_docs.py --warning-only --line-count-gate \
  --migration-0093-rollout-gate
fi

if run_check contracts "Repository source shell contracts"; then
bash tests/test_doc_path_refs.sh
bash tests/test_t5_post_terminal_user_boundary_5464.sh
bash tests/test_prompt_api_routes.sh
fi

if run_check contracts "Shell test suites (tests/*.sh)"; then
# #4255: these suites existed but NOTHING executed them — `tests/**` appears in
# ci-pr.yml only as a path filter that triggers the Rust jobs. Their assertions
# had therefore never run on CI, so a shell guard could regress (or ship broken)
# while every required check stayed green. Run them here, in the job that already
# owns script-level gates.
SHELL_TESTS_FAILED=0
required_shell_suites=(
  tests/test_cluster_deploy_peer_transfer_7242.sh
  tests/test_cluster_deploy_peer_host_paths_6162.sh
  tests/test_cluster_deploy_peer_verdict_5189.sh
  tests/test_deploy_codesign_keychain_7775.sh
  tests/test_deploy_e2e_readers_gate_6577.sh
  tests/test_deploy_migration_floor_fail_forward_6090.sh
  tests/test_deploy_o_writer_rollback_guard_6325.sh
  tests/test_deploy_rollback_policies_6355.sh
  tests/test_deploy_smoke_scope.sh
  tests/test_deploy_smoke_runner_profile.sh
  tests/test_deploy_smoke_warn_scope_4511.sh
  tests/test_deploy_smoke_wedge_coverage_5244.sh
  tests/test_deploy_smoke_turn_scenarios_6561.sh
  tests/test_deploy_verdict_health_axis_6092.sh
  tests/test_required_check_mirror.sh
)
for required_suite in "${required_shell_suites[@]}"; do
  [ -f "$required_suite" ] || { echo "✗ required shell suite missing: $required_suite" >&2; SHELL_TESTS_FAILED=1; }
done
for shell_test in tests/*.sh; do
  [ -f "$shell_test" ] || continue
  case "$shell_test" in
    tests/test_doc_path_refs.sh|tests/test_t5_post_terminal_user_boundary_5464.sh|tests/test_prompt_api_routes.sh) continue ;;
  esac
  echo "--- $shell_test"
  bash "$shell_test" || SHELL_TESTS_FAILED=1
done
if [ "$SHELL_TESTS_FAILED" -ne 0 ]; then
  echo "one or more tests/*.sh suites failed" >&2
  exit 1
fi
fi

if run_check cargo "Agent maintenance freshness tests"; then
"$PYTHON" -m unittest tests.test_agent_maintenance_docs
fi

if run_check cargo "Maintainability audit tests"; then
"$PYTHON" -m unittest tests.test_audit_maintainability tests.test_module_layer_baseline_records tests.test_module_layer_measurement tests.test_module_layer_ratchet tests.test_module_layer_classification tests.test_module_layer_gate
fi

if run_check guards "Low-level accessor ratchet tests"; then
"$PYTHON" -m unittest tests.test_low_level_accessors
"$PYTHON" -m unittest tests.test_low_level_accessor_baseline
"$PYTHON" -m unittest tests.test_low_level_accessor_wiring
fi

if run_check guards "Repeated condition advisory tests"; then
"$PYTHON" -m unittest tests.test_duplicate_conditions
fi

if run_check cargo "Maintainability audit"; then
mkdir -p target
# The default stdout format is the YAML artifact; --check findings go to stderr.
"$PYTHON" scripts/audit_maintainability.py --check > target/maintainability-audit.yaml
echo "Wrote target/maintainability-audit.yaml"
fi

if run_check contracts "Landing regeneration contracts"; then
"$PYTHON" -m unittest -v tests.test_landing_regeneration
fi
