use super::*;
use crate::services::discord::outbound::completed_turn_ledger;
use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, SourceMessageQueuedGeneration};

const HANDOFF_BODY: &str = "[family-counsel → project-agentdesk 핸드오프] 제안 수용";

struct ScopedRuntimeRoot {
    _lock: std::sync::MutexGuard<'static, ()>,
    temp: tempfile::TempDir,
    prev: Option<std::ffi::OsString>,
}

impl Drop for ScopedRuntimeRoot {
    fn drop(&mut self) {
        unsafe {
            match self.prev.take() {
                Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
            }
        }
    }
}

fn scoped_runtime_root() -> ScopedRuntimeRoot {
    let lock = crate::config::shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let prev = std::env::var_os("AGENTDESK_ROOT_DIR");
    let temp = tempfile::tempdir().expect("temp runtime root");
    unsafe { std::env::set_var("AGENTDESK_ROOT_DIR", temp.path()) };
    ScopedRuntimeRoot {
        _lock: lock,
        temp,
        prev,
    }
}

fn queued(id: u64, text: &str) -> Intervention {
    Intervention {
        author_id: UserId::new(7),
        author_is_bot: true,
        message_id: MessageId::new(id),
        queued_generation: crate::services::discord::runtime_store::process_generation(),
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: vec![SourceMessageQueuedGeneration::new(
            MessageId::new(id),
            crate::services::discord::runtime_store::process_generation(),
        )],
        source_text_segments: Vec::new(),
        text: text.to_string(),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}

async fn enqueue(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    item: Intervention,
) -> ChannelMailboxHandle {
    let mailbox = shared.mailbox(channel);
    mailbox
        .v2_ensure_channel(
            &shared.queue_persistence_context(&ProviderKind::Claude),
            channel,
        )
        .await
        .unwrap();
    let original =
        input_owner::ingress::original(&ProviderKind::Claude, channel, None, &item).unwrap();
    assert!(matches!(
        original.admit(&mailbox).await,
        input_owner::admission::Admission::Accepted(_)
    ));
    mailbox
}

async fn front(mailbox: &ChannelMailboxHandle) -> Option<Intervention> {
    mailbox
        .v2_request(|slot| {
            Ok(slot.as_ref().unwrap().front().map(|front| {
                pending_queue_item_to_intervention(
                    front.1,
                    std::time::SystemTime::now(),
                    std::time::Instant::now(),
                )
            }))
        })
        .await
        .unwrap()
}

async fn actor_take(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    mailbox: &ChannelMailboxHandle,
) -> Option<Intervention> {
    if mailbox.has_blocking_active_turn().await.unwrap() {
        return None;
    }
    let front = mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            let Some(front) = owner.front() else {
                return Ok(None);
            };
            assert!(owner.grant_front(&front)?);
            Ok(owner.claim_turn(front.1.message_id, &front))
        })
        .await
        .unwrap()?;
    let started = mailbox
        .try_start_owner_front(
            (Arc::new(CancelToken::new()), UserId::new(front.1.author_id)),
            front.clone(),
            shared.queue_persistence_context(&ProviderKind::Claude),
        )
        .await;
    assert!(started.started);
    let original = front.1.clone();
    mailbox
        .v2_request(move |slot| {
            let owner = slot.as_mut().unwrap();
            owner
                .hand_off_claimed((&front, owner.claim_number()), 0)
                .map_err(String::from)
        })
        .await
        .unwrap();
    Some(pending_queue_item_to_intervention(
        original,
        std::time::SystemTime::now(),
        std::time::Instant::now(),
    ))
}

fn disk_queue_ids(shared: &SharedData, channel: ChannelId) -> Vec<u64> {
    let (path, _) = crate::services::turn_orchestrator::v2_queue(
        &shared.queue_persistence_context(&ProviderKind::Claude),
        channel,
    )
    .unwrap();
    let disk: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    disk["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["message_id"].as_u64().unwrap())
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn released_mailbox_delivers_a_same_body_new_id() {
    let _root = scoped_runtime_root();
    let shared = make_shared_data_for_tests();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(6_288_100);
    let handoff = MessageId::new(1_000_000_006_288_102);
    let occupant = MessageId::new(1_000_000_006_288_101);
    let token = Arc::new(CancelToken::new());
    assert!(mailbox_try_start_turn(&shared, channel, token, UserId::new(1), occupant).await);
    let mailbox = enqueue(&shared, channel, queued(handoff.get(), HANDOFF_BODY)).await;
    assert!(actor_take(&shared, channel, &mailbox).await.is_none());
    assert_eq!(disk_queue_ids(&shared, channel), [handoff.get()]);
    mailbox_finish_turn(&shared, &provider, channel).await;
    let first = actor_take(&shared, channel, &mailbox).await.unwrap();
    assert_eq!(
        (first.message_id, first.text.as_str()),
        (handoff, HANDOFF_BODY)
    );
    mailbox_finish_turn(&shared, &provider, channel).await;
    assert!(disk_queue_ids(&shared, channel).is_empty());

    let fresh = MessageId::new(1_000_000_006_288_103);
    enqueue(&shared, channel, queued(fresh.get(), HANDOFF_BODY)).await;
    let delivered = actor_take(&shared, channel, &mailbox).await.unwrap();
    assert_eq!(delivered.message_id, fresh);
    assert_eq!(delivered.text, HANDOFF_BODY);
    assert!(disk_queue_ids(&shared, channel).is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn absent_or_unreadable_ledger_settles_nothing() {
    let root = scoped_runtime_root();
    let provider = ProviderKind::Claude;
    let absent = 6_288_400;
    let corrupt = 6_288_410;
    let path = root
        .temp
        .path()
        .join("runtime/discord_completed_turn_ledger/claude")
        .join(format!("{corrupt}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"{").unwrap();
    for channel in [absent, corrupt] {
        assert!(completed_turn_ledger::read_ledger(&provider, channel).is_none());
        assert!(completed_turn_ledger::settled_user_msg_ids(&provider, channel).is_empty());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn clock_sample_preserves_original_source_time() {
    for human in [false, true] {
        let _root = scoped_runtime_root();
        let shared = make_shared_data_for_tests();
        let channel = ChannelId::new(6_289_900);
        let h = 1_000_000_006_289_901;
        let mut item = queued(h, "new episode");
        item.source_message_queued_generations = vec![if human {
            SourceMessageQueuedGeneration::user_instruction(
                MessageId::new(h),
                item.queued_generation,
            )
        } else {
            SourceMessageQueuedGeneration::new(MessageId::new(h), item.queued_generation)
        }];
        let source_time = Some(1_700_000_000_000_001);
        item.source_message_queued_generations[0].enqueued_at_epoch_us = source_time;
        let called = std::rc::Rc::new(std::cell::Cell::new(false));
        let hook_called = called.clone();
        Intervention::source_clock_sample_hook_for_tests(move || hook_called.set(true));
        let mailbox = enqueue(&shared, channel, item).await;
        assert!(called.get());
        let dispatched = front(&mailbox).await.unwrap();
        assert_eq!(dispatched.message_id.get(), h);
        assert_eq!(
            dispatched.source_message_queued_generations[0].enqueued_at_epoch_us,
            source_time
        );
    }
}
