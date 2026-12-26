#!/usr/bin/env bash
set -uo pipefail

if [ -n "${AGENTDESK_REPO_ROOT+x}" ]; then echo "ERROR: AGENTDESK_REPO_ROOT is not honored; the runner validates only the checkout that contains it" >&2; exit 1; fi
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# The first cargo below starts the job's sccache server. Its idle timer resets only on new
# requests, so the long Windows lib-test rustc must not run against the 600s default.
export SCCACHE_IDLE_TIMEOUT="${SCCACHE_IDLE_TIMEOUT:-0}"
readonly engine="$root/scripts/exact_rust_test_proof.py"
if command -v python3 >/dev/null 2>&1; then
  interpreter=python3
elif command -v python >/dev/null 2>&1; then
  interpreter=python
else
  echo "ERROR: exact Rust proof requires python3 or python >= 3.11" >&2; exit 86
fi
if ! "$interpreter" -c 'import sys; raise SystemExit(sys.version_info < (3, 11))'; then
  echo "ERROR: exact Rust proof interpreter must be >= 3.11" >&2; exit 87
fi
readonly interpreter
status=0
readonly runtime_store="src/services/discord/runtime_store.rs"
# adk-runtime declares `services::discord` inline, so its gate is the `mod runtime_store;` line itself.
"$interpreter" "$engine" run --repo-root "$root" --platform windows \
  --pass-prefix DIR_FSYNC_WINDOWS_TARGET --package adk-runtime src/adk_runtime_lib.rs \
  --gate discord src/adk_runtime_lib.rs runtime_store "$runtime_store" required \
  --owner runtime_store discord src/adk_runtime_lib.rs runtime_store "$runtime_store" \
    services::discord::runtime_store::windows_contract::tests required \
  --owner-id runtime_store \
    services::discord::runtime_store::windows_contract::tests::windows_parent_dir_sync_succeeds_without_flushing \
  || status=$?
# The CLI parse test pins the Windows 1 MiB default main-thread stack contract on Windows debug.
cargo nextest run --workspace --lib --profile ci --no-tests fail \
  -E 'test(=cli::args::tests::cli_parse_fits_in_the_windows_default_main_thread_stack) | test(=runtime_layout::skill_sync::provider_sync_tests::windows_link_removal_preserves_live_targets_and_removes_dangling_links) | test(=db::dispatched_sessions::hosted_execution::record::tests::only_an_agy_relay_execution_is_bound_without_a_host_location) | test(=services::tui_o::store::agy_delivery::tests::the_recorded_journal_opens_and_replaces_on_every_platform) | test(=services::tui_o::writer::agy_delivery::agy_delivery_tests::restart_between_a_post_and_its_receipt_commit_does_not_post_again) | test(=services::discord::turn_finalizer::writer_completion::agy_delivery_owner_tests::agy_completion_after_a_posted_reply_commits_once_across_a_restart) | test(=services::discord::runtime_bootstrap::queued_recovery::native_input::agy_boot_tests::a_failed_native_write_holds_agy_input_until_a_write_succeeds)' \
  || { rc=$?; [ "$status" -ne 0 ] || status=$rc; }
exit "$status"
