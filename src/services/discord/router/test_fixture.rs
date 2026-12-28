pub use super::ports::ROUTER_PORTS;
use crate::services::discord::SharedData;
use crate::services::discord::catch_up::RUNTIME_PORTS;
use crate::services::discord::shared_data::make_shared_data_for_tests_with_ports;
use std::sync::{Arc, atomic::AtomicUsize};

pub fn queued_intervention(
    id: u64,
    text: impl Into<String>,
) -> crate::services::turn_orchestrator::Intervention {
    use crate::services::turn_orchestrator::test_support::queue_input;
    queue_input(id, 7, 1, text, std::time::Instant::now)
}

pub fn make_shared_data_for_tests() -> Arc<SharedData> {
    make_shared_data_for_tests_with_storage(None)
}

pub fn make_shared_data_for_tests_with_storage(pg_pool: Option<sqlx::PgPool>) -> Arc<SharedData> {
    make_shared_data_for_tests_with_barrier(pg_pool, Arc::new(AtomicUsize::new(0)))
}

pub fn make_shared_data_for_tests_with_barrier(
    pg_pool: Option<sqlx::PgPool>,
    shutdown_remaining: Arc<AtomicUsize>,
) -> Arc<SharedData> {
    make_shared_data_for_tests_with_ports(pg_pool, shutdown_remaining, ROUTER_PORTS, RUNTIME_PORTS)
}

#[cfg(unix)]
pub struct StoredRuntime {
    authority: crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot,
    base: std::path::PathBuf,
}

#[cfg(unix)]
impl StoredRuntime {
    pub fn at(root: &std::path::Path) -> Self {
        let base = root.canonicalize().unwrap();
        let authority =
            adk_runtime::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
        Self { authority, base }
    }

    pub fn attach(&self, shared: &SharedData) {
        use crate::services::discord::shared_state::ChannelOwners;
        use crate::services::turn_orchestrator::native_settlement::boot::ActivationRoot;
        let namespace = format!("{}/{}", shared.provider.as_str(), shared.token_hash);
        let root = ActivationRoot::activate(&self.authority, &self.base, &namespace).unwrap();
        let owners = ChannelOwners::new(root).unwrap();
        assert!(shared.restart.native_channel_owners.set(owners).is_ok());
    }

    pub async fn restart(&self, previous: Arc<SharedData>) -> Arc<SharedData> {
        use crate::test_support::wait::{WAIT_CAP, poll_within};
        let mut next = make_shared_data_for_tests_with_storage(previous.pg_pool.clone());
        let data = Arc::get_mut(&mut next).unwrap();
        data.provider = previous.provider.clone();
        data.token_hash = previous.token_hash.clone();
        let mut previous =
            Some(previous).filter(|old| old.restart.native_channel_owners.get().is_some());
        poll_within(
            async || {
                previous = previous.take().and_then(|old| Arc::try_unwrap(old).err());
                previous.as_ref().map_or(Ok(()), |old| {
                    Err(format!("predecessor SharedData strong references (including rig): {}", Arc::strong_count(old)))
                })
            },
            WAIT_CAP,
            "stored runtime predecessor release (inspect live-turn notice, reaction drain, registry)",
        ).await.unwrap();
        self.attach(&next);
        next
    }
}

#[cfg(unix)]
pub fn intake_request(
    channel: u64,
    message: u64,
) -> crate::services::cluster::intake_turn::IntakeRequest {
    use crate::domain::ids::{ChannelId, MessageId, UserId};
    use crate::services::cluster::intake_turn::{IntakeRequest, TurnKind};
    IntakeRequest {
        intake_outbox_id: None,
        channel_id: ChannelId::new(channel),
        user_msg_id: MessageId::new(message),
        source_message_ids: vec![],
        request_owner: UserId::new(7),
        request_owner_name: "author".into(),
        user_text: "raw\r\n_ WIP literal".into(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: Some("raw quote".into()),
        has_reply_boundary: true,
        dm_hint: None,
        turn_kind: TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: true,
    }
}
