use crate::services::chat::status::test_support::queued_for_process;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use crate::domain::ids::ChannelId;
use axum::http::StatusCode;
use futures::FutureExt;
use poise::serenity_prelude as serenity;
use serde_json::{Value, json};

use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::provider::ProviderKind;
use crate::services::chat::admin_host_guard::tests::Recorder;
use crate::services::chat::krx_session_host_test_host::hosted_termination_rig as hosted;
use crate::services::chat::session_termination::{
    probe_after_close, probe_before_postlude, test_turn,
};
use crate::services::chat::status::HealthRegistry;
use crate::services::chat::terminal::relay_e2e::discord_mock;
use crate::services::chat::{Data, SharedData, queue_persistence_context};
use crate::services::turn_orchestrator::{
    Intervention, read_channel_queue, test_support::admit_v2_fixture,
};

const CHANNEL: u64 = 6_772_301;
const AUTH: &str = "c2-clear-overlap";

const HTTP_FIRST: [&str; 2] = ["http-first-before-postlude", "http-first-after-capture"];
const CLEAR_FIRST: [&str; 1] = ["clear-first"];

fn channel() -> ChannelId {
    ChannelId::new(CHANNEL)
}

fn input(id: u64, text: &str) -> Intervention {
    Intervention {
        text: text.into(),
        ..queued_for_process(id)
    }
}

struct Overlap {
    db: TestPostgresDb,
    pool: sqlx::PgPool,
    shared: Arc<SharedData>,
    registry: Arc<HealthRegistry>,
    text: Arc<Text>,
    gateway: tokio::task::JoinHandle<()>,
    _switches: hosted::LiveSwitches,
}

struct Text {
    api: Recorder,
    ctx: serenity::Context,
    data: Data,
}

impl Overlap {
    async fn bind(rig: &hosted::P11TerminationRig, idle: bool) -> Self {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (shared, registry) =
            crate::services::chat::host_teardown_fixture_test_host::runtime(&pool).await;
        let provider = ProviderKind::Claude;
        crate::services::chat::host_defer_gate::tests::map_channel(&shared, channel(), "c2").await;
        let key = crate::services::chat::adk_session::build_adk_session_key;
        let key = key(&shared, channel(), &provider, None).await.unwrap();
        let bound = hosted::HostedState::Bound;
        let switches = rig.bind(&pool, &shared.token_hash, &key, bound).await;
        let root = crate::config::runtime_root().unwrap().display().to_string();
        sqlx::query("UPDATE sessions SET hosted_execution = jsonb_set(jsonb_set(hosted_execution, '{owner,runtime_root}', to_jsonb($2::text)), '{source_ref,runtime_root}', to_jsonb($2::text)) WHERE session_key = $1")
            .bind(&key).bind(root).execute(&pool).await.unwrap();
        sqlx::query("UPDATE sessions SET status = 'turn_active', last_heartbeat = NOW() WHERE session_key = $1")
            .bind(&key).execute(&pool).await.unwrap();
        if idle {
            rig.end();
        } else {
            test_turn::start(&shared, channel(), 51, "turn-a").await;
        }
        let api = Recorder::start().await;
        let (_, gateway_url, gateway) =
            discord_mock::start(discord_mock::DiscordMockState::new()).await;
        let rest = format!("http://127.0.0.1:{}", api.port);
        let ctx = discord_mock::serenity_context(rest, gateway_url).await;
        let data = Data {
            shared: shared.clone(),
            token: "c2-clear-overlap".into(),
            provider,
        };
        Self {
            db,
            pool,
            shared,
            registry,
            text: Arc::new(Text { api, ctx, data }),
            gateway,
            _switches: switches,
        }
    }

    async fn enqueue(shared: &Arc<SharedData>, id: u64, text: &str) {
        let context = queue_persistence_context(shared, &ProviderKind::Claude, channel());
        let mailbox = shared.mailbox(channel());
        admit_v2_fixture(&mailbox, channel(), input(id, text), &context)
            .await
            .unwrap();
    }

    fn app(&self) -> axum::Router {
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(AUTH.into());
        let (pool, registry) = (Some(self.pool.clone()), Some(self.registry.clone()));
        crate::server::routes::cancel_route_test_app(config, pool, registry, hosted::NODE)
    }

    fn cancel(&self) -> impl std::future::Future<Output = (StatusCode, Value)> + use<> {
        let app = self.app();
        async move {
            let bearer = format!("Bearer {AUTH}");
            let headers = [
                ("authorization", bearer.as_str()),
                ("content-type", "application/json"),
            ];
            let uri = format!("/turns/{CHANNEL}/cancel");
            let body = json!({"force": true}).to_string();
            crate::server::routes::cancel_route_test_post(&app, &uri, &headers, &body).await
        }
    }

    async fn dead_lettered(&self) -> BTreeSet<u64> {
        let dead: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT message_id FROM relay_dead_letter WHERE channel_id = $1 ORDER BY message_id",
        )
        .bind(CHANNEL.to_string())
        .fetch_all(&self.pool)
        .await
        .unwrap();
        dead.into_iter()
            .flatten()
            .map(|id| id.parse().unwrap())
            .collect()
    }

    async fn finish(self) {
        self.gateway.abort();
        self.pool.close().await;
        self.db.drop().await;
    }
}

impl Text {
    async fn text_clear(&self) -> (bool, Vec<String>) {
        let mut message = serenity::Message::default();
        message.id = serenity::MessageId::new(CHANNEL + 2);
        message.channel_id = crate::services::chat::ids::sdk_channel(channel());
        message.author.id = serenity::UserId::new(1);
        message.author.name = "clear-test".into();
        message.content = "!clear".into();
        self.api.take();
        let handled = Box::pin(super::super::handle_text_command(
            &self.ctx,
            &message,
            &self.data,
            channel(),
            "!clear",
        ))
        .await;
        let posted = format!("POST /api/v10/channels/{CHANNEL}/messages ");
        let replies = self.api.take().into_iter().filter_map(|call| {
            let body: Value = serde_json::from_str(call.strip_prefix(&posted)?).ok()?;
            Some(body["content"].as_str()?.to_owned())
        });
        (handled.expect("the clear ran"), replies.collect())
    }
}

fn discarded_count(replies: &[String]) -> Option<usize> {
    let reply = replies
        .iter()
        .find(|reply| reply.contains("대기 중인 글 "))?;
    let count = reply.split("대기 중인 글 ").nth(1)?.split('개').next()?;
    count.parse().ok()
}

fn http_receipt(status: StatusCode, reply: &Value) -> BTreeSet<u64> {
    let claimed = match status {
        StatusCode::OK => &reply["queue_dead_lettered_message_ids"],
        _ => &reply["context"]["queue_dead_lettered_message_ids"],
    };
    let claimed = claimed.as_array().cloned().unwrap_or_default();
    let id = |id: &Value| id.as_str().and_then(|id| id.parse().ok()).or(id.as_u64());
    claimed.iter().filter_map(id).collect()
}

#[test]
fn force_root_replaced_text_clear_overlap_pg() {
    let name = "force_root_replaced_text_clear_overlap_pg";
    overlap(&format!("{}::{name}", module_path!()), &HTTP_FIRST);
}

#[test]
fn force_root_replaced_text_clear_first_overlap_pg() {
    let name = "force_root_replaced_text_clear_first_overlap_pg";
    overlap(&format!("{}::{name}", module_path!()), &CLEAR_FIRST);
}

fn overlap(path: &str, orders: &[&str]) {
    if !hosted::in_child(path, CHANNEL) {
        return;
    }
    for &order in orders {
        let rig = hosted::P11TerminationRig::boot(CHANNEL);
        rig.thread_installer()();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .on_thread_start(rig.thread_installer())
            .build()
            .unwrap();
        runtime.block_on(async {
            let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
            let idle = order == "clear-first";
            let close = |(method, _): &(String, String)| method == hosted::SINGLE_PANE_TERMINATION;
            let closed_before = rig.writes().iter().filter(|w| close(w)).count();
            let node = Overlap::bind(&rig, idle).await;
            Overlap::enqueue(&node.shared, 61, "waiting before both").await;
            let cleared = Arc::new(Mutex::new(None));
            let late = order != "clear-first";
            let (status, reply) = if idle {
                let (request, answered) = (node.cancel(), Arc::new(Mutex::new(None)));
                let probe_answer = answered.clone();
                probe_after_close(Box::new(move || {
                    Box::pin(async move {
                        *probe_answer.lock().unwrap() = Some(request.await);
                    })
                }));
                *cleared.lock().unwrap() = Some(node.text.text_clear().await);
                let answer = answered.lock().unwrap().take();
                answer.unwrap_or_else(|| panic!("{order}: the cancel ran inside the clear"))
            } else {
                let (text, shared) = (node.text.clone(), node.shared.clone());
                let probe_cleared = cleared.clone();
                let hold = move || {
                    async move {
                        *probe_cleared.lock().unwrap() = Some(text.text_clear().await);
                        Overlap::enqueue(&shared, 62, "after the clear").await;
                    }
                    .boxed()
                };
                match order {
                    "http-first-before-postlude" => {
                        probe_before_postlude(Box::new(move || Box::pin(hold())))
                    }
                    _ => crate::services::queue::set_pre_purge_probe_for_test(
                        channel(),
                        Box::new(hold),
                    ),
                }
                node.cancel().await
            };
            let (handled, replies) = cleared
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| panic!("{order}: the clear ran while the other was held"));
            assert!(handled, "{order}: the command is consumed");
            let notices = replies
                .iter()
                .filter(|reply| reply.contains("대기 중인 글 "));
            assert_eq!(notices.count(), 1, "{order}: one clear notice: {replies:?}");

            let waiting: BTreeSet<u64> = [61].into_iter().chain(late.then_some(62)).collect();
            let receipt = http_receipt(status, &reply);
            let recorded = node.dead_lettered().await;
            let queue: Vec<u64> = node
                .shared
                .mailbox(channel())
                .v2_request(|slot| {
                    Ok(slot
                        .as_ref()
                        .unwrap()
                        .snapshot
                        .items
                        .iter()
                        .map(|item| item.message_id)
                        .collect())
                })
                .await
                .unwrap();
            let filed =
                read_channel_queue(&ProviderKind::Claude, &node.shared.token_hash, channel())
                    .unwrap()
                    .unwrap();
            assert_eq!(
                filed
                    .items
                    .iter()
                    .map(|item| item.message_id)
                    .collect::<Vec<_>>(),
                queue,
                "{order}: the file holds the actor's queue"
            );
            let kept: BTreeSet<u64> = queue.iter().copied().collect();
            let by_clear: BTreeSet<u64> = &(&waiting - &kept) - &receipt;
            assert_eq!(
                recorded, receipt,
                "{order}: the cancel records what it claims: {reply}"
            );
            assert!(
                receipt.is_disjoint(&by_clear),
                "{order}: nothing discarded twice"
            );
            assert_eq!(
                by_clear,
                BTreeSet::from([61]),
                "{order}: the clear took 61: {reply}"
            );
            assert_eq!(discarded_count(&replies), Some(1), "{order}: {replies:?}");
            let closes = rig.writes().iter().filter(|w| close(w)).count() - closed_before;
            let most = usize::from(order != "clear-first");
            assert!(closes <= most, "{order}: nothing closed twice: {closes}");
            let expected = match order {
                "http-first-before-postlude" => (StatusCode::OK, vec![62], vec![]),
                "http-first-after-capture" => (StatusCode::INTERNAL_SERVER_ERROR, vec![], vec![62]),
                _ => (StatusCode::CONFLICT, vec![], vec![]),
            };
            let receipt: Vec<u64> = receipt.into_iter().collect();
            assert_eq!(
                (status, receipt, queue),
                expected,
                "{order}: {reply} {replies:?}"
            );
            let detail = reply["context"]["termination"]["detail"]
                .as_str()
                .unwrap_or_default();
            if order == "clear-first" {
                assert_eq!(detail, "transition busy", "{order}: {reply}");
                let row = hosted::row(&node.pool, &hosted_key(&node).await).await;
                assert_eq!(
                    row.map(|row| row.0),
                    Some(hosted::HostedState::Retired),
                    "{order}"
                );
            }
            node.finish().await;
        });
    }
}

async fn hosted_key(node: &Overlap) -> String {
    let key = crate::services::chat::adk_session::build_adk_session_key;
    key(&node.shared, channel(), &ProviderKind::Claude, None)
        .await
        .unwrap()
}

#[path = "clear_http_overlap_tests/channel_clear_api"]
mod channel_clear_api {
    use std::sync::atomic::Ordering;

    use crate::domain::ids::ChannelId;
    use axum::http::StatusCode;
    use serde_json::{Value, json};

    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::chat::actions::SESSION_CLEARED_RESPONSE;
    use crate::services::chat::host_defer_gate::tests::map_channel;
    use crate::services::chat::session_termination::test_turn;
    use crate::services::chat::state::test_rest;
    use crate::services::provider_hosting::ForcedHosting;

    const CHANNEL: u64 = 8_979_001;
    const AUTH: &str = "i8979-channel-clear";

    async fn post_clear(app: &axum::Router, body: Value) -> (StatusCode, Value) {
        let bearer = format!("Bearer {AUTH}");
        let headers = [
            ("authorization", bearer.as_str()),
            ("content-type", "application/json"),
            ("x-agent-id", "project-agentdesk"),
        ];
        let uri = format!("/channels/{CHANNEL}/clear");
        crate::server::routes::cancel_route_test_post(app, &uri, &headers, &body.to_string()).await
    }

    fn assert_notice_posted(log: &std::sync::Mutex<Vec<(String, u64)>>, outcome: &Value) {
        let id: u64 = outcome["notice_message_id"]
            .as_str()
            .and_then(|id| id.parse().ok())
            .unwrap_or_else(|| panic!("notice posted: {outcome}"));
        assert!(log.lock().unwrap().contains(&("POST".to_string(), id)));
    }

    #[tokio::test]
    async fn http_clear_resets_all_open_ais_only_for_an_untargeted_request_pg() {
        use crate::db::agents::{channel_ai, finish_switch, has_open_session};
        use crate::db::dispatched_session_canonical_identity::{
            CanonicalSessionIdentity, SessionIdentityKind, upsert_hook_session_with_identity_pg,
        };
        use crate::db::dispatched_sessions::HookSessionUpsert;
        use crate::domain::provider::ProviderKind::{Antigravity, Claude, Codex};
        use crate::services::chat::{
            adk_session, discord_fixture, outbound::registry::new_registry,
        };
        use std::sync::Arc;

        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(AUTH.into());
        config.agents = serde_json::from_value(json!([{
            "id":"clear-entry", "name":"Clear", "provider":"claude",
            "channels":{"claude":{"id":CHANNEL.to_string()}}
        }]))
        .unwrap();
        config.discord.channel_ai_switch = vec!["clear-entry".into()];
        for p in [Claude, Codex, Antigravity] {
            config
                .providers
                .entry(p.as_str().into())
                .or_default()
                .tui_hosting = Some(false);
        }
        let _hosting = ForcedHosting::install(&config);
        crate::config_live_reload::install(config.clone());
        let channel = ChannelId::new(CHANNEL);
        let id = channel.to_string();
        let (posts, _rest) = test_rest::recording_mock(12551, CHANNEL).await;

        enum Scope {
            Targeted,
            MissingRuntime,
            All,
        }
        for scope in [Scope::Targeted, Scope::All, Scope::MissingRuntime] {
            let db = TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            crate::services::settings::startup::sync_agents_from_config_pg(&pool, &config.agents)
                .await
                .unwrap();
            let registry = Arc::new(new_registry());
            let open = async |p: &str| has_open_session(&pool, CHANNEL, p).await.unwrap();
            for provider in [Claude, Codex, Antigravity] {
                let mut shared =
                    discord_fixture::make_shared_data_for_tests_with_storage(Some(pool.clone()));
                let runtime = Arc::get_mut(&mut shared).unwrap();
                runtime.health_registry = Arc::downgrade(&registry);
                runtime.provider = provider.clone();
                runtime.settings.get_mut().provider = provider.clone();
                runtime.settings.get_mut().allowed_channel_ids = vec![CHANNEL];
                runtime
                    .http
                    .cached_bot_token
                    .set("test-token".into())
                    .unwrap();
                map_channel(&shared, channel, "clear-entry").await;
                let key = adk_session::build_adk_session_key(&shared, channel, &provider, None)
                    .await
                    .unwrap();
                let p = provider.as_str();
                upsert_hook_session_with_identity_pg(
                    &pool,
                    HookSessionUpsert {
                        session_key: &key,
                        instance_id: None,
                        agent_id: Some("clear-entry"),
                        provider: p,
                        status: "idle",
                        session_info: None,
                        model: None,
                        tokens: None,
                        cwd: None,
                        thread_channel_id: None,
                        channel_id: Some(&id),
                        claude_session_id: (provider == Claude).then_some("old-claude"),
                        raw_provider_session_id: Some("old-session"),
                        turn_start_nonce: None,
                        dispatched_origin: false,
                    },
                    Some(CanonicalSessionIdentity {
                        kind: SessionIdentityKind::DiscordChannel,
                        discord_token_hash: &shared.token_hash,
                        channel_id: &id,
                    }),
                )
                .await
                .unwrap();
                assert!(open(p).await, "{p} session was not opened");
                if provider != Antigravity || !matches!(scope, Scope::MissingRuntime) {
                    registry.register(p.into(), shared).await;
                }
            }
            channel_ai(&pool, CHANNEL, CHANNEL, &Claude, Some(&Codex))
                .await
                .unwrap();
            finish_switch(&pool, CHANNEL, &Claude, &Codex)
                .await
                .unwrap();
            let app = crate::server::routes::cancel_route_test_app(
                config.clone(),
                Some(pool.clone()),
                Some(registry.clone()),
                "node-i12551",
            );
            match scope {
                Scope::Targeted => {
                    let (status, body) =
                        post_clear(&app, json!({"reason":"only one","provider":"claude"})).await;
                    assert_eq!(status, StatusCode::OK, "{body}");
                    assert!(
                        !open("claude").await && open("codex").await && open("antigravity").await,
                        "{body}"
                    );
                    let forwarded = registry
                        .clear_channel(
                            channel,
                            Some("codex"),
                            "42",
                            "/clear".into(),
                            Some("/clear"),
                            None,
                        )
                        .await
                        .unwrap();
                    assert!(
                        forwarded.cleared && forwarded.notice_message_id.is_none(),
                        "{forwarded:?}"
                    );
                    assert!(!open("codex").await && open("antigravity").await);
                }
                Scope::MissingRuntime => {
                    let (status, body) =
                        post_clear(&app, json!({"reason":"missing runtime"})).await;
                    assert!(
                        !status.is_success() && body["cleared"] == false,
                        "unreachable Antigravity must not be reported as cleared: {status} {body}"
                    );
                    assert!(
                        body["reason"]
                            .as_str()
                            .is_some_and(|text| text.contains(Antigravity.display_name())),
                        "{body}"
                    );
                    assert!(open("antigravity").await);
                }
                Scope::All => {
                    let (status, body) =
                        post_clear(&app, json!({"reason":"reset shared conversation"})).await;
                    assert_eq!(status, StatusCode::OK, "{body}");
                    assert_eq!(body["cleared"], true, "{body}");
                    assert_eq!(body["provider"], "codex", "{body}");
                    assert_notice_posted(&posts, &body);
                    for p in ["claude", "codex", "antigravity"] {
                        assert!(!open(p).await, "{p} is still resumable: {body}");
                    }
                    let audits: i64 = sqlx::query_scalar(
                        "SELECT count(*) FROM audit_logs WHERE action='reset' AND actor='api:project-agentdesk'
                         AND detail->>'reason'='reset shared conversation' AND detail->>'command'='POST /api/channels/{id}/clear'"
                    ).fetch_one(&pool).await.unwrap();
                    assert_eq!(audits, 3);
                }
            }
            pool.close().await;
            db.drop().await;
        }
    }

    #[tokio::test]
    async fn http_clear_runs_the_text_clear_path_on_running_and_idle_channels_pg() {
        let _hosting = ForcedHosting::non_terminal("claude");
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (shared, registry) =
            crate::services::chat::host_teardown_fixture_test_host::runtime(&pool).await;
        let channel = ChannelId::new(CHANNEL);
        map_channel(&shared, channel, "i8979").await;
        let token = test_turn::start(&shared, channel, 51, "turn-a").await;
        let provider = crate::domain::provider::ProviderKind::Claude;
        let context = crate::services::chat::queue_persistence_context(&shared, &provider, channel);
        let waiting = super::input(61, "waiting behind the turn");
        super::admit_v2_fixture(&shared.mailbox(channel), channel, waiting, &context)
            .await
            .unwrap();
        let (rest_log, _rest) = test_rest::recording_mock(7_000, CHANNEL).await;
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(AUTH.into());
        let app = crate::server::routes::cancel_route_test_app(
            config,
            Some(pool.clone()),
            Some(registry.clone()),
            "node-i8979",
        );

        let (status, running) = post_clear(
            &app,
            json!({"reason": "stuck adoption", "provider": "claude"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{running}");
        assert_eq!(
            (
                &running["cleared"],
                &running["refused"],
                &running["channel_id"]
            ),
            (&json!(true), &json!(false), &json!(CHANNEL.to_string())),
            "a running turn is stopped and cleared as !clear does, not refused: {running}"
        );
        assert_eq!(
            (
                &running["turn_stopped"],
                &running["discarded_count"],
                &running["failed"]
            ),
            (&json!(true), &json!(1), &json!([])),
            "{running}"
        );
        assert!(
            running["notice"]
                .as_str()
                .is_some_and(|notice| notice.contains(SESSION_CLEARED_RESPONSE)),
            "{running}"
        );
        assert_notice_posted(&rest_log, &running);
        assert!(
            token.cancelled.load(Ordering::SeqCst),
            "running turn stopped"
        );
        assert!(
            shared
                .mailbox(channel)
                .snapshot()
                .await
                .cancel_token
                .is_none()
        );

        let (status, idle) = post_clear(&app, json!({"reason": "fresh start"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{idle}");
        let (status, idle) =
            post_clear(&app, json!({"reason": "fresh start", "provider": "claude"})).await;
        assert_eq!(status, StatusCode::OK, "{idle}");
        assert_eq!(
            (&idle["cleared"], &idle["refused"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(
            (&idle["turn_stopped"], &idle["discarded_count"]),
            (&json!(false), &json!(0)),
            "{idle}"
        );
        assert_notice_posted(&rest_log, &idle);

        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT actor, detail->>'command', detail->>'reason'
             FROM audit_logs WHERE action = 'reset' ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let command = Some("POST /api/channels/{id}/clear".to_string());
        let actor = "api:project-agentdesk".to_string();
        assert_eq!(
            rows,
            [
                (
                    actor.clone(),
                    command.clone(),
                    Some("stuck adoption".into())
                ),
                (actor, command, Some("fresh start".into())),
            ]
        );

        let key = crate::services::chat::adk_session::build_adk_session_key;
        let key = key(
            &shared,
            channel,
            &crate::domain::provider::ProviderKind::Claude,
            None,
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, claude_session_id) VALUES ($1, 'claude', 'selector-8979') ON CONFLICT (session_key) DO UPDATE SET claude_session_id = EXCLUDED.claude_session_id",
        )
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
        for refuse in [
            "CREATE FUNCTION refuse_session_update() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'selector clear refused'; END $$",
            "CREATE TRIGGER refuse_session_update BEFORE UPDATE ON sessions FOR EACH STATEMENT EXECUTE FUNCTION refuse_session_update()",
        ] {
            sqlx::query(refuse).execute(&pool).await.unwrap();
        }
        let (status, unconfirmed) = post_clear(
            &app,
            json!({"reason": "selector kept", "provider": "claude"}),
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{unconfirmed}");
        assert_eq!(
            (
                &unconfirmed["cleared"],
                &unconfirmed["refused"],
                &unconfirmed["channel_id"],
                &unconfirmed["failed"]
            ),
            (
                &json!(false),
                &json!(false),
                &json!(CHANNEL.to_string()),
                &json!(["session_selector"])
            ),
            "a kept selector is not reported as cleared: {unconfirmed}"
        );
        assert!(
            unconfirmed["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("⚠️")),
            "{unconfirmed}"
        );
        assert_notice_posted(&rest_log, &unconfirmed);
        let kept: Option<String> =
            sqlx::query_scalar("SELECT claude_session_id FROM sessions WHERE session_key = $1")
                .bind(&key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(kept.as_deref(), Some("selector-8979"));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn api_docs_lists_channel_clear_under_clear_and_reset() {
        let axum::Json(docs) = crate::server::routes::docs::api_docs(axum::extract::Query(
            crate::server::routes::docs::ApiDocsQuery {
                format: Some("flat".into()),
                category: None,
            },
        ))
        .await
        .1;
        let endpoint = docs["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|endpoint| {
                endpoint["method"] == "POST" && endpoint["path"] == "/api/channels/{id}/clear"
            })
            .expect("POST /api/channels/{id}/clear documented");
        let description = endpoint["description"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase();
        assert!(
            description.contains("clear") && description.contains("reset"),
            "{description}"
        );
        assert_eq!(endpoint["params"]["reason"]["required"], json!(true));
    }
}
