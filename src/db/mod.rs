pub mod agent_read;
pub mod agents;
pub mod auto_queue;
pub(crate) mod automation_candidate_card_program;
pub mod automation_candidates;
pub mod campaigns;
pub use adk_store::cancel_tombstones;
pub(crate) mod channel_custody_lock;
pub mod channel_home_preferences;
pub mod decision_forums;
pub mod decisions;
#[cfg(test)]
mod discarded_tx_result_scan_tests;
pub mod discord_audit;
pub mod dispatch_semaphores;
#[cfg(any(test, feature = "test-support"))]
#[path = "dispatch_test_db_tests.rs"]
pub mod dispatch_test_db;
#[path = "dispatched_sessions/canonical_identity.rs"]
pub mod dispatched_session_canonical_identity;
#[path = "dispatched_sessions/rebind_override.rs"]
pub mod dispatched_session_rebind_override;
pub mod dispatched_sessions;
pub mod dispatches;
#[cfg(any(test, feature = "test-support"))]
mod fixture_target;
pub mod idempotency;
pub mod imsg_reply;
pub mod intake_outbox;
pub mod intake_outbox_delivery_proof;
pub(crate) mod intake_outbox_dispatch_stamp;
pub mod intake_outbox_dispatched_audit;
pub mod intake_outbox_force_fail;
pub mod intake_outbox_open_status;
pub mod intake_outbox_status;
pub mod kanban;
pub mod kanban_cards;
pub(crate) mod message_outbox;
pub mod o_channel_activation;
// Stays at its allowlisted path: its forwarding loop waits on a channel without a cap.
#[cfg(any(test, feature = "test-support"))]
#[path = "../services/health_diagnostics/pg_wire_proxy_tests.rs"]
pub mod pg_wire_proxy;
pub mod postgres;
pub mod prompt_manifests;
pub use adk_store::provider_session_prompts;
pub mod relay_dead_letter;
pub mod replay_disposition;
#[cfg(test)]
mod rust_sql_schema_pg_tests;
pub mod scheduled_messages;
pub mod search;
pub mod server_campaigns;
pub mod session_agent_resolution;
pub mod session_evidence;
pub mod session_observability;
pub mod session_status;
pub mod session_transcripts;
#[cfg(any(test, feature = "test-support"))]
#[path = "test_support/status_check.rs"]
pub mod status_check_test_support;
#[cfg(any(test, feature = "test-support"))]
pub mod test_postgres_db;
pub(crate) mod timestamps;
pub mod transcript_rotation_requests;
pub mod turns;

/// A PostgreSQL observation can be repeated after pool, transport, or timeout failures.
pub fn retryable_pg_read(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed
    ) || error
        .as_database_error()
        .and_then(|error| error.code())
        .is_some_and(|code| {
            code.starts_with("08")
                || matches!(
                    code.as_ref(),
                    "55P03" | "57014" | "57P01" | "57P02" | "57P03"
                )
        })
}
