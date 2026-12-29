#[path = "state/legacy_state.rs"]
pub(crate) mod legacy_state;
#[path = "state/session.rs"]
pub mod session;

use std::{ops::Deref, sync::Arc};

use self::legacy_state::LegacyState;
use crate::domain::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;

pub struct EngineRuntime {
    legacy: LegacyState,
    pub mailboxes: ChannelMailboxRegistry,
    pub skills_cache: tokio::sync::RwLock<Vec<(String, String)>>,
    pub last_turn_at: std::sync::Mutex<Option<String>>,
    pub provider: ProviderKind,
    pub api_port: u16,
    pub pg_pool: Option<sqlx::PgPool>,
}

impl EngineRuntime {
    pub fn new(
        provider: ProviderKind,
        api_port: u16,
        pg_pool: Option<sqlx::PgPool>,
        initial_skills: Vec<(String, String)>,
        session_storage: impl FnOnce() -> (
            tokio::sync::Mutex<session::CoreState>,
            ChannelMailboxRegistry,
        ),
    ) -> Arc<Self> {
        let session_transition_locks = Default::default();
        let skills_cache = tokio::sync::RwLock::new(initial_skills);
        let last_turn_at = std::sync::Mutex::new(None);
        let (core, mailboxes) = session_storage();
        Arc::new(Self {
            legacy: LegacyState {
                session_transition_locks,
                core,
            },
            mailboxes,
            skills_cache,
            last_turn_at,
            provider,
            api_port,
            pg_pool,
        })
    }
}

impl Deref for EngineRuntime {
    type Target = LegacyState;

    fn deref(&self) -> &Self::Target {
        &self.legacy
    }
}
