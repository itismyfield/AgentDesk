#![cfg(unix)]
use crate::services::chat::outbound::bot_http;
use crate::services::chat::outbound::channel::turn_io;

use std::collections::HashMap;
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

use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::ids;
use crate::services::chat::terminal::relay_e2e::discord_mock;
use crate::services::chat::{Data, input, mailbox_ops::mailbox_snapshot, session_runtime as route};
use crate::services::provider::CancelToken;
use crate::services::turn_orchestrator::{
    Intervention, InterventionMode, pending_queue_item_to_intervention,
    queued_head::{v2::Fault, v2_types::SnapshotV2},
};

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
    AllowedBot,
    DrainMode = 4,
    IdleBacklog,
}

impl Branch {
    fn channel(self) -> u64 {
        940_632_600_000_000 + self as u64 * 10
    }
}

type ChannelReplies = Arc<Mutex<HashMap<u64, (StatusCode, Value)>>>;

#[derive(Clone)]
struct HttpState {
    calls: Arc<Mutex<Vec<(Method, String)>>>,
    notices: Arc<Mutex<Vec<String>>>,
    channels: ChannelReplies,
    starter: Arc<Mutex<Option<Value>>>,
}

async fn discord_http(State(state): State<HttpState>, request: Request<Body>) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    discord_mock::wait_gateway_fixture(&method, &path).await;
    state
        .calls
        .lock()
        .unwrap()
        .push((method.clone(), path.clone()));
    let channel = path
        .strip_prefix("/api/v10/channels/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|id| id.parse::<u64>().ok());
    if let Some(id) = channel.filter(|id| method == Method::GET && path.ends_with(&id.to_string()))
    {
        if let Some((status, body)) = state.channels.lock().unwrap().get(&id).cloned() {
            return (status, axum::Json(body)).into_response();
        }
        return axum::Json(json!({
            "id": id.to_string(), "type": 0,
            "guild_id": "96326000999", "name": "c2b-live-cc",
            "position": 0, "permission_overwrites": [], "nsfw": false,
            "parent_id": null
        }))
        .into_response();
    }
    if method == Method::GET
        && path.contains("/messages/")
        && let Some(card) = state.starter.lock().unwrap().as_ref()
        && path
            == format!(
                "/api/v10/channels/{}/messages/{}",
                card["channel_id"].as_str().unwrap(),
                card["id"].as_str().unwrap()
            )
    {
        return axum::Json(card.clone()).into_response();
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
        let content = body["content"].as_str().unwrap_or_default();
        state
            .notices
            .lock()
            .unwrap()
            .push(discord_mock::displayed_text(&body, content).to_owned());
        if matches!(body["content"].as_str(), Some("..." | "⠋ 계속 처리 중")) {
            return (
                StatusCode::FORBIDDEN,
                axum::Json(json!({"message": "fixture refuses provider start", "code": 50001})),
            )
                .into_response();
        }
        let mut reply = discord_mock::user_message(940_632_699_000_001, content);
        if let Some(embeds) = body.get("embeds") {
            reply.embeds = serde_json::from_value(embeds.clone()).unwrap();
        }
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
    channels: ChannelReplies,
    starter: Arc<Mutex<Option<Value>>>,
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
    fn channel_reads(&self, channel: ChannelId) -> usize {
        let path = format!("/api/v10/channels/{channel}");
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .filter(|(m, uri)| *m == Method::GET && *uri == path)
            .count()
    }

    async fn send(&self, data: &Data, message: serenity::Message) {
        let id = message.id.get();
        let event = serenity::FullEvent::Message {
            new_message: message,
        };
        let handler = Box::pin(super::handle_event(&self.ctx, &event, data));
        crate::logging::intake_stage::gateway(Some(id), handler)
            .await
            .unwrap();
    }

    async fn start() -> Self {
        Self::start_for(discord_mock::BOT_ID).await
    }

    async fn start_for(bot: u64) -> Self {
        let (_, gateway_url, gateway) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let calls = Arc::new(Mutex::new(Vec::new()));
        let notices = Arc::new(Mutex::new(Vec::new()));
        let channels = ChannelReplies::default();
        let starter = Arc::default();
        let app = axum::Router::new()
            .fallback(discord_http)
            .with_state(HttpState {
                calls: calls.clone(),
                notices: notices.clone(),
                channels: channels.clone(),
                starter: Arc::clone(&starter),
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        let http = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let ctx = discord_mock::serenity_context(proxy, gateway_url.clone()).await;
        if bot != discord_mock::BOT_ID {
            let mut ready: serenity::ReadyEvent = serde_json::from_value(json!({
                "v": 10, "user": discord_mock::discord_user_json(bot, "queue-bot", true),
                "guilds": [], "session_id": "queue-wake-e2e", "resume_gateway_url": gateway_url,
                "shard": [0, 1], "application": {"id": bot.to_string(), "flags": 0}
            }))
            .unwrap();
            ctx.cache.update(&mut ready);
        }
        Self {
            ctx,
            calls,
            notices,
            channels,
            starter,
            http,
            gateway,
        }
    }
}

async fn wait_started<T>(started: &std::cell::RefCell<Vec<T>>, expected: usize) {
    crate::test_support::wait::poll_within(
        async || {
            let seen = started.borrow().len();
            (seen >= expected)
                .then_some(())
                .ok_or_else(|| format!("{seen} of {expected} inputs started"))
        },
        crate::test_support::wait::WAIT_CAP,
        "accepted input start",
    )
    .await
    .unwrap();
}

async fn nothing_waits(data: &Data, channel: ChannelId) -> bool {
    mailbox_snapshot(&data.shared, channel)
        .await
        .v2_queue
        .is_none_or(|(count, _)| count == 0)
}

async fn verify_channel_reads(
    transport: &Transport,
    data: &Data,
    original: &serenity::Message,
    trace: &Trace,
) {
    let shared = &data.shared;
    let guards = {
        let mut settings = shared.settings.write().await;
        (
            settings.owner_user_id.replace(original.author.id.get() + 1),
            std::mem::replace(&mut settings.allow_all_users, false),
            std::mem::take(&mut settings.allowed_user_ids),
        )
    };
    let channel = ids::channel_id(original.channel_id);
    for offset in [5, 7] {
        let mut denied = original.clone();
        let id = original.id.get() + offset;
        denied.id = serenity::MessageId::new(id);
        let before = transport.channel_reads(channel);
        transport.send(data, denied).await;
        assert_eq!(transport.channel_reads(channel) - before, 1, "denied {id}");
        let logs = trace.0.lock().unwrap();
        let logs = String::from_utf8_lossy(&logs);
        for (stage, result) in [
            ("auth", "rejected"),
            ("policy_http_thread_guard_target", "read"),
        ] {
            let key = format!("msg_id={id} stage={stage} ");
            let result = format!("result={result}");
            assert!(
                logs.lines()
                    .any(|s| s.contains(&key) && s.contains(&result)),
                "{logs}"
            );
        }
    }
    verify_channel_policy_fallbacks(transport, data, original).await;
    {
        let mut settings = shared.settings.write().await;
        (
            settings.owner_user_id,
            settings.allow_all_users,
            settings.allowed_user_ids,
        ) = guards;
    }
    let calls = || transport.calls.lock().unwrap();
    assert!(calls().iter().all(|(method, _)| *method == Method::GET));
    let mut dm = original.clone();
    let id = original.id.get() + 6;
    dm.id = serenity::MessageId::new(id);
    dm.guild_id = None;
    let before = calls().len();
    transport.send(data, dm).await;
    assert_eq!(calls().len(), before);
    let dedup = &shared.dispatch.intake_dedup;
    assert!(!dedup.contains_key(&format!("mid:{id}")));

    let before = transport.channel_reads(channel);
    let gateway = turn_io(&transport.ctx.http);
    let restore = route::auto_restore_session_force(shared, channel, &gateway);
    Box::pin(restore).await;
    assert_eq!(transport.channel_reads(channel) - before, 2);
    verify_dm_components(transport, data, original).await;
    transport.calls.lock().unwrap().clear();
}

async fn verify_dm_components(transport: &Transport, data: &Data, original: &serenity::Message) {
    let mut message = original.clone();
    message.channel_id = serenity::ChannelId::new(original.channel_id.get() + 29);
    message.guild_id = None;
    let channel = ids::channel_id(message.channel_id);
    let before = transport.calls.lock().unwrap().len();
    for custom_id in ["agentdesk:node-picker", "agentdesk:model-picker"] {
        let component: serenity::ComponentInteraction = serde_json::from_value(json!({
            "id":"940487400000042", "application_id":"940487400000003",
            "data":{"custom_id":custom_id,"component_type":3,"values":[]},
            "channel_id":channel.to_string(),"token":"fixture-token","version":1,
            "message":message,"locale":"ko","entitlements":[],"attachment_size_limit":10485760,
            "user":message.author
        }))
        .unwrap();
        let event = serenity::FullEvent::InteractionCreate {
            interaction: serenity::Interaction::Component(component),
        };
        Box::pin(super::handle_event(&transport.ctx, &event, data))
            .await
            .unwrap();
    }
    assert_eq!(transport.calls.lock().unwrap().len(), before);

    let mut settings = data.shared.settings.read().await.clone();
    settings.allowed_channel_ids.push(channel.get());
    let (ctx, provider) = (&transport.ctx, &data.provider);
    let other = Arc::new(
        serenity::HttpBuilder::new("other-bot")
            .proxy(ctx.http.proxy.clone().unwrap())
            .ratelimiter_disabled(true)
            .build(),
    );
    route::scope_intake_reads(true, async {
        let read = route::resolve_channel_category;
        assert!(read(&turn_io(&ctx.http), None, channel).await.0.is_some());
        let dm = json!({"id":channel.to_string(),"type":1,"recipients":[message.author]});
        transport
            .channels
            .lock()
            .unwrap()
            .insert(channel.get(), (StatusCode::OK, dm));
        assert!(read(&turn_io(&other), None, channel).await.0.is_none());
        assert_eq!(transport.channel_reads(channel), 2);
        let background = ctx.http.clone();
        let task = tokio::spawn(async move { read(&turn_io(&background), None, channel).await });
        assert!(task.await.unwrap().0.is_none());
        assert_eq!(
            route::validate_rest_channel_routing_with_parent(
                &turn_io(&ctx.http),
                provider,
                &settings,
                channel,
                None
            )
            .await
            .map(|_| ()),
            Err(crate::services::chat::settings::BotChannelRoutingGuardFailure::ChannelNotAllowed)
        );
        assert!(
            !route::provider_handles_channel(&turn_io(&ctx.http), provider, &settings, channel)
                .await
        );
    })
    .await;
}

#[tokio::test]
async fn system_resend_keeps_category_on_failed_reads_until_confirmed_removed() {
    let transport = Transport::start().await;
    let shared = crate::services::chat::make_shared_data_for_tests();
    let io = turn_io(&transport.ctx.http);
    let channel = ChannelId::new(940_632_889_000_101);
    let parent = channel.get() + 1;
    crate::services::chat::host_defer_gate::tests::map_channel(&shared, channel, "fixture").await;
    let guild = json!({
        "id": channel.to_string(), "type": 0, "guild_id": "96326000999", "name": "fixture",
        "position": 0, "permission_overwrites": [], "parent_id": parent.to_string()
    });
    let failed = (
        StatusCode::FORBIDDEN,
        json!({"message":"forbidden","code":50001}),
    );
    let restore = async |expected: Option<&str>| {
        route::auto_restore_session_force(&shared, channel, &io).await;
        let core = shared.core.lock().await;
        assert_eq!(core.sessions[&channel].category_name.as_deref(), expected);
    };
    let replies = || transport.channels.lock().unwrap();
    replies().insert(channel.get(), (StatusCode::OK, guild));
    restore(Some("c2b-live-cc")).await;
    replies().insert(parent, failed.clone());
    restore(Some("c2b-live-cc")).await;
    replies().insert(channel.get(), failed);
    restore(Some("c2b-live-cc")).await;
    replies().clear();
    restore(None).await;
}

async fn verify_channel_policy_fallbacks(
    transport: &Transport,
    data: &Data,
    original: &serenity::Message,
) {
    use route::{
        RuntimeChannelBindingStatus::{Owned, Unknown},
        observe_intake_channel, resolve_intake_channel_binding_status as binding,
    };
    let parent = ids::channel_id(original.channel_id);
    let settings = data.shared.settings.read().await.clone();
    let http = &turn_io(&transport.ctx.http);
    for (index, kind) in [(20, 10), (21, 11), (22, 12)] {
        let id = ChannelId::new(parent.get() + index);
        transport.channels.lock().unwrap().insert(id.get(), (StatusCode::OK, json!({
            "id": id.get().to_string(), "type": kind, "guild_id": "96326000999",
            "name": "child-without-provider-suffix", "parent_id": parent.get().to_string(), "owner_id": "1",
            "message_count": 0, "member_count": 1, "thread_metadata": {"archived": false,
                "locked": false, "auto_archive_duration": 1440, "archive_timestamp": "2026-10-12T00:00:00Z"}
        })));
        let before = transport.channel_reads(parent);
        let mut child = original.clone();
        child.channel_id = ids::sdk_channel(id);
        child.id = serenity::MessageId::new(original.id.get() + index);
        transport.send(data, child).await;
        assert_eq!(transport.channel_reads(id), 1);
        assert_eq!(transport.channel_reads(parent) - before, 1);
        let obs = observe_intake_channel(http, id).await;
        assert_eq!(obs.effective_channel_id(), parent, "thread kind {kind}");
        for (provider, accepted) in [(&data.provider, true), (&ProviderKind::Codex, false)] {
            let policy = obs.validate(provider, &settings, Some(false));
            assert_eq!(policy.is_ok(), accepted);
        }
        assert_eq!(binding(http, &data.provider, &obs).await, Owned);
    }

    let failed = ChannelId::new(parent.get() + 23);
    for id in [parent, failed] {
        transport.channels.lock().unwrap().insert(
            id.get(),
            (
                StatusCode::FORBIDDEN,
                json!({"message": "fixture forbidden", "code": 50001}),
            ),
        );
    }
    for (id, expected) in [(parent, Owned), (failed, Unknown)] {
        let obs = observe_intake_channel(http, id).await;
        assert_eq!(binding(http, &data.provider, &obs).await, expected);
    }
    let before = transport.channel_reads(parent);
    route::scope_intake_reads(true, async {
        let read = route::resolve_channel_category;
        assert!(read(http, None, parent).await.0.is_none());
        transport.channels.lock().unwrap().clear();
        for _ in 0..2 {
            let name = read(http, None, parent).await.0;
            assert_eq!(name.as_deref(), Some("c2b-live-cc"));
        }
    })
    .await;
    assert_eq!(transport.channel_reads(parent) - before, 2);
}

struct Outcome {
    original: Value,
    after: Value,
    queued: Vec<Intervention>,
    durable: Vec<Intervention>,
    checkpoint: Option<u64>,
    http: Vec<(Method, String)>,
    message: MessageId,
    notices: Vec<String>,
    followup_checkpoint: Option<u64>,
    logs: String,
}

async fn live_fixture(
    branch: Branch,
    root: &Path,
) -> (serenity::Message, Arc<crate::services::chat::SharedData>) {
    let channel = ChannelId::new(branch.channel());
    let message_id = MessageId::new(branch.channel() + 4);
    assert!(crate::domain::human_input::is_real_discord_message_id_value(message_id.get()));
    let mut message = discord_mock::user_message(message_id.get(), "  original live input  ");
    message.channel_id = ids::sdk_channel(channel);
    message.guild_id = Some(serenity::GuildId::new(96_326_000_999));
    if matches!(branch, Branch::AllowedBot) {
        message.content = "DISPATCH: original live input".into();
    }
    message.author.bot = matches!(branch, Branch::AllowedBot);
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    {
        let mut settings = shared.settings.write().await;
        settings.owner_user_id = Some(message.author.id.get());
        settings.allow_all_users = true;
        settings.allowed_channel_ids = vec![channel.get()];
        if message.author.bot {
            settings.allowed_bot_ids.push(message.author.id.get());
        }
    }
    crate::services::chat::host_defer_gate::tests::map_channel(&shared, channel, "c2b-live-cc")
        .await;
    {
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        session.current_path = Some(root.join("workspace").display().to_string());
    }
    (message, shared)
}

async fn invoke(branch: Branch, root: &Path, trace: &Trace) -> Outcome {
    let (message, mut shared) = live_fixture(branch, root).await;
    Arc::get_mut(&mut shared).unwrap().owner_wake = |_, _| {};
    let channel = ids::channel_id(message.channel_id);
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(&ProviderKind::Claude);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let (queue_path, _) =
        crate::services::turn_orchestrator::v2_queue(&persistence, channel).unwrap();
    let message_id = ids::message_id(message.id);
    shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&channel)
        .unwrap()
        .pending_uploads = vec!["retained-upload".into()];
    match branch {
        Branch::AllowedBot | Branch::DrainMode => shared
            .restart
            .restart_pending
            .store(true, Ordering::Relaxed),
        Branch::IdleBacklog => {
            let older = MessageId::new(channel.get() + 3);
            let backlog = Intervention {
                author_id: UserId::new(message.author.id.get() + 1),
                author_is_bot: false,
                message_id: older,
                queued_generation: crate::services::chat::runtime_store::process_generation(),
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
            crate::services::chat::mailbox_enqueue_intervention(
                &shared,
                &ProviderKind::Claude,
                channel,
                backlog,
            )
            .await;
            assert!(
                mailbox_snapshot(&shared, channel)
                    .await
                    .v2_queue
                    .is_some_and(|(count, _)| count > 0),
                "fixture retains the idle Soft backlog"
            );
        }
    }
    let mut transport = Transport::start().await;
    assert!(
        shared
            .http
            .gateway
            .set(bot_http::connection(transport.ctx.clone()))
            .is_ok()
    );
    shared.turn_view_reconciler.enable_test_http_reactions();
    assert_eq!(
        route::resolve_runtime_channel_binding_status(
            &turn_io(&transport.ctx.http),
            &ProviderKind::Claude,
            channel
        )
        .await,
        route::RuntimeChannelBindingStatus::Owned,
        "fixture has a real AgentDef-owned GuildText binding"
    );
    assert!(
        route::provider_handles_channel(
            &turn_io(&transport.ctx.http),
            &ProviderKind::Claude,
            &shared.settings.read().await.clone(),
            channel
        )
        .await,
        "fixture passes current provider routing"
    );
    assert!(
        crate::services::chat::settings::check_auth(
            ids::user_id(message.author.id),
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
    if matches!(branch, Branch::IdleBacklog) {
        verify_channel_reads(&transport, &data, &message, trace).await;
    }
    let ctx = transport.ctx.clone();
    let event = serenity::FullEvent::Message {
        new_message: message,
    };
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            owner.fault = Fault::Before;
            Ok(())
        })
        .await
        .unwrap();
    let task_data = data.clone();
    let task_ctx = ctx.clone();
    let mut called = tokio::spawn(async move {
        let _ = super::handle_event(&task_ctx, &event, &task_data).await;
        event
    });
    let completed = tokio::time::timeout(Duration::from_secs(10), &mut called).await;
    if completed.is_err() {
        called.abort();
        let _ = called.await;
    }
    let event = completed
        .expect("fixture: native FullEvent completed; timeout is not a live-gate mutant kill")
        .expect("fixture: native handler task remained healthy");
    let serenity::FullEvent::Message { new_message } = event else {
        unreachable!()
    };
    let after = serde_json::to_value(&new_message).unwrap();
    let (now, instant) = (std::time::SystemTime::now(), Instant::now());
    let queued = mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
        .await
        .unwrap()
        .into_iter()
        .map(|item| pending_queue_item_to_intervention(item, now, instant))
        .collect();
    let read_durable = || {
        let snapshot: SnapshotV2 = match std::fs::read(&queue_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => panic!("{error}"),
        };
        snapshot
            .items
            .into_iter()
            .map(|item| pending_queue_item_to_intervention(item, now, instant))
            .collect::<Vec<_>>()
    };
    let durable = read_durable();
    mailbox
        .v2_request(|slot| {
            let owner = slot.as_mut().unwrap();
            assert!(owner.fault == Fault::Before);
            owner.fault = Fault::None;
            Ok(())
        })
        .await
        .unwrap();
    let checkpoint = shared.last_message_ids.get(&channel).map(|entry| *entry);
    if matches!(branch, Branch::IdleBacklog) {
        assert_eq!(transport.channel_reads(channel), 1, "live restore");
    }
    let http = transport.calls.lock().unwrap().clone();
    let logs = String::from_utf8(trace.0.lock().unwrap().clone()).unwrap();
    let mut later = new_message.clone();
    later.id = serenity::MessageId::new(message_id.get() + 1);
    if matches!(branch, Branch::AllowedBot) {
        later.content = format!("DISPATCH: later-{} - follow-up input", later.id);
    } else {
        later.content.push_str(" later");
    }
    let later_event = serenity::FullEvent::Message { new_message: later };
    for _ in 0..2 {
        super::handle_event(&ctx, &later_event, &data)
            .await
            .expect("later input and its duplicate succeed");
    }
    let followup_checkpoint = shared.last_message_ids.get(&channel).map(|entry| *entry);
    let saved = read_durable();
    assert!(
        saved.iter().all(
            |row| !row.source_message_ids.contains(&message_id) && row.message_id != message_id
        ),
        "failed input is absent even after a later input is saved"
    );
    let notices = transport.notices.lock().unwrap().clone();
    shared.mailboxes.remove_fixture_for_test(channel);
    transport.http.abort();
    transport.gateway.abort();
    let _ = (&mut transport.http).await;
    let _ = (&mut transport.gateway).await;
    Outcome {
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

fn with_gateway(
    test: &str,
    branches: &[Branch],
    run: impl FnOnce(&Path, &Trace, tokio::runtime::Runtime),
) {
    let qualified = format!("{}::{test}", module_path!().split_once("::").unwrap().1);
    if !crate::services::chat::test_fixtures::recorder::api_child(
        &qualified,
        env!("CARGO_CRATE_NAME"),
    ) {
        return;
    }
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let scratch = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(scratch.path()).unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        &root,
    );
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    for name in ["claude", "codex"] {
        let binary = bin.join(name);
        std::fs::write(&binary, "#!/bin/sh\nprintf '%s %s\\n' \"$0\" \"$*\" >> \"$ADK_C2B_TEST_PROCESS_LOG\"\nexit 97\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let _process_log = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "ADK_C2B_TEST_PROCESS_LOG",
        &root.join("process-calls"),
    );
    let _providers = [
        ("AGENTDESK_CLAUDE_PATH", "claude"),
        ("AGENTDESK_CODEX_PATH", "codex"),
    ]
    .map(|(key, name)| {
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(key, &bin.join(name))
    });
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
    run(&root, &trace, runtime);
}

fn run(test: &str, branches: &[Branch]) {
    with_gateway(test, branches, |root, trace, runtime| {
        verify_save_failure(branches, root, trace, runtime)
    });
}

fn verify_save_failure(
    branches: &[Branch],
    root: &Path,
    trace: &Trace,
    runtime: tokio::runtime::Runtime,
) {
    let outcomes = runtime.block_on(async {
        let mut outcomes = Vec::new();
        for &branch in branches {
            outcomes.push((branch, Box::pin(invoke(branch, root, trace)).await));
        }
        outcomes
    });
    drop(runtime);
    for (branch, outcome) in outcomes {
        assert_eq!(
            outcome.original, outcome.after,
            "{branch:?}: the whole gateway Message stays original"
        );
        let notice = "몇 분 뒤에도 시작되지 않으면 다시 보내 주세요";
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
        assert!(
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
fn unrelated_recovery_allows_timed_live_intake_with_and_without_one_upload() {
    use crate::services::chat::shared_state::RestartWork;
    use crate::services::cluster::intake_turn::IntakeExecution;
    use input::start::attachments::TEST_DOWNLOADS;
    let branch = Branch::IdleBacklog;
    with_gateway(
        "unrelated_recovery_allows_timed_live_intake_with_and_without_one_upload",
        &[branch],
        |root, _, runtime| {
            let _timing =
                tracing::subscriber::set_default(crate::logging::test_capture::intake_subscriber());
            runtime.block_on(async {
            let (mut message, shared) = live_fixture(branch, root).await;
            let channel = ids::channel_id(message.channel_id);
            let other = ChannelId::new(channel.get()+10);
            shared.restart.reconcile_done.store(false, Ordering::Release);
            assert!(shared.channel_restart_recovery_pending(channel));
            shared.register_restart_recovery([(other, RestartWork::History)]);
            let transport = Transport::start().await;
            assert!(shared.http.gateway.set(bot_http::connection(transport.ctx.clone())).is_ok());
            shared.http.cached_bot_token.set("test-token".into()).unwrap();
            let data = Arc::new(Data { shared: shared.clone(), token: "test-token".into(), provider: ProviderKind::Claude });
            let delivered = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let seen = delivered.clone();
            let _probe = input::boot_probe::install_final_local_probe(move |submission| {
                let id = submission.request.user_msg_id;
                assert!(crate::logging::intake_timing::span_for(id.get()).id().is_some());
                seen.borrow_mut().push((id, submission.preloaded_uploads.clone()));
                Ok(IntakeExecution::Executed)
            });
            let url = "https://cdn.discordapp.com/attachments/9284/1/one.txt";
            let first = message.id;
            let second = serenity::MessageId::new(first.get()+1);
            for (started, id) in [first, second].into_iter().enumerate() {
                if id == second {
                    message.content = "with one file".into();
                    message.id = id;
                    TEST_DOWNLOADS.with(|map| map.borrow_mut().insert(url.into(), b"one".to_vec()));
                    message.attachments.push(serde_json::from_value(json!({
                        "id": "940632600000060", "filename":"one.txt", "size":3, "url": url, "proxy_url":url
                    })).unwrap());
                }
                let event = serenity::FullEvent::Message { new_message: message.clone() };
                Box::pin(super::handle_event(&transport.ctx,&event,&data)).await.unwrap();
                wait_started(&delivered, started + 1).await;
                Box::pin(super::handle_event(&transport.ctx, &event, &data)).await.unwrap();
                assert_eq!(delivered.borrow().len(), started + 1);
                assert!(!shared.restart.reconcile_done.load(Ordering::Acquire));
                assert!(shared.channel_restart_recovery_pending(other));
            }
            TEST_DOWNLOADS.with(|map| map.borrow_mut().remove(url));
            let rows = delivered.borrow();
            assert_eq!(rows.len(),2);
            assert_eq!(rows[0].0.get(), first.get());
            assert!(rows[0].1.is_empty());
            assert_eq!(rows[1].0.get(), second.get());
            assert_eq!(rows[1].1.len(),1);
            assert!(rows[1].1[0].history_record().contains("one.txt"));
            assert!(!transport.notices.lock().unwrap().iter().any(|text|text.contains("글을 보관했어요. 준비되면 자동으로 전달해요. 따로 하실 일은 없어요.")));
        });
        },
    );
}

#[test]
fn allowed_bot_reports_queue_save_failure() {
    run(
        "allowed_bot_reports_queue_save_failure",
        &[Branch::AllowedBot],
    );
}

#[test]
fn drain_and_idle_backlog_ask_to_resend_a_lost_input() {
    run(
        "drain_and_idle_backlog_ask_to_resend_a_lost_input",
        &[Branch::DrainMode, Branch::IdleBacklog],
    );
}

#[tokio::test(flavor = "current_thread")]
async fn thread_dedup_releases_shard_and_checks_the_same_stamp() {
    use crate::services::chat::input::queue_effects::{
        Arrival, admit_message_id, parent_owns_message,
    };
    use std::future::{pending, ready};
    use tokio::sync::{Barrier, mpsc, oneshot};

    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let entries = &shared.dispatch.intake_dedup;
    let provider = ProviderKind::Claude;
    let parent = ChannelId::new(940_632_888_000_000);
    let source = MessageId::new(parent.get() + 1);
    let key = format!("mid:{source}");
    let first = Instant::now();
    let budget = Duration::from_secs(3);
    assert_eq!(
        admit_message_id(entries, &provider, source, None, first, ready(false)).await,
        Arrival::First
    );

    let (entered, mut blocked) = mpsc::channel(2);
    let release = Arc::new(Barrier::new(3));
    let promote = || {
        let (shared, entered, release) = (shared.clone(), entered.clone(), release.clone());
        tokio::spawn(async move {
            let provider = ProviderKind::Claude;
            admit_message_id(
                &shared.dispatch.intake_dedup,
                &provider,
                source,
                Some(parent),
                Instant::now(),
                async {
                    entered.send(()).await.unwrap();
                    release.wait().await;
                    parent_owns_message(&shared, Some(parent), source).await
                },
            )
            .await
        })
    };
    let left = promote();
    tokio::time::timeout(budget, blocked.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(entries.try_get(&key).try_unwrap(), Some(stamp) if *stamp == (first, false, None)),
        "an unfinished mailbox probe must not pin its DashMap shard"
    );
    let right = promote();
    tokio::time::timeout(budget, blocked.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(budget, release.wait()).await.unwrap();
    let outcomes = tokio::time::timeout(budget, async {
        [left.await.unwrap(), right.await.unwrap()]
    })
    .await
    .unwrap();
    assert!(matches!(
        outcomes,
        [Arrival::Promoted, Arrival::Changed] | [Arrival::Changed, Arrival::Promoted]
    ));

    let changed = MessageId::new(parent.get() + 2);
    let changed_key = format!("mid:{changed}");
    entries.insert(changed_key.clone(), (first, false, None));
    let (ready_probe, waiting) = oneshot::channel();
    let (release_probe, wait_for_change) = oneshot::channel();
    let changed_shared = shared.clone();
    let old = tokio::spawn(async move {
        admit_message_id(
            &changed_shared.dispatch.intake_dedup,
            &ProviderKind::Claude,
            changed,
            Some(parent),
            Instant::now(),
            async {
                ready_probe.send(()).unwrap();
                wait_for_change.await.unwrap();
                false
            },
        )
        .await
    });
    tokio::time::timeout(budget, waiting)
        .await
        .unwrap()
        .unwrap();
    let new_stamp = (Instant::now(), false, None);
    assert_ne!(new_stamp, (first, false, None));
    entries.insert(changed_key.clone(), new_stamp);
    release_probe.send(()).unwrap();
    assert_eq!(
        tokio::time::timeout(budget, old).await.unwrap().unwrap(),
        Arrival::Changed
    );
    assert_eq!(*entries.get(&changed_key).unwrap(), new_stamp);

    let (ready_probe, waiting) = oneshot::channel();
    let cancelled_shared = shared.clone();
    let cancelled = tokio::spawn(async move {
        admit_message_id(
            &cancelled_shared.dispatch.intake_dedup,
            &ProviderKind::Claude,
            changed,
            Some(parent),
            Instant::now(),
            async {
                ready_probe.send(()).unwrap();
                pending::<bool>().await
            },
        )
        .await
    });
    tokio::time::timeout(budget, waiting)
        .await
        .unwrap()
        .unwrap();
    cancelled.abort();
    assert!(cancelled.await.unwrap_err().is_cancelled());
    assert_eq!(*entries.get(&changed_key).unwrap(), new_stamp);

    let active = MessageId::new(parent.get() + 3);
    let merged = MessageId::new(parent.get() + 4);
    let head = MessageId::new(parent.get() + 5);
    let author = UserId::new(7);
    let mailbox = shared.mailbox(parent);
    assert!(
        mailbox
            .try_start_turn(Arc::new(CancelToken::new()), author, active)
            .await
    );
    let queued = Intervention {
        author_id: author,
        author_is_bot: false,
        message_id: head,
        queued_generation: crate::services::chat::runtime_store::process_generation(),
        source_message_ids: vec![head, merged],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: "parent backlog".into(),
        mode: InterventionMode::Soft,
        created_at: first,
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    };
    crate::services::chat::mailbox_enqueue_intervention(&shared, &provider, parent, queued).await;
    let injected = MessageId::new(parent.get() + 6);
    let inject_gate =
        crate::services::chat::input::busy_send::test_support::open_gate(parent.get());
    crate::services::chat::runtime_store::dispatched::record_joined(&provider, parent, injected)
        .unwrap();
    for original in [active, merged, injected] {
        entries.insert(format!("mid:{original}"), (first, false, None));
        assert_eq!(
            admit_message_id(
                entries,
                &provider,
                original,
                Some(parent),
                Instant::now(),
                parent_owns_message(&shared, Some(parent), original),
            )
            .await,
            Arrival::ParentOwns,
        );
        assert_eq!(
            admit_message_id(
                entries,
                &provider,
                original,
                Some(parent),
                Instant::now(),
                ready(false)
            )
            .await,
            Arrival::Duplicate,
        );
    }
    drop(inject_gate);
    shared.mailboxes.remove_fixture_for_test(parent);
}

#[tokio::test]
async fn a_thread_message_runs_when_its_parent_queue_cannot_be_read() {
    use crate::services::chat::input::queue_effects::{
        Arrival, admit_message_id, parent_owns_message,
    };

    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let provider = &shared.provider;
    let parent = ChannelId::new(940_632_889_000_000);
    let message = MessageId::new(parent.get() + 1);
    let queue = crate::services::turn_orchestrator::pending_queue_file_path(
        provider,
        &shared.token_hash,
        parent,
    )
    .unwrap();
    std::fs::create_dir_all(queue.parent().unwrap()).unwrap();
    std::fs::write(&queue, "[]").unwrap();

    let entries = &shared.dispatch.intake_dedup;
    let now = Instant::now();
    let in_parent = std::future::ready(false);
    let first = admit_message_id(entries, provider, message, None, now, in_parent).await;
    let in_thread = parent_owns_message(&shared, Some(parent), message);
    let second = admit_message_id(entries, provider, message, Some(parent), now, in_thread).await;
    assert_eq!([first, second], [Arrival::First, Arrival::Promoted]);
}

#[test]
fn routine_announce_and_authorized_reply_reach_the_same_inherited_thread_intake() {
    use crate::domain::bot_role::UtilityBotRole;
    use crate::services::cluster::intake_turn::{IntakeExecution, TurnKind};

    let branch = Branch::IdleBacklog;
    with_gateway(
        "routine_announce_and_authorized_reply_reach_the_same_inherited_thread_intake",
        &[branch],
        |root, _, runtime| {
            runtime.block_on(async {
                let (mut first, mut shared) = live_fixture(branch, root).await;
                let parent = ids::channel_id(first.channel_id);
                let thread = ChannelId::new(parent.get() + 20);
                let human = first.author.clone();
                let announce = serenity::UserId::new(parent.get() + 21);
                {
                    let mut settings = shared.settings.write().await;
                    settings.allow_all_users = false;
                    assert_eq!(settings.allowed_channel_ids, vec![parent.get()]);
                    assert!(!settings.allowed_bot_ids.contains(&announce.get()));
                }
                let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
                crate::services::chat::outbound::bot_http::clients(&registry)
                    .set_utility_bot_user_id_for_tests(UtilityBotRole::Command, announce.get())
                    .await;
                let notify = serenity::UserId::new(parent.get() + 23);
                crate::services::chat::outbound::bot_http::clients(&registry)
                    .set_utility_bot_user_id_for_tests(UtilityBotRole::Notify, notify.get())
                    .await;
                Arc::get_mut(&mut shared).unwrap().health_registry = std::sync::Arc::downgrade(&registry);
                shared.restart.reconcile_done.store(true, Ordering::Release);
                let transport = Transport::start().await;
                assert!(shared.http.gateway.set(bot_http::connection(transport.ctx.clone())).is_ok());
                shared.http.cached_bot_token.set("test-token".into()).unwrap();
                transport.channels.lock().unwrap().insert(thread.get(), (StatusCode::OK, json!({
                    "id": thread.to_string(), "type": 11, "guild_id": "96326000999",
                    "name": "routine-thread-with-no-provider-suffix", "parent_id": parent.to_string(),
                    "owner_id": announce.to_string(), "message_count": 0, "member_count": 1,
                    "thread_metadata": {"archived": false, "locked": false,
                        "auto_archive_duration": 1440, "archive_timestamp": "2026-10-12T00:00:00Z"}
                })));
                let data = Data { shared, token: "test-token".into(), provider: ProviderKind::Claude };
                let observed = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                let rows = observed.clone();
                let _probe = input::boot_probe::install_final_local_probe(move |submission| {
                    rows.borrow_mut().push((submission.provider.clone(), submission.request.clone()));
                    Ok(IntakeExecution::Executed)
                });

                first.channel_id = ids::sdk_channel(thread);
                first.author.id = announce;
                first.author.bot = true;
                first.content = "Run the scheduled briefing".into();
                transport.send(&data, first.clone()).await;
                wait_started(&observed, 1).await;

                let mut answer = first.clone();
                answer.id = serenity::MessageId::new(first.id.get() + 1);
                answer.author.id = transport.ctx.cache.current_user().id;
                answer.content = "The briefing result".into();
                let mut reply = first.clone();
                reply.id = serenity::MessageId::new(first.id.get() + 2);
                reply.author = human.clone();
                reply.content = "Which date did you check?".into();
                reply.message_reference = Some(serenity::MessageReference::from((ids::sdk_channel(thread), answer.id)));
                reply.referenced_message = Some(answer.into());
                transport.send(&data, reply.clone()).await;
                wait_started(&observed, 2).await;

                let mut stranger = first.clone();
                stranger.id = serenity::MessageId::new(first.id.get() + 3);
                stranger.author.id = serenity::UserId::new(parent.get() + 22);
                transport.send(&data, stranger).await;

                let mut dispatch = first.clone();
                dispatch.author.id = notify;
                dispatch.content = "DISPATCH: verify the thread".into();
                dispatch.id = serenity::MessageId::new(first.id.get() + 4);
                transport.send(&data, dispatch.clone()).await;
                data.shared.settings.write().await.allowed_bot_ids.push(notify.get());
                let mut alert = dispatch.clone();
                alert.id = serenity::MessageId::new(first.id.get() + 5);
                alert.content = crate::domain::outbound::alert_origin::prepend_operational_alert_origin(&dispatch.content);
                transport.send(&data, alert).await;
                dispatch.id = serenity::MessageId::new(first.id.get() + 6);
                transport.send(&data, dispatch.clone()).await;
                wait_started(&observed, 3).await;
                assert!(transport.channel_reads(parent) > 0);
                let policy = route::observe_intake_channel(&turn_io(&transport.ctx.http), thread).await;
                assert_eq!(policy.effective_channel_id(), parent);

                #[cfg(unix)]
                {
                    let mut card = crate::services::chat::test_fixtures::discord_http::message_json(
                        thread.get(),parent.get(),transport.ctx.cache.current_user().id.get(),"완료","2026-12-05T14:08:00Z");
                    card["author"]["bot"] = json!(true);
                    card["components"] = json!([{"type":1,"components":[{"type":2,"style":1,"custom_id":"adk:bg:connect","label":"스레드 연결"}]}]);
                    transport.channels.lock().unwrap().get_mut(&thread.get()).unwrap().1["owner_id"] =
                        json!(transport.ctx.cache.current_user().id);
                    *transport.starter.lock().unwrap() = Some(card);
                    let mut output_reply = reply.clone();
                    output_reply.id = serenity::MessageId::new(first.id.get()+7);
                    transport.send(&data,output_reply.clone()).await;
                    assert!(nothing_waits(&data, thread).await);
                    assert!(observed.borrow().iter().all(|(_,req)| req.user_msg_id.get() != output_reply.id.get()));
                }
                let rows = observed.borrow();
                let delivered = rows.iter().find(|(_, request)| request.user_msg_id.get() == dispatch.id.get())
                    .expect("explicitly allowed driver input must reach the thread");
                assert_eq!(delivered.1.request_owner.get(), notify.get());
                assert_eq!(delivered.1.user_text, dispatch.content);
                assert_eq!(rows.len(), 3);
                for (provider, request) in rows.iter() {
                    assert_eq!(provider, &ProviderKind::Claude);
                    assert_eq!(request.channel_id, thread);
                    assert_eq!(request.turn_kind, TurnKind::Foreground);
                }
                assert_eq!(rows[0].1.user_msg_id.get(), first.id.get());
                assert_eq!(rows[0].1.request_owner.get(), announce.get());
                assert_eq!(rows[0].1.user_text, first.content);
                assert_eq!(rows[1].1.user_msg_id.get(), reply.id.get());
                assert_eq!(rows[1].1.request_owner.get(), human.id.get());
                assert_eq!(rows[1].1.user_text, reply.content);
                assert!(rows[1].1.has_reply_boundary);
                assert!(rows[1].1.reply_context.as_deref().is_some_and(|text| text.contains("The briefing result")));
                assert!(transport.notices.lock().unwrap().is_empty());
            });
        },
    );
}

#[tokio::test(flavor = "current_thread")]
async fn agy_standby_live_gate_leaves_checkpoint_untouched() {
    use crate::services::chat::test_fixtures::classification_order_tests::agy_boot;
    if !crate::services::tui_o::cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::agy_standby_live_gate_leaves_checkpoint_untouched"
    )) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    crate::services::chat::agentdesk_config::write_bindings_for_test(
        root.path(),
        json!([{
            "id":"one","name":"One","provider":"antigravity","channels":{"antigravity":Branch::DrainMode.channel().to_string()}
        }]),
    );
    let (message, shared) = live_fixture(Branch::DrainMode, root.path()).await;
    let channel = ids::channel_id(message.channel_id);
    let _boot = agy_boot(channel.get(), "mini");
    let transport = Transport::start().await;
    transport.channels.lock().unwrap().insert(
        channel.get(),
        (
            StatusCode::OK,
            json!({
                "id":channel.to_string(),"guild_id":"96326000999","name":"fixture-agy","type":0
            }),
        ),
    );
    let data = Data {
        shared: shared.clone(),
        provider: ProviderKind::Antigravity,
        token: "fixture".into(),
    };
    assert!(super::gate::left_for_remote_writer(&data, channel.get()));
    transport.send(&data, message).await;
    assert!(!shared.last_message_ids.contains_key(&channel));
    assert!(nothing_waits(&data, channel).await);
    assert!(transport.notices.lock().unwrap().is_empty());
}

#[test]
fn live_inputs_keep_order_across_slow_rejected_and_cancelled_reads() {
    use crate::test_support::wait::{WAIT_CAP, await_within};
    let branch = Branch::IdleBacklog;
    let check = async |root: &Path| {
        let (original, shared) = live_fixture(branch, root).await;
        let transport = Transport::start().await;
        let token = String::from("test-token");
        let cached = &shared.http.gateway;
        assert!(
            cached
                .set(bot_http::connection(transport.ctx.clone()))
                .is_ok()
        );
        shared.http.cached_bot_token.set(token.clone()).unwrap();
        let data = Data {
            shared,
            token,
            provider: ProviderKind::Claude,
        };
        let parent = original.channel_id;
        let thread = serenity::ChannelId::new(parent.get() + 20);
        let info = json!({
            "id": thread, "type": 11, "guild_id": original.guild_id,
            "parent_id": parent, "name": "busy-thread"
        });
        transport
            .channels
            .lock()
            .unwrap()
            .insert(thread.get(), (StatusCode::OK, info));
        let delivered = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = delivered.clone();
        let _probe = input::boot_probe::install_final_local_probe(move |submission| {
            seen.borrow_mut().push(submission.request.user_msg_id);
            Ok(input::IntakeExecution::Executed)
        });
        let mut expected = Vec::new();
        for (offset, reject, cancel) in [(0u64, false, false), (3, true, false), (6, false, true)] {
            let message = |n: u64| {
                let mut msg = original.clone();
                msg.id = serenity::MessageId::new(original.id.get() + offset + n);
                msg
            };
            let (mut first, second, mut child) = (message(0), message(1), message(2));
            child.channel_id = thread;
            if reject {
                first.author.id = transport.ctx.cache.current_user().id;
            }
            let held = discord_mock::hang_channel_reads(parent.get(), 1);
            let mut earlier = Box::pin(transport.send(&data, first));
            tokio::select! {
                _ = held.1.entered.notified() => (),
                () = &mut earlier => panic!("first input did not reach channel lookup"),
            }
            let mut later = Box::pin(transport.send(&data, second));
            expected.push(ids::message_id(child.id));
            tokio::select! {
                biased;
                () = &mut later => panic!("later input overtook the stalled input"),
                () = async {
                    transport.send(&data, child).await;
                    wait_started(&delivered, expected.len()).await;
                } => (),
            }
            assert_eq!(*delivered.borrow(), expected);
            if cancel {
                drop(earlier);
                held.1.release.notify_one();
                later.await;
            } else {
                held.1.release.notify_one();
                tokio::join!(earlier, later);
                if !reject {
                    expected.push(ids::message_id(message(0).id));
                }
            }
            expected.push(ids::message_id(message(1).id));
            wait_started(&delivered, expected.len()).await;
            assert_eq!(*delivered.borrow(), expected);
        }
    };
    with_gateway(
        "live_inputs_keep_order_across_slow_rejected_and_cancelled_reads",
        &[branch],
        |root, _, runtime| {
            runtime.block_on(await_within(check(root), WAIT_CAP));
            runtime.block_on(await_within(check_across_receivers(root, branch), WAIT_CAP));
        },
    );
}

async fn check_across_receivers(root: &Path, branch: Branch) {
    use crate::services::chat::{
        DiscordBotSettings,
        recovery::boot::{
            shared_data::{ProcessLifecycleCounters, RuntimeServices, run_bot_build_shared_data},
            startup_doctor::ReconcileBarrier,
        },
    };
    use tokio::sync::{Notify, Semaphore};
    let channel = ChannelId::new(branch.channel());
    let parent = ids::sdk_channel(channel);
    let thread = serenity::ChannelId::new(channel.get() + 31);
    let base = channel.get() + 100;
    let message = |offset: u64| {
        let mut msg = discord_mock::user_message(base + offset, "ordered live input");
        msg.channel_id = parent;
        msg.guild_id = Some(serenity::GuildId::new(96_326_000_999));
        msg
    };
    let mut config = crate::config::runtime_config_optional().unwrap();
    let agent_id = format!("c2b-live-{}", branch as u64);
    config.discord.channel_ai_switch = vec![agent_id.clone()];
    let switch = |provider: &ProviderKind| {
        let mut config = config.clone();
        let agent = config.agents.iter_mut().find(|a| a.id == agent_id).unwrap();
        let mut binding = agent.channels.get("claude").unwrap().clone();
        binding.provider = None;
        agent.channels = crate::config::AgentChannels::new().with(provider.as_str(), binding);
        agent.provider = provider.as_str().into();
        crate::config_live_reload::install(config);
    };
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let boot = ReconcileBarrier::inactive(0, registry.clone());
    let counters = || ProcessLifecycleCounters::new(Arc::default(), Arc::default(), Arc::default());
    let transport = Transport::start().await;
    let other = Transport::start_for(discord_mock::BOT_ID + 1).await;
    let runtime = async |provider: ProviderKind, transport: &Transport| {
        let token = format!("fixture-runtime-{}", provider.as_str());
        let settings = DiscordBotSettings {
            provider: provider.clone(),
            owner_user_id: Some(message(0).author.id.get()),
            allow_all_users: true,
            allowed_channel_ids: vec![channel.get()],
            ..Default::default()
        };
        let shared = run_bot_build_shared_data(
            settings,
            &provider,
            RuntimeServices::new(
                Vec::new(),
                crate::utils::discord::discord_token_hash(&token),
                &boot,
                None,
            ),
            counters(),
            &[],
        );
        shared.receiver_gate.acquired();
        shared.restart.reconcile_done.store(true, Ordering::Release);
        assert!(
            shared
                .http
                .gateway
                .set(bot_http::connection(transport.ctx.clone()))
                .is_ok()
        );
        shared.http.cached_bot_token.set(token.clone()).unwrap();
        crate::services::chat::host_defer_gate::tests::map_channel(&shared, channel, "c2b-live-cc")
            .await;
        shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&channel)
            .unwrap()
            .current_path = Some(root.join("workspace").display().to_string());
        registry
            .register(provider.as_str().into(), shared.clone())
            .await;
        transport.channels.lock().unwrap().insert(
            thread.get(),
            (
                StatusCode::OK,
                json!({
                    "id": thread, "type": 11, "guild_id": message(0).guild_id,
                    "parent_id": parent, "name": "switch-thread"
                }),
            ),
        );
        Data {
            shared,
            token,
            provider,
        }
    };
    switch(&ProviderKind::Claude);
    let old = runtime(ProviderKind::Claude, &transport).await;
    let new = runtime(ProviderKind::Codex, &other).await;
    assert_ne!(
        transport.ctx.cache.current_user().id,
        other.ctx.cache.current_user().id
    );

    let delivered = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = delivered.clone();
    let _probe = input::boot_probe::install_final_local_probe(move |submission| {
        seen.borrow_mut().push((
            submission.request.user_msg_id.get(),
            submission.provider.clone(),
        ));
        Ok(input::IntakeExecution::Executed)
    });
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Semaphore::new(0));
    let pause = input::boot_probe::pause_boot_preflight_for_tests(entered.clone(), release.clone());
    let mut earlier = Box::pin(transport.send(&old, message(0)));
    tokio::select! {
        () = entered.notified() => (),
        () = &mut earlier => panic!("old receiver did not reach admitted input"),
    }
    other.send(&new, message(0)).await;
    switch(&ProviderKind::Codex);
    other.send(&new, message(0)).await;
    transport.send(&old, message(1)).await;
    let mut later = Box::pin(other.send(&new, message(1)));
    let mut child = message(2);
    child.channel_id = thread;
    tokio::select! {
        biased;
        () = &mut later => panic!("new receiver overtook the admitted old receiver"),
        () = async {
            other.send(&new, child).await;
            wait_started(&delivered, 1).await;
        } => (),
    }
    assert_eq!(*delivered.borrow(), [(base + 2, ProviderKind::Codex)]);
    release.add_permits(1);
    tokio::join!(earlier, later);
    drop(pause);
    wait_started(&delivered, 3).await;
    assert_eq!(
        *delivered.borrow(),
        [
            (base + 2, ProviderKind::Codex),
            (base, ProviderKind::Claude),
            (base + 1, ProviderKind::Codex),
        ]
    );

    transport.send(&old, message(3)).await;
    switch(&ProviderKind::Claude);
    tokio::join!(
        transport.send(&old, message(3)),
        other.send(&new, message(3))
    );
    wait_started(&delivered, 4).await;
    assert_eq!(
        delivered.borrow().last(),
        Some(&(base + 3, ProviderKind::Codex))
    );
    tokio::join!(
        other.send(&new, message(4)),
        transport.send(&old, message(4))
    );
    wait_started(&delivered, 5).await;
    assert_eq!(
        delivered.borrow().last(),
        Some(&(base + 4, ProviderKind::Claude))
    );
    assert_eq!(delivered.borrow().len(), 5);

    let held = discord_mock::hang_channel_reads(parent.get(), 1);
    let mut cancelled = Box::pin(transport.send(&old, message(5)));
    tokio::select! {
        () = held.1.entered.notified() => (),
        () = &mut cancelled => panic!("old receiver did not reach channel lookup"),
    }
    switch(&ProviderKind::Codex);
    let mut later = Box::pin(other.send(&new, message(6)));
    let mut child = message(7);
    child.channel_id = thread;
    tokio::select! {
        biased;
        () = &mut later => panic!("new receiver overtook a stalled old channel read"),
        () = async {
            other.send(&new, child).await;
            wait_started(&delivered, 6).await;
        } => (),
    }
    assert_eq!(
        delivered.borrow().last(),
        Some(&(base + 7, ProviderKind::Codex))
    );
    drop(cancelled);
    held.1.release.notify_one();
    later.await;
    wait_started(&delivered, 7).await;
    assert_eq!(
        delivered.borrow().last(),
        Some(&(base + 6, ProviderKind::Codex))
    );
    assert_eq!(delivered.borrow().len(), 7);

    let mut rejected = message(8);
    rejected.author.id = other.ctx.cache.current_user().id;
    other.send(&new, rejected.clone()).await;
    switch(&ProviderKind::Claude);
    transport.send(&old, rejected).await;
    transport.send(&old, message(9)).await;
    wait_started(&delivered, 8).await;
    assert_eq!(
        delivered.borrow().last(),
        Some(&(base + 9, ProviderKind::Claude))
    );
    assert_eq!(delivered.borrow().len(), 8);
}

#[test]
fn first_input_goes_to_the_chosen_ai_outside_its_bot_channel_list_pg() {
    use crate::test_support::wait::{WAIT_CAP, await_within};
    let branch = Branch::IdleBacklog;
    let check = async |root: &Path| {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let mut config = crate::config::runtime_config_optional().unwrap();
        let agent_id = format!("c2b-live-{}", branch as u64);
        config.discord.channel_ai_switch = vec![agent_id];
        crate::config_live_reload::install(config.clone());
        crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
            .await
            .unwrap();
        let (message, _) = live_fixture(branch, root).await;
        let channel = ids::channel_id(message.channel_id);
        let (claude, codex) = (ProviderKind::Claude, ProviderKind::Codex);
        use crate::db::agents::{channel_ai, finish_switch};
        channel_ai(&pool, channel.get(), channel.get(), &claude, Some(&codex))
            .await
            .unwrap();
        finish_switch(&pool, channel.get(), &claude, &codex)
            .await
            .unwrap();
        let transport = Transport::start().await;
        let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
        let mut runtimes = Vec::new();
        for (provider, allowed) in [(&claude, channel.get()), (&codex, channel.get() + 900)] {
            let (_, mut shared) = live_fixture(branch, root).await;
            let data = Arc::get_mut(&mut shared).unwrap();
            data.pg_pool = Some(pool.clone());
            data.provider = provider.clone();
            data.health_registry = Arc::downgrade(&registry);
            shared.settings.write().await.allowed_channel_ids = vec![allowed];
            shared.restart.reconcile_done.store(true, Ordering::Release);
            let token = "test-token".to_string();
            shared.http.cached_bot_token.set(token.clone()).unwrap();
            let connected = bot_http::connection(transport.ctx.clone());
            assert!(shared.http.gateway.set(connected).is_ok());
            registry
                .register(provider.as_str().into(), shared.clone())
                .await;
            runtimes.push(Data {
                shared,
                token,
                provider: provider.clone(),
            });
        }
        let delivered = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = delivered.clone();
        let _probe = input::boot_probe::install_final_local_probe(move |submission| {
            seen.borrow_mut().push((
                submission.request.user_msg_id.get(),
                submission.provider.clone(),
            ));
            Ok(input::IntakeExecution::Executed)
        });
        transport.send(&runtimes[0], message.clone()).await;
        wait_started(&delivered, 1).await;
        assert_eq!(*delivered.borrow(), [(message.id.get(), codex)]);
        pool.close().await;
        db.drop().await;
    };
    with_gateway(
        "first_input_goes_to_the_chosen_ai_outside_its_bot_channel_list_pg",
        &[branch],
        |root, _, runtime| runtime.block_on(await_within(check(root), WAIT_CAP)),
    );
}

#[test]
fn forwarded_inputs_reach_live_intake() {
    use crate::services::chat::test_fixtures::classification_order_tests::forwarded_inputs;
    let branch = Branch::IdleBacklog;
    with_gateway(
        "forwarded_inputs_reach_live_intake",
        &[branch],
        |root, _, runtime| {
            runtime.block_on(async {
                let (message, shared) = live_fixture(branch, root).await;
                let transport = Transport::start().await;
                assert!(
                    shared
                        .http
                        .gateway
                        .set(bot_http::connection(transport.ctx.clone()))
                        .is_ok()
                );
                shared
                    .http
                    .cached_bot_token
                    .set("test-token".into())
                    .unwrap();
                let data = Data {
                    shared,
                    token: "test-token".into(),
                    provider: ProviderKind::Claude,
                };
                let delivered = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                let seen = delivered.clone();
                let _probe = input::boot_probe::install_final_local_probe(move |submission| {
                    seen.borrow_mut().push((
                        submission.request.user_msg_id,
                        submission.request.user_text.clone(),
                        submission.preloaded_uploads.len(),
                    ));
                    Ok(input::IntakeExecution::Executed)
                });
                use crate::services::provider::registry::fixture::{LIMITED, LIMITED_DESCRIPTOR};
                use crate::test_support::wait::{WAIT_CAP, await_within};
                let (mut direct, mut limited) = live_fixture(branch, root).await;
                Arc::get_mut(&mut limited)
                    .unwrap()
                    .runtime_ports
                    .provider_descriptor = |_| Ok(&LIMITED_DESCRIPTOR);
                assert!(
                    limited
                        .http
                        .gateway
                        .set(bot_http::connection(transport.ctx.clone()))
                        .is_ok()
                );
                limited
                    .http
                    .cached_bot_token
                    .set("test-token".into())
                    .unwrap();
                let limited = Data {
                    shared: limited,
                    token: data.token.clone(),
                    provider: data.provider.clone(),
                };
                let channel = ids::channel_id(direct.channel_id);
                direct.id = serenity::MessageId::new(message.id.get() - 3);
                let forwarded = forwarded_inputs(direct.clone()).remove(1);
                direct
                    .attachments
                    .clone_from(&forwarded.message_snapshots[0].attachments);
                let url = direct.attachments[0].url.clone();
                let history = || async {
                    let core = limited.shared.core.lock().await;
                    core.sessions.get(&channel).unwrap().history.len()
                };
                let before = history().await;
                for input in [direct, forwarded] {
                    transport.send(&limited, input).await;
                    assert!(
                        input::start::TEST_DOWNLOADS.with(|map| map.borrow().contains_key(&url))
                    );
                    assert!(delivered.borrow().is_empty());
                    assert!(!root.join("process-calls").exists());
                    assert!(nothing_waits(&limited, channel).await);
                    assert_eq!(history().await, before);
                }
                let public = crate::domain::provider::ProviderCatalogEntry::from_descriptor(
                    &LIMITED_DESCRIPTOR,
                );
                let reason = public.attachments_unavailable_reason.unwrap();
                let count = transport
                    .notices
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|body| body.contains(&reason))
                    .count();
                assert_eq!(count, 2);
                let mut text = message.clone();
                text.id = serenity::MessageId::new(message.id.get() - 1);
                text.content = "new conversation".into();
                transport.send(&limited, text).await;
                wait_started(&delivered, 1).await;
                let (_, prompt, files) = delivered.borrow_mut().pop().unwrap();
                assert_eq!(files, 0);
                let cli = LIMITED
                    .with_command(None, || {
                        let mut command = std::process::Command::new("/bin/sh");
                        command.args([
                            "-c",
                            r#"IFS= read -r input
[ "$input" = "new conversation" ] || exit 11
echo final
echo final"#,
                        ]);
                        command
                    })
                    .unwrap();
                let result = cli.run(
                    prompt,
                    WAIT_CAP,
                    "conversation".into(),
                    None,
                    Arc::new(CancelToken::new()),
                );
                let reply = await_within(result, WAIT_CAP).await.unwrap();
                limited.shared.say(channel, &reply, false).await.unwrap();
                let posts = transport.notices.lock().unwrap().clone();
                assert_eq!(posts.iter().filter(|s| s.as_str() == "final").count(), 1);
                let messages = forwarded_inputs(message);
                for (started, msg) in messages.iter().enumerate() {
                    transport.send(&data, msg.clone()).await;
                    wait_started(&delivered, started + 1).await;
                }
                let mut blocked = messages[0].clone();
                blocked.id = serenity::MessageId::new(blocked.id.get() + 3);
                blocked.message_snapshots[0].content =
                    format!("<@{}>", transport.ctx.cache.current_user().id);
                data.shared
                    .settings
                    .write()
                    .await
                    .require_mention_channel_ids
                    .push(blocked.channel_id.get());
                let channel = ids::channel_id(blocked.channel_id);
                transport.send(&data, blocked).await;
                assert!(nothing_waits(&data, channel).await);
                let rows = delivered.borrow();
                assert_eq!(rows.len(), 3);
                for (row, msg) in rows.iter().zip(messages) {
                    assert_eq!(row.0.get(), msg.id.get());
                    assert!(row.1.contains("전달한 글"));
                }
                assert!(rows[0].1.contains("> /clear\n> !stop <@9001>"));
                assert!(rows[1].1.contains("사진"));
                assert_eq!(rows[1].2, 1);
                assert!(rows[2].1.contains("읽을 수 없"));
            });
        },
    );
}

#[test]
fn a_full_queue_gives_one_same_notice_while_recovering_or_draining() {
    use crate::services::chat::shared_state::RestartWork;
    let branches = [Branch::IdleBacklog, Branch::DrainMode];
    with_gateway(
        "a_full_queue_gives_one_same_notice_while_recovering_or_draining",
        &branches,
        |root, _, runtime| {
            let seen = runtime.block_on(async {
                let mut seen = Vec::new();
                for branch in branches {
                    let (message, mut shared) = live_fixture(branch, root).await;
                    Arc::get_mut(&mut shared).unwrap().owner_wake = |_, _| {};
                    let channel = ids::channel_id(message.channel_id);
                    let mailbox = shared.mailbox(channel);
                    let persistence = shared.queue_persistence_context(&ProviderKind::Claude);
                    mailbox
                        .v2_ensure_channel(&persistence, channel)
                        .await
                        .unwrap();
                    for n in 0..30 {
                        let id = MessageId::new(channel.get() + 100 + n);
                        let waiting = crate::services::chat::mailbox_ops::soft_input(
                            id,
                            UserId::new(message.author.id.get()),
                            format!("waiting {n}"),
                            None,
                            None,
                            None,
                        );
                        let put = crate::services::chat::mailbox_enqueue_intervention(
                            &shared,
                            &ProviderKind::Claude,
                            channel,
                            waiting,
                        )
                        .await;
                        assert!(put.enqueued, "{n}");
                    }
                    match branch {
                        Branch::DrainMode => shared
                            .restart
                            .restart_pending
                            .store(true, Ordering::Relaxed),
                        _ => shared.register_restart_recovery([(channel, RestartWork::History)]),
                    }
                    let transport = Transport::start().await;
                    assert!(
                        shared
                            .http
                            .gateway
                            .set(bot_http::connection(transport.ctx.clone()))
                            .is_ok()
                    );
                    let data = Arc::new(Data {
                        shared: shared.clone(),
                        token: "test-token".into(),
                        provider: ProviderKind::Claude,
                    });
                    let id = ids::message_id(message.id);
                    let event = serenity::FullEvent::Message {
                        new_message: message,
                    };
                    let handled = Box::pin(super::handle_event(&transport.ctx, &event, &data))
                        .await
                        .is_ok();
                    let rows = mailbox
                        .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
                        .await
                        .unwrap();
                    let saved = rows.iter().any(|row| row.message_id == id.get());
                    let checkpoint = shared.last_message_ids.get(&channel).map(|entry| *entry);
                    let notices = transport.notices.lock().unwrap().clone();
                    seen.push((handled, rows.len(), saved, checkpoint, notices));
                }
                seen
            });
            for (handled, waiting, saved, checkpoint, notices) in &seen {
                assert!(*handled && !saved, "{seen:#?}");
                assert_eq!((*waiting, *checkpoint), (30, None), "{seen:#?}");
                assert_eq!(notices.len(), 1, "{seen:#?}");
                assert!(
                    notices[0].contains("글을 접수하지 못해 다시 확인하고 있어요"),
                    "{seen:#?}"
                );
            }
        },
    );
}
