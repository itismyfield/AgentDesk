macro_rules! stored_labels {
    (
        $(#[$attr:meta])*
        pub enum $name:ident { $($variant:ident => $label:literal),+ $(,)? }
        $vis:vis fn $parse:ident;
        $($as_str:tt)+
    ) => {
        enum_labels!(
            $(#[$attr])*
            pub enum $name { $($variant => $label,)+ }
            $($as_str)+
        );

        impl $name {
            $vis fn $parse(raw: &str) -> Option<Self> {
                match raw {
                    $($label => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}
pub(crate) use stored_labels;

pub mod agent_read;
pub mod agents;
pub mod calendar;
pub mod campaigns;
pub(crate) mod channel_custody_lock;
pub mod channel_home_preferences;
pub mod chat_cards;
pub mod dashboard_users;
pub mod decision_forums;
pub mod decisions;
#[cfg(test)]
mod discarded_tx_result_scan_tests;
pub mod discord_audit;
#[cfg(any(test, feature = "test-support"))]
#[path = "dispatch_test_db_tests.rs"]
pub mod dispatch_test_db;
#[path = "dispatched_sessions/canonical_identity.rs"]
pub mod dispatched_session_canonical_identity;
pub mod dispatched_sessions;
#[cfg(any(test, feature = "test-support"))]
mod fixture_target;
pub mod global_stop;
pub mod imsg_reply;
pub mod intake_outbox;
pub mod intake_outbox_delivery_proof;
pub(crate) mod intake_outbox_dispatch_stamp;
pub mod intake_outbox_open_status;
pub mod intake_outbox_status;
pub mod integration_sync;
pub mod message_outbox;
pub mod mobile_devices;
pub mod my_tasks;
pub mod o_channel_activation;
#[cfg(any(test, feature = "test-support"))]
#[path = "../services/health_diagnostics/pg_wire_proxy_tests.rs"]
pub mod pg_wire_proxy;
pub mod postgres;
pub mod projects;
pub mod prompt_manifests;
pub use adk_store::provider_session_prompts;
pub mod relay_dead_letter;
pub mod replay_disposition;
pub mod session_agent_resolution;
pub mod session_evidence;
pub mod session_status;
pub mod session_transcripts;
#[cfg(any(test, feature = "test-support"))]
#[path = "test_support/status_check.rs"]
pub mod status_check_test_support;
#[cfg(any(test, feature = "test-support"))]
pub mod test_postgres_db;
pub(crate) mod timestamps;
pub mod turns;
pub mod user_sessions;

pub(crate) fn normalized_opt(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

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
