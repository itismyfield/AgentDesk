//! A kept front whose Discord message a recorded turn already completed, on any node, leaves the
//! queue without a turn; without that `completed` receipt, or with merged followers, it starts.
use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::queue_io::cancel_backstop_test_support::set_owner_wake_for_tests;
use crate::services::discord::queue_io::input_owner::ingress;
use crate::services::discord::shared_state::test_rest;
use crate::services::discord::{Intervention, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::turn_orchestrator::InterventionMode;
use poise::serenity_prelude::{self as serenity, ChannelId, MessageId, UserId};
use serde_json::{Value, json};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

/// The channel and message a standby kept in its queue file when it fenced during a handback.
const CHANNEL: u64 = 42_101;
const MESSAGE: u64 = 42_201;
/// That file's admission receipt begins with this ticket, derived from provider, channel, sources.
const KEPT_TICKET: &str = "tk:discord-718066637a98568e2b19a5851d2c4ed4";
const ANNOUNCE_BOT: u64 = 42_301;
const RETIRED_LOG: &str = "owner front retired";

/// Restores the config before the root guard releases the shared environment lock.
struct Env {
    _config: crate::config::TestEnvVarGuard,
    _root: crate::config::TestRuntimeRootGuard,
}

fn env() -> Env {
    let root = crate::config::TestRuntimeRootGuard::new();
    let config = crate::runtime_layout::config_file_path(root.path());
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "server: {}\ndata: {dir: data}\n").unwrap();
    let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &config,
    );
    let generation = crate::services::discord::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "977").unwrap();
    Env {
        _config: config,
        _root: root,
    }
}

type Posts = Arc<Mutex<Vec<Value>>>;

/// Discord REST on this thread; keeps every request body the code sends.
async fn rest() -> (Posts, test_rest::Guard) {
    rest_with_revocation(None).await
}

async fn rest_with_revocation(
    revoke: Option<super::ChannelMailboxHandle>,
) -> (Posts, test_rest::Guard) {
    use axum::{Json, Router, body::Bytes};
    let posts = Posts::default();
    let kept = posts.clone();
    let app = Router::new().fallback(move |body: Bytes| {
        let kept = kept.clone();
        let revoke = revoke.clone();
        async move {
            if let Some(mailbox) = revoke {
                mailbox
                    .v2_request(|slot| {
                        let owner = slot.as_mut().ok_or("no owner")?;
                        let front = owner.front().ok_or("no front")?;
                        owner.hold_front(&front)
                    })
                    .await
                    .unwrap();
            }
            kept.lock()
                .unwrap()
                .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
            Json(json!({
                "id": "1", "channel_id": CHANNEL.to_string(), "content": "",
                "author": {"id":"1", "username":"bot", "discriminator":"0001", "avatar":null},
                "timestamp":"2026-11-09T00:00:00+00:00", "edited_timestamp":null,
                "tts":false, "mention_everyone":false, "mentions":[], "mention_roles":[],
                "attachments":[], "embeds":[], "pinned":false, "type":0
            }))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Arc::new(
        serenity::HttpBuilder::new("settled-front")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build(),
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (posts, test_rest::install(http))
}

fn queue_notices(posts: &Posts) -> usize {
    let posts = posts.lock().unwrap();
    posts
        .iter()
        .filter(|body| body["content"] == "큐에 들어갔습니다")
        .count()
}

/// A process of one node on this root: its owner adopts the channel's queue file as recovery does.
async fn node(pool: &sqlx::PgPool) -> Arc<SharedData> {
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    shared
        .http
        .cached_bot_token
        .set("settled-front".into())
        .unwrap();
    let channel = ChannelId::new(CHANNEL);
    let context = crate::services::discord::queue_dispatch::persistence_context(
        &shared,
        &ProviderKind::Claude,
        channel,
    );
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&context, channel).unwrap();
    shared
        .mailbox(channel)
        .v2_ensure(path, namespace)
        .await
        .unwrap();
    shared
}

fn arrival(message: u64, author: u64, bot: bool, merge: bool) -> Intervention {
    Intervention {
        author_id: UserId::new(author),
        author_is_bot: bot,
        message_id: MessageId::new(message),
        queued_generation: 977,
        source_message_ids: vec![MessageId::new(message)],
        source_message_queued_generations: Vec::new(),
        source_text_segments: Vec::new(),
        text: format!("failover probe {message}"),
        mode: InterventionMode::Soft,
        created_at: std::time::Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: merge,
        pending_uploads: Vec::new(),
    }
}

async fn catch_up_enqueue(shared: &Arc<SharedData>, item: &Intervention) {
    shared.restart.reconcile_done.store(false, Relaxed);
    let queued =
        ingress::enqueue(shared, &ProviderKind::Claude, ChannelId::new(CHANNEL), item).await;
    assert!(queued.is_some_and(|outcome| outcome.enqueued));
}

async fn record(pool: &sqlx::PgPool, message: u64, outcome: TerminalOutcome, aged_days: i64) {
    let (turn_id, channel_id) = (format!("discord:{CHANNEL}:{message}"), CHANNEL.to_string());
    let receipt = TurnReceipt {
        turn_id: &turn_id,
        channel_id: &channel_id,
        agent_id: None,
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &[],
        outcome,
        confirmed_at: chrono::Utc::now() - chrono::Duration::days(aged_days),
    };
    record_turn_receipt(pool, &receipt).await.unwrap();
}

async fn items(shared: &Arc<SharedData>) -> Vec<u64> {
    let state = shared
        .mailbox(ChannelId::new(CHANNEL))
        .v2_request(|slot| slot.as_ref().ok_or("no owner")?.json())
        .await
        .unwrap();
    let items = state["items"].as_array().unwrap();
    items
        .iter()
        .map(|item| item["message_id"].as_u64().unwrap())
        .collect()
}

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn grant_front(
    shared: &Arc<SharedData>,
) -> crate::services::discord::queue_io::input_owner::drive::Front {
    shared
        .mailbox(ChannelId::new(CHANNEL))
        .v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            owner.grant_front(&front)?;
            Ok(front)
        })
        .await
        .unwrap()
}

async fn start_front(shared: &Arc<SharedData>) -> (Result<(), String>, Vec<String>) {
    start_front_logging(shared, RETIRED_LOG).await
}

/// The idle start the owner's drive runs for the granted front, with its log lines naming `kind`.
async fn start_front_logging(
    shared: &Arc<SharedData>,
    kind: &str,
) -> (Result<(), String>, Vec<String>) {
    shared.restart.reconcile_done.store(true, Relaxed);
    let channel = ChannelId::new(CHANNEL);
    let front = grant_front(shared).await;
    let sink = Sink::default();
    let writer = sink.clone();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let result = {
        let _log = tracing::subscriber::set_default(subscriber);
        let start = super::super::start_idle(shared.clone(), channel, front);
        crate::test_support::wait::await_within(start, crate::test_support::wait::WAIT_CAP).await
    };
    let log = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    let retired = log
        .lines()
        .filter(|line| line.contains(kind))
        .map(str::to_string)
        .collect();
    (result.map_err(String::from), retired)
}

/// This node is not the channel's O home, as the standby was, so a start it may not run is held.
fn standby_site() -> crate::services::tui_o::cutover::test_override::ChannelsGuard {
    crate::services::tui_o::cutover::test_override::force_foreign(
        &[(CHANNEL, RuntimeHandoffKind::ClaudeTui)],
        "mac-book-release",
    )
}

fn assert_started_and_held(result: &Result<(), String>, retired: &[String]) {
    let error = result.as_ref().expect_err("a start that ran admission");
    assert!(error.contains("owner_front_not_admitted"), "{error}");
    assert!(retired.is_empty(), "{retired:?}");
}

/// The standby holds the arrival and keeps it in its queue file through the fence; the preferred
/// node then completes the same message; the standby's next lease retires the kept front.
#[tokio::test(flavor = "current_thread")]
async fn a_kept_front_another_node_completed_leaves_without_a_turn_pg() {
    let _env = env();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(CHANNEL);
    let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    let _site = standby_site();
    let (posts, _rest) = rest().await;
    let path = {
        let standby = node(&pool).await;
        catch_up_enqueue(&standby, &arrival(MESSAGE, ANNOUNCE_BOT, true, false)).await;
        crate::services::discord::input_queue_path_for_test(&standby, CHANNEL)
    };
    assert_eq!(
        queue_notices(&posts),
        0,
        "admission during a restart window posts no queue notice"
    );
    let kept: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let keys = |value: &Value| {
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    assert_eq!(
        keys(&kept),
        [
            "admission_binds",
            "admission_receipts",
            "admission_sequence",
            "head_injection",
            "items",
            "namespace",
            "retained_inputs",
            "terminal_identities",
            "version"
        ]
    );
    assert_eq!(
        keys(&kept["items"][0]),
        [
            "author_id",
            "author_is_bot",
            "channel_id",
            "channel_name",
            "created_at_wall_time_ms",
            "has_reply_boundary",
            "merge_consecutive",
            "message_id",
            "override_channel_id",
            "queued_generation",
            "reply_context",
            "source_message_ids",
            "source_message_queued_generations",
            "text"
        ]
    );
    assert_eq!(kept["version"], 2);
    assert!(
        kept["items"][0]["channel_id"].as_u64() == Some(42_101),
        "the first retained queue item must persist channel 42_101"
    );
    assert_eq!(kept["items"][0]["message_id"], MESSAGE);
    assert!(kept["items"][0].get("queue_notice_claimed").is_none());
    assert_eq!(kept["admission_binds"][0]["at"]["kind"], "queued");
    let receipt = kept["admission_receipts"][0].as_str().unwrap();
    assert!(receipt.starts_with(&format!("{KEPT_TICKET}:")), "{receipt}");

    record(&pool, MESSAGE, TerminalOutcome::Completed, 0).await;
    let standby = node(&pool).await;
    let (result, retired) = start_front(&standby).await;
    assert_eq!(result, Ok(()), "the retired front settles its drive");
    assert!(items(&standby).await.is_empty(), "no kept input remains");
    assert_eq!(retired.len(), 1, "{retired:?}");
    assert!(retired[0].contains(&MESSAGE.to_string()), "{retired:?}");
    let owed = standby
        .mailbox(channel)
        .v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.owed_drops().len()))
        .await
        .unwrap();
    assert_eq!(
        owed, 0,
        "a Discord input carries no origin to owe a receipt to"
    );
    assert_eq!(queue_notices(&posts), 0, "retiring posts no notice");
    set_owner_wake_for_tests(channel, previous);
    pool.close().await;
    db.drop().await;
}

/// A front carrying merged followers is one input; its primary's receipt does not prove them.
#[tokio::test(flavor = "current_thread")]
async fn a_front_with_merged_followers_starts_as_before_pg() {
    let _env = env();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(CHANNEL);
    let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    let _site = standby_site();
    let (_posts, _rest) = rest().await;
    let standby = node(&pool).await;
    for message in [MESSAGE, MESSAGE + 1] {
        catch_up_enqueue(&standby, &arrival(message, 343_742_347, false, true)).await;
    }
    let followers = standby
        .mailbox(channel)
        .v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.followers().len()))
        .await
        .unwrap();
    assert_eq!(followers, 1, "the second arrival merges behind the front");
    record(&pool, MESSAGE, TerminalOutcome::Completed, 0).await;

    let (result, retired) = start_front(&standby).await;
    assert_started_and_held(&result, &retired);
    assert_eq!(items(&standby).await, [MESSAGE, MESSAGE + 1]);
    set_owner_wake_for_tests(channel, previous);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_exhausted_forward_leaves_the_front_with_one_resend_reply_pg() {
    use crate::db::intake_outbox::{
        claim_pending_for_target, mark_failed_pre_accept, notify_exhausted_once,
        owner_fence_pg_tests::seed,
    };
    let _env = env();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = ChannelId::new(CHANNEL);
    let previous = set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
    let _site = standby_site();
    let (posts, _rest) = rest().await;
    let standby = node(&pool).await;
    for message in [MESSAGE, MESSAGE + 1] {
        catch_up_enqueue(&standby, &arrival(message, 343_742_347, false, false)).await;
    }
    let route = seed(&pool, &CHANNEL.to_string(), "pending", false).await;
    sqlx::query("UPDATE intake_outbox SET user_msg_id = $2 WHERE id = $1")
        .bind(route)
        .bind(MESSAGE.to_string())
        .execute(&pool)
        .await
        .unwrap();
    claim_pending_for_target(&pool, "fence-worker", "claude", "refusing-worker")
        .await
        .unwrap()
        .expect("claim");
    assert!(
        mark_failed_pre_accept(&pool, route, "refusing-worker", "runtime ownership")
            .await
            .unwrap()
    );
    let (result, retired) = start_front(&standby).await;
    assert_started_and_held(&result, &retired);
    assert_eq!(items(&standby).await, [MESSAGE, MESSAGE + 1]);

    assert_eq!(
        notify_exhausted_once(&pool, None).await.unwrap(),
        Some(route)
    );
    let running = Arc::new(crate::services::provider::CancelToken::new());
    let mailbox = standby.mailbox(channel);
    assert!(
        mailbox
            .try_start_turn(
                running,
                UserId::new(343_742_347),
                MessageId::new(MESSAGE + 9)
            )
            .await
    );
    let front = grant_front(&standby).await;
    let handed = (super::super::drive(&standby, channel).handoff)(front).await;
    assert_eq!(
        (handed.map_err(String::from), items(&standby).await),
        (Ok(()), vec![MESSAGE + 1]),
        "the next input reaches the front"
    );

    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    standby.settings.write().await.allowed_channel_ids = vec![CHANNEL];
    registry.register("claude".into(), standby.clone()).await;
    let rows: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(m) FROM message_outbox m")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let field = |name: &str| rows[0][name].as_str().unwrap();
    let (status, body) = crate::services::discord::outbound::recovery_notice::deliver(
        &*registry,
        (field("source"), Some(field("reason_code"))),
        (field("target"), field("bot")),
        (field("content"), Some(field("session_key"))),
    )
    .await
    .expect("the reply route takes this notice");
    assert_eq!(status, "200 OK", "{body}");
    let replies: Vec<Value> = posts
        .lock()
        .unwrap()
        .iter()
        .filter(|body| body["content"] == rows[0]["content"])
        .cloned()
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0]["message_reference"]["message_id"],
        MESSAGE.to_string()
    );
    set_owner_wake_for_tests(channel, previous);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn i9101_revoked_local_and_writer_claims_stay_unsent() {
    use super::{Cause, Failure, InputOrigin, OwnerTurn, Refusal};
    use crate::services::discord::router::intake_dispatch::fail_unstartable_front;
    use crate::services::tui_o::{cutover::test_override, writer::host};

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::i9101_revoked_local_and_writer_claims_stay_unsent"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let shared = crate::services::discord::make_shared_data_for_tests_with_storage(None);
    let mailbox = shared.mailbox(ChannelId::new(CHANNEL));
    let path = crate::services::discord::input_queue_path_for_test(&shared, CHANNEL);
    mailbox.v2_adopt(path, "input-owner".into()).await.unwrap();
    let item = serde_json::from_value(json!({"author_id":7,"message_id":MESSAGE,
        "channel_id":CHANNEL,"source_message_ids":[MESSAGE],"queued_generation":1,"text":"input"}))
    .unwrap();
    super::admit(&mailbox, &item, super::AdmissionTicket::new()).await;
    let grant = || {
        mailbox.v2_request(|slot| {
            let owner = slot.as_mut().ok_or("no owner")?;
            let front = owner.front().ok_or("no front")?;
            assert!(owner.grant_front(&front)?);
            Ok(front)
        })
    };
    let front = grant().await.unwrap();
    let claim = super::claim_turn(&mailbox, MESSAGE, &front)
        .await
        .unwrap()
        .unwrap();
    let (settled, answer) = tokio::sync::oneshot::channel();
    let local = OwnerTurn {
        mailbox: mailbox.clone(),
        runtime: None,
        claim,
        settled,
        origin: InputOrigin::Discord,
        late: Default::default(),
        recovery: Default::default(),
        refusal: Default::default(),
    };
    let _site = test_override::force_channels(&[(CHANNEL, RuntimeHandoffKind::ClaudeTui)]);
    let (posts, _rest) = rest_with_revocation(Some(mailbox.clone())).await;
    let writer = || async {
        fail_unstartable_front(
            Some(&shared),
            &mailbox,
            &ProviderKind::Claude,
            CHANNEL,
            &front,
        )
        .await
        .unwrap()
        .unwrap_err()
    };
    let (_, (spent, revoked)) = host::after_actor_abort_for_test(CHANNEL, async {}, async {
        let spent = writer().await;
        grant().await.unwrap();
        let revoked = writer().await;
        (spent, revoked)
    })
    .await;
    assert_eq!(posts.lock().unwrap().len(), 1);
    local.complete_locally().await;
    let failures = [answer.await.unwrap().unwrap_err(), spent, revoked];
    assert_eq!(
        failures.each_ref().map(Failure::proof),
        [Refusal::BeforeKey(Cause::FrontChanged); 3]
    );
    assert!(
        failures
            .iter()
            .all(|failure| failure.proof().surely_unsent())
    );
    assert_eq!(items(&shared).await, [MESSAGE]);
}

#[test]
fn setting_wait_keeps_input_through_transition_and_restart_pg() {
    use super::super::{install_root_recovery_launch, recover, start_idle};
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support as rows};
    use crate::services::discord::queue_io::input_owner::admission::{
        Admission, AdmissionTicket, admit,
    };
    use crate::services::discord::recovery_engine::herdr_attach::HerdrSourceAttach;
    use crate::services::turn_orchestrator::{PendingQueueItem, v2_queue};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    let _env = env();
    let hosts = || {
        crate::config::session_hosts::force_at_for_test(
            Some("test-node"),
            &[(CHANNEL, "test-node")],
            "/adk/herdr.sock",
            Some("herdr.default"),
        )
    };
    let _hosts = hosts();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || std::mem::forget(hosts()))
        .build()
        .unwrap()
        .block_on(async {
            let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
            let pool = db.connect_and_migrate().await;
            let channel = ChannelId::new(CHANNEL);
            let (posts, _rest) = rest().await;
            for (provider, restart) in [
                (ProviderKind::Claude, false),
                (ProviderKind::Codex, false),
                (ProviderKind::Antigravity, false),
                (ProviderKind::Claude, true),
            ] {
                let runtime = || {
                    let mut shared =
                        crate::services::discord::make_shared_data_for_tests_with_storage(Some(
                            pool.clone(),
                        ));
                    let data = Arc::get_mut(&mut shared).unwrap();
                    data.provider = provider.clone();
                    data.token_hash = format!("setting-{}-{restart}", provider.as_str());
                    data.router_ports.attach_restarted_herdr_source =
                        |_, _, _, _| Box::pin(async { HerdrSourceAttach::NoBaseline });
                    data.http
                        .cached_bot_token
                        .set("setting-wait".into())
                        .unwrap();
                    shared
                };
                let shared = runtime();
                let mut owner = rows::owner(&CHANNEL.to_string());
                owner.provider = provider.as_str().into();
                owner.logical_key = provider.build_tmux_session_name("setting-wait");
                owner.discord_token_hash.clone_from(&shared.token_hash);
                owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
                let mut row = rows::record(
                    &owner,
                    &uuid::Uuid::new_v4().simple().to_string(),
                    HostedState::Bound,
                );
                row.expected.as_mut().unwrap().binding_provider = provider.as_str().into();
                rows::insert_session(&pool, &row).await;
                let context = crate::services::discord::queue_dispatch::persistence_context(
                    &shared, &provider, channel,
                );
                let (path, namespace) = v2_queue(&context, channel).unwrap();
                let mailbox = shared.mailbox(channel);
                mailbox.v2_ensure(path, namespace).await.unwrap();
                let held = shared
                    .session_transition_locks
                    .acquire(channel)
                    .await
                    .unwrap();
                let item: PendingQueueItem = serde_json::from_value(json!({
                    "author_id":7,"message_id":MESSAGE,"channel_id":CHANNEL,
                    "source_message_ids":[MESSAGE],"queued_generation":977,"text":"during settings"
                }))
                .unwrap();
                assert!(matches!(
                    admit(&mailbox, &item, AdmissionTicket::new()).await,
                    Admission::Accepted(_)
                ));
                let front = grant_front(&shared).await;
                let start = start_idle(shared.clone(), channel, front);
                assert!(await_within(start, WAIT_CAP).await.is_err());
                assert_eq!(items(&shared).await, [MESSAGE], "{provider:?}");
                let (sent, delivered) = tokio::sync::oneshot::channel();
                let _launch = install_root_recovery_launch(
                    channel,
                    Box::new(move |owner, text| {
                        let input = (owner.front().1.message_id, text.to_owned());
                        tokio::spawn(async move {
                            owner.complete_locally().await;
                            sent.send(input).unwrap();
                        });
                        Ok(())
                    }),
                );
                let active = if restart {
                    shared.restart.legacy_sigterm();
                    let next = runtime();
                    drop(held);
                    assert!(recover(&next, channel).await);
                    next
                } else {
                    drop(held);
                    shared
                };
                assert_eq!(
                    await_within(delivered, WAIT_CAP).await.unwrap(),
                    (MESSAGE, item.text)
                );
                assert!(items(&active).await.is_empty());
                assert!(
                    !posts
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|post| post.to_string().contains("이 입력을 폐기했습니다"))
                );
            }
            pool.close().await;
            db.drop().await;
        });
}

struct AcpOwner {
    shared: Arc<SharedData>,
    mailbox: super::ChannelMailboxHandle,
    db: crate::db::test_postgres_db::TestPostgresDb,
    pool: sqlx::PgPool,
    posts: Posts,
    _rest: test_rest::Guard,
}

impl AcpOwner {
    async fn finish(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

async fn acp_owner(message: u64) -> AcpOwner {
    acp_owner_with(message, None).await
}

async fn acp_owner_with(message: u64, context: Option<Value>) -> AcpOwner {
    use crate::services::discord::queue_io::input_owner::admission::{
        Admission, AdmissionTicket, admit, admit_with_context,
    };
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (posts, _rest) = rest().await;
    let mut shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = ProviderKind::Antigravity;
    data.http.cached_bot_token.set("acp-owner".into()).unwrap();
    let channel = ChannelId::new(CHANNEL);
    let context = crate::services::discord::queue_dispatch::persistence_context(
        &shared,
        &shared.provider,
        channel,
    );
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&context, channel).unwrap();
    let mailbox = shared.mailbox(channel);
    mailbox.v2_ensure(path, namespace).await.unwrap();
    let item = serde_json::from_value(json!({
        "author_id":7,"message_id":message,"channel_id":CHANNEL,
        "source_message_ids":[message],"queued_generation":977,"text":"steer this"
    }))
    .unwrap();
    let ticket = AdmissionTicket::new();
    let admitted = match context {
        Some(context) => admit_with_context(&mailbox, &item, ticket, context).await,
        None => admit(&mailbox, &item, ticket).await,
    };
    assert!(matches!(admitted, Admission::Accepted(_)));
    AcpOwner {
        shared,
        mailbox,
        db,
        pool,
        posts,
        _rest,
    }
}

fn acp_test(test: impl std::future::Future<Output = ()>) {
    let hosts = || {
        crate::config::session_hosts::force_at_for_test(
            Some("test-node"),
            &[(CHANNEL, "test-node")],
            "/adk/herdr.sock",
            Some("herdr.default"),
        )
    };
    let _hosts = hosts();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || std::mem::forget(hosts()))
        .build()
        .unwrap()
        .block_on(test);
}

#[test]
fn unread_imessage_binding_leaves_the_front_for_the_next_recheck_pg() {
    use super::super::{install_root_recovery_launch, start_idle};
    use crate::services::discord::queue_io::input_owner::drive::grant_stalled_for_tests;
    use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    const INPUT: u64 = SYNTHETIC_KEY_BASE + 42_401;
    let _env = env();
    acp_test(async {
        let fixture = acp_owner(INPUT).await;
        let channel = ChannelId::new(CHANNEL);
        let rename = async |from: &str, to: &str| {
            let table = format!("ALTER TABLE {from} RENAME TO {to}");
            sqlx::raw_sql(sqlx::AssertSqlSafe(table))
                .execute(&fixture.pool)
                .await
                .unwrap();
        };
        rename("imsg_reply_obligations", "imsg_reply_unread").await;
        let front = grant_front(&fixture.shared).await;
        let start = start_idle(fixture.shared.clone(), channel, front);
        let refused = await_within(start, WAIT_CAP).await.unwrap_err();
        assert!(String::from(refused).contains("origin lookup failed"));
        rename("imsg_reply_unread", "imsg_reply_obligations").await;

        let front = grant_stalled_for_tests(fixture.mailbox.clone(), CHANNEL)
            .await
            .expect("the recheck gets the same input back");
        let (sent, delivered) = tokio::sync::oneshot::channel();
        let _launch = install_root_recovery_launch(
            channel,
            Box::new(move |owner, text| {
                let input = (owner.front().1.message_id, text.to_owned());
                tokio::spawn(async move {
                    owner.complete_locally().await;
                    sent.send(input).unwrap();
                });
                Ok(())
            }),
        );
        let start = start_idle(fixture.shared.clone(), channel, front);
        let _ = await_within(start, WAIT_CAP).await;
        let delivered = await_within(delivered, WAIT_CAP).await.unwrap();
        assert_eq!(delivered, (INPUT, "steer this".into()));
        assert!(items(&fixture.shared).await.is_empty());
        fixture.finish().await;
    });
}

const STEERED: u64 = 100_000_000_042_501;

async fn seat_that_cannot_confirm(
    fixture: &AcpOwner,
) -> (
    impl Drop + use<>,
    crate::services::tui_o::store::agy_delivery::TurnKey,
    uuid::Uuid,
) {
    use crate::services::agy_acp::relay::{
        Action, Direction, Header, Record, output, steering_tests,
    };
    use crate::services::tui_o::{ownership, store::agy_delivery::TurnKey};
    use std::num::NonZeroU64;
    let gateway = ownership::gate("antigravity").acquired();
    let root = crate::config::runtime_root().unwrap();
    let relay = root.join("steering-relay");
    let execution = uuid::Uuid::new_v4();
    let mut header = Header::new(CHANNEL, execution, "fixture".into());
    header.owner_node = Some("test-node".into());
    let key = TurnKey {
        destination: NonZeroU64::new(CHANNEL).unwrap(),
        id: NonZeroU64::new(MESSAGE).unwrap(),
        nonce: uuid::Uuid::new_v4(),
    };
    steering_tests::fixture_log_observed(&relay, &header, |append| {
        let body = output::prompt_intent(key);
        let cause = append(Record::Intent { epoch: 1, body }, None).start;
        let prompt = json!({"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{
            "sessionId":execution,"prompt":[{"type":"text","text":"original"}]}});
        let action = Action {
            key: output::prompt_action(key),
            cause,
            members: Vec::new(),
            direction: Direction::Request,
            rpc_id: Some(1.into()),
            raw: format!("{prompt}\n").into_bytes(),
        };
        let accepted_start = append(Record::Accepted { epoch: 1, action }, None).start;
        let written = Record::WriteResult {
            accepted_start,
            complete: true,
        };
        append(written, None);
    });
    let seat = steering_tests::fixture_seat(&relay, &header, key, (1, gateway));
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind, channel_id,
             discord_token_hash, instance_id, active_turn_nonce, hosted_execution)
         VALUES ('steer', 'antigravity', 'turn_active', 'discord_channel', $1, $2,
             'test-node', $3, jsonb_build_object('execution_nonce', $4::text))",
    )
    .bind(CHANNEL.to_string())
    .bind(&fixture.shared.token_hash)
    .bind(key.nonce.to_string())
    .bind(execution.simple().to_string())
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION refuse_retract() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'steering row unavailable'; END $$;
         CREATE TRIGGER refuse_retract BEFORE DELETE ON agy_acp_steering
             FOR EACH ROW EXECUTE FUNCTION refuse_retract();",
    )
    .execute(&fixture.pool)
    .await
    .unwrap();
    (seat, key, execution)
}

async fn unknown_steering_never_reads_as_answered(crashed_before_settling: bool) {
    use crate::db::turns::discord_turn_id;
    use crate::services::agents::input_result::{InputResult, OriginChannel, lookup};
    use crate::services::agy_acp::recorded_steering::{SteeringOffer, active};
    use crate::services::agy_acp::{relay::steering_tests, steering};
    use crate::services::discord::queue_io::input_owner::notice;
    use crate::services::queue::settle_v2_drops;
    const ORIGIN: &str = "steer-unconfirmed";
    let kept = json!({"origin":"headless","source":"http","request_owner":7,
        "request_owner_name":"caller","metadata":{"human_input":{"origin_id":ORIGIN}}});
    let fixture = acp_owner_with(STEERED, Some(kept.clone())).await;
    let _enabled = steering_tests::enable();
    let (_seat, key, execution) = seat_that_cannot_confirm(&fixture).await;
    let channel = ChannelId::new(CHANNEL);
    let result = async || {
        let channels = [OriginChannel {
            provider: "antigravity".into(),
            channel_id: CHANNEL,
        }];
        lookup(&fixture.pool, "", ORIGIN, &channels).await.unwrap()
    };
    if crashed_before_settling {
        let seat = active(CHANNEL).unwrap();
        let origins = [ORIGIN.to_string()];
        let token = &fixture.shared.token_hash;
        let offer = seat.offer(&fixture.pool, token, STEERED, "steer this".into(), &origins);
        assert_eq!(offer.await, SteeringOffer::Unconfirmed);
    }
    for _ in 0..2 {
        if !items(&fixture.shared).await.is_empty() {
            let front = grant_front(&fixture.shared).await;
            let settle = super::super::acp_input::settle_running;
            let _ = settle(
                &fixture.shared,
                &fixture.mailbox,
                channel,
                &front,
                Some(&kept),
            )
            .await;
        }
    }
    assert!(items(&fixture.shared).await.is_empty());
    let drain = notice::drain_synchronously_for_tests;
    drain(&fixture.pool, &fixture.mailbox, "antigravity", CHANNEL)
        .await
        .unwrap();
    let told: Vec<String> =
        sqlx::query_scalar("SELECT content FROM message_outbox WHERE target = $1")
            .bind(format!("channel:{CHANNEL}"))
            .fetch_all(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("전달 여부를 확인하지 못해"), "{told:?}");
    let running = result().await;
    assert!(
        matches!(running, Some(InputResult::Retained(_))),
        "{running:?}"
    );

    settle_v2_drops(
        Some(&fixture.pool),
        &fixture.mailbox,
        "antigravity",
        channel,
    )
    .await;
    sqlx::raw_sql("DROP TRIGGER refuse_retract ON agy_acp_steering")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let host = discord_turn_id(CHANNEL, MESSAGE);
    let mut tx = fixture.pool.begin().await.unwrap();
    let receipt = TurnReceipt {
        turn_id: &host,
        channel_id: &CHANNEL.to_string(),
        agent_id: None,
        provider: "antigravity",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &[],
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    steering::delivered(&mut tx, key, execution, &receipt, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let ended = result().await;
    assert!(matches!(ended, Some(InputResult::Retained(_))), "{ended:?}");
    let cleared = fixture
        .mailbox
        .v2_request(|slot| slot.as_mut().ok_or("V2 not adopted")?.clear_waiting())
        .await
        .unwrap();
    assert_eq!(cleared.uncertain, 1);
    fixture.finish().await;
}

#[test]
fn steering_with_unknown_delivery_is_kept_and_told_pg() {
    let _env = env();
    acp_test(unknown_steering_never_reads_as_answered(false));
}

#[test]
fn steering_left_unconfirmed_by_a_crash_is_kept_and_told_pg() {
    let _env = env();
    acp_test(unknown_steering_never_reads_as_answered(true));
}

#[test]
fn unproven_or_reply_owing_imessage_waits_for_the_running_turn_pg() {
    use crate::db::imsg_reply::{AdmissionIdentity, bind_queued, reserve_admission_for_source};
    use crate::services::agy_acp::relay::steering_tests;
    use crate::services::imsg_reply::agy_input::{
        SELECTED_WRITER, WriterGate, WriterSelection, request_hash,
    };
    use crate::services::imsg_reply::{AdmissionInput, ReplyObligation};
    use crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE;
    const INPUT: u64 = SYNTHETIC_KEY_BASE + 42_502;
    const GUID: &str = "waiting-imessage";
    let _env = env();
    acp_test(async {
        let fixture = acp_owner(INPUT).await;
        let _enabled = steering_tests::enable();
        let _seat = seat_that_cannot_confirm(&fixture).await;
        let plain = json!({"human_input":{"origin_id":GUID}});
        let owing = ReplyObligation::new(fixture.pool.clone(), GUID)
            .mark_started(Some(plain.clone()))
            .unwrap();
        let ready = || {
            WriterGate::ready(WriterSelection {
                root: crate::config::runtime_root().unwrap(),
                destination: CHANNEL,
                logical_channel: CHANNEL,
                generation: std::num::NonZeroU64::MIN,
            })
        };
        let waits = async |case: &str, writer: WriterGate, metadata: &Value| {
            let kept = json!({"origin":"headless","source":"imessage","request_owner":7,
                "request_owner_name":"imessage:7","metadata":metadata});
            let front = grant_front(&fixture.shared).await;
            let settle = super::super::acp_input::settle_running;
            let channel = ChannelId::new(CHANNEL);
            let settled = settle(
                &fixture.shared,
                &fixture.mailbox,
                channel,
                &front,
                Some(&kept),
            );
            let settled = SELECTED_WRITER.scope(writer, settled).await;
            assert!(settled.is_err(), "{case}");
            assert_eq!(items(&fixture.shared).await, [INPUT], "{case}");
        };
        waits("no binding", ready(), &plain).await;
        let input = AdmissionInput {
            origin_id: GUID,
            agent_id: "fixture",
            provider: "antigravity",
            channel_id: CHANNEL,
            author_id: 7,
            source: "imessage",
            text: "steer this",
        };
        let hash = request_hash(&input, CHANNEL);
        let identity = AdmissionIdentity {
            origin_id: GUID,
            agent_id: "fixture",
            channel_id: &CHANNEL.to_string(),
            person_id: 7,
            request_hash: &hash,
        };
        let reserved = reserve_admission_for_source(&fixture.pool, &identity, "external").await;
        assert!(reserved.unwrap());
        let bound = bind_queued(&fixture.pool, GUID, &INPUT.to_string()).await;
        assert!(bound.unwrap());
        waits("writer not ready", WriterGate::unready(CHANNEL), &plain).await;
        waits("reply owed", ready(), &owing).await;
        fixture.finish().await;
    });
}

#[test]
fn steering_recorded_before_a_restart_is_observed_and_clears_its_marker_pg() {
    use crate::services::discord::inject_disposition;
    use crate::services::discord::turn_view_reconciler::{
        TurnViewIdentity, TurnViewOwner, TurnViewTarget,
    };
    let _env = env();
    acp_test(async {
        let fixture = acp_owner(STEERED).await;
        let (channel, message) = (ChannelId::new(CHANNEL), MessageId::new(STEERED));
        let view = &fixture.shared.turn_view_reconciler;
        view.record_test_reactions(Arc::new(serenity::Http::new("")));
        view.note_queue_marker_added(
            &fixture.shared,
            TurnViewTarget::intake_user_message(channel, message),
            TurnViewOwner::for_message(channel, message, 977),
            TurnViewIdentity::IntakeShared,
            '📬',
            "owner_queued",
        )
        .await;
        sqlx::query(
            "INSERT INTO agy_acp_steering (channel_id, message_id, turn_id, turn_nonce,
                 execution_nonce, relay_log, original)
             VALUES ($1, $2, '42201', $3, $3, $3, 'steer this')",
        )
        .bind(CHANNEL.to_string())
        .bind(STEERED.to_string())
        .bind(uuid::Uuid::new_v4())
        .execute(&fixture.pool)
        .await
        .unwrap();
        let front = grant_front(&fixture.shared).await;
        let settle = super::super::acp_input::settle_running;
        let settled = settle(&fixture.shared, &fixture.mailbox, channel, &front, None).await;
        assert!(matches!(settled, Ok(Some(()))));
        assert!(items(&fixture.shared).await.is_empty());
        let now = (
            chrono::Utc::now().timestamp_millis(),
            std::time::Instant::now(),
        );
        assert!(inject_disposition::taken(
            &ProviderKind::Antigravity,
            message,
            now.0,
            now.1
        ));
        assert!(
            view.ops().iter().any(|op| op.emoji == '📬' && !op.add),
            "{:?}",
            view.ops()
        );
        assert!(fixture.posts.lock().unwrap().is_empty());
        fixture.finish().await;
    });
}
