#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use poise::serenity_prelude as serenity;
use serde_json::{Value, json};

use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
use crate::services::discord::{Data, mailbox_snapshot, router};
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::{Intervention, InterventionMode};

#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Trace {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
enum Branch {
    ThreadGuard,
    DrainMode = 4,
    IdleBacklog,
}

impl Branch {
    fn channel(self) -> u64 {
        940_632_600_000_000 + self as u64 * 10
    }
}

#[derive(Clone)]
struct HttpState {
    calls: Arc<Mutex<Vec<(Method, String)>>>,
    notices: Arc<Mutex<Vec<String>>>,
    posts: Arc<Mutex<Vec<Value>>>,
}

async fn discord_http(State(state): State<HttpState>, request: Request<Body>) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    state
        .calls
        .lock()
        .unwrap()
        .push((method.clone(), path.clone()));
    let channel = path
        .strip_prefix("/api/v10/channels/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|id| id.parse::<u64>().ok());
    if method == Method::GET && channel.is_some_and(|id| path.ends_with(&id.to_string())) {
        return axum::Json(json!({
            "id": channel.unwrap().to_string(), "type": 0,
            "guild_id": "96326000999", "name": "c2b-live-cc",
            "position": 0, "permission_overwrites": [], "nsfw": false,
            "parent_id": null
        }))
        .into_response();
    }
    if method == Method::GET && path.ends_with("/messages") {
        return axum::Json(json!([])).into_response();
    }
    if method == Method::PUT || method == Method::DELETE {
        return StatusCode::NO_CONTENT.into_response();
    }
    if method == Method::POST && path.ends_with("/messages") {
        let body = axum::body::to_bytes(request.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        state.posts.lock().unwrap().push(body.clone());
        state
            .notices
            .lock()
            .unwrap()
            .push(body["content"].as_str().unwrap_or_default().to_string());
        if matches!(body["content"].as_str(), Some("..." | "⠋ 계속 처리 중")) {
            return (
                StatusCode::FORBIDDEN,
                axum::Json(json!({"message": "fixture refuses provider start", "code": 50001})),
            )
                .into_response();
        }
        let mut reply = discord_mock::user_message(
            940_632_699_000_001,
            body["content"].as_str().unwrap_or_default(),
        );
        reply.channel_id = serenity::ChannelId::new(channel.unwrap());
        reply.guild_id = Some(serenity::GuildId::new(96_326_000_999));
        reply.author.bot = true;
        return axum::Json(serde_json::to_value(reply).unwrap()).into_response();
    }
    (
        StatusCode::NOT_FOUND,
        axum::Json(json!({"message": "unexpected fixture endpoint", "code": 0})),
    )
        .into_response()
}

struct Transport {
    ctx: serenity::Context,
    calls: Arc<Mutex<Vec<(Method, String)>>>,
    notices: Arc<Mutex<Vec<String>>>,
    posts: Arc<Mutex<Vec<Value>>>,
    http: tokio::task::JoinHandle<()>,
    gateway: tokio::task::JoinHandle<()>,
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.http.abort();
        self.gateway.abort();
    }
}

impl Transport {
    async fn start() -> Self {
        let (_, gateway_url, gateway) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let posts = Arc::new(Mutex::new(Vec::new()));
        let app = axum::Router::new()
            .fallback(discord_http)
            .with_state(HttpState {
                calls: calls.clone(),
                notices: notices.clone(),
                posts: posts.clone(),
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ctx = discord_mock::serenity_context(proxy, gateway_url).await;
        Self {
            ctx,
            calls,
            notices,
            posts,
            http,
            gateway,
        }
    }
}

struct Outcome {
    held: bool,
    original: Value,
    after: Value,
    queued: Vec<Intervention>,
    durable: Vec<Intervention>,
    checkpoint: Option<u64>,
    http: Vec<(Method, String)>,
    message: serenity::MessageId,
    notices: Vec<String>,
    followup_checkpoint: Option<u64>,
    logs: String,
}

async fn invoke(branch: Branch, root: &Path, trace: &Trace) -> Outcome {
    let channel = serenity::ChannelId::new(branch.channel());
    let thread = serenity::ChannelId::new(branch.channel() + 1);
    let message_id = serenity::MessageId::new(branch.channel() + 4);
    assert!(crate::services::discord::reaction_lifecycle::is_real_discord_message_id(message_id));
    let mut message = discord_mock::user_message(message_id.get(), "  original live input  ");
    message.channel_id = channel;
    message.guild_id = Some(serenity::GuildId::new(96_326_000_999));
    if matches!(branch, Branch::ThreadGuard) {
        message.content = "DISPATCH: original live input".into();
    }
    message.author.bot = matches!(branch, Branch::ThreadGuard);
    let shared = crate::services::discord::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(message.author.id.get());
        settings.allow_all_users = true;
        settings.allowed_channel_ids = vec![channel.get()];
        if message.author.bot {
            settings.allowed_bot_ids.push(message.author.id.get());
        }
    }
    crate::services::discord::host_defer_gate::tests::map_channel(&shared, channel, "c2b-live-cc")
        .await;
    {
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.current_path = Some(root.join("workspace").display().to_string());
        session.pending_uploads = vec!["retained-upload".into()];
    }
    match branch {
        Branch::ThreadGuard => {
            assert!(
                shared
                    .mailbox(thread)
                    .try_start_turn(
                        Arc::new(CancelToken::new()),
                        message.author.id,
                        serenity::MessageId::new(thread.get() + 2)
                    )
                    .await,
                "fixture installs a real active-turn claim"
            );
            shared.dispatch.thread_parents.insert(channel, thread);
        }
        Branch::DrainMode => shared
            .restart
            .restart_pending
            .store(true, Ordering::Relaxed),
        Branch::IdleBacklog => {
            let older = serenity::MessageId::new(channel.get() + 3);
            let backlog = Intervention {
                author_id: serenity::UserId::new(message.author.id.get() + 1),
                author_is_bot: false,
                message_id: older,
                queued_generation: 0,
                source_message_ids: vec![older],
                source_message_queued_generations: Vec::new(),
                source_text_segments: Vec::new(),
                text: "older backlog".into(),
                mode: InterventionMode::Soft,
                created_at: Instant::now(),
                reply_context: None,
                has_reply_boundary: false,
                merge_consecutive: false,
                pending_uploads: Vec::new(),
            };
            crate::services::discord::mailbox_enqueue_intervention(
                &shared,
                &ProviderKind::Claude,
                channel,
                backlog,
            )
            .await;
            for id in [older, message_id] {
                for _ in
                    0..crate::services::discord::busy_followup_retry_store::MAX_BUSY_RETRY_COUNT
                {
                    crate::services::discord::busy_followup_retry_store::record_busy_retry(
                        &ProviderKind::Claude,
                        channel.get(),
                        id.get(),
                        channel.get() + 8,
                    )
                    .unwrap();
                }
            }
            assert!(
                crate::services::discord::mailbox_has_pending_soft_queue(
                    &shared,
                    &ProviderKind::Claude,
                    channel
                )
                .await
                .has_pending,
                "fixture retains the idle Soft backlog"
            );
        }
    }
    let mut transport = Transport::start().await;
    assert!(
        shared
            .http
            .cached_serenity_ctx
            .set(transport.ctx.clone())
            .is_ok()
    );
    shared.turn_view_reconciler.enable_test_http_reactions();
    assert_eq!(
        crate::services::discord::resolve_runtime_channel_binding_status(
            &transport.ctx.http,
            &ProviderKind::Claude,
            channel
        )
        .await,
        crate::services::discord::RuntimeChannelBindingStatus::Owned,
        "fixture has a real AgentDef-owned GuildText binding"
    );
    assert!(
        crate::services::discord::provider_handles_channel(
            &transport.ctx,
            &ProviderKind::Claude,
            &shared.settings.read().await.clone(),
            channel
        )
        .await,
        "fixture passes current provider routing"
    );
    assert!(
        crate::services::discord::check_auth(
            message.author.id,
            &message.author.name,
            &shared,
            "test-token"
        )
        .await,
        "fixture passes fresh user authorization"
    );
    transport.calls.lock().unwrap().clear();
    let original = serde_json::to_value(&message).unwrap();
    let data = Arc::new(Data {
        shared: shared.clone(),
        token: "test-token".into(),
        provider: ProviderKind::Claude,
    });
    let ctx = transport.ctx.clone();
    let event = serenity::FullEvent::Message {
        new_message: message,
    };
    crate::services::turn_orchestrator::test_support::fail_queue_saves(channel, 1);
    let task_data = data.clone();
    let task_ctx = ctx.clone();
    let mut called = tokio::spawn(async move {
        let result = router::handle_event(&task_ctx, &event, &task_data).await;
        (result, event)
    });
    let completed = tokio::time::timeout(Duration::from_secs(10), &mut called).await;
    if completed.is_err() {
        called.abort();
        let _ = called.await;
    }
    let (result, event) = completed
        .expect("fixture: native FullEvent completed; timeout is not a live-gate mutant kill")
        .expect("fixture: native handler task remained healthy");
    let serenity::FullEvent::Message { new_message } = event else {
        unreachable!()
    };
    let after = serde_json::to_value(&new_message).unwrap();
    let snapshot = mailbox_snapshot(&shared, channel).await;
    let queued = snapshot.intervention_queue;
    let (durable, _) = crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
        &ProviderKind::Claude,
        &shared.token_hash,
        channel,
    );
    let checkpoint = shared.last_message_ids.get(&channel).map(|entry| *entry);
    let http = transport.calls.lock().unwrap().clone();
    let logs = String::from_utf8(trace.0.lock().unwrap().clone()).unwrap();
    assert_eq!(
        crate::services::turn_orchestrator::test_support::queue_save_faults(channel, false),
        0,
        "{branch:?}: the real queue save consumed the injected failure"
    );
    let mut later = new_message.clone();
    later.id = serenity::MessageId::new(message_id.get() + 1);
    if matches!(branch, Branch::ThreadGuard) {
        later.content = format!("DISPATCH: later-{} - follow-up input", later.id);
    } else {
        later.content.push_str(" later");
    }
    let later_event = serenity::FullEvent::Message { new_message: later };
    for _ in 0..2 {
        router::handle_event(&ctx, &later_event, &data)
            .await
            .expect("later input and its duplicate succeed");
    }
    let followup_checkpoint = shared.last_message_ids.get(&channel).map(|entry| *entry);
    let (saved, _) = crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
        &ProviderKind::Claude,
        &shared.token_hash,
        channel,
    );
    assert!(
        saved.iter().all(
            |row| !row.source_message_ids.contains(&message_id) && row.message_id != message_id
        ),
        "failed input is absent even after a later input is saved"
    );
    let notices = transport.notices.lock().unwrap().clone();
    shared.mailboxes.remove_fixture_for_test(channel);
    shared.mailboxes.remove_fixture_for_test(thread);
    transport.http.abort();
    transport.gateway.abort();
    let _ = (&mut transport.http).await;
    let _ = (&mut transport.gateway).await;
    Outcome {
        held: result.is_err(),
        original,
        after,
        queued,
        durable,
        checkpoint,
        http,
        message: message_id,
        notices,
        followup_checkpoint,
        logs,
    }
}

fn run(test: &str, branches: &[Branch]) {
    let qualified = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
    if !crate::services::discord::admin_host_guard::tests::api_child(&qualified) {
        return;
    }
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let base = Path::new(crate::runtime_layout::REPO_ROOT).join("target/c2b-live-gate");
    std::fs::create_dir_all(&base).unwrap();
    let scratch = tempfile::tempdir_in(base).unwrap();
    let root = std::fs::canonicalize(scratch.path()).unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        &root,
    );
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["tmux", "claude", "codex"] {
        let binary = bin.join(name);
        std::fs::write(&binary, "#!/bin/sh\nprintf '%s %s\\n' \"$0\" \"$*\" >> \"$ADK_C2B_TEST_PROCESS_LOG\"\nexit 97\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let _process_log = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "ADK_C2B_TEST_PROCESS_LOG",
        &root.join("process-calls"),
    );
    let _path = crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(&bin);
    let _provider = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CLAUDE_PATH",
        &bin.join("claude"),
    );
    let config_path = root.join("fixture-config.json");
    assert_eq!(crate::config::runtime_root().unwrap(), root);
    assert!(config_path.starts_with(&root));
    std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    assert!(
        std::fs::canonicalize(config_path.parent().unwrap())
            .unwrap()
            .starts_with(&root)
    );
    std::fs::create_dir(root.join("workspace")).unwrap();
    let agents: Vec<_> = branches.iter().copied().map(|branch| json!({
        "id": format!("c2b-live-{}", branch as u64), "name": format!("C2b fixture {}", branch as u64),
        "provider": "claude", "channels": {"claude": {"id": branch.channel().to_string(), "name": "c2b-live-cc", "workspace": root.join("workspace"), "runtime": "tui"}}
    })).collect();
    std::fs::write(
        &config_path,
        serde_json::to_vec(
            &json!({"server": {}, "data": {"dir": root.join("data")}, "agents": agents}),
        )
        .unwrap(),
    )
    .unwrap();
    let _config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &config_path,
    );
    assert_eq!(std::fs::canonicalize(&config_path).unwrap(), config_path);
    assert_eq!(crate::config::resolved_config_path(), config_path);
    let trace = Trace::default();
    let writer = trace.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    let _tracing = tracing::subscriber::set_default(subscriber);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let outcomes = runtime.block_on(async {
        let mut outcomes = Vec::new();
        for &branch in branches {
            outcomes.push((branch, Box::pin(invoke(branch, &root, &trace)).await));
        }
        outcomes
    });
    drop(runtime);
    for (branch, outcome) in outcomes {
        assert_eq!(
            outcome.original, outcome.after,
            "{branch:?}: the whole gateway Message stays original"
        );
        let lost = matches!(branch, Branch::DrainMode | Branch::IdleBacklog);
        let notice = if lost {
            "큐에 넣지 못해"
        } else {
            "메시지 큐 저장 중 오류"
        };
        assert_eq!(
            outcome
                .notices
                .iter()
                .filter(|text| text.contains(notice))
                .count(),
            1,
            "{branch:?}: exactly one save-failure notice, including later duplicate replay"
        );
        let warned = format!("message_id={}", outcome.message);
        assert_eq!(
            lost,
            outcome.logs.lines().any(|line| line.contains("WARN")
                && line.contains("input lost")
                && line.contains(&warned)),
            "{branch:?}: a lost input is warned: {}",
            outcome.logs
        );
        assert!(
            !outcome.logs.contains("was not accepted"),
            "{branch:?}: the WARN replaces the old refusal INFO"
        );
        assert!(
            !outcome
                .logs
                .lines()
                .any(
                    |line| (line.contains("THREAD-GUARD:") || line.contains("DISPATCH-GUARD:"))
                        && line.contains("queued")
                ),
            "{branch:?}: failed save must not log queued: {}",
            outcome.logs
        );
        assert_eq!(outcome.held, !lost, "the thread guard returns failure");
        let kept = |rows: &[Intervention]| rows.iter().all(|row| row.text == "older backlog");
        assert!(
            kept(&outcome.queued) && kept(&outcome.durable),
            "failed save retains no queue row beyond the idle backlog"
        );
        assert_eq!(
            outcome.checkpoint, None,
            "failed input does not advance checkpoint"
        );
        assert_eq!(
            outcome.followup_checkpoint,
            Some(outcome.message.get() + 1),
            "the failure notice remains observable after a later input advances checkpoint"
        );
        assert!(
            !outcome
                .http
                .iter()
                .any(|(method, path)| *method == Method::PUT && path.contains("/reactions/")),
            "failed input has no pending reaction"
        );
    }
}

#[test]
fn thread_guard_reports_queue_save_failure() {
    run(
        "thread_guard_reports_queue_save_failure",
        &[Branch::ThreadGuard],
    );
}

#[test]
fn drain_and_idle_backlog_ask_to_resend_a_lost_input() {
    run(
        "drain_and_idle_backlog_ask_to_resend_a_lost_input",
        &[Branch::DrainMode, Branch::IdleBacklog],
    );
}

#[test]
fn remote_mailbox_commits_before_local_dedup_and_accepts_the_same_message_once_pg() {
    use crate::config::remote_agents;
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::herdr_terminate::route_tests;
    use crate::services::discord::{health::HealthRegistry, outbound::send_gate};
    use adk_runtime::services::remote_agent_mailbox as mailbox;

    if !route_tests::in_child(concat!(
        module_path!(),
        "::remote_mailbox_commits_before_local_dedup_and_accepts_the_same_message_once_pg"
    )) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    route_tests::current_thread().block_on(async {
        let database = TestPostgresDb::create().await;
        let pool = database.connect_and_migrate().await;
        let transport = Transport::start().await;
        let bot = transport.ctx.cache.current_user().id.get();
        let channel = serenity::ChannelId::new(940_632_609_000_000);
        let config: crate::config::Config = serde_json::from_value(json!({
            "server": {},
            "remote_agents": {
                "bindings": [{"channel_id":channel.get(),"ingress_bot_user_id":bot,"service":"dot","peer":"pilot"}],
                "peers":{"pilot":{"subject":"pilot-owner","mailbox_id":"pilot","home_node":"test-node","callback_host":"callback.example"}},
                "oauth":{
                    "resource":"https://mailbox.example/api/integrations/remote-agent/mcp",
                    "issuer":"https://id.example",
                    "introspection_url":"https://id.example/introspect",
                    "client_id":"fixture","client_secret_env":"MAILBOX_FIXTURE_SECRET"
                }
            }
        })).unwrap();
        remote_agents::install(&config, std::collections::BTreeSet::from([channel.get()]));
        let mut message = discord_mock::user_message(940_632_609_000_001, "  original  ");
        message.channel_id = channel;
        message.guild_id = Some(serenity::GuildId::new(96_326_000_999));
        let id = message.id.get();
        let guild = message.guild_id.unwrap().get();
        let shared = crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        {
            let mut settings = shared.settings.write().await;
            settings.owner_user_id = Some(message.author.id.get());
            settings.allowed_channel_ids = vec![channel.get()];
            settings.allow_all_users = true;
        }
        let data = Data {
            shared: shared.clone(),
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        };
        let mut other = message.clone();
        other.author.id = serenity::UserId::new(message.author.id.get() + 1);
        other.id = serenity::MessageId::new(id + 1);
        let other_id = other.id.get();
        let rejected = serenity::FullEvent::Message { new_message: other };
        router::handle_event(&transport.ctx, &rejected, &data).await.unwrap();
        assert!(!mailbox::contains_message(&pool, other_id).await.unwrap());

        let event = serenity::FullEvent::Message { new_message: message };
        sqlx::query("ALTER TABLE remote_agent_requests ADD CONSTRAINT fixture_refuse CHECK (false)")
            .execute(&pool).await.unwrap();
        assert!(router::handle_event(&transport.ctx, &event, &data).await.is_err());
        assert!(!mailbox::contains_message(&pool, id).await.unwrap());
        sqlx::query("ALTER TABLE remote_agent_requests DROP CONSTRAINT fixture_refuse")
            .execute(&pool).await.unwrap();
        router::handle_event(&transport.ctx, &event, &data).await.unwrap();
        router::handle_event(&transport.ctx, &event, &data).await.unwrap();
        let stored: (i64, Option<String>) = sqlx::query_as(
            "SELECT count(*), min(request_text) FROM remote_agent_requests WHERE discord_message_id=$1",
        ).bind(id.to_string()).fetch_one(&pool).await.unwrap();
        assert_eq!(stored, (1, Some("  original  ".into())));
        assert!(mailbox::historical_message(Some(&pool), channel.get(), id).await.unwrap());
        assert!(!mailbox::historical_message(Some(&pool), channel.get(), other_id).await.unwrap());
        assert!(mailbox::historical_message(None, channel.get(), id).await.is_err());
        assert!(!mailbox::historical_message(None, channel.get() + 1, id).await.unwrap());
        assert!(mailbox_snapshot(&shared, channel).await.intervention_queue.is_empty());
        assert!(transport.notices.lock().unwrap().is_empty());
        assert!(!shared.dispatch.intake_dedup.contains_key(&format!("mid:{id}")));
        let request: (uuid::Uuid, String, String) = sqlx::query_as(
            "SELECT request_id, peer_identity, mailbox_id FROM remote_agent_requests WHERE discord_message_id=$1",
        ).bind(id.to_string()).fetch_one(&pool).await.unwrap();
        let access = mailbox::Access { peer_identity: &request.1, mailbox_id: &request.2,
            expires_at: chrono::Utc::now() + chrono::Duration::minutes(1) };
        let receipt = mailbox::reply(&pool, request.0, access, "/clear @everyone https://example.test/").await.unwrap();
        let delivery = mailbox::begin_delivery(&pool, receipt.outbox_id).await.unwrap().unwrap();
        shared.http.cached_serenity_ctx.set(transport.ctx.clone()).ok().unwrap();
        let registry = HealthRegistry::new();
        registry.register("claude".into(), shared).await;
        assert!(send_gate::remote_mailbox_port(&registry, (channel.get(), guild, bot + 1)).await.is_err());
        assert!(send_gate::remote_mailbox_port(&registry, (channel.get(), guild + 1, bot)).await.is_err());
        let port = send_gate::remote_mailbox_port(&registry, (channel.get(), guild, bot)).await.unwrap();
        assert_ne!(port.post(&delivery.content, "fixture-remote-mailbox").await.unwrap(), 0);
        {
            let posts = transport.posts.lock().unwrap();
            assert_eq!(posts.len(), 1);
            assert_eq!(posts[0]["content"], json!("/clear @everyone https://example.test/"));
            assert_eq!(posts[0]["allowed_mentions"]["parse"], json!([]));
            assert_eq!(posts[0]["allowed_mentions"]["replied_user"], json!(false));
            assert_eq!(posts[0]["flags"], json!(4));
            assert_eq!(posts[0]["nonce"], json!("fixture-remote-mailbox"));
            assert_eq!(posts[0]["enforce_nonce"], json!(true));
        }
        pool.close().await;
        database.drop().await;
    });
    drop(root);
}
