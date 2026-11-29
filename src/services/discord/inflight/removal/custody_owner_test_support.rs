//! Owner-node custody notice fixtures: Discord threads under one parent, standby provider
//! runtimes that hold only a bot token, and input-not-sent episodes on the owner's root.

use super::super::stale_read_test_support::Env;
use crate::services::discord::health::HealthRegistry;
use crate::services::discord::{SharedData, shared_state::test_rest};
use std::sync::{Arc, Mutex};

const GUILD: &str = "72281001";

type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// The owner host's runtime root for one test, under the custody fixtures' locks.
pub(crate) struct OwnerRoot(Env);

impl OwnerRoot {
    pub(crate) fn new() -> Self {
        Self(Env::new())
    }

    /// Runs `run` as another host whose runtime root is `root`.
    pub(crate) async fn as_host<T>(
        &self,
        root: &std::path::Path,
        run: impl Future<Output = T>,
    ) -> T {
        self.0.with_root(root, run).await
    }
}

/// A recording Discord REST mock serving `threads` under the guild text channel `parent`.
pub(crate) struct ThreadDiscord {
    seen: Seen,
    task: tokio::task::AbortHandle,
    _rest: test_rest::Guard,
}

impl ThreadDiscord {
    /// Every runtime on this test thread then reaches Discord through the mock.
    pub(crate) async fn new(threads: &[u64], parent: u64, parent_name: &str) -> Self {
        use axum::http::{Method, StatusCode, Uri};
        use axum::response::IntoResponse;
        let (seen, threads) = (Seen::default(), threads.to_vec());
        let (recorded, parent_name) = (seen.clone(), parent_name.to_string());
        let app = axum::Router::new().fallback(move |method: Method, uri: Uri| {
            let (recorded, threads) = (recorded.clone(), threads.clone());
            let parent_name = parent_name.clone();
            async move {
                let path = uri.path().trim_start_matches("/api/v10").to_string();
                recorded
                    .lock()
                    .unwrap()
                    .push((method.to_string(), path.clone()));
                let mut parts = path.trim_start_matches("/channels/").split('/');
                let channel = parts.next().and_then(|id| id.parse::<u64>().ok());
                let (thread, tail) = (channel.filter(|id| threads.contains(id)), parts.next());
                let (get, post) = (method == Method::GET, method == Method::POST);
                let body = match (thread, tail) {
                    (Some(id), None) if get => serde_json::json!({
                        "id": id.to_string(), "type": 11, "guild_id": GUILD,
                        "parent_id": parent.to_string(), "name": "t-fixture", "owner_id": "72281002",
                        "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
                            "archive_timestamp": "2026-11-01T00:00:00+00:00", "locked": false},
                        "position": 0, "permission_overwrites": [], "nsfw": false
                    }),
                    (None, None) if get && channel == Some(parent) => serde_json::json!({
                        "id": parent.to_string(), "type": 0, "guild_id": GUILD, "name": parent_name,
                        "position": 0, "permission_overwrites": [], "nsfw": false, "parent_id": null
                    }),
                    (Some(id), Some("messages")) if post => serde_json::json!({
                        "id": "72281099", "channel_id": id.to_string(), "content": "",
                        "author": {"id":"72281098", "username":"fixture", "discriminator":"0001", "avatar":null, "bot":true},
                        "timestamp":"2026-11-01T00:00:00+00:00", "edited_timestamp":null, "tts":false,
                        "mention_everyone":false, "mentions":[], "mention_roles":[], "attachments":[],
                        "embeds":[], "pinned":false, "type":0
                    }),
                    _ => return StatusCode::NOT_FOUND.into_response(),
                };
                axum::Json(body).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = poise::serenity_prelude::HttpBuilder::new("thread-fixture-token")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build();
        let task =
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }).abort_handle();
        Self {
            seen,
            task,
            _rest: test_rest::install(Arc::new(http)),
        }
    }

    /// The number of GET requests so far.
    pub(crate) fn gets(&self) -> usize {
        let seen = self.seen.lock().unwrap();
        seen.iter().filter(|(method, _)| method == "GET").count()
    }

    /// The paths of the POST requests so far.
    pub(crate) fn posts(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        let posts = seen.iter().filter(|(method, _)| method == "POST");
        posts.map(|(_, path)| path.clone()).collect()
    }
}

impl Drop for ThreadDiscord {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Registers a standby runtime: a bot token and no gateway context, allowing `allowed`.
pub(crate) async fn install_standby_runtime(
    registry: &HealthRegistry,
    provider: &str,
    allowed: Vec<u64>,
    agent: Option<&str>,
    pg: Option<sqlx::PgPool>,
) -> Arc<SharedData> {
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(pg);
    {
        let mut settings = shared.settings.write().await;
        settings.allowed_channel_ids = allowed;
        settings.agent = agent.map(str::to_string);
    }
    let token = shared
        .http
        .cached_bot_token
        .set("standby-test-token".into());
    token.unwrap();
    registry
        .register_standby(provider.to_string(), shared.clone())
        .await;
    shared
}

/// Writes a Claude input-not-sent custody episode on `channel` under the env's root.
#[cfg(unix)]
pub(crate) fn seed_input_episode(env: &OwnerRoot, channel: u64) {
    use super::custody_notice_tests::{NativeOutcome, native_attempt};
    let runtime = env.0.dir().with_file_name("");
    native_attempt(
        &runtime,
        channel,
        &format!("owner-{channel}"),
        NativeOutcome::NotSent,
    );
}

/// The owner's boot notice pass over the env's Claude custody.
pub(crate) async fn boot_notice_pass(env: &OwnerRoot, pool: &sqlx::PgPool) -> usize {
    let custody = super::custody_notice_tests::custody(&env.0);
    let provider = crate::services::discord::ProviderKind::Claude;
    super::custody_notice::enqueue_custody_notices(&custody, &provider, Some(pool)).await
}

/// Enqueues, as a build without owner stamps did, the notice the env's episode on `channel` raises.
pub(crate) async fn seed_unowned_notice(env: &OwnerRoot, pool: &sqlx::PgPool, channel: u64) -> i64 {
    use crate::services::message_outbox::{
        OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
    };
    let custody = super::custody_notice_tests::custody(&env.0);
    let notices =
        super::custody_notice::notices(&custody, &crate::services::discord::ProviderKind::Claude);
    let target = format!("channel:{channel}");
    let notice = notices
        .iter()
        .find(|notice| notice.target == target)
        .unwrap();
    let message = OutboxMessage {
        target: &notice.target,
        content: &notice.text,
        bot: "notify",
        source: "boot_custody_notice",
        reason_code: Some("boot_custody.notice"),
        session_key: Some(&notice.session),
    };
    enqueue_outbox_pg_returning_id_with_persistent_dedupe(pool, message)
        .await
        .unwrap()
}
