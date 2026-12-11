pub(crate) mod legacy_state;
pub mod session;

use std::{ops::Deref, sync::Arc};

use self::legacy_state::LegacyState;
use super::relay_state;
use crate::domain::provider::ProviderKind;
use crate::services::turn_orchestrator::ChannelMailboxRegistry;

pub struct PolicyRuntime {
    pub engine: Option<crate::engine::PolicyEngine>,
}

pub struct EngineRuntime {
    legacy: LegacyState,
    pub mailboxes: ChannelMailboxRegistry,
    pub watcher_registry: Arc<relay_state::RegistryState>,
    pub skills_cache: tokio::sync::RwLock<Vec<(String, String)>>,
    pub last_turn_at: std::sync::Mutex<Option<String>>,
    pub provider: ProviderKind,
    pub api_port: u16,
    pub pg_pool: Option<sqlx::PgPool>,
    pub policy: PolicyRuntime,
}

impl EngineRuntime {
    pub fn new(
        provider: ProviderKind,
        api_port: u16,
        pg_pool: Option<sqlx::PgPool>,
        policy: PolicyRuntime,
        initial_skills: Vec<(String, String)>,
        session_storage: impl FnOnce() -> (
            tokio::sync::Mutex<session::CoreState>,
            ChannelMailboxRegistry,
            Arc<relay_state::RegistryState>,
        ),
    ) -> Arc<Self> {
        let session_transition_locks = Default::default();
        let turn_start_times = Default::default();
        let skills_cache = tokio::sync::RwLock::new(initial_skills);
        let last_turn_at = std::sync::Mutex::new(None);
        let (core, mailboxes, watcher_registry) = session_storage();
        let runtime = Arc::new(Self {
            legacy: LegacyState {
                session_transition_locks,
                turn_start_times,
                core,
            },
            mailboxes,
            watcher_registry,
            skills_cache,
            last_turn_at,
            provider,
            api_port,
            pg_pool,
            policy,
        });
        #[cfg(any(test, feature = "test-support"))]
        ALLOCATIONS.with(|slot| {
            if let Some(records) = slot.borrow().as_ref() {
                records.borrow_mut().push(Arc::downgrade(&runtime));
            }
        });
        runtime
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn record_allocations_for_tests() -> AllocationRecorder {
        let records: AllocationLog = Default::default();
        ALLOCATIONS.with(|slot| {
            let mut slot = slot.borrow_mut();
            assert!(slot.is_none(), "allocation recording cannot nest");
            *slot = Some(std::rc::Rc::clone(&records));
        });
        AllocationRecorder { records }
    }
}

impl Deref for EngineRuntime {
    type Target = LegacyState;

    fn deref(&self) -> &Self::Target {
        &self.legacy
    }
}

#[cfg(any(test, feature = "test-support"))]
type AllocationLog = std::rc::Rc<std::cell::RefCell<Vec<std::sync::Weak<EngineRuntime>>>>;

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    static ALLOCATIONS: std::cell::RefCell<Option<AllocationLog>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-support"))]
pub struct AllocationRecorder {
    records: AllocationLog,
}

#[cfg(any(test, feature = "test-support"))]
impl AllocationRecorder {
    pub fn finish(self) -> Vec<std::sync::Weak<EngineRuntime>> {
        self.records.take()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for AllocationRecorder {
    fn drop(&mut self) {
        ALLOCATIONS.with(|slot| drop(slot.take()));
    }
}
