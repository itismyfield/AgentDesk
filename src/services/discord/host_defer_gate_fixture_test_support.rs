use crate::services::session_host;

use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use crate::db::dispatched_sessions::hosted_execution::test_support::{owner, pending, wire};
use crate::services::discord::host_key_derivation::test_support::seed_row;
use crate::services::discord::host_teardown_gate::test_support::{Stored, seed};
use crate::services::discord::{DiscordSession, SharedData};
use crate::services::provider::ProviderKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    Stored(Stored),
    Conflict,
}

impl Case {
    pub const ALL: [Self; 7] = [
        Self::Stored(Stored::Legacy),
        Self::Stored(Stored::Hosted),
        Self::Stored(Stored::Future),
        Self::Stored(Stored::Missing),
        Self::Stored(Stored::MissingHostedMarker),
        Self::Stored(Stored::LegacyHostedMarker),
        Self::Conflict,
    ];

    pub async fn seed(self, pool: &PgPool, key: &str, tmux_name: &str, channel_id: u64) {
        match self {
            Self::Stored(stored) => seed(pool, key, tmux_name, channel_id, stored).await,
            Self::Conflict => {
                let foreign = wire(&pending(&owner("1"), "n9"));
                crate::db::dispatched_sessions::hosted_execution::test_support::seed_session_row_keyed(pool, key, channel_id, Some(foreign)).await;
            }
        }
    }
}

pub async fn postgres() -> (crate::db::test_postgres_db::TestPostgresDb, PgPool) {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    (db, pool)
}

pub fn isolated_runtime_root() -> crate::config::TestRuntimeRootGuard {
    crate::config::TestRuntimeRootGuard::new()
}

pub async fn map_channel(shared: &SharedData, channel: ChannelId, channel_name: &str) {
    let session = DiscordSession {
        session_id: None,
        memento_context_loaded: false,
        selector_generation: 0,
        memento_reflected: false,
        current_path: None,
        history: Vec::new(),
        pending_uploads: Vec::new(),
        cleared: false,
        channel_id: Some(channel.get()),
        channel_name: Some(channel_name.to_string()),
        category_name: None,
        last_active: tokio::time::Instant::now(),
        worktree: None,
        born_generation: shared.restart.current_generation,
    };
    shared.core.lock().await.sessions.insert(channel, session);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Nameless {
    Legacy,
    Hosted,
    Future,
    Missing,
    LegacyHostedMarker,
    TwoRows,
    HostedKeyOnly,
}

impl Nameless {
    pub const ALL: [Self; 6] = [
        Self::Legacy,
        Self::Hosted,
        Self::Future,
        Self::Missing,
        Self::LegacyHostedMarker,
        Self::TwoRows,
    ];

    pub async fn seed(self, pool: &PgPool, hash: &str, other: &str, channel: u64, tmux_name: &str) {
        use crate::db::dispatched_sessions::hosted_execution::HostedState;
        use crate::db::dispatched_sessions::hosted_execution::test_support::{
            future_schema, record,
        };
        let build = crate::services::discord::adk_session::build_namespaced_session_key;
        let mut row_owner = owner(&channel.to_string());
        row_owner.discord_token_hash = hash.to_string();
        let raw = match self {
            Self::Hosted | Self::HostedKeyOnly => {
                Some(wire(&record(&row_owner, "n1", HostedState::Bound)))
            }
            Self::Future => Some(future_schema(&row_owner)),
            _ => None,
        };
        let key = |hash: &str| build(hash, &ProviderKind::Claude, tmux_name);
        let identity = (self != Self::HostedKeyOnly).then_some(hash);
        if self != Self::Missing {
            seed_row(pool, "claude", identity, &key(hash), channel, raw).await;
        }
        if self == Self::TwoRows {
            seed_row(pool, "claude", Some(other), &key(other), channel, None).await;
        }
        if self == Self::LegacyHostedMarker {
            let marker = session_host::session_temp_path(tmux_name, "host_kind");
            std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
            std::fs::write(marker, "herdr_core").unwrap();
        }
    }
}
