use std::future::Future;
use std::time::Duration;

use tokio::time::{Instant, error::Elapsed, timeout_at};

use crate::services::health_diagnostics::{self, HealthKvMeta, MailboxSessions, SessionLookups};

use super::AppState;
use super::runtime_profile::cluster_standby_without_gateway;

pub(super) const HEALTH_DB_BUDGET: Duration = Duration::from_millis(1_500);

pub(super) fn deadline() -> Instant {
    Instant::now() + HEALTH_DB_BUDGET
}

enum Late<T> {
    Done(T),
    Elapsed,
    NotStarted,
}

async fn late<T>(deadline: Instant, read: impl Future<Output = T>) -> Late<T> {
    if Instant::now() >= deadline {
        return Late::NotStarted;
    }
    match timeout_at(deadline, read).await {
        Ok(value) => Late::Done(value),
        Err(_) => Late::Elapsed,
    }
}

pub(super) struct Initial {
    pub(super) server_up: Option<bool>,
    pub(super) kv: Result<Option<HealthKvMeta>, Elapsed>,
}

impl Initial {
    pub(super) fn from_recipient_lookup(elapsed: Duration) -> Self {
        Self {
            server_up: (elapsed < HEALTH_DB_BUDGET).then_some(true),
            kv: Ok(None),
        }
    }
}

pub(super) async fn read_initial_alongside<T>(
    state: &AppState,
    deadline: Instant,
    alongside: impl Future<Output = T>,
) -> (Initial, T) {
    let pool = state.pg_pool_ref();
    let (server_up, kv, alongside) = tokio::join!(
        timeout_at(deadline, health_diagnostics::probe_server_up(pool)),
        timeout_at(deadline, health_diagnostics::load_health_kv_meta(pool)),
        alongside,
    );
    let initial = Initial {
        server_up: server_up.ok(),
        kv,
    };
    (initial, alongside)
}

pub(super) struct LateReads {
    pub(super) sessions: Option<MailboxSessions>,
    pub(super) standby_without_gateway: bool,
    pub(super) timed_out: bool,
}

pub(super) async fn read_late(
    pool: Option<&sqlx::PgPool>,
    config: &crate::config::Config,
    detailed: bool,
    json: &serde_json::Value,
    deadline: Instant,
) -> LateReads {
    let channels = if detailed {
        health_diagnostics::mailbox_session_channels(json)
    } else {
        Vec::new()
    };
    let reasons = json["degraded_reasons"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let sessions = async {
        if channels.is_empty() {
            return Late::Done(SessionLookups::new());
        }
        late(
            deadline,
            health_diagnostics::load_mailbox_session_states(pool, &channels),
        )
        .await
    };
    let standby = late(
        deadline,
        cluster_standby_without_gateway(pool, &config.cluster, reasons),
    );
    let (sessions, standby) = tokio::join!(sessions, standby);
    let unmeasured = |message: &str| {
        channels
            .iter()
            .map(|channel| (*channel, Err(message.to_string())))
            .collect::<SessionLookups>()
    };
    let timed_out = matches!(&sessions, Late::Elapsed) || matches!(&standby, Late::Elapsed);
    let not_started = matches!(sessions, Late::NotStarted);
    let lookups = match sessions {
        Late::Done(lookups) => lookups,
        Late::Elapsed => unmeasured("health deadline elapsed during session lookup"),
        Late::NotStarted => unmeasured("health deadline elapsed before session lookup"),
    };
    let sessions = MailboxSessions {
        lookups,
        not_started,
    };
    let standby_without_gateway = match standby {
        Late::Done(standby) => standby,
        Late::Elapsed | Late::NotStarted => false,
    };
    LateReads {
        sessions: detailed.then_some(sessions),
        standby_without_gateway,
        timed_out,
    }
}
