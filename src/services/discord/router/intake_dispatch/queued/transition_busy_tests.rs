use super::*;
use crate::services::discord::router::{IntakeExecution, message_handler::IntakeDeps};
use crate::services::discord::{self as discord, DiscordSession, SharedData, queue_dispatch};
use crate::services::turn_orchestrator::{
    InterventionMode, SourceMessageQueuedGeneration, SourceMessageTextSegment,
};
use poise::serenity_prelude::{self as serenity, ChannelId, MessageId, UserId};
use std::{
    cell::RefCell,
    sync::Arc,
    time::{Duration, Instant},
};

struct UploadHook {
    channel: ChannelId,
    entered: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}
thread_local! { static UPLOAD_TAKE: RefCell<Option<UploadHook>> = const { RefCell::new(None) }; }
pub(in crate::services::discord::router) struct UploadTakeProbe(ChannelId);

impl UploadTakeProbe {
    pub(in crate::services::discord::router) fn pause(
        self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        pause_upload_take(self.0)
    }
}

pub(in crate::services::discord::router) async fn after_upload_take(
    channel: ChannelId,
) -> UploadTakeProbe {
    let hook = UPLOAD_TAKE.with(|slot| {
        if slot
            .borrow()
            .as_ref()
            .is_some_and(|hook| hook.channel == channel)
        {
            slot.borrow_mut().take()
        } else {
            None
        }
    });
    if let Some(hook) = hook {
        hook.entered.send(()).unwrap();
        hook.release.await.unwrap();
    }
    UploadTakeProbe(channel)
}
fn pause_upload_take(
    channel: ChannelId,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (entered, observed) = tokio::sync::oneshot::channel();
    let (resume, release) = tokio::sync::oneshot::channel();
    UPLOAD_TAKE.with(|slot| {
        *slot.borrow_mut() = Some(UploadHook {
            channel,
            entered,
            release,
        })
    });
    (observed, resume)
}
fn item(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(1),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 7,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: vec![SourceMessageQueuedGeneration {
            message_id: MessageId::new(id),
            queued_generation: 7,
            enqueued_at_epoch_us: Some(123456),
            preserve_on_cancel: true,
            route: None,
            origin: None,
            origin_id: None,
        }],
        source_text_segments: vec![SourceMessageTextSegment {
            message_id: MessageId::new(id),
            text: format!("body {id}"),
        }],
        text: format!("body {id}"),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}
fn session(path: &std::path::Path) -> DiscordSession {
    DiscordSession {
        session_id: Some("r1-session".into()),
        memento_context_loaded: false,
        memento_reflected: false,
        current_path: Some(path.display().to_string()),
        history: Vec::new(),
        pending_uploads: vec!["U".into()],
        cleared: false,
        channel_id: None,
        channel_name: Some("r1-test".into()),
        category_name: None,
        last_active: tokio::time::Instant::now(),
        worktree: None,
        born_generation: 0,
    }
}
struct Fixture {
    shared: Arc<SharedData>,
    channel: ChannelId,
    provider: ProviderKind,
    http: Arc<serenity::Http>,
    task: tokio::task::JoinHandle<()>,
    _env: crate::config::TestEnvVarGuard,
    _routing: crate::config::TestEnvVarGuard,
    _config: crate::config::TestEnvVarGuard,
    _root: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new(channel: u64) -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            "disabled".as_ref(),
        );
        let config = super::local_admission_config_after_shared_test_env_lock(root.path());
        let channel = ChannelId::new(channel);
        let app = axum::Router::new().route("/gateway", axum::routing::get(
            |ws: axum::extract::ws::WebSocketUpgrade| async {
                ws.on_upgrade(|mut socket| async move { while socket.recv().await.is_some() {} })
            }
        )).fallback(move |uri: axum::http::Uri| async move {
            let id = uri.path().rsplit('/').next().and_then(|id| id.parse::<u64>().ok()).unwrap_or(channel.get());
            let body = if uri.path() == "/api/internal/card-thread" {
                serde_json::json!({"active_thread_id":null,"dispatch_type":"implementation"})
            } else {
                serde_json::json!({"id": id.to_string(), "type": 0, "name": "r1-test-cdx",
                    "guild_id": "8000000", "position": 0, "permission_overwrites": [], "nsfw": false,
                    "parent_id": null,
                    "thread_metadata":{"archived":false,"locked":false,"auto_archive_duration":1440,"archive_timestamp":"2026-10-12T00:00:00Z"}})
            };
            axum::Json(body)
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let proxy = format!("http://127.0.0.1:{port}");
        let http = Arc::new(
            serenity::HttpBuilder::new("r1-test-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let shared = discord::make_shared_data_for_tests();
        shared
            .core
            .lock()
            .await
            .sessions
            .insert(channel, session(root.path()));
        shared.settings.write().await.provider = ProviderKind::Codex;
        Self {
            shared,
            channel,
            provider: ProviderKind::Codex,
            http,
            task,
            _env: env,
            _routing: routing,
            _config: config,
            _root: root,
        }
    }
    fn deps(&self) -> IntakeDeps<'_> {
        IntakeDeps {
            http: &self.http,
            cache: None,
            ctx_for_chained_dispatch: None,
            shared: &self.shared,
            token: "r1-test-token",
        }
    }
    async fn enqueue(&self, intervention: Intervention) {
        let result = discord::queue_io::with_post_enqueue_idle_queue_kick_suppressed(
            discord::mailbox_enqueue_intervention(
                &self.shared,
                &self.provider,
                self.channel,
                intervention,
            ),
        )
        .await;
        assert!(result.enqueued && result.persistence_error.is_none());
    }
    async fn take(&self) -> queue_dispatch::MailboxTakeNextSoftOutcome {
        discord::idle_queue_take_next_soft_if_ready(&self.shared, &self.provider, self.channel)
            .await
    }
    async fn admit(
        &self,
        taken: &queue_dispatch::MailboxTakeNextSoftOutcome,
    ) -> AdmittedQueuedIntake {
        let intervention = taken.intervention.as_ref().unwrap();
        match admit_queued_intake(
            &self.deps(),
            self.provider.clone(),
            self.channel,
            intervention,
            intervention.author_id,
            "owner".into(),
            false,
            false,
            "r1-test",
            taken.dispatch_lease.clone(),
        )
        .await
        {
            QueuedAdmissionDisposition::Admitted(admitted) => admitted,
            _ => panic!("real queued local admission required"),
        }
    }
    async fn ids(&self) -> Vec<u64> {
        discord::mailbox_snapshot(&self.shared, self.channel)
            .await
            .intervention_queue
            .iter()
            .map(|i| i.message_id.get())
            .collect()
    }
}

#[tokio::test]
async fn t1_a_busy_restores_original_uploads_and_new_lease() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut f = Fixture::new(8_001_000).await;
    let registry = Arc::new(discord::health::HealthRegistry::new());
    registry
        .set_utility_bot_user_id_for_tests(crate::domain::bot_role::UtilityBotRole::Announce, 1)
        .await;
    Arc::get_mut(&mut f.shared).unwrap().health_registry = (&registry).into();
    let mut original = item(8_001_002);
    original.author_is_bot = true;
    original
        .source_message_ids
        .insert(0, MessageId::new(8_001_001));
    let mut source = SourceMessageQueuedGeneration::new(MessageId::new(8_001_001), 4);
    source.enqueued_at_epoch_us = Some(111222);
    original.source_message_queued_generations.insert(0, source);
    original.source_text_segments.insert(
        0,
        SourceMessageTextSegment {
            message_id: MessageId::new(8_001_001),
            text: "source one".into(),
        },
    );
    original.text = original
        .source_text_segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    original.pending_uploads = vec!["Q".into()];
    original.reply_context = Some("original reply".into());
    original.has_reply_boundary = true;
    f.enqueue(original.clone()).await;
    f.enqueue(item(8_001_003)).await;
    let taken = f.take().await;
    let admitted = f.admit(&taken).await;
    let held = f
        .shared
        .session_transition_locks
        .lock(f.channel)
        .lock_owned()
        .await;
    let (entered, release) = pause_upload_take(f.channel);
    let deps = f.deps();
    let finish = finish_admitted_queued_intake(&deps, admitted);
    let arrivals = async {
        entered.await.unwrap();
        f.shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&f.channel)
            .unwrap()
            .pending_uploads
            .push("U2".into());
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(finish, arrivals)
    })
    .await
    .expect("busy must finish");
    assert_eq!(
        f.ids().await,
        [8_001_002, 8_001_003],
        "restore preserves the original front"
    );
    assert!(
        matches!(result.unwrap(), IntakeExecution::Deferred),
        "busy must return literal Deferred"
    );
    let snapshot = discord::mailbox_snapshot(&f.shared, f.channel).await;
    let restored = &snapshot.intervention_queue[0];
    assert_eq!(restored.pending_uploads, ["U", "Q"]);
    assert_eq!(restored.source_message_ids, original.source_message_ids);
    assert_eq!(
        restored
            .source_text_segments
            .iter()
            .map(|s| (s.message_id, &s.text))
            .collect::<Vec<_>>(),
        original
            .source_text_segments
            .iter()
            .map(|s| (s.message_id, &s.text))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        restored
            .source_message_queued_generations
            .iter()
            .map(|g| (
                g.message_id,
                g.queued_generation,
                g.enqueued_at_epoch_us,
                g.preserve_on_cancel
            ))
            .collect::<Vec<_>>(),
        original
            .source_message_queued_generations
            .iter()
            .map(|g| (
                g.message_id,
                g.queued_generation,
                g.enqueued_at_epoch_us,
                g.preserve_on_cancel
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(restored.author_id, original.author_id);
    assert_eq!(restored.author_is_bot, original.author_is_bot);
    assert_eq!(restored.text, original.text);
    assert_eq!(restored.reply_context, original.reply_context);
    assert_eq!(restored.has_reply_boundary, original.has_reply_boundary);
    assert_eq!(restored.merge_consecutive, original.merge_consecutive);
    assert_eq!(restored.queued_generation, original.queued_generation);
    assert_eq!(restored.created_at, original.created_at);
    assert!(snapshot.pending_user_dispatch.is_none());
    assert!(
        crate::services::turn_orchestrator::load_channel_pending_dispatch_marker(
            &f.provider,
            &f.shared.token_hash,
            f.channel
        )
        .is_none()
    );
    let (disk, _) = crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
        &f.provider,
        &f.shared.token_hash,
        f.channel,
    );
    assert_eq!(
        disk.iter().map(|i| i.message_id.get()).collect::<Vec<_>>(),
        [8_001_002, 8_001_003]
    );
    assert_eq!(disk[0].pending_uploads, ["U", "Q"]);
    assert_eq!(disk[0].source_message_ids, original.source_message_ids);
    assert_eq!(
        disk[0]
            .source_text_segments
            .iter()
            .map(|s| (s.message_id, &s.text))
            .collect::<Vec<_>>(),
        original
            .source_text_segments
            .iter()
            .map(|s| (s.message_id, &s.text))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        disk[0]
            .source_message_queued_generations
            .iter()
            .map(|g| (
                g.message_id,
                g.queued_generation,
                g.enqueued_at_epoch_us,
                g.preserve_on_cancel
            ))
            .collect::<Vec<_>>(),
        original
            .source_message_queued_generations
            .iter()
            .map(|g| (
                g.message_id,
                g.queued_generation,
                g.enqueued_at_epoch_us,
                g.preserve_on_cancel
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(disk[0].author_id, original.author_id);
    assert_eq!(disk[0].author_is_bot, original.author_is_bot);
    assert_eq!(disk[0].text, original.text);
    assert_eq!(disk[0].reply_context, original.reply_context);
    assert_eq!(disk[0].has_reply_boundary, original.has_reply_boundary);
    assert_eq!(disk[0].merge_consecutive, original.merge_consecutive);
    assert!(
        disk[0]
            .created_at
            .elapsed()
            .abs_diff(original.created_at.elapsed())
            < Duration::from_secs(1)
    );
    assert_eq!(
        f.shared.core.lock().await.sessions[&f.channel].pending_uploads,
        ["U2"]
    );
    drop(held);
    let next = f.take().await;
    assert_eq!(next.intervention.unwrap().message_id, original.message_id);
    assert!(!Arc::ptr_eq(
        taken.dispatch_lease.as_ref().unwrap(),
        next.dispatch_lease.as_ref().unwrap()
    ));
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

#[tokio::test]
async fn t1_b_selection_before_restore_must_not_take_tail() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_002_000).await;
    f.enqueue(item(8_002_002)).await;
    f.enqueue(item(8_002_003)).await;
    let taken = f.take().await;
    let admitted = f.admit(&taken).await;
    let (entered, release) = queue_dispatch::kickoff::pause_before_take(f.channel);
    let select = f.take();
    let restore = async {
        entered.await.unwrap();
        let result = finish_admitted_queued_intake(&f.deps(), admitted)
            .await
            .unwrap();
        release.send(()).unwrap();
        result
    };
    let (result, busy) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(select, restore)
    })
    .await
    .unwrap();
    assert!(
        result.intervention.is_none(),
        "old M3 selection must finish without a Take"
    );
    assert!(matches!(busy, IntakeExecution::Deferred));
    assert!(result.selection_stale, "the observed physical head changed");
    assert!(result.dispatch_lease.is_none());
    assert_eq!(f.ids().await, [8_002_002, 8_002_003]);
    let (disk, _) = crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
        &f.provider,
        &f.shared.token_hash,
        f.channel,
    );
    assert_eq!(
        disk.iter().map(|i| i.message_id.get()).collect::<Vec<_>>(),
        [8_002_002, 8_002_003]
    );
    assert!(
        discord::mailbox_snapshot(&f.shared, f.channel)
            .await
            .pending_user_dispatch
            .is_none()
    );
    assert!(
        crate::services::turn_orchestrator::load_channel_pending_dispatch_marker(
            &f.provider,
            &f.shared.token_hash,
            f.channel
        )
        .is_none()
    );
    assert_eq!(
        f.take().await.intervention.unwrap().message_id.get(),
        8_002_002
    );
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

#[tokio::test]
async fn t4_failed_restore_holds_payload_until_sixty_second_retry() {
    use crate::services::turn_orchestrator::PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER;
    use futures::FutureExt;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_004_000).await;
    let mut original = item(8_004_002);
    original.pending_uploads = vec!["Q".into()];
    f.enqueue(original).await;
    f.enqueue(item(8_004_003)).await;
    let taken = f.take().await;
    let admitted = f.admit(&taken).await;
    drop(taken);
    let _held = f
        .shared
        .session_transition_locks
        .lock(f.channel)
        .lock_owned()
        .await;
    let (entered, release) = pause_upload_take(f.channel);
    let deps = f.deps();
    let mut finish = Box::pin(finish_admitted_queued_intake(&deps, admitted));
    tokio::select! {
        result = &mut finish => panic!("finish before upload barrier: {result:?}"),
        _ = entered => {}
    }
    f.shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&f.channel)
        .unwrap()
        .pending_uploads
        .push("U2".into());
    crate::services::turn_orchestrator::test_support::fail_queue_saves(f.channel, 1);
    tokio::time::pause();
    release.send(()).unwrap();
    let consumed = async {
        for _ in 0..100 {
            tokio::task::yield_now().await;
            if crate::services::turn_orchestrator::test_support::queue_save_faults(f.channel, false)
                == 0
            {
                return;
            }
        }
        panic!("restore must attempt its first write");
    };
    tokio::select! { result = &mut finish => panic!("failed restore cannot finish: {result:?}"), _ = consumed => {} }
    assert!(
        finish.as_mut().now_or_never().is_none(),
        "restore owner must enter its retry wait before advancing time"
    );
    assert_eq!(f.ids().await, [8_004_003]);
    assert_eq!(
        discord::mailbox_snapshot(&f.shared, f.channel)
            .await
            .pending_user_dispatch,
        Some(MessageId::new(8_004_002))
    );
    f.shared
        .mailbox(f.channel)
        .age_inbound_waits_for_test(
            PENDING_USER_DISPATCH_LEASE_ORPHAN_AFTER + Duration::from_secs(1),
        )
        .await;
    let withheld = f
        .shared
        .mailbox(f.channel)
        .take_soft_matching_or_refused(
            queue_dispatch::persistence_context(&f.shared, &f.provider, f.channel),
            None,
            crate::services::turn_orchestrator::TakeHeadCondition::Unchecked,
        )
        .await
        .unwrap();
    assert!(
        withheld.intervention.is_none(),
        "only the owner lease prevents real-time orphan recovery"
    );
    assert_eq!(
        f.shared.core.lock().await.sessions[&f.channel].pending_uploads,
        ["U2"]
    );
    assert_eq!(
        f.shared
            .restart
            .deferred_hook_backlog
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "failed restore cannot arm kickoff"
    );
    tokio::time::advance(Duration::from_millis(59_999)).await;
    assert!(finish.as_mut().now_or_never().is_none());
    tokio::time::advance(Duration::from_millis(1)).await;
    let result = tokio::time::timeout(Duration::from_secs(1), finish)
        .await
        .expect("restore retry must finish within the bound")
        .unwrap();
    assert!(matches!(result, IntakeExecution::Deferred));
    assert_eq!(f.ids().await, [8_004_002, 8_004_003]);
    let (disk, _) = crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
        &f.provider,
        &f.shared.token_hash,
        f.channel,
    );
    assert_eq!(disk[0].pending_uploads, ["U", "Q"]);
    assert_eq!(
        f.shared.core.lock().await.sessions[&f.channel].pending_uploads,
        ["U2"]
    );
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

#[tokio::test]
async fn p2_a_full_identity_changes_refuse_but_matching_identity_takes() {
    use crate::services::turn_orchestrator::{QueueIdentity, TakeHeadCondition};
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_007_000).await;
    let original = item(8_007_002);
    let expected = QueueIdentity::of(&original);
    let mut primary_generation = original.clone();
    primary_generation.queued_generation += 1;
    let mut source_generation = original.clone();
    source_generation.source_message_queued_generations[0].queued_generation += 1;
    let mut source_composition = original.clone();
    source_composition
        .source_message_ids
        .push(MessageId::new(8_007_001));
    source_composition.source_message_queued_generations.push(
        SourceMessageQueuedGeneration::user_instruction(MessageId::new(8_007_001), 4),
    );
    let mut source_order = source_composition.clone();
    source_order.source_message_ids.reverse();
    for (head, observed) in [
        (primary_generation, expected.clone()),
        (source_generation, expected.clone()),
        (source_composition.clone(), expected.clone()),
        (source_order, QueueIdentity::of(&source_composition)),
    ] {
        f.shared
            .mailbox(f.channel)
            .replace_queue(
                vec![head.clone()],
                queue_dispatch::persistence_context(&f.shared, &f.provider, f.channel),
            )
            .await;
        let result = f
            .shared
            .mailbox(f.channel)
            .take_soft_matching_or_refused(
                queue_dispatch::persistence_context(&f.shared, &f.provider, f.channel),
                Some(original.message_id),
                TakeHeadCondition::Observed(Some(observed)),
            )
            .await
            .unwrap();
        assert!(
            result.selection_stale,
            "any generation/source/order change invalidates selection"
        );
        assert!(result.intervention.is_none() && result.dispatch_lease.is_none());
        assert_eq!(result.queue_len_after, 1);
        assert!(result.queue_exit_events.is_empty() && result.persistence_error.is_none());
        assert_eq!(f.ids().await, [8_007_002]);
    }
    f.shared
        .mailbox(f.channel)
        .replace_queue(
            vec![original.clone()],
            queue_dispatch::persistence_context(&f.shared, &f.provider, f.channel),
        )
        .await;
    let normal = f
        .shared
        .mailbox(f.channel)
        .take_soft_matching_or_refused(
            queue_dispatch::persistence_context(&f.shared, &f.provider, f.channel),
            Some(original.message_id),
            TakeHeadCondition::Observed(Some(expected)),
        )
        .await
        .unwrap();
    assert!(!normal.selection_stale);
    assert_eq!(normal.intervention.unwrap().message_id, original.message_id);
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

mod retry_tests;

#[tokio::test]
async fn race_lost_owner_returns_original_and_marker_before_exactly_one_execution() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_091_401).await;
    let original = item(8_091_402);
    f.enqueue(original.clone()).await;
    let taken = f.take().await;
    let admitted = f.admit(&taken).await;
    let handle = f.shared.mailbox(f.channel);
    assert!(
        handle
            .try_start_turn(
                Arc::new(crate::services::provider::CancelToken::new()),
                UserId::new(99),
                MessageId::new(8_091_499),
            )
            .await
    );
    let outcome = finish_admitted_queued_intake(&f.deps(), admitted)
        .await
        .unwrap();
    assert!(matches!(outcome, IntakeExecution::Deferred));
    assert_eq!(f.ids().await, [original.message_id.get()]);
    assert!(
        crate::services::turn_orchestrator::load_channel_pending_dispatch_marker(
            &f.provider,
            &f.shared.token_hash,
            f.channel,
        )
        .is_some(),
        "owner return keeps durable marker"
    );
    let ctx = queue_dispatch::persistence_context(&f.shared, &f.provider, f.channel);
    handle.finish_turn(ctx.clone()).await;
    let next = f.take().await;
    assert_eq!(next.intervention.unwrap().message_id, original.message_id);
    assert!(
        handle
            .try_start_turn(
                Arc::new(crate::services::provider::CancelToken::new()),
                original.author_id,
                original.message_id,
            )
            .await
    );
    handle.finish_turn(ctx).await;
    assert!(f.take().await.intervention.is_none());
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}
