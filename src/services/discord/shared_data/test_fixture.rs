use std::sync::{Arc, atomic::AtomicUsize};

use super::super::shared_state::{RouterPorts, RuntimePorts};
use super::{SharedData, make_shared_data_for_tests_with_ports};

fn unexpected_port(port: &str) -> ! {
    use std::io::Write as _;

    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(stderr, "DL_PORT_CALL {port}");
    std::process::abort()
}

pub(in crate::services::discord) const ROUTER_PORTS: RouterPorts = RouterPorts {
    #[cfg(unix)]
    owner_wake: |_, _| unexpected_port("owner_wake"),
    checkpoint_waits: |_| unexpected_port("checkpoint_waits"),
    promote_readiness_blocked: |_, _, _| unexpected_port("promote_readiness_blocked"),
    admit_and_finish_queued: |_, _, _| unexpected_port("admit_and_finish_queued"),
    start_exact_retry: |_, _, _, _| unexpected_port("start_exact_retry"),
    defer_promoted_dispatch: |_, _, _, _, _| unexpected_port("defer_promoted_dispatch"),
    queued_head_inject_covers: |_, _| unexpected_port("queued_head_inject_covers"),
    queued_head_ready: |_, _| unexpected_port("queued_head_ready"),
    inject_queued_head: |_, _, _, _, _| unexpected_port("inject_queued_head"),
    owned_original: |_, _, _, _| unexpected_port("owned_original"),
    #[cfg(unix)]
    capture_dormant_partial: |_, _, _| unexpected_port("capture_dormant_partial"),
    #[cfg(unix)]
    attach_restarted_herdr_source: |_, _, _, _| unexpected_port("attach_restarted_herdr_source"),
    #[cfg(unix)]
    rehydrate_codex_rollout: |_, _, _| unexpected_port("rehydrate_codex_rollout"),
    #[cfg(unix)]
    other_session_claimed_claude_transcripts: |_, _| {
        unexpected_port("other_session_claimed_claude_transcripts")
    },
    #[cfg(unix)]
    resolve_rehydrated_claude_channel: |_| unexpected_port("resolve_rehydrated_claude_channel"),
    #[cfg(unix)]
    claude_tui_launch_context: |_| unexpected_port("claude_tui_launch_context"),
    #[cfg(unix)]
    owner_start_session_key: |_, _, _| unexpected_port("owner_start_session_key"),
};

pub(in crate::services::discord) const RUNTIME_PORTS: RuntimePorts = RuntimePorts {
    catch_up_retry_sweep: |_, _, _, _| unexpected_port("catch_up_retry_sweep"),
    announce_restart: |_| unexpected_port("announce_restart"),
    clear_restart_report: |_, _, _| unexpected_port("clear_restart_report"),
    clear_restart_report_for_orphan: |_, _| unexpected_port("clear_restart_report_for_orphan"),
    load_restart_report: |_, _| unexpected_port("load_restart_report"),
    clear_loaded_restart_report: |_| unexpected_port("clear_loaded_restart_report"),
    idle_tmux_repair_ready_for_input:
        super::super::destructive_cancel_gate::idle_tmux_readiness::idle_tmux_repair_ready_for_input,
    #[cfg(unix)]
    consent_endpoint: super::super::recovery_engine::consent_endpoint::endpoint,
};

pub(crate) fn make_shared_data_for_tests() -> Arc<SharedData> {
    make_shared_data_for_tests_with_storage(None)
}

pub(crate) fn make_shared_data_for_tests_with_storage(
    pg_pool: Option<sqlx::PgPool>,
) -> Arc<SharedData> {
    make_shared_data_for_tests_with_barrier(pg_pool, Arc::new(AtomicUsize::new(0)))
}

pub(in crate::services) fn make_shared_data_for_tests_with_barrier(
    pg_pool: Option<sqlx::PgPool>,
    shutdown_remaining: Arc<AtomicUsize>,
) -> Arc<SharedData> {
    make_shared_data_for_tests_with_ports(pg_pool, shutdown_remaining, ROUTER_PORTS, RUNTIME_PORTS)
}

const _: fn() -> Arc<SharedData> = make_shared_data_for_tests;
