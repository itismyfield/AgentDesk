use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::chat::queue::cancel_backstop_test_support::set_owner_wake_for_tests;
use crate::services::chat::queue::input_owner::ingress;
use crate::services::chat::state::test_rest;
use crate::services::chat::{Intervention, SharedData};
use poise::serenity_prelude as serenity;
use serde_json::{Value, json};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

const CHANNEL: u64 = 42_101;
const MESSAGE: u64 = 42_201;
const KEPT_TICKET: &str = "tk:discord-718066637a98568e2b19a5851d2c4ed4";
const ANNOUNCE_BOT: u64 = 42_301;
const RETIRED_LOG: &str = "owner front retired";

struct Env {
    _config: crate::config::TestEnvVarGuard,
    _root: crate::config::TestRuntimeRootGuard,
}

fn env() -> Env {
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let config = crate::runtime_layout::config_file_path(root.path());
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "server: {}\ndata: {dir: data}\n").unwrap();
    let config = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &config,
    );
    let generation = crate::services::chat::runtime_store::generation_path().unwrap();
    std::fs::create_dir_all(generation.parent().unwrap()).unwrap();
    std::fs::write(generation, "977").unwrap();
    Env {
        _config: config,
        _root: root,
    }
}

type Posts = Arc<Mutex<Vec<Value>>>;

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
        .filter(|body| {
            body["embeds"][0]["description"]
                == "글을 보관했어요. 준비되면 자동으로 전달해요. 따로 하실 일은 없어요."
        })
        .count()
}

async fn node(pool: &sqlx::PgPool) -> Arc<SharedData> {
    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pool.clone()),
    );
    shared
        .http
        .cached_bot_token
        .set("settled-front".into())
        .unwrap();
    let channel = ChannelId::new(CHANNEL);
    let context = crate::services::chat::queue_dispatch::persistence_context(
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
    use crate::services::turn_orchestrator::test_support::queue_input;
    Intervention {
        author_is_bot: bot,
        merge_consecutive: merge,
        ..queue_input(
            message,
            author,
            977,
            format!("failover probe {message}"),
            std::time::Instant::now,
        )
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
) -> crate::services::chat::queue::input_owner::drive::Front {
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
        let start = super::super::start_granted_front(shared.clone(), channel, front);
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
        crate::services::chat::input_queue_path_for_test(&standby, CHANNEL)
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

    recovery_reply(&pool, &standby, &posts).await;
    set_owner_wake_for_tests(channel, previous);
    pool.close().await;
    db.drop().await;
}

async fn recovery_reply(pool: &sqlx::PgPool, standby: &Arc<SharedData>, posts: &Posts) -> Value {
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    standby.settings.write().await.allowed_channel_ids = vec![CHANNEL];
    registry.register("claude".into(), standby.clone()).await;
    let rows: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(m) FROM message_outbox m")
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let field = |name: &str| rows[0][name].as_str().unwrap();
    let (status, body) = crate::services::chat::outbound::recovery_notice::deliver(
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
        .filter(|body| body["embeds"][0]["description"] == rows[0]["content"])
        .cloned()
        .collect();
    assert_eq!(replies.len(), 1);
    assert_eq!(
        replies[0]["message_reference"]["message_id"],
        MESSAGE.to_string()
    );
    replies.into_iter().next().unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn uncertain_owner_change_offers_one_resend_without_replaying_pg() {
    let human = interrupted_handoff_reply(true, Handoff::Started).await;
    assert_eq!(
        human["components"][0]["components"][0]["custom_id"],
        format!("a2c:resend:{MESSAGE}")
    );
    let bot = interrupted_handoff_reply(false, Handoff::Started).await;
    assert!(bot["components"].as_array().is_none_or(Vec::is_empty));
}

#[tokio::test(flavor = "current_thread")]
async fn owner_change_returns_unstarted_first_and_skips_busy_input_pg() {
    for phase in [Handoff::Claimed, Handoff::Queued, Handoff::Busy] {
        interrupted_handoff_reply(false, phase).await;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Handoff {
    Claimed,
    Queued,
    Busy,
    Started,
}

async fn interrupted_handoff_reply(verified_human: bool, phase: Handoff) -> Value {
    use crate::db::intake_outbox as outbox;
    use crate::domain::intake_identity::InputWriter;
    use crate::services::chat::input::dispatch::replay_admission::discord_input;
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, cleanup, custody,
        input_start::{admit_busy, admit_source},
        output::tests::payload,
    };
    let _env = env();
    let instance = |name: &str| {
        crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            name.as_ref(),
        )
    };
    let _previous = instance("previous");
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (posts, _rest) = rest().await;
    let standby = node(&pool).await;
    sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','fixture','claude')")
        .execute(&pool)
        .await
        .unwrap();
    let channel = CHANNEL.to_string();
    let id = OwnerIdentity::new("claude", &channel);
    let mut original = payload(&channel, &MESSAGE.to_string(), "previous");
    original.verified_human = Some(verified_human);
    let first = custody::stage(
        &pool,
        custody::StageRequest {
            payload: &original,
            home_revision: 0,
            wait_generation: None,
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    assert!(
        custody::promote(
            &pool,
            first,
            "previous",
            None,
            custody::SwitchReadiness::Wait
        )
        .await
        .unwrap()
    );
    let row = outbox::claim_pending_for_target(&pool, "previous", "claude", "first")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, first);
    let input = || discord_input("claude", CHANNEL, MESSAGE, [MESSAGE], &original.user_text);
    let writer: fn(&str, &str, &str) -> InputWriter = |_, _, _| InputWriter::Unmanaged;
    let busy = || std::iter::once((input(), json!(["queue", 1, 2])));
    if phase != Handoff::Claimed {
        assert!(outbox::mark_accepted(&pool, first, "first").await.unwrap());
        assert!(outbox::mark_spawned(&pool, first, "first").await.unwrap());
        let queued = phase != Handoff::Started;
        assert!(
            admit_source(&pool, &input(), Some((first, queued)), None, writer)
                .await
                .unwrap()
                .unwrap()
                .local
        );
        if queued {
            assert!(outbox::mark_done(&pool, first, "first").await.unwrap());
        }
        if phase == Handoff::Busy {
            admit_busy(&pool, busy(), writer).await.unwrap();
        }
    }
    let generation = row.owner_generation.unwrap();
    let next = payload(&channel, &(MESSAGE + 1).to_string(), "other");
    let second = custody::stage(
        &pool,
        custody::StageRequest {
            payload: &next,
            home_revision: 0,
            wait_generation: Some(generation),
            grace_seconds: 0,
        },
    )
    .await
    .unwrap();
    assert!(
        cleanup::request(&pool, &id, ("previous", generation), second, "other", 12)
            .await
            .unwrap()
    );
    let work = cleanup::due(&pool, "claude", "previous")
        .await
        .unwrap()
        .pop()
        .unwrap();
    let work = cleanup::claim(&pool, &work).await.unwrap().unwrap();
    assert!(
        cleanup::respond(&pool, &work, cleanup::Response::NeedsOperator)
            .await
            .unwrap()
    );
    let returned = matches!(phase, Handoff::Claimed | Handoff::Queued);
    assert_eq!(cleanup::advance(&pool, work.id).await.unwrap(), !returned);
    if returned {
        assert!(
            custody::promote(
                &pool,
                first,
                "other",
                Some(("other", generation + 1)),
                custody::SwitchReadiness::Wait
            )
            .await
            .unwrap()
        );
    }
    let claimed = outbox::claim_pending_for_target(&pool, "other", "claude", "second")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.id, if returned { first } else { second });
    let state: String = sqlx::query_scalar(
        "SELECT r.replay_disposition FROM intake_outbox d JOIN intake_outbox r ON r.id=d.routing_receipt_id WHERE d.id=$1",
    ).bind(first).fetch_one(&pool).await.unwrap();
    if phase != Handoff::Started {
        let notices: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(notices, 0);
        if returned {
            assert_eq!(state, "registered_not_started");
            assert!(outbox::mark_accepted(&pool, first, "second").await.unwrap());
            assert!(outbox::mark_spawned(&pool, first, "second").await.unwrap());
            assert!(admit_busy(&pool, busy(), writer).await.is_err());
            let _next = instance("other");
            let start = || async {
                admit_source(&pool, &input(), Some((first, false)), None, writer)
                    .await
                    .unwrap()
                    .unwrap()
                    .local
            };
            assert!(start().await);
            assert!(!start().await);
        } else {
            assert_eq!(state, "started_unclassified");
        }
        pool.close().await;
        db.drop().await;
        return Value::Null;
    }
    assert_eq!(state, "withheld");
    let reply = recovery_reply(&pool, &standby, &posts).await;
    assert_eq!(reply["embeds"][0]["title"], "다시 보내기");
    pool.close().await;
    db.drop().await;
    reply
}

#[tokio::test]
async fn i9101_revoked_local_and_writer_claims_stay_unsent() {
    use super::{Cause, Failure, OwnerTurn, Refusal};
    use crate::services::chat::input::dispatch::fail_unstartable_front;
    use crate::services::tui_o::{cutover::test_override, writer::host};

    if !test_override::isolated_binding_case(concat!(
        module_path!(),
        "::i9101_revoked_local_and_writer_claims_stay_unsent"
    )) {
        return;
    }
    let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
    let mailbox = shared.mailbox(ChannelId::new(CHANNEL));
    let path = crate::services::chat::input_queue_path_for_test(&shared, CHANNEL);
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
    let local = OwnerTurn::local_for_test(mailbox.clone(), claim, settled);
    let _site =
        test_override::force_channels(&[(CHANNEL, RuntimeHandoffKind::ClaudeTui)]).with_screen();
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
    use super::super::{install_root_recovery_launch, recover, start_granted_front};
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support as rows};
    use crate::services::chat::queue::input_owner::admission::{Admission, AdmissionTicket, admit};
    use crate::services::chat::recovery::hosted_attach::HostedSourceAttach;
    use crate::services::turn_orchestrator::{PendingQueueItem, v2_queue};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    let _env = env();
    let hosts = || {
        crate::config::session_hosts::force_at_for_test(
            Some("test-node"),
            &[(CHANNEL, "test-node")],
            "/adk/hosted.sock",
            Some("hosted.default"),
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
                    let mut shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
                        Some(pool.clone()),
                    );
                    let data = Arc::get_mut(&mut shared).unwrap();
                    data.provider = provider.clone();
                    data.token_hash = format!("setting-{}-{restart}", provider.as_str());
                    data.attach_restarted_hosted_source =
                        Some(|_, _, _, _| Box::pin(async { HostedSourceAttach::NoBaseline }));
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
                row.location.as_mut().unwrap().named_session =
                    crate::domain::provider::naming::build_hosted_session_name(CHANNEL);
                row.expected.as_mut().unwrap().binding_provider = provider.as_str().into();
                row.location.as_mut().unwrap().named_session =
                    crate::domain::provider::naming::build_hosted_session_name(CHANNEL);
                rows::insert_session(&pool, &row).await;
                let context = crate::services::chat::queue_dispatch::persistence_context(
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
                let start = start_granted_front(shared.clone(), channel, front);
                assert!(await_within(start, WAIT_CAP).await.is_err());
                assert_eq!(items(&shared).await, [MESSAGE], "{provider:?}");
                let (sent, delivered) = tokio::sync::oneshot::channel();
                let _launch = install_root_recovery_launch(
                    channel,
                    Box::new(move |owner, text| {
                        let input = (owner.claim().front().1.message_id, text.to_owned());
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
                assert!(!posts.lock().unwrap().iter().any(|post| {
                    post.to_string()
                        .contains("이전 대화를 이어 가지 못했어요. 글을 처리하지 못했어요")
                }));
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
    _rest: test_rest::Guard,
}

impl AcpOwner {
    async fn finish(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

async fn admit_acp(mailbox: &super::ChannelMailboxHandle, message: u64) {
    use crate::services::chat::queue::input_owner::admission::{Admission, AdmissionTicket, admit};
    use crate::services::turn_orchestrator::test_support::queue_item;
    let item = queue_item(CHANNEL, message, 7, 977, format!("input {message}"));
    let admitted = admit(mailbox, &item, AdmissionTicket::new()).await;
    assert!(matches!(admitted, Admission::Accepted(_)));
}

async fn acp_owner(message: u64) -> AcpOwner {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (_, _rest) = rest().await;
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        ));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = ProviderKind::Antigravity;
    data.http.cached_bot_token.set("acp-owner".into()).unwrap();
    let channel = ChannelId::new(CHANNEL);
    let context = crate::services::chat::queue_dispatch::persistence_context(
        &shared,
        &shared.provider,
        channel,
    );
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&context, channel).unwrap();
    let mailbox = shared.mailbox(channel);
    mailbox.v2_ensure(path, namespace).await.unwrap();
    admit_acp(&mailbox, message).await;
    AcpOwner {
        shared,
        mailbox,
        db,
        pool,
        _rest,
    }
}

fn acp_test(test: impl std::future::Future<Output = ()>) {
    let hosts = || {
        crate::config::session_hosts::force_at_for_test(
            Some("test-node"),
            &[(CHANNEL, "test-node")],
            "/adk/hosted.sock",
            Some("hosted.default"),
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

async fn answer_front(
    shared: &Arc<SharedData>,
    front: crate::services::chat::queue::input_owner::drive::Front,
) -> (u64, String) {
    use super::super::{install_root_recovery_launch, start_granted_front};
    use crate::test_support::wait::{WAIT_CAP, await_within};
    let channel = ChannelId::new(CHANNEL);
    let (sent, answered) = tokio::sync::oneshot::channel();
    let _launch = install_root_recovery_launch(
        channel,
        Box::new(move |owner, text| {
            let input = (owner.claim().front().1.message_id, text.to_owned());
            tokio::spawn(async move {
                owner.complete_locally().await;
                sent.send(input).unwrap();
            });
            Ok(())
        }),
    );
    let _ = await_within(
        start_granted_front(shared.clone(), channel, front),
        WAIT_CAP,
    )
    .await;
    await_within(answered, WAIT_CAP).await.unwrap()
}

#[test]
fn unread_imessage_binding_leaves_the_front_for_the_next_recheck_pg() {
    use super::super::start_granted_front;
    use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests;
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
        let start = start_granted_front(fixture.shared.clone(), channel, front);
        let refused = await_within(start, WAIT_CAP).await.unwrap_err();
        assert!(String::from(refused).contains("origin lookup failed"));
        rename("imsg_reply_unread", "imsg_reply_obligations").await;

        let front = grant_stalled_for_tests(fixture.mailbox.clone(), CHANNEL)
            .await
            .expect("the recheck gets the same input back");
        let answered = answer_front(&fixture.shared, front).await;
        assert_eq!(answered, (INPUT, format!("input {INPUT}")));
        assert!(items(&fixture.shared).await.is_empty());
        fixture.finish().await;
    });
}

#[test]
fn inputs_that_did_not_join_an_acp_turn_are_answered_once_in_order_after_it_pg() {
    use crate::services::chat::queue::input_owner::drive::grant_stalled_for_tests;
    use crate::services::chat::{mailbox_finish, mailbox_try_start_turn};
    const INPUTS: [u64; 3] = [
        100_000_000_042_501,
        100_000_000_042_502,
        100_000_000_042_503,
    ];
    let _env = env();
    acp_test(async {
        let fixture = acp_owner(INPUTS[0]).await;
        let (shared, mailbox) = (&fixture.shared, &fixture.mailbox);
        let channel = ChannelId::new(CHANNEL);
        let cancel = Arc::new(crate::services::provider::CancelToken::new());
        let running = MessageId::new(100_000_000_042_500);
        assert!(mailbox_try_start_turn(shared, channel, cancel, UserId::new(7), running).await);
        for later in &INPUTS[1..] {
            admit_acp(mailbox, *later).await;
        }
        let granted = grant_stalled_for_tests(mailbox.clone(), CHANNEL).await;
        assert!(granted.is_none());
        assert_eq!(items(shared).await, INPUTS);

        let ended = mailbox_finish::mailbox_finish_turn(shared, &shared.provider, channel).await;
        assert!(ended.removed_token.is_some());
        let mut answered = Vec::new();
        while let Some(front) = grant_stalled_for_tests(mailbox.clone(), CHANNEL).await {
            answered.push(answer_front(shared, front).await);
        }
        assert_eq!(
            answered,
            INPUTS.map(|input| (input, format!("input {input}")))
        );
        assert!(items(shared).await.is_empty());
        fixture.finish().await;
    });
}
