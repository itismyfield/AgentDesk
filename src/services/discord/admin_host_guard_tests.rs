use crate::services::session_host;
use std::sync::{Arc, Mutex};

use crate::services::discord::{
    admin_host_guard::ManagedReset,
    commands::{
        build_health_report, build_status_report, clear_channel_session_state,
        reset_channel_provider_state, reset_provider_session_if_pending,
    },
    host_defer_gate::tests::{Case, Nameless, ScriptedTmux, map_channel, postgres},
    host_teardown_fixture_test_host::{shared_on, with_second_bot},
    host_teardown_gate::test_support::channel_key,
};
use crate::services::provider::ProviderKind;
use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
use axum::body::Bytes;
use axum::http::{Method, StatusCode, Uri};
use axum::response::IntoResponse;
use poise::serenity_prelude::{ChannelId, Http, HttpBuilder};

pub(crate) struct Recorder {
    pub(crate) http: Arc<Http>,
    pub(crate) port: u16,
    calls: Arc<Mutex<Vec<String>>>,
    server: tokio::task::AbortHandle,
}

type Answer = Arc<dyn Fn(&Method, &str) -> Option<serde_json::Value> + Send + Sync>;
pub(crate) type StatusAnswer =
    Arc<dyn Fn(&Method, &Uri) -> Option<(StatusCode, serde_json::Value)> + Send + Sync>;

impl Recorder {
    pub(crate) async fn start() -> Self {
        Self::start_with(Arc::new(|_: &Method, _: &str| None)).await
    }

    pub(crate) async fn start_with(answer: Answer) -> Self {
        Self::start_with_status(Arc::new(move |method, uri| {
            answer(method, uri.path()).map(|body| (StatusCode::OK, body))
        }))
        .await
    }

    pub(crate) async fn start_with_status(answer: StatusAnswer) -> Self {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let recorded = calls.clone();
        let app = axum::Router::new().fallback(axum::routing::any(
            move |method: Method, uri: Uri, body: Bytes| {
                let (recorded, answer) = (recorded.clone(), answer.clone());
                async move {
                    let body = String::from_utf8_lossy(&body);
                    let call = format!("{method} {} {body}", uri.path());
                    recorded.lock().unwrap().push(call);
                    if method == Method::DELETE {
                        return StatusCode::NO_CONTENT.into_response();
                    }
                    if let Some((status, body)) = answer(&method, &uri) {
                        return (status, axum::Json(body)).into_response();
                    }
                    axum::Json(serde_json::json!({
                        "id": "900001", "channel_id": "1", "content": "",
                        "author": {"id": "1", "username": "t", "discriminator": "0001", "avatar": null},
                        "timestamp": "2026-10-02T00:00:00+00:00", "edited_timestamp": null,
                        "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
                        "attachments": [], "embeds": [], "pinned": false, "type": 0
                    }))
                    .into_response()
                }
            },
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let http = HttpBuilder::new("test-token")
            .proxy(format!("http://127.0.0.1:{port}"))
            .ratelimiter_disabled(true)
            .build();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let server = server.abort_handle();
        let http = Arc::new(http);
        Self {
            http,
            port,
            calls,
            server,
        }
    }

    pub(crate) fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.server.abort();
    }
}

pub(crate) fn api_child(test: &str) -> bool {
    const CHILD: &str = "ADK_ADMIN_HOST_GUARD_API_CHILD";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let test = test
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(test);
    let exe = std::env::current_exe().expect("test binary");
    let output = std::process::Command::new(exe)
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .expect("child test run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let passed = output.status.success() && stdout.contains("1 passed");
    assert!(passed, "{stderr}\n{stdout}");
    false
}

pub(crate) async fn serve_api(
    registry: Arc<crate::services::discord::health::HealthRegistry>,
    pool: sqlx::PgPool,
) -> std::net::SocketAddr {
    let tx = crate::eventbus::new_broadcast();
    let buffer = crate::eventbus::spawn_batch_flusher(tx.clone());
    let api = crate::server::routes::api_router_with_pg(
        crate::config::Config::default(),
        tx,
        buffer,
        Some(registry),
        Some(pool),
    );
    let app = axum::Router::new().nest("/api", api);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    addr
}
pub(crate) async fn start_writer_session(
    shared: &crate::services::discord::SharedData,
    turn: &crate::services::discord::turn_finalizer::execution_context::ExecutionContext,
) -> String {
    use crate::services::discord::{adk_session, health::HealthRegistry, internal_api};
    let pool = shared.pg_pool.as_ref().unwrap();
    let api = serve_api(Arc::new(HealthRegistry::new()), pool.clone()).await;
    internal_api::init(api.port(), Some(pool.clone()));
    let key = turn.session_key.clone().unwrap();
    adk_session::record_turn_start_origin(
        shared,
        Some(&key),
        &shared.provider,
        ChannelId::new(turn.channel_id),
        turn.turn_nonce.as_deref(),
    )
    .await;
    let active: (String, Option<String>) =
        sqlx::query_as("SELECT status, active_turn_nonce FROM sessions WHERE session_key = $1")
            .bind(&key)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(
        active,
        ("turn_active".into(), Some(turn.turn_nonce.clone().unwrap()))
    );
    key
}

pub(crate) async fn assert_writer_idle(pool: &sqlx::PgPool, key: &str) {
    let status: String = sqlx::query_scalar("SELECT status FROM sessions WHERE session_key = $1")
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(status, "idle");
}

async fn session_id(shared: &crate::services::discord::SharedData, channel: ChannelId) -> bool {
    let core = shared.core.lock().await;
    core.sessions[&channel].session_id.is_some()
}

pub(crate) struct LiveCore(FakeCore);

impl LiveCore {
    pub(crate) fn untouched(&self) -> bool {
        let world = self.0.world();
        let session = &world.sessions[0];
        session.live && session.typed.is_empty() && session.keys.is_empty()
    }
}

pub(crate) async fn live_core(pool: &sqlx::PgPool, channel: ChannelId) -> LiveCore {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    let core = FakeCore::start(HostKind::HerdrCore);
    let owner = test_support::owner(&channel.to_string());
    let mut run = test_support::record(&owner, "n1", HostedState::Bound);
    drop(core.take_over(&mut run, &[]));
    sqlx::query(
        "UPDATE sessions SET hosted_execution = hosted_execution || $2
         WHERE channel_id = $1 AND hosted_execution ->> 'location' IS NOT NULL",
    )
    .bind(channel.to_string())
    .bind(serde_json::json!({"location": run.location, "expected": run.expected}))
    .execute(pool)
    .await
    .unwrap();
    LiveCore(core)
}

#[tokio::test]
async fn a_clear_goes_ahead_on_any_host_while_a_reset_refuses_a_kept_session_pg() {
    use crate::db::dispatched_sessions::hosted_execution::test_support::TOKEN;
    use crate::services::discord::host_teardown_gate::test_support::Stored;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    let mut shared = shared_on(&pool).await;
    Arc::get_mut(&mut shared).unwrap().token_hash = TOKEN.into();
    let _node = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let (provider, http) = (ProviderKind::Claude, Arc::new(Http::new("")));
    for (n, case) in Case::ALL.into_iter().enumerate() {
        let channel = ChannelId::new(1_479_671_302_589_000_000 + n as u64);
        let channel_name = format!("p4c2-clear-{n}");
        let name = provider.build_tmux_session_name(&channel_name);
        map_channel(&shared, channel, &channel_name).await;
        let remember = async || {
            let mut core = shared.core.lock().await;
            core.sessions.get_mut(&channel).unwrap().session_id = Some("sid".into());
        };
        remember().await;
        case.seed(&pool, &channel_key(&shared, &name), &name, channel.get())
            .await;
        let core = live_core(&pool, channel).await;

        let clear = clear_channel_session_state(&http, &shared, &provider, channel, "/clear");
        clear.await.expect("a clear never refuses");
        assert!(
            !session_id(&shared, channel).await,
            "{case:?}: the clear forgets"
        );
        let kept = matches!(
            case,
            Case::Conflict | Case::Stored(Stored::Hosted | Stored::Future)
        );
        if kept {
            remember().await;
            let reset =
                reset_channel_provider_state(&http, &shared, &provider, channel, true, None);
            let reset = reset.await;
            assert!(
                matches!(reset, ManagedReset::Refused(_)),
                "{case:?}: {reset:?}"
            );
            let pending = &shared.overrides.model_session_reset_pending;
            pending.insert(channel);
            let discord = Recorder::start().await;
            reset_provider_session_if_pending(
                &discord.http,
                &shared,
                &provider,
                channel,
                channel,
                None,
            )
            .await;
            let notices = discord.take();
            assert_eq!(notices.len(), 1, "{case:?}: {notices:?}");
            assert!(
                !notices[0].contains("model session reset pending"),
                "{notices:?}"
            );
            assert!(
                pending.contains(&channel),
                "{case:?}: the pending reset is kept"
            );
            assert!(session_id(&shared, channel).await, "{case:?}: session kept");
        }
        assert!(
            core.untouched(),
            "{case:?}: an unverified execution is left alone"
        );
    }
    db.drop().await;
}

#[tokio::test]
async fn a_nameless_channel_clears_whatever_its_own_row_says_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let (shared, _registry) = with_second_bot(&pool, "p4c2-second-bot").await;
    let (provider, http) = (ProviderKind::Claude, Arc::new(Http::new("")));
    let own = shared.token_hash.clone();
    for (n, case) in Nameless::ALL.into_iter().enumerate() {
        let channel = ChannelId::new(1_479_671_302_923_000_000 + n as u64);
        let name = provider.build_tmux_session_name(&format!("p4c2-nameless-{n}"));
        map_channel(&shared, channel, "unnamed").await;
        let mut core = shared.core.lock().await;
        let session = core.sessions.get_mut(&channel).unwrap();
        (session.channel_name, session.session_id) = (None, Some("sid".into()));
        drop(core);
        case.seed(&pool, &own, "p4c2-second-bot", channel.get(), &name)
            .await;
        tmux.take_calls();

        let clear = clear_channel_session_state(&http, &shared, &provider, channel, "/clear");
        clear.await.expect("a clear never refuses");
        assert!(
            !session_id(&shared, channel).await,
            "{case:?}: the clear forgets"
        );
        let core = shared.core.lock().await;
        assert!(core.sessions[&channel].cleared, "{case:?}: cleared");
        drop(core);
        let calls = tmux.take_calls();
        assert_eq!(calls, Vec::<String>::new(), "{case:?}: no tmux call");
    }
    db.drop().await;
}

#[tokio::test]
async fn reports_name_a_kept_host_without_probing_tmux_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    for (n, case) in Case::ALL.into_iter().enumerate() {
        let channel = ChannelId::new(1_479_671_302_672_000_000 + n as u64);
        let channel_name = format!("p4c2-report-{n}");
        let name = provider.build_tmux_session_name(&channel_name);
        map_channel(&shared, channel, &channel_name).await;
        case.seed(&pool, &channel_key(&shared, &name), &name, channel.get())
            .await;
        tmux.take_calls();
        let status = build_status_report(&shared, &provider, channel).await;
        let health = build_health_report(&shared, &provider, channel).await;
        assert!(status.contains("- pane: `확인 불가`"), "{case:?}: {status}");
        assert!(
            health.contains("- pane: `unsupported-host`"),
            "{case:?}: {health}"
        );
        let probes = tmux.take_calls();
        assert!(probes.is_empty(), "{case:?}: {probes:?}");
    }
    db.drop().await;
}

fn dispatch_api(thread: ChannelId, parent: ChannelId) -> Answer {
    Arc::new(move |method: &Method, path: &str| {
        let channel = |id: ChannelId, kind: u8, parent: Option<String>| {
            serde_json::json!({
                "id": id.to_string(), "type": kind, "name": "p4c2-dispatch", "guild_id": "42000",
                "position": 0, "permission_overwrites": [], "nsfw": false, "parent_id": parent,
                "thread_metadata": {"archived": false, "auto_archive_duration": 60,
                    "archive_timestamp": "2026-10-02T00:00:00Z", "locked": false}
            })
        };
        match (method.as_str(), path) {
            ("GET", path) if path == format!("/api/v10/channels/{thread}") => {
                Some(channel(thread, 11, Some(parent.to_string())))
            }
            ("GET", path) if path == format!("/api/v10/channels/{parent}") => {
                Some(channel(parent, 0, None))
            }
            _ => None,
        }
    })
}

async fn stored_session(
    shared: &crate::services::discord::SharedData,
    pool: &sqlx::PgPool,
    channel: ChannelId,
    workdir: &std::path::Path,
) -> String {
    use crate::services::discord::host_teardown_gate::test_support::Stored;
    let label = format!("p9b1-entry-{}", channel.get() % 10_000);
    let name = ProviderKind::Claude.build_tmux_session_name(&label);
    map_channel(shared, channel, &label).await;
    let mut core = shared.core.lock().await;
    let session = core.sessions.get_mut(&channel).unwrap();
    session.current_path = Some(workdir.display().to_string());
    session.session_id = Some("sid".into());
    (session.pending_uploads, session.cleared) = (vec!["taken-upload".into()], true);
    drop(core);
    let key = channel_key(shared, &name);
    Case::Stored(Stored::Legacy)
        .seed(pool, &key, &name, channel.get())
        .await;
    let binding = crate::services::tui_prompt_dedupe::TuiRuntimeBinding {
        runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        output_path: "/runtime/p9b1-tui.jsonl".to_string(),
        relay_output_path: None,
        input_fifo_path: None,
        session_id: None,
        last_offset: 0,
        relay_last_offset: None,
    };
    crate::services::tui_prompt_dedupe::register_tmux_runtime_binding(&name, binding);
    let prompt = session_host::session_temp_path(&name, "prompt");
    std::fs::write(prompt, "pending prompt").unwrap();
    name
}

fn assert_untouched(tmux: &ScriptedTmux, name: &str) {
    assert_eq!(
        tmux.take_calls(),
        Vec::<String>::new(),
        "{name}: no tmux call"
    );
    let bound = crate::services::tui_prompt_dedupe::runtime_binding_for_tmux_session(name);
    assert!(bound.is_some(), "{name}: the binding is kept");
    let prompt = session_host::session_temp_path(name, "prompt");
    assert!(std::path::Path::new(&prompt).exists(), "{name}: files kept");
}

fn stub_provider_clis() {
    let stubs = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .next()
        .unwrap();
    for cli in ["claude", "codex"] {
        std::fs::write(stubs.join(cli), "#!/bin/sh\nexit 1\n").unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(stubs.join(cli), mode).unwrap();
    }
}

fn intake_request(
    channel: ChannelId,
    text: &str,
) -> crate::services::cluster::intake_turn::IntakeRequest {
    let message = poise::serenity_prelude::MessageId::new(channel.get() + 7);
    crate::services::cluster::intake_turn::IntakeRequest {
        intake_outbox_id: None,
        channel_id: channel,
        user_msg_id: message,
        source_message_ids: Vec::new(),
        request_owner: poise::serenity_prelude::UserId::new(4350),
        request_owner_name: "p9b1-entry".to_string(),
        user_text: text.to_string(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: crate::services::discord::TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: false,
    }
}

fn assert_refusal_notice(calls: &[String], channel: u64) {
    let post = format!("POST /api/v10/channels/{channel}/messages ");
    assert!(
        calls.iter().any(|call| call.starts_with(&post)
            && call.contains("요청을 시작하지 못했어요")
            && call.contains("다시 시도해 주세요")),
        "{calls:?}"
    );
    assert!(
        !calls
            .iter()
            .any(|call| call.contains("session turn refused")),
        "{calls:?}"
    );
}

async fn refused_start_keeps(
    shared: &crate::services::discord::SharedData,
    pool: &sqlx::PgPool,
    channel: ChannelId,
) -> crate::services::turn_orchestrator::PendingQueueItem {
    use crate::services::discord::router::message_handler::OwnerTurn;
    let mailbox = shared.mailbox(channel);
    let refused = async {
        loop {
            let refused = OwnerTurn::drive_results(channel.get())
                .iter()
                .any(|result| result.starts_with("Err("));
            let kept = mailbox.v2_request(move |slot| {
                let owner = slot.as_ref().ok_or("no owner")?;
                let retired = owner.snapshot.retained_inputs.first();
                let withdrawn =
                    owner.last_grant_number_for_test() > 0 && !owner.front_outstanding();
                let waiting = owner
                    .snapshot
                    .items
                    .first()
                    .filter(|_| refused || withdrawn);
                Ok(retired
                    .map(|kept| (true, kept.input.original.clone()))
                    .or(waiting.map(|item| (false, item.clone()))))
            });
            if let Some((retired, item)) = kept.await.unwrap() {
                let told: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM message_outbox
                     WHERE source = 'retained_input_notice' AND target = $1",
                )
                .bind(format!("channel:{channel}"))
                .fetch_one(pool)
                .await
                .unwrap();
                if told == i64::from(retired) {
                    return item;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    let limit = std::time::Duration::from_secs(10);
    let kept = tokio::time::timeout(limit, refused).await;
    kept.expect("a refused start leaves its input at the front, or retires it with one notice")
}

#[tokio::test]
async fn intake_refuses_a_configured_turn_before_its_runtime_recreate_pg() {
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::hosted_launch::{force_writer_accepts, o_store_for_test};
    let test = "services::discord::admin_host_guard::tests::intake_refuses_a_configured_turn_before_its_runtime_recreate_pg";
    if !api_child(test) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    stub_provider_clis();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let api = Recorder::start().await;
    let _rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
    (shared.http.cached_bot_token)
        .set("test-token".into())
        .unwrap();
    let workdir = tempfile::tempdir().unwrap();
    let base = 1_479_671_303_256_000_000;
    let (unready, ready) = (base, base + 1);
    let runtime_root = crate::config::runtime_root().expect("a runtime root");
    let (store, era) = o_store_for_test(&runtime_root, &[ready]);
    let mut seeded = store.open_channel(&era, ready).unwrap().unwrap();
    seeded.set_binding_checkpoint(3).unwrap();
    let _owned =
        crate::services::tui_o::cutover::test_override::force_channels(&[(ready, ClaudeTui)]);
    let _writer = force_writer_accepts(Some(true));
    let cases = [
        (unready, "o_writer_not_ready"),
        (ready, "executor_not_wired"),
        (base + 2, "host_unconfigured"),
        (base + 3, "no_terminal"),
    ];
    for (channel, refusal) in cases {
        let channel = ChannelId::new(channel);
        let name = stored_session(&shared, &pool, channel, workdir.path()).await;
        let _hosts = [unready, ready].contains(&channel.get()).then(|| {
            crate::config::session_hosts::force_for_test(
                Some("mac-mini"),
                &[(channel.get(), "mac-mini")],
            )
        });
        let queued = refusal != "no_terminal";
        let _hosting = (!queued)
            .then(|| crate::services::provider_hosting::ForcedHosting::non_terminal("claude"));
        tmux.take_calls();
        api.take();

        let intake = crate::services::discord::execute_intake_turn_core;
        let request = intake_request(channel, "hello");
        let preloaded = vec!["preloaded-upload".into()];
        intake(&api.http, &shared, "test-token", request, preloaded)
            .await
            .expect("intake");
        let returned = if queued {
            let kept = refused_start_keeps(&shared, &pool, channel).await;
            assert_eq!(kept.text, "hello", "{refusal}");
            assert_eq!(kept.pending_uploads, ["preloaded-upload"], "{refusal}");
            &["taken-upload"][..]
        } else {
            assert_refusal_notice(&api.take(), channel.get());
            &["taken-upload", "preloaded-upload"][..]
        };

        assert_untouched(&tmux, &name);
        let core = shared.core.lock().await;
        let session = &core.sessions[&channel];
        assert_eq!(session.session_id.as_deref(), Some("sid"), "{refusal}");
        assert_eq!(session.pending_uploads, returned, "{refusal}");
        assert!(session.cleared, "{refusal}: the clear flag returns");
        drop(core);
        assert!(!shared.mailbox(channel).has_active_turn().await.unwrap());
    }
    db.drop().await;
}

#[tokio::test]
async fn a_configured_channel_refuses_a_turn_before_any_change_pg() {
    use crate::services::discord::host_teardown_gate::test_support::Stored;
    let test = "services::discord::admin_host_guard::tests::a_configured_channel_refuses_a_turn_before_any_change_pg";
    if !api_child(test) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    stub_provider_clis();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let (thread, parent) = (
        ChannelId::new(1_479_671_303_340_000_001),
        ChannelId::new(1_479_671_303_340_000_000),
    );
    let api = Recorder::start_with(dispatch_api(thread, parent)).await;
    let _rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
    (shared.http.cached_bot_token)
        .set("test-token".into())
        .unwrap();
    crate::services::discord::internal_api::init(api.port, None);
    let name = ProviderKind::Claude.build_tmux_session_name("p4c2-dispatch");
    map_channel(&shared, thread, "p4c2-dispatch").await;
    let workdir = tempfile::tempdir().unwrap();
    let mut core = shared.core.lock().await;
    let session = core.sessions.get_mut(&thread).unwrap();
    session.current_path = Some(workdir.path().display().to_string());
    session.session_id = Some("sid".into());
    drop(core);
    let key = channel_key(&shared, &name);
    Case::Stored(Stored::Hosted)
        .seed(&pool, &key, &name, thread.get())
        .await;
    let core = live_core(&pool, thread).await;
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(thread.get(), "test-node")],
    );
    let stopped = crate::services::hosted_admission::Admission::new(false, None);
    let _off = crate::services::hosted_admission::force_for_test(stopped);
    tmux.take_calls();

    let intake = crate::services::discord::execute_intake_turn_core;
    let request = intake_request(thread, "DISPATCH:p9b1-dispatch-1 implement it");
    intake(&api.http, &shared, "test-token", request, Vec::new())
        .await
        .expect("intake");
    let kept = refused_start_keeps(&shared, &pool, thread).await;

    assert_eq!(kept.text, "DISPATCH:p9b1-dispatch-1 implement it");
    assert!(core.untouched(), "the running execution is kept");
    let kills: Vec<_> = tmux
        .take_calls()
        .into_iter()
        .filter(|c| c.starts_with("kill-"))
        .collect();
    assert_eq!(kills, Vec::<String>::new(), "no tmux kill");
    assert!(
        session_id(&shared, thread).await,
        "the provider session is kept"
    );
    assert!(!shared.mailbox(thread).has_active_turn().await.unwrap());
    db.drop().await;
}

#[tokio::test]
async fn headless_refuses_a_configured_turn_before_its_runtime_recreate_pg() {
    use crate::services::discord::router::{
        HeadlessTurnStartError, reserve_headless_turn, start_reserved_headless_turn_with_owner,
    };
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    let test = "services::discord::admin_host_guard::tests::headless_refuses_a_configured_turn_before_its_runtime_recreate_pg";
    if !api_child(test) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    stub_provider_clis();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let (proxy, gateway, _server) =
        discord_mock::start(discord_mock::DiscordMockState::new()).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    let workdir = tempfile::tempdir().unwrap();
    for configured in [true, false] {
        let channel = ChannelId::new(1_479_671_303_423_000_000 + u64::from(configured));
        let name = stored_session(&shared, &pool, channel, workdir.path()).await;
        let _hosts = configured.then(|| {
            crate::config::session_hosts::force_for_test(
                Some("mac-mini"),
                &[(channel.get(), "mac-mini")],
            )
        });
        tmux.take_calls();

        let start = |reservation| {
            start_reserved_headless_turn_with_owner(
                &ctx,
                channel,
                "status",
                "p9b1-entry",
                poise::serenity_prelude::UserId::new(1),
                &shared,
                "test-token",
                None,
                None,
                None,
                Some(false),
                reservation,
            )
        };
        let started = start(reserve_headless_turn()).await;

        assert_untouched(&tmux, &name);
        assert!(!shared.mailbox(channel).has_active_turn().await.unwrap());
        assert!(
            session_id(&shared, channel).await,
            "the provider session is kept"
        );
        let code = if configured {
            "o_writer_not_ready"
        } else {
            "host_unconfigured"
        };
        let refused =
            HeadlessTurnStartError::InvalidTarget(format!("session turn refused: {code}"));
        assert_eq!(started, Err(refused.clone()));
        let reservation = reserve_headless_turn().http_start();
        let http = start(reservation).await;
        assert_untouched(&tmux, &name);
        if !configured {
            assert_eq!(http, Err(refused));
            let snapshot = shared.mailbox(channel).snapshot().await;
            assert!(!snapshot.holds_input());
            continue;
        }
        let queued = http.unwrap();
        assert_eq!(queued.status.as_str(), "accepted");
        assert_eq!(queued.turn_id, reservation.turn_id(channel));
        let mailbox = shared.mailbox(channel);
        let snapshot = mailbox.snapshot().await;
        assert!(snapshot.cancel_token.is_none());
        assert_eq!(snapshot.queue_depth(), 1);
        let queue = mailbox
            .v2_request(|slot| Ok(slot.as_ref().unwrap().snapshot.items.clone()))
            .await
            .unwrap();
        assert_eq!(queue[0].message_id, reservation.user_msg_id().get());
        assert_eq!(queue[0].text, "status");
    }
    db.drop().await;
}

#[tokio::test]
async fn a_worker_refusal_without_a_session_fails_its_row_with_its_attachments_pg() {
    use crate::services::cluster::attachment_transfer::*;
    use crate::services::cluster::intake_worker::{TickOutcome, run_intake_worker_tick};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosting = crate::services::provider_hosting::ForcedHosting::non_terminal("claude");
    let (db, pool) = postgres().await;
    let agent = "INSERT INTO agents (id, name, provider, discord_channel_id) \
                 VALUES ('agent-h', 'Test', 'claude', 'unused')";
    sqlx::query(agent).execute(&pool).await.unwrap();
    let channel = 1_479_671_303_507_000_000_u64;
    let identity = AttachmentMessageIdentity {
        provider: "claude".into(),
        channel_id: channel.to_string(),
        user_msg_id: "75001".into(),
    };
    let entry = AttachmentEntryV1 {
        filename: "a.png".into(),
        bytes: b"png fixture".to_vec(),
        sha256: attachment_sha256_hex(b"png fixture"),
    };
    let bundle = AttachmentBundleV1 {
        version: 1,
        identity: identity.clone(),
        source_attachment_count: 1,
        entries: vec![entry],
    };
    let bundle = validate_attachment_bundle_v1(bundle, &identity).unwrap();
    let refs = vec![store::put_checked(&pool, &bundle).await.unwrap()];
    let refs = serde_json::to_value(refs).unwrap();
    let payload = crate::db::intake_outbox::InsertPendingPayload {
        target_instance_id: "worker-1".into(),
        forwarded_by_instance_id: "leader-1".into(),
        required_labels: serde_json::json!([]),
        execution_requirements: serde_json::json!({}),
        attachment_refs: refs.clone(),
        channel_id: channel.to_string(),
        user_msg_id: "75001".into(),
        replay_source_message_ids: None,
        request_owner_id: "100".into(),
        request_owner_name: Some("Tester".into()),
        user_text: "hello".into(),
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: "standard".into(),
        merge_consecutive: false,
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: false,
        agent_id: "agent-h".into(),
        provider: "claude".into(),
    };
    let insert = crate::db::intake_outbox::insert_pending;
    let row = insert(&pool, &payload, 1, None).await.unwrap();
    let api = Recorder::start().await;
    let _rest = crate::services::discord::shared_state::test_rest::install(api.http.clone());
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let mut owner = shared_on(&pool).await;
    Arc::get_mut(&mut owner).unwrap().health_registry = (&registry).into();
    owner
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    registry.register("claude".into(), owner.clone()).await;
    let _hosts =
        crate::config::session_hosts::force_for_test(Some("mac-mini"), &[(channel, "mac-mini")]);

    let not_cancelled = || false;
    let tick = run_intake_worker_tick(
        &pool,
        &owner,
        "worker-1",
        "claude",
        "o",
        &not_cancelled,
        crate::krx_services_tests::intake_worker_executor_tests::PORT,
    );
    assert_eq!(tick.await.unwrap(), TickOutcome::Processed);
    assert_eq!(
        run_intake_worker_tick(
            &pool,
            &owner,
            "worker-1",
            "claude",
            "o",
            &not_cancelled,
            crate::krx_services_tests::intake_worker_executor_tests::PORT
        )
        .await
        .unwrap(),
        TickOutcome::QueueEmpty,
        "the failed refusal is not left pending for another worker tick"
    );

    let row: (String, Option<String>, serde_json::Value) = sqlx::query_as(
        "SELECT status::TEXT, last_error, attachment_refs FROM intake_outbox WHERE id = $1",
    )
    .bind(row)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, "failed_post_accept", "not done: {row:?}");
    assert_eq!(row.2, refs, "the row keeps its attachments");
    let error = row.1.unwrap_or_default();
    assert!(error.contains("요청을 시작하지 못했어요"), "{error}");
    assert!(!error.contains("session turn refused"), "{error}");
    let core = owner.core.lock().await;
    assert!(
        !core.sessions.contains_key(&ChannelId::new(channel)),
        "no session started"
    );
    drop(core);
    assert_refusal_notice(&api.take(), channel);
    db.drop().await;
}

fn reuse_api(parent: ChannelId, thread: ChannelId) -> Answer {
    Arc::new(move |method: &Method, path: &str| {
        let channel = |id: ChannelId, kind: u8, parent: Option<String>| {
            serde_json::json!({
                "id": id.to_string(), "type": kind, "name": "p9b1-reuse", "guild_id": "42000",
                "position": 0, "permission_overwrites": [], "nsfw": false, "parent_id": parent,
                "thread_metadata": {"archived": true, "auto_archive_duration": 60,
                    "archive_timestamp": "2026-10-02T00:00:00Z", "locked": false}
            })
        };
        match (method.as_str(), path) {
            ("GET", path) if path == format!("/api/v10/channels/{thread}") => {
                Some(channel(thread, 11, Some(parent.to_string())))
            }
            ("GET", path) if path == format!("/api/v10/channels/{parent}") => {
                Some(channel(parent, 0, None))
            }
            _ => None,
        }
    })
}

#[tokio::test]
async fn a_configured_thread_refuses_bootstrap_pg() {
    let test =
        "services::discord::admin_host_guard::tests::a_configured_thread_refuses_bootstrap_pg";
    if !api_child(test) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _tmux = ScriptedTmux::install();
    stub_provider_clis();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let workdir = tempfile::tempdir().unwrap();
    for thread_has_session in [false, true] {
        let base = 1_479_671_303_590_000_000 + 10 * u64::from(thread_has_session);
        let (parent, thread) = (ChannelId::new(base), ChannelId::new(base + 1));
        let api = Recorder::start_with(reuse_api(parent, thread)).await;
        if thread_has_session {
            map_channel(&shared, thread, "p9b1-reuse-thread").await;
        }
        let before = shared.core.lock().await.sessions.get(&thread).cloned();
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("mac-mini"),
            &[(thread.get(), "mac-mini")],
        );
        let label = format!("thread session {thread_has_session}");
        let sessions = || async {
            let core = shared.core.lock().await;
            let session = core.sessions.get(&thread);
            session.map(|s| (s.current_path.clone(), s.worktree.is_some()))
        };
        let before = before.map(|s| (s.current_path, s.worktree.is_some()));
        let path = workdir.path().display().to_string();
        let bootstrap = crate::services::discord::bootstrap_thread_session;
        let fresh = bootstrap(&shared, thread, &path, &api.http, None).await;
        assert_eq!(
            sessions().await,
            before,
            "{label}: bootstrap creates nothing"
        );
        assert!(!fresh, "{label}: not bootstrapped");
    }
    db.drop().await;
}

#[tokio::test]
async fn an_unmanaged_runtime_clear_of_a_configured_channel_resets_it_without_tmux_pg() {
    let test = "services::discord::admin_host_guard::tests::an_unmanaged_runtime_clear_of_a_configured_channel_resets_it_without_tmux_pg";
    if !api_child(test) {
        return;
    }
    use crate::services::discord::host_teardown_gate::test_support::Stored;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let tmux = ScriptedTmux::install();
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let api = Recorder::start().await;
    crate::services::discord::internal_api::init(api.port, None);
    let (provider, http) = (ProviderKind::Antigravity, Arc::new(Http::new("")));
    assert!(!provider.supports_tui_hosting());
    let channel = ChannelId::new(1_479_671_303_674_000_000);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("mac-mini"),
        &[(channel.get(), "mac-mini")],
    );
    let name = provider.build_tmux_session_name("p9b1-unmanaged");
    map_channel(&shared, channel, "p9b1-unmanaged").await;
    let mut core = shared.core.lock().await;
    let session = core.sessions.get_mut(&channel).unwrap();
    (session.session_id, session.pending_uploads) = (Some("sid".into()), vec!["kept".into()]);
    drop(core);
    Case::Stored(Stored::Legacy)
        .seed(&pool, &channel_key(&shared, &name), &name, channel.get())
        .await;
    tmux.take_calls();

    let clear = clear_channel_session_state(&http, &shared, &provider, channel, "/clear");
    clear.await.expect("a configured channel's clear commits");
    let core = shared.core.lock().await;
    let session = &core.sessions[&channel];
    assert_eq!(session.session_id, None, "selector forgotten");
    assert!(session.pending_uploads.is_empty(), "input discarded");
    drop(core);
    assert_eq!(tmux.take_calls(), Vec::<String>::new(), "no tmux call");
    db.drop().await;
}

pub(in crate::services::discord) fn intake_replay_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}
