use super::*;
use crate::db::{intake_outbox as outbox, test_postgres_db::TestPostgresDb};
use crate::services::cluster::intake_router_hook::owner_record::output;
use crate::services::session_host;
use crate::services::tui_o::writer::{DiscordPort, PostOutcome};
use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership::execution};
use serde_json::{Value, json};
use std::sync::{Mutex, atomic::Ordering};

struct Discord {
    http: Arc<serenity::Http>,
    posts: Arc<Mutex<Vec<Value>>>,
    edits: Arc<Mutex<Vec<Value>>>,
    server: tokio::task::AbortHandle,
}
impl Discord {
    async fn new() -> Self {
        Self::with_hold(None).await
    }
    async fn with_hold(
        hold: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Semaphore>)>,
    ) -> Self {
        let posts = Arc::new(Mutex::new(Vec::new()));
        let recorded = posts.clone();
        let edits = Arc::new(Mutex::new(Vec::new()));
        let edited = edits.clone();
        let app = axum::Router::new().fallback(axum::routing::any(move |method:axum::http::Method,uri:axum::http::Uri,body:axum::body::Bytes| {
            use axum::response::IntoResponse;
            let (recorded, edited, hold) = (recorded.clone(), edited.clone(), hold.clone());
            async move {
                if uri.path().ends_with("/users/@me") { return axum::Json(json!({"id":"1","username":"fixture","discriminator":"0001","avatar":null,"bot":true})).into_response(); }
                if method==axum::http::Method::GET {
                    return axum::Json(json!([])).into_response();
                }
                let edit = method==axum::http::Method::PATCH;
                assert!(edit || method==axum::http::Method::POST);
                let payload:Value=serde_json::from_slice(&body).unwrap();
                let id = if edit {
                    edited.lock().unwrap().push(payload.clone());
                    uri.path().rsplit('/').next().unwrap().parse().unwrap()
                } else {
                    let mut posts = recorded.lock().unwrap();
                    posts.push(payload.clone());
                    9000 + posts.len()
                };
                if id == 9001 && let Some((entered, release)) = hold {
                    entered.notify_one();
                    release.acquire_owned().await.unwrap().forget();
                }
                let channel=uri.path().split('/').nth(4).unwrap();
                axum::Json(json!({"id":id.to_string(),"channel_id":channel,"content":payload["content"],
                    "author":{"id":"1","username":"fixture","discriminator":"0001","avatar":null,"bot":true},
                    "timestamp":"2026-10-28T00:00:00+00:00","edited_timestamp":null,"tts":false,
                    "mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"type":0})).into_response()
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .default_allowed_mentions(
                    serenity::CreateAllowedMentions::new()
                        .everyone(true)
                        .all_roles(true),
                )
                .ratelimiter_disabled(true)
                .build(),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            http,
            posts,
            edits,
            server: server.abort_handle(),
        }
    }
}
impl Drop for Discord {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn select(
    provider: &ProviderKind,
    channel: u64,
    local: &str,
    preferred: &str,
) -> cutover::test_override::ChannelsGuard {
    let config=serde_json::from_value(json!({"server":{},"cluster":{"enabled":true,"instance_id":local,"gateway_preferred_instance_id":preferred},
        "agents":[{"id":"custody-agent","name":"fixture","channels":{(provider.as_str()):{"id":channel.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[channel]}}})).unwrap();
    cutover::test_override::force_boot(BootChannels::validate(&config).unwrap()).with_screen()
}
#[cfg(unix)]
fn native_boot(shared: &SharedData) {
    crate::services::chat::finish::native_prepare::fixtures::activate(
        shared,
        &crate::services::chat::runtime_store::agentdesk_root().unwrap(),
    );
}
async fn runtime(
    pool: &sqlx::PgPool,
    provider: ProviderKind,
    channel: u64,
    role: &str,
) -> (Arc<status::HealthRegistry>, Arc<SharedData>) {
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        ));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = provider.clone();
    data.health_registry = std::sync::Arc::downgrade(&registry);
    shared.settings.write().await.allowed_channel_ids = vec![channel];
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    match role {
        "gateway" => {
            registry
                .register(provider.as_str().into(), shared.clone())
                .await
        }
        "standby" => {
            registry
                .register_standby(provider.as_str().into(), shared.clone())
                .await
        }
        _ => {
            registry
                .register_worker(provider.as_str().into(), shared.clone())
                .await
        }
    };
    (registry, shared)
}
async fn origin(
    pool: &sqlx::PgPool,
    provider: &str,
    channel: u64,
    local: &str,
    delivery: i64,
) -> output::Origin {
    let row = outbox::claim_pending_for_target_except(pool, local, provider, "owner-http", &[])
        .await
        .unwrap()
        .unwrap_or_else(|| {
            panic!("{provider}/{channel} on {local} could not claim delivery {delivery}")
        });
    assert_eq!(row.id, delivery);
    assert!(
        outbox::mark_accepted(pool, delivery, "owner-http")
            .await
            .unwrap()
    );
    assert!(
        outbox::mark_spawned(pool, delivery, "owner-http")
            .await
            .unwrap()
    );
    use crate::services::tui_prompt_dedupe::binding_context::{
        BindingContext, PreparedIncarnation,
    };
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let owner = format!("owner-http-native-{channel}");
    let root = session_host::current_tmux_owner_marker();
    let _context = PreparedIncarnation::create(BindingContext {
        schema: 1,
        provider: provider.into(),
        created_at: chrono::Utc::now(),
        execution_nonce: nonce.clone(),
        tmux_session: owner.clone(),
        channel_id: Some(channel),
        owner_runtime_root: root.clone(),
        host: Some(local.into()),
        expected_native_session_id: None,
        launch_mode: "fresh".into(),
        provider_root: None,
        first_prompt_digest: None,
        source_policy: None,
        resume_start: None,
    })
    .unwrap();
    let marker = session_host::session_temp_path(&owner, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    let binding = json!({"host":"herdr_core","endpoint":local,"owner":owner,"root":root,"execution_nonce":nonce});
    output::tests::start_delivery(
        pool,
        delivery,
        (local, "owner-http", "owner-http-runtime"),
        &binding,
    )
    .await
}

#[tokio::test]
async fn owner_http_symmetric_real_rest_uses_execution_scope_without_gateway_context_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_http_symmetric_real_rest_uses_execution_scope_without_gateway_context_pg"
    )) {
        return;
    }
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate_with_max_connections(1).await;
    let discord = Discord::new().await;
    let mut n = 0;
    for provider in [ProviderKind::Claude, ProviderKind::Codex] {
        for (local, peer) in [("mac-a", "mac-b"), ("mac-b", "mac-a")] {
            for role in ["gateway", "standby", "worker"] {
                n += 1;
                let channel = 73369400 + n;
                let _selected = select(&provider, channel, local, peer);
                let delivery =
                    execution::tests::admission(&pool, provider.as_str(), channel, local).await;
                let permit = execution::read(&pool, provider.as_str(), channel, local)
                    .await
                    .unwrap()
                    .unwrap();
                let snapshot = cutover::boot_snapshot().unwrap();
                snapshot.install_execution(channel, Some(Ok(permit)));
                let (_registry, shared) = runtime(&pool, provider.clone(), channel, role).await;
                assert!(shared.http.gateway.get().is_none());
                let parts = parts_with_rest(&shared, &provider, None, Some(discord.http.clone()));
                let port = tokio::time::timeout(Duration::from_secs(3), parts.io.port_for(channel))
                    .await
                    .unwrap()
                    .unwrap();
                let notice = "finished without a Discord message";
                let unprompted = |stamp| port.post_origin(channel, notice.into(), stamp);
                let stamp = port.output_scope().and_then(|scope| scope.stamp());
                let shown = unprompted(stamp.clone()).await;
                assert!(
                    matches!(&shown, PostOutcome::Created(post) if post.content == notice),
                    "{local}/{role} owner must POST output no message asked for: {shown:?}"
                );
                assert!(matches!(unprompted(None).await, PostOutcome::Withheld(_)));
                let original = origin(&pool, provider.as_str(), channel, local, delivery).await;
                let body = format!("{local} {role} {}", provider.as_str());
                assert!(
                    matches!(
                        port.post_origin(channel, body.clone(), Some(original.seal(&body)))
                            .await,
                        PostOutcome::Created(post) if post.content == body
                    ),
                    "{local}/{role} owner must POST through its real REST port"
                );
                let before = discord.posts.lock().unwrap().len();
                output::tests::revoke(&pool, &original).await;
                assert!(matches!(
                    port.post_origin(channel, body.clone(), Some(original.seal(&body)))
                        .await,
                    PostOutcome::Withheld(_)
                ));
                assert!(matches!(unprompted(stamp).await, PostOutcome::Withheld(_)));
                assert_eq!(discord.posts.lock().unwrap().len(), before);
            }
        }
    }
    assert_eq!(discord.posts.lock().unwrap().len(), 24);
    pool.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn switching_a_stream_owner_to_screen_admits_the_opening_turn_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::switching_a_stream_owner_to_screen_admits_the_opening_turn_pg"
    )) {
        switch_stream_to_screen(false).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn switching_a_stream_thread_with_a_saved_session_to_screen_pg() {
    if cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::switching_a_stream_thread_with_a_saved_session_to_screen_pg"
    )) {
        switch_stream_to_screen(true).await;
    }
}

#[cfg(unix)]
async fn switch_stream_to_screen(thread: bool) {
    use crate::domain::channel::ChannelInfo;
    use crate::domain::{host_observation::HostKind::HerdrCore, ids::ChannelId};
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::chat::state::test_rest;
    use crate::services::chat::{Data, actions::admit_mode_for_tests, adk_session};
    use adk_runtime::services::turn_host::{ExecutionMode, refusal_before_turn};
    use session_host::{
        registry::session_core_rig_tests::{FakeCore, boot_config},
        surface_policy::{VerifiedSurface, mode},
        thread_host::{Mode, saved_mode_for_test},
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, provider) = (73_369_451, ProviderKind::Claude);
    let id = if thread { 733_694_510_000_001 } else { parent };
    let core = FakeCore::start(HerdrCore);
    let config = boot_config(
        ("mac-b", &parent.to_string(), &provider),
        HerdrCore,
        &[&core],
    );
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    crate::config_live_reload::install(config);
    let _selected = select(
        &provider,
        parent,
        "mac-b",
        if thread { "mac-b" } else { "mac-a" },
    );
    let boot = cutover::boot_snapshot().unwrap();
    if thread {
        let info = ChannelInfo::thread_for_test(id, parent);
        boot.reserve_boot_children(&[(id, parent)]);
        assert!(boot.resolve_child_for_test(
            id,
            VerifiedSurface::from_discord_for_test(&info, ClaudeTui).unwrap()
        ));
        crate::services::tui_o::ownership::gate("claude").acquired();
    } else {
        execution::tests::admission(&pool, "claude", id, "mac-b").await;
        let permit = execution::read(&pool, "claude", id, "mac-b")
            .await
            .unwrap()
            .unwrap();
        boot.install_execution(id, Some(Ok(permit)));
    }
    let discord = Discord::new().await;
    let _rest = test_rest::install(discord.http.clone());
    let role = if thread { "gateway" } else { "standby" };
    let (_registry, shared) = runtime(&pool, provider.clone(), parent, role).await;
    saved_mode_for_test(id, Some(Mode::Stream));
    let _tasks = host::start(ShadowProvider::Claude, thread, || {
        parts_with_rest(&shared, &provider, None, Some(discord.http.clone()))
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !host::channel_accepts(id) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the writer must accept input before the first conversation");
    let channel = ChannelId::new(id);
    let name = if thread {
        format!("bind-t{id}")
    } else {
        "bind".into()
    };
    let key = adk_session::build_adk_session_key(&shared, channel, &provider, Some(&name))
        .await
        .unwrap();
    if thread {
        sqlx::query("INSERT INTO sessions(session_key, provider, status, identity_kind, discord_token_hash, channel_id, thread_channel_id, raw_provider_session_id)
            VALUES ($1, 'claude', 'disconnected', 'discord_channel', $2, $3, $3, 'previous')")
            .bind(&key)
            .bind(&shared.token_hash).bind(id.to_string()).execute(&pool).await.unwrap();
    }
    let data = Data {
        provider: provider.clone(),
        shared,
        token: "test-token".into(),
    };
    let opening = pool.clone();
    let (admitted, mut result) = tokio::sync::oneshot::channel();
    let start = async move {
        let refusal = refusal_before_turn(
            Some(&opening),
            &ProviderKind::Claude,
            id,
            || async move { Some(key) },
            ExecutionMode::Interactive,
        )
        .await;
        admitted.send(refusal.clone()).unwrap();
        refusal.map_or(Ok(()), |why| Err(why.to_string()))
    };
    let switch = admit_mode_for_tests(&data, channel, (Mode::Tui, false), start)
        .await
        .unwrap()
        .unwrap();
    switch.begin(None).await.unwrap().settle(true).await;
    let selected = mode(&provider, id);
    host::process_readiness().retire(id).await;
    pool.close().await;
    db.drop().await;
    assert_eq!(result.try_recv(), Ok(None));
    assert_eq!(selected, Ok(Mode::Tui));
}

#[tokio::test]
async fn owner_host_fresh_claude_starts_without_gateway_and_restarts_same_pg_generation_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_host_fresh_claude_starts_without_gateway_and_restarts_same_pg_generation_pg"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 73369450;
    let _selected = select(&ProviderKind::Claude, channel, "mac-b", "mac-a");
    let delivery = execution::tests::admission(&pool, "claude", channel, "mac-b").await;
    let snapshot = cutover::boot_snapshot().unwrap();
    let permit = execution::read(&pool, "claude", channel, "mac-b")
        .await
        .unwrap()
        .unwrap();
    let local_gate = permit.gate();
    snapshot.install_execution(channel, Some(Ok(permit)));
    let discord = Discord::new().await;
    let ready = Arc::new(host::Readiness::default());
    let global = crate::services::tui_o::ownership::gate("claude");
    global.acquired();
    let mut original = None;
    for restart in [false, true] {
        let (_registry, shared) = runtime(
            &pool,
            ProviderKind::Claude,
            channel,
            if restart { "standby" } else { "gateway" },
        )
        .await;
        let mut prepared = parts_with_rest(
            &shared,
            &ProviderKind::Claude,
            None,
            Some(discord.http.clone()),
        );
        prepared.readiness = ready.clone();
        let io = prepared.io.clone();
        let mut handles = host::start_managed(
            ShadowProvider::Claude,
            !restart,
            cutover::boot_ownership(),
            || prepared,
        );
        assert_eq!(
            handles.len(),
            1,
            "a PG channel owner must host independently of the gateway lease"
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while !ready.accepts(channel) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(local_gate.current().epoch().is_some());
        if original.is_none() {
            original = Some(origin(&pool, "claude", channel, "mac-b", delivery).await);
        }
        let original = original.as_ref().unwrap();
        let port = io.port_for(channel).await.unwrap();
        let body = if restart {
            "after node-local restart"
        } else {
            "before gateway loss"
        };
        assert!(matches!(
            port.post_origin(channel, body.into(), Some(original.seal(body)))
                .await,
            PostOutcome::Created(_)
        ));
        if !restart {
            crate::services::chat::recovery::boot::owner_execution::gateway_transport_lost(&shared);
            crate::services::tui_o::ownership::release_gateway(&global, async {}).await;
            assert_eq!(
                global.current(),
                crate::services::tui_o::ownership::GatewayOwnership::Lost
            );
            assert!(ready.accepts(channel));
            let body = "after gateway loss";
            assert!(matches!(
                port.post_origin(channel, body.into(), Some(original.seal(body)))
                    .await,
                PostOutcome::Created(_)
            ));
            let rebound = execution::read(&pool, "claude", channel, "mac-b")
                .await
                .unwrap()
                .unwrap();
            snapshot.install_execution(channel, Some(Ok(rebound)));
            assert!(
                Arc::ptr_eq(
                    &local_gate,
                    &snapshot.execution(channel).unwrap().permit.unwrap().gate()
                ),
                "first native binding must not close the running turn's gate"
            );
            assert!(ready.accepts(channel));
        }
        handles.pop().unwrap().stop_and_join().await.unwrap();
        assert!(!ready.is_hosted(channel));
    }
    let owner:i64=sqlx::query_scalar("SELECT generation FROM intake_session_owners WHERE provider='claude' AND raw_channel_id=$1 AND status='active'").bind(channel.to_string()).fetch_one(&pool).await.unwrap();
    assert_eq!(owner, 0);
    assert_eq!(discord.posts.lock().unwrap().len(), 3);
    pool.close().await;
}

#[tokio::test]
async fn owner_http_wire_mentions_override_unsafe_client_defaults() {
    let discord = Discord::new().await;
    let port = GatewayPort::new(discord.http.clone(), 1);
    let outcome = port.post(73369470, "@everyone <@&42> <@43>".into()).await;
    assert!(matches!(outcome, PostOutcome::Created(_)));
    let requests = discord.posts.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["allowed_mentions"]["parse"], json!(["users"]));
}

#[tokio::test]
async fn owner_host_fence_serializes_current_generation_with_one_connection_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_host_fence_serializes_current_generation_with_one_connection_pg"
    )) {
        return;
    }
    use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, custody};
    let db = TestPostgresDb::create().await;
    let setup = db.connect_and_migrate().await;
    let channel = 73369471;
    let _selected = select(&ProviderKind::Claude, channel, "mac-b", "mac-a");
    execution::tests::admission(&setup, "claude", channel, "mac-b").await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect(&db.database_url)
        .await
        .unwrap();
    let snapshot = cutover::boot_snapshot().unwrap();
    snapshot.install_execution(
        channel,
        Some(Ok(execution::read(&pool, "claude", channel, "mac-b")
            .await
            .unwrap()
            .unwrap())),
    );
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, channel, "standby").await;
    let io = parts_with_rest(&shared, &ProviderKind::Claude, None, None).io;
    let fence = tokio::time::timeout(
        Duration::from_secs(3),
        io.intake_fence(channel, ShadowProvider::Claude),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(fence.facts.open_intake, 0);
    let competing = setup.clone();
    let mut changing = tokio::spawn(async move {
        let mut tx = competing.begin().await.unwrap();
        custody::lock(&mut tx, &OwnerIdentity::new("claude", &channel.to_string()))
            .await
            .unwrap();
        sqlx::query("UPDATE intake_session_owners SET generation=generation+1 WHERE provider='claude' AND raw_channel_id=$1")
            .bind(channel.to_string()).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(75), &mut changing)
            .await
            .is_err()
    );
    fence.hold.release().await.unwrap();
    tokio::time::timeout(Duration::from_secs(3), changing)
        .await
        .unwrap()
        .unwrap();
    assert!(
        io.intake_fence(channel, ShadowProvider::Claude)
            .await
            .is_err(),
        "a pinned old generation must not initialize after ownership changes"
    );
    pool.close().await;
    assert!(
        io.intake_fence(channel, ShadowProvider::Claude)
            .await
            .is_err(),
        "PG errors must not restore old authority"
    );
    setup.close().await;
}

#[path = "owner_execution/refresh_tests.rs"]
mod refresh_tests;

#[test]
fn late_owner_host_confirms_turns_by_the_boot_selection_not_the_live_config() {
    use crate::services::tui_o::turn_mode::{TestConfirmation, transcript_turns};
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests();
    let config = |channel: u64, all_owned: bool| -> crate::config::Config {
        serde_json::from_value(json!({"server":{},
            "agents":[{"id":"turn-agent","name":"fixture","channels":{"claude":{"id":channel.to_string(),"runtime":"tui"}}}],
            "tui_o":{"writer":{"channels":[channel]},"turn":{"all_owned":all_owned}}})).unwrap()
    };
    for (channel, boot_on) in [(63_761_801, false), (63_761_802, true)] {
        let _hosts = crate::config::session_hosts::force_for_test(
            Some("test-node"),
            &[(channel, "test-node")],
        );
        let _boot = cutover::test_override::force_boot(
            BootChannels::validate(&config(channel, boot_on)).unwrap(),
        )
        .with_screen();
        let live = config(channel, !boot_on);
        let io = parts(&shared, &ProviderKind::Claude, live.tui_o.as_ref()).io;
        io.adopted(channel, ShadowProvider::Claude);
        assert_eq!(
            transcript_turns(channel),
            boot_on,
            "a turn edit after boot must not change confirmation (boot all_owned={boot_on})"
        );
        if boot_on {
            drop(TestConfirmation::confirmed(channel));
        }
    }
}
