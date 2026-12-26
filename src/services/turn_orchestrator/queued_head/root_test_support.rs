use super::*;

pub const TOKEN: &str = "queued-head-s2a";
pub(super) const GENERATION: u64 = 5;

pub fn root() -> crate::config::TestRuntimeRootGuard {
    crate::config::TestRuntimeRootGuard::new()
}

pub fn run(work: impl std::future::Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(work);
}

pub fn ctx() -> QueuePersistenceContext {
    QueuePersistenceContext::new(&ProviderKind::Claude, TOKEN, None)
}

pub fn human(id: u64, author: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(author),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: GENERATION,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: vec![SourceMessageQueuedGeneration::user_instruction(
            MessageId::new(id),
            GENERATION,
        )],
        source_text_segments: Vec::new(),
        text: text.into(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: true,
        pending_uploads: Vec::new(),
    }
}

pub fn path(channel: ChannelId) -> std::path::PathBuf {
    pending_queue_file_path(&ProviderKind::Claude, TOKEN, channel).unwrap()
}

pub fn bytes(channel: ChannelId) -> Vec<u8> {
    std::fs::read(path(channel)).unwrap()
}

pub fn plant_head(
    persistence: &QueuePersistenceContext,
    channel: ChannelId,
    items: &[Intervention],
    phase: HeadPhase,
    submitted: &[Intervention],
) {
    use super::v2_types::{AttemptIdentity, AttemptSource, PreparedPayload, TargetIdentity};
    let (file, namespace) = v2_queue(persistence, channel).unwrap();
    let mut owner = v2::Owner::adopt(file, namespace).unwrap();
    let add = |owner: &mut v2::Owner, input: &Intervention| {
        let now = std::time::SystemTime::now();
        let original =
            super::super::pending_queue_persistence::pending_queue_item_from_intervention(
                input,
                channel,
                None,
                now,
                input.created_at,
            );
        assert!(owner.enqueue_fixture(&original).unwrap());
    };
    let attempt = |owner: &mut v2::Owner, input: &Intervention| {
        owner
            .reserve(
                AttemptIdentity {
                    nonce: format!("fixture-{}", input.message_id),
                    provider: persistence.provider.as_str().into(),
                    target: TargetIdentity {
                        host: "tmux".into(),
                        owner: format!("fixture-{channel}"),
                        root: "/test".into(),
                        execution_nonce: "fixture-execution".into(),
                    },
                    source: AttemptSource::Existing {
                        session_id: "fixture".into(),
                        transcript: "/test/fixture".into(),
                        file: [1, 2],
                        offset: 0,
                    },
                },
                PreparedPayload {
                    frame: input.text.clone(),
                    digest: "digest".into(),
                    attribution: serde_json::json!({}),
                    followers: Vec::new(),
                },
            )
            .unwrap()
    };
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    for input in submitted {
        add(&mut owner, input);
        let key = attempt(&mut owner, input);
        drop(owner.arm(&key, now).unwrap());
        owner.settle(&key, true, now).unwrap();
    }
    for input in items {
        add(&mut owner, input);
    }
    let key = attempt(&mut owner, &items[0]);
    if phase == HeadPhase::MayHaveSent {
        drop(owner.arm_bootstrap(&key, now).unwrap());
    } else if phase == HeadPhase::Unknown {
        drop(owner.arm(&key, now).unwrap());
        owner.settle(&key, false, now).unwrap();
    }
}

pub async fn hydrate(
    handle: &ChannelMailboxHandle,
    persistence: QueuePersistenceContext,
    channel: ChannelId,
) {
    handle
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
}

pub async fn queue(handle: &ChannelMailboxHandle) -> Vec<(u64, String)> {
    handle
        .v2_request(|slot| {
            Ok(slot
                .as_ref()
                .ok_or("no V2 owner")?
                .snapshot
                .items
                .iter()
                .map(|item| (item.message_id, item.text.clone()))
                .collect())
        })
        .await
        .unwrap()
}

impl ChannelMailboxRegistry {
    pub fn remove_fixture_for_test(&self, channel: ChannelId) {
        if let Some((_, handle)) = self.handles.remove(&channel) {
            handle.unregister(channel);
        }
    }
}
