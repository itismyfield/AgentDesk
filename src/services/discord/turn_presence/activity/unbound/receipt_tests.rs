use super::*;
use crate::services::discord::router::message_handler::{
    CLAUDE_LEGACY_PROBE, INPUT_EFFECT_PROBE, InputEffectProbe,
};
use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::turn_bridge::resume_pin_tests::BRIDGE_COMPLETION_PROBE;
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::turn_lifecycle::{TurnLifecycleTarget, force_kill_turn};
use std::sync::atomic::{AtomicUsize, Ordering};

struct ProviderTurn {
    entered: Option<tokio::sync::oneshot::Receiver<std::thread::ThreadId>>,
    release: Option<std::sync::mpsc::Sender<()>>,
    done: Option<tokio::sync::oneshot::Receiver<()>>,
    extra: Arc<AtomicUsize>,
}
impl ProviderTurn {
    fn arm(channel: u64, unexpected_channel: u64) -> Self {
        let (entered, ran) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let probe = InputEffectProbe {
            channel,
            entered,
            release: wait,
            terminal_before_release: false,
        };
        assert!(INPUT_EFFECT_PROBE.lock().unwrap().replace(probe).is_none());
        let extra = Arc::new(AtomicUsize::new(0));
        let count = extra.clone();
        assert!(
            CLAUDE_LEGACY_PROBE
                .lock()
                .unwrap()
                .replace((
                    unexpected_channel,
                    Box::new(move || {
                        count.fetch_add(1, Ordering::SeqCst);
                        Err("unexpected real provider start".into())
                    })
                ))
                .is_none()
        );
        let (completed, done) = tokio::sync::oneshot::channel();
        assert!(
            BRIDGE_COMPLETION_PROBE
                .lock()
                .unwrap()
                .replace((ChannelId::new(channel), completed))
                .is_none()
        );
        Self {
            entered: Some(ran),
            release: Some(release),
            done: Some(done),
            extra,
        }
    }
    async fn entered(&mut self) {
        let ran = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            self.entered.take().unwrap(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_ne!(ran, std::thread::current().id());
        assert!(INPUT_EFFECT_PROBE.lock().unwrap().is_none());
    }
    async fn finish(mut self, pool: &sqlx::PgPool) {
        self.release.take().unwrap().send(()).unwrap();
        let delivered = AtomicUsize::new(0);
        // Stand in for the outbox worker while the real bridge/postlude completes.
        let worker = async {
            loop {
                let rows = sqlx::query("UPDATE message_outbox SET status='sent', sent_at=NOW() WHERE status='pending' AND source='headless_turn'")
                    .execute(pool).await.unwrap().rows_affected();
                delivered.fetch_add(rows as usize, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            result = tokio::time::timeout(std::time::Duration::from_secs(10), self.done.take().unwrap()) => {
                result.unwrap().unwrap();
            },
            _ = worker => unreachable!(),
        }
        assert!(delivered.load(Ordering::SeqCst) > 0);
        assert_eq!(self.extra.load(Ordering::SeqCst), 0);
    }
}
impl Drop for ProviderTurn {
    fn drop(&mut self) {
        self.release.take();
        INPUT_EFFECT_PROBE.lock().unwrap().take();
        CLAUDE_LEGACY_PROBE.lock().unwrap().take();
        BRIDGE_COMPLETION_PROBE.lock().unwrap().take();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn reset_releases_watcher_and_starts_one_provider_turn_pg() {
    const CHILD: &str = "ADK_RECEIPT_E2E_CHILD";
    const TEST: &str = concat!(
        module_path!(),
        "::reset_releases_watcher_and_starts_one_provider_turn_pg"
    );
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                TEST.strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
                    .unwrap_or(TEST),
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .env(
                crate::services::tui_o::cutover::test_override::CHANNELS_ENV,
                "[]",
            )
            .output()
            .unwrap();
        let logs = format!(
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        eprintln!("{logs}");
        assert!(result.status.success(), "{logs}");
        assert!(
            logs.contains("RESET_E2E route=1 extra=0")
        );
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .without_time()
        .try_init();
    let mut rig = Rig::new_on(make, 69_183_106, false, false).await;
    Arc::get_mut(&mut rig.shared).unwrap().token_hash = "discord_0123456789abcdef".into();
    let _turn_mode = TestConfirmation::new(rig.channel.get());
    let host = HostSessions::new(&rig).await;
    host.start(MANUAL);
    let pool = rig.shared.pg_pool.clone().unwrap();
    let parent = rig.channel.get();
    let thread = THREAD + 1;
    let thread_id = ChannelId::new(thread);
    let agent = "receipt-agent";
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        agent,
        Some(&parent.to_string()),
        None,
    )
    .await;
    let workspace = rig.root.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    crate::services::discord::host_defer_gate::tests::map_channel(
        &rig.shared,
        thread_id,
        "receipt-primary",
    )
    .await;
    {
        let mut core = rig.shared.core.lock().await;
        for id in [rig.channel, thread_id] {
            core.sessions.get_mut(&id).unwrap().current_path =
                Some(workspace.display().to_string());
        }
    }
    {
        let mut settings = rig.shared.settings.write().await;
        settings.owner_user_id = Some(100);
        settings.allowed_user_ids = vec![200];
        settings.allowed_channel_ids = vec![parent, thread];
    }
    let mock = discord_mock::DiscordMockState::new();
    mock.park_first_placeholder.store(false, Ordering::SeqCst);
    mock.allow_channel(parent);
    mock.add_thread(thread, parent);
    let (proxy, gateway, discord_server) = discord_mock::start(mock.clone()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    rig.shared.http.cached_serenity_ctx.set(ctx).unwrap();
    rig.shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    let registry = Arc::new(HealthRegistry::new());
    registry.register("claude".into(), rig.shared.clone()).await;
    registry
        .register_http(
            "claude".into(),
            rig.shared
                .http
                .cached_serenity_ctx
                .get()
                .unwrap()
                .http
                .clone(),
        )
        .await;
    let config = crate::config::Config::default();
    let broadcast = crate::eventbus::new_broadcast();
    let buffer = crate::eventbus::spawn_batch_flusher(broadcast.clone());
    let app = crate::server::routes::api_router_with_pg(
        config,
        broadcast,
        buffer,
        Some(registry.clone()),
        Some(pool.clone()),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    crate::services::discord::internal_api::init(port, Some(pool.clone()));
    let serving = axum::Router::new().nest("/api", app.clone());
    let api_server = tokio::spawn(async move {
        axum::serve(
            listener,
            serving.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap()
    });
    let bound = ProviderKind::Claude.build_tmux_session_name(&format!("s1e-{parent}"));
    let bound_output = rig.root.path().join("reset-bound.jsonl");
    std::fs::write(&bound_output, b"").unwrap();
    crate::services::discord::turn_presence::activity::tests::companion_attach_log_watcher(
        &rig.shared,
        parent,
        &bound,
        &bound_output,
    );
    assert!(
        rig.shared
            .tmux_watchers
            .channel_binding(&rig.channel)
            .is_some()
    );
    crate::services::discord::host_teardown_gate::test_support::busy_turn(
        &rig.shared,
        rig.channel,
        &bound,
    )
    .await;
    let target = TurnLifecycleTarget {
        provider: Some(ProviderKind::Claude),
        channel_id: Some(rig.channel),
        tmux_name: bound,
    };
    let stopped = force_kill_turn(Some(&registry), &target, "receipt reset", "receipt_test").await;
    assert_eq!(stopped.lifecycle_path, "runtime-fallback", "{stopped:?}");
    assert_eq!(stopped.mailbox_foreground_free, Some(true));
    assert!(
        rig.shared
            .tmux_watchers
            .channel_binding(&rig.channel)
            .is_none()
    );
    let mut turn = ProviderTurn::arm(parent, parent);
    let (status, body) = post_start(&app, agent).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["status"], "started");
    turn.entered().await;
    let row = inflight::load_inflight_state(&ProviderKind::Claude, parent).unwrap();
    assert!(!row.routine_presentation.holds_body());
    assert_eq!(
        body["turn_id"],
        format!("discord:{parent}:{}", row.user_msg_id)
    );
    let (again, refused) = post_start(&app, agent).await;
    assert_eq!(again, axum::http::StatusCode::CONFLICT, "{refused}");
    turn.finish(&pool).await;
    assert!(
        mock.unhandled.lock().unwrap().is_empty(),
        "{:?}",
        mock.unhandled.lock().unwrap()
    );
    eprintln!("RESET_E2E route=1 extra=0");
    api_server.abort();
    discord_server.abort();
}
