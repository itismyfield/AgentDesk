use super::*;
use crate::db::{auto_queue::test_support::TestPostgresDb, intake_outbox as outbox};
use crate::services::cluster::intake_router_hook::owner_record::{input_start, output};
use crate::services::tui_o::writer::{DiscordPort, PostOutcome};
use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership::execution};
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

struct Discord {
    http: Arc<serenity::Http>,
    posts: Arc<Mutex<Vec<Value>>>,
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
        let app = axum::Router::new().fallback(axum::routing::any(move |method:axum::http::Method,uri:axum::http::Uri,body:axum::body::Bytes| {
            let recorded=recorded.clone();let hold=hold.clone();async move {
                if uri.path().ends_with("/users/@me") { return axum::Json(json!({"id":"1","username":"fixture","discriminator":"0001","avatar":null,"bot":true})); }
                if method==axum::http::Method::GET { return axum::Json(json!([])); }
                assert_eq!(method,axum::http::Method::POST);
                let payload:Value=serde_json::from_slice(&body).unwrap();recorded.lock().unwrap().push(payload.clone());
                let first = recorded.lock().unwrap().len() == 1;
                if first && let Some((entered, release)) = hold {
                    entered.notify_one();
                    release.acquire_owned().await.unwrap().forget();
                }
                let channel=uri.path().split('/').nth(4).unwrap();
                axum::Json(json!({"id":"9001","channel_id":channel,"content":payload["content"],
                    "author":{"id":"1","username":"fixture","discriminator":"0001","avatar":null,"bot":true},
                    "timestamp":"2026-10-28T00:00:00+00:00","edited_timestamp":null,"tts":false,
                    "mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"type":0}))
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
    cutover::test_override::force_boot(BootChannels::validate(&config).unwrap())
}
async fn runtime(
    pool: &sqlx::PgPool,
    provider: ProviderKind,
    channel: u64,
    role: &str,
) -> (Arc<health::HealthRegistry>, Arc<SharedData>) {
    let registry = Arc::new(health::HealthRegistry::new());
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = provider.clone();
    data.health_registry = (&registry).into();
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
        .unwrap();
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
    let root = crate::services::tmux_common::current_tmux_owner_marker();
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
    let marker = crate::services::tmux_common::session_temp_path(&owner, "spawn_nonce");
    std::fs::create_dir_all(std::path::Path::new(&marker).parent().unwrap()).unwrap();
    std::fs::write(marker, &nonce).unwrap();
    let binding =
        json!({"host":"tmux","endpoint":local,"owner":owner,"root":root,"execution_nonce":nonce});
    let permit = input_start::prepare(
        pool,
        input_start::StartRequest {
            delivery_id: delivery,
            executor: local,
            claim_owner: "owner-http",
            incarnation: "owner-http-runtime",
            frame: "frame",
            native_binding: &binding,
        },
    )
    .await
    .unwrap();
    let origin = permit.output_origin();
    let submitted = Arc::new(AtomicUsize::new(0));
    let count = submitted.clone();
    permit
        .submit("frame", &binding, move |_| async move {
            count.fetch_add(1, Ordering::SeqCst);
        })
        .await
        .unwrap();
    assert_eq!(submitted.load(Ordering::SeqCst), 1);
    origin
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

#[path = "owner_execution/refresh_tests.rs"]
mod refresh_tests;

/// A REST client whose bot-identity lookup either succeeds or fails.
async fn identity_rest(ready: bool) -> (Arc<serenity::Http>, tokio::task::AbortHandle) {
    let app = axum::Router::new().fallback(axum::routing::any(move |uri: axum::http::Uri| async move {
        use axum::response::IntoResponse;
        if ready && uri.path().ends_with("/users/@me") {
            axum::Json(json!({"id":"7336","username":"owner","discriminator":"0001","avatar":null,"bot":true})).into_response()
        } else {
            axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = serenity::HttpBuilder::new("token-present")
        .proxy(proxy)
        .ratelimiter_disabled(true)
        .build();
    (Arc::new(http), server.abort_handle())
}
