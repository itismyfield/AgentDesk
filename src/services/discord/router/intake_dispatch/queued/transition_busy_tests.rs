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
