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
    let (provider, token) = (&persistence.provider, &persistence.token_hash);
    save_channel_queue(provider, token, channel, items, None).unwrap();
    let file = pending_queue_file_path(provider, token, channel).unwrap();
    let saved = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let meta = SnapshotMeta {
        head_injection: Some(PersistedHeadInjection {
            identity: QueueIdentity::of(&items[0]),
            original: canonical_item(&items[0], channel),
            phase,
            attempt: None,
        }),
        terminal_identities: submitted.iter().map(QueueIdentity::of).collect(),
    };
    std::fs::write(file, snapshot_json(saved, Some(&meta)).unwrap()).unwrap();
}

pub async fn hydrate(handle: &ChannelMailboxHandle, persistence: QueuePersistenceContext) {
    let hydrated = handle.hydrate_pending_queue_from_disk(persistence).await;
    assert_eq!(hydrated.persistence_error, None);
}

pub async fn queue(handle: &ChannelMailboxHandle) -> Vec<(u64, String)> {
    handle
        .snapshot()
        .await
        .intervention_queue
        .into_iter()
        .map(|item| (item.message_id.get(), item.text))
        .collect()
}

impl ChannelMailboxRegistry {
    pub fn remove_fixture_for_test(&self, channel: ChannelId) {
        if let Some((_, handle)) = self.handles.remove(&channel) {
            handle.unregister(channel);
        }
    }
}
