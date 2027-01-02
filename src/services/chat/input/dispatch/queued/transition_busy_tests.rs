use super::*;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::ids::{ChannelId, MessageId, UserId};
use crate::services::chat::input::dispatch::upload_take::pause_upload_take;
use crate::services::chat::input::start::provider_dispatch::OwnerTurn;
use crate::services::chat::input::{IntakeDeps, IntakeExecution};
use crate::services::chat::queue::input_owner::ingress;
use crate::services::chat::status::HostedReadyChannel;
use crate::services::chat::{self, DiscordSession, SharedData};
use crate::services::tui_o::writer::host::test_io::{DeliveryWriterGuard, ready_delivery_writer};
use crate::services::turn_orchestrator::{
    InterventionMode, SourceMessageQueuedGeneration, SourceMessageTextSegment,
};
use poise::serenity_prelude as serenity;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn local_admission_config_after_shared_test_env_lock(
    root: &std::path::Path,
) -> crate::config::TestEnvVarGuard {
    crate::config::test_env_lock::assert_shared_test_env_lock_held();
    let config = crate::runtime_layout::config_file_path(root);
    std::fs::create_dir_all(config.parent().expect("config dir")).expect("create config dir");
    std::fs::write(&config, "server: {}\ndata: {dir: data}\n").expect("write config");
    crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &config)
}

fn item(id: u64) -> Intervention {
    Intervention {
        author_id: UserId::new(1),
        author_is_bot: false,
        message_id: MessageId::new(id),
        queued_generation: 7,
        source_message_ids: vec![MessageId::new(id)],
        source_message_queued_generations: vec![SourceMessageQueuedGeneration {
            message_id: MessageId::new(id),
            queued_generation: 7,
            enqueued_at_epoch_us: Some(123456),
            preserve_on_cancel: true,
            verified_human: false,
            route: None,
            origin: None,
            origin_id: None,
        }],
        source_text_segments: vec![SourceMessageTextSegment {
            message_id: MessageId::new(id),
            text: format!("body {id}"),
        }],
        text: format!("body {id}"),
        mode: InterventionMode::Soft,
        created_at: Instant::now(),
        reply_context: None,
        has_reply_boundary: false,
        merge_consecutive: false,
        pending_uploads: Vec::new(),
    }
}
fn session(path: &std::path::Path) -> DiscordSession {
    DiscordSession {
        session_id: Some("r1-session".into()),
        memento_context_loaded: false,
        selector_generation: 0,
        memento_reflected: false,
        current_path: Some(path.display().to_string()),
        history: Vec::new(),
        pending_uploads: vec!["U".into()],
        cleared: false,
        channel_id: None,
        channel_name: Some("r1-test-cdx".into()),
        category_name: None,
        last_active: tokio::time::Instant::now(),
        worktree: None,
        born_generation: 0,
    }
}
struct Fixture {
    shared: Arc<SharedData>,
    channel: ChannelId,
    provider: ProviderKind,
    http: Arc<serenity::Http>,
    task: tokio::task::JoinHandle<()>,
    writer: tokio::sync::OnceCell<DeliveryWriterGuard>,
    _db: TestPostgresDb,
    _hosted: HostedReadyChannel,
    _env: crate::config::TestEnvVarGuard,
    _routing: crate::config::TestEnvVarGuard,
    _config: crate::config::TestEnvVarGuard,
    root: tempfile::TempDir,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Fixture {
    async fn new(channel: u64) -> Self {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        Self::with_db(channel, db, pool, None).await
    }
    async fn with_db(
        channel: u64,
        db: TestPostgresDb,
        pool: sqlx::PgPool,
        parent: Option<u64>,
    ) -> Self {
        let f = Self::cold(channel, db, pool, parent).await;
        f.shared
            .core
            .lock()
            .await
            .sessions
            .insert(f.channel, session(f.root.path()));
        f
    }
    async fn without_session(channel: u64, db: TestPostgresDb, pool: sqlx::PgPool) -> Self {
        Self::cold(channel, db, pool, None).await
    }
    async fn cold(
        channel: u64,
        db: TestPostgresDb,
        pool: sqlx::PgPool,
        parent: Option<u64>,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            root.path(),
        );
        let routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            "disabled".as_ref(),
        );
        let config = local_admission_config_after_shared_test_env_lock(root.path());
        let local =
            crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
        let hosted = HostedReadyChannel::codex_on(channel, &local);
        let channel = ChannelId::new(channel);
        let app = axum::Router::new().route("/gateway", axum::routing::get(
            |ws: axum::extract::ws::WebSocketUpgrade| async {
                ws.on_upgrade(|mut socket| async move { while socket.recv().await.is_some() {} })
            }
        )).fallback(move |uri: axum::http::Uri| async move {
            let id = uri.path().rsplit('/').next().and_then(|id| id.parse::<u64>().ok()).unwrap_or(channel.get());
            let parent = parent.filter(|_| id == channel.get());
            axum::Json(serde_json::json!({"id": id.to_string(), "type": if parent.is_some() {11} else {0}, "name": "r1-test-cdx",
                    "guild_id": "8000000", "position": 0, "permission_overwrites": [], "nsfw": false,
                    "parent_id": parent.map(|id| id.to_string()),
                "thread_metadata":{"archived":false,"locked":false,"auto_archive_duration":1440,"archive_timestamp":"2026-10-12T00:00:00Z"}}))
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let proxy = format!("http://127.0.0.1:{port}");
        let http = Arc::new(
            serenity::HttpBuilder::new("r1-test-token")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let mut shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pool,
            ));
        Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
        Arc::get_mut(&mut shared).unwrap().owner_wake = |_, _| {};
        shared.settings.write().await.provider = ProviderKind::Codex;
        Self {
            shared,
            channel,
            provider: ProviderKind::Codex,
            http,
            task,
            writer: tokio::sync::OnceCell::new(),
            _db: db,
            _hosted: hosted,
            _env: env,
            _routing: routing,
            _config: config,
            root,
        }
    }
    fn deps(&self) -> IntakeDeps<'_> {
        IntakeDeps {
            io: crate::services::chat::outbound::channel::turn_io(&self.http),
            cache: None,
            ctx_for_chained_dispatch: None,
            shared: &self.shared,
            token: "r1-test-token",
        }
    }
    async fn enqueue(&self, intervention: Intervention) {
        let mailbox = self.shared.mailbox(self.channel);
        let persistence =
            chat::queue_persistence_context(&self.shared, &self.provider, self.channel);
        mailbox
            .v2_ensure_channel(&persistence, self.channel)
            .await
            .unwrap();
        let input = ingress::original(&self.provider, self.channel, None, &intervention).unwrap();
        assert!(matches!(
            input.admit(&mailbox).await,
            chat::queue::input_owner::admission::Admission::Accepted(_)
        ));
    }
    async fn items(&self) -> Vec<Intervention> {
        let now = (std::time::SystemTime::now(), Instant::now());
        self.shared
            .mailbox(self.channel)
            .v2_request(move |slot| {
                Ok(slot
                    .as_ref()
                    .unwrap()
                    .snapshot
                    .items
                    .iter()
                    .cloned()
                    .map(|item| {
                        crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                            item, now.0, now.1,
                        )
                    })
                    .collect())
            })
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn t1_a_busy_restores_original_uploads_and_new_lease_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut f = Fixture::new(8_001_000).await;
    let registry = Arc::new(crate::services::chat::outbound::registry::new_registry());
    crate::services::chat::outbound::bot_http::clients(&registry)
        .set_utility_bot_user_id_for_tests(crate::domain::bot_role::UtilityBotRole::Command, 1)
        .await;
    Arc::get_mut(&mut f.shared).unwrap().health_registry = std::sync::Arc::downgrade(&registry);
    let mut original = item(8_001_002);
    original.author_is_bot = true;
    original
        .source_message_ids
        .insert(0, MessageId::new(8_001_001));
    let mut source = SourceMessageQueuedGeneration::new(MessageId::new(8_001_001), 4);
    source.enqueued_at_epoch_us = Some(111222);
    original.source_message_queued_generations.insert(0, source);
    original.source_text_segments.insert(
        0,
        SourceMessageTextSegment {
            message_id: MessageId::new(8_001_001),
            text: "source one".into(),
        },
    );
    original.text = original
        .source_text_segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    original.pending_uploads = vec!["Q".into()];
    original.reply_context = Some("original reply".into());
    original.has_reply_boundary = true;
    f.enqueue(original.clone()).await;
    f.enqueue(item(8_001_003)).await;
    let (owner, rejected) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let previous = owner.claim().front().clone();
    assert_eq!(previous.1.message_id, original.message_id.get());
    let held = f
        .shared
        .session_transition_locks
        .lock(f.channel)
        .lock_owned()
        .await;
    let (entered, release) = pause_upload_take(f.channel);
    let deps = f.deps();
    let finish = start_owner_front(
        &deps,
        (f.provider.clone(), f.channel),
        &original,
        "owner".into(),
        owner,
    );
    let arrivals = async {
        entered.await.unwrap();
        f.shared
            .core
            .lock()
            .await
            .sessions
            .get_mut(&f.channel)
            .unwrap()
            .pending_uploads
            .push("U2".into());
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(finish, arrivals)
    })
    .await
    .expect("busy must finish");
    assert!(matches!(result.unwrap(), IntakeExecution::Deferred));
    assert!(rejected.await.unwrap().unwrap_err().proof().no_key());
    let items = f.items().await;
    assert_eq!(
        items
            .iter()
            .map(|item| item.message_id.get())
            .collect::<Vec<_>>(),
        [8_001_002, 8_001_003]
    );
    let restored = &items[0];
    assert_eq!(restored.pending_uploads, ["Q"]);
    assert_eq!(restored.source_message_ids, original.source_message_ids);
    assert_eq!(
        restored
            .source_text_segments
            .iter()
            .map(|s| (s.message_id, &s.text))
            .collect::<Vec<_>>(),
        original
            .source_text_segments
            .iter()
            .map(|s| (s.message_id, &s.text))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        restored
            .source_message_queued_generations
            .iter()
            .map(|g| (
                g.message_id,
                g.queued_generation,
                g.enqueued_at_epoch_us,
                g.preserve_on_cancel
            ))
            .collect::<Vec<_>>(),
        original
            .source_message_queued_generations
            .iter()
            .map(|g| (
                g.message_id,
                g.queued_generation,
                g.enqueued_at_epoch_us,
                g.preserve_on_cancel
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(restored.author_id, original.author_id);
    assert_eq!(restored.author_is_bot, original.author_is_bot);
    assert_eq!(restored.text, original.text);
    assert_eq!(restored.reply_context, original.reply_context);
    assert_eq!(restored.has_reply_boundary, original.has_reply_boundary);
    assert_eq!(restored.merge_consecutive, original.merge_consecutive);
    assert_eq!(restored.queued_generation, original.queued_generation);
    let persistence = chat::queue_persistence_context(&f.shared, &f.provider, f.channel);
    let (file, _) = crate::services::turn_orchestrator::v2_queue(&persistence, f.channel).unwrap();
    let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let on_disk = &raw["items"][0];
    assert_eq!(on_disk["pending_uploads"], serde_json::json!(["Q"]));
    assert_eq!(on_disk["queued_generation"], original.queued_generation);
    assert!(!file.with_extension("dispatch").exists());
    assert_eq!(
        f.shared.core.lock().await.sessions[&f.channel].pending_uploads,
        ["U", "U2"]
    );
    drop(held);
    let (owner, _) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    assert_eq!(owner.claim().front().1.message_id, previous.1.message_id);
    assert_eq!(
        owner.claim().front().1.queued_generation,
        previous.1.queued_generation
    );
    owner.complete_locally().await;
    assert_eq!(f.items().await.len(), 1);
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

#[tokio::test]
async fn race_lost_owner_returns_original_and_marker_before_exactly_one_execution_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_091_401).await;
    let original = item(8_091_402);
    f.enqueue(original.clone()).await;
    let handle = f.shared.mailbox(f.channel);
    let persistence = chat::queue_persistence_context(&f.shared, &f.provider, f.channel);
    let (owner, rejected) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let front = owner.claim().front().clone();
    let winner = Arc::new(crate::services::provider::CancelToken::new());
    assert!(
        handle
            .try_start_turn(winner.clone(), UserId::new(99), MessageId::new(8_091_499))
            .await
    );
    let claim = handle
        .try_start_owner_front(
            (
                Arc::new(crate::services::provider::CancelToken::new()),
                original.author_id,
            ),
            front.clone(),
            persistence.clone(),
        )
        .await;
    assert!(!claim.started);
    owner.hold_before_submit("turn_claim_lost").await;
    assert!(rejected.await.unwrap().unwrap_err().proof().no_key());
    assert_eq!(f.items().await.len(), 1);
    assert_eq!(
        f.items().await[0].queued_generation,
        original.queued_generation
    );
    let (file, _) = crate::services::turn_orchestrator::v2_queue(&persistence, f.channel).unwrap();
    assert!(!file.with_extension("dispatch").exists());
    assert!(Arc::ptr_eq(
        &handle.cancel_token().await.unwrap().unwrap(),
        &winner
    ));
    handle.finish_turn(persistence.clone()).await;
    let (next, settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    assert_eq!(next.claim().front().1.message_id, front.1.message_id);
    next.complete_locally().await;
    assert_eq!(settled.await.unwrap(), Ok(()));
    assert!(f.items().await.is_empty());
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

#[tokio::test]
async fn an_input_that_already_ran_elsewhere_leaves_the_queue_to_the_next_one_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_092_600).await;
    let (ran, waiting) = (item(8_092_601), item(8_092_602));
    f.enqueue(ran.clone()).await;
    f.enqueue(waiting.clone()).await;
    crate::db::replay_disposition::tests::receipt_on(
        f.shared.pg_pool.as_ref().unwrap(),
        &f.channel.to_string(),
        f.provider.as_str(),
        &[&ran.message_id.to_string()],
        "started_unclassified",
    )
    .await
    .unwrap();
    let (owner, settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let deps = f.deps();
    let at = (f.provider.clone(), f.channel);
    let started = start_owner_front(&deps, at, &ran, "owner".into(), owner).await;
    assert!(matches!(started.unwrap(), IntakeExecution::Executed));
    assert_eq!(settled.await.unwrap(), Ok(()));
    let left: Vec<_> = f.items().await.iter().map(|item| item.message_id).collect();
    assert_eq!(left, [waiting.message_id]);
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

#[tokio::test]
async fn an_unreadable_turn_record_does_not_keep_a_waiting_input_from_starting_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_092_700).await;
    let waiting = item(8_092_701);
    f.enqueue(waiting.clone()).await;
    sqlx::query("ALTER TABLE turns RENAME TO turns_unreadable")
        .execute(f.shared.pg_pool.as_ref().unwrap())
        .await
        .unwrap();
    let transitions = f.shared.session_transition_locks.lock(f.channel);
    let _busy = transitions.lock_owned().await;
    let (owner, settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let deps = f.deps();
    let at = (f.provider.clone(), f.channel);
    let started = start_owner_front(&deps, at, &waiting, "owner".into(), owner).await;
    assert!(matches!(started.unwrap(), IntakeExecution::Deferred));
    assert!(settled.await.unwrap().unwrap_err().proof().no_key());
    let left: Vec<_> = f.items().await.iter().map(|item| item.message_id).collect();
    assert_eq!(left, [waiting.message_id]);
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

async fn stage_routed(f: &Fixture, sender: &str, generation: Option<i64>) -> i64 {
    register_routing_agent(f).await;
    stage_message(f, sender, "8092801", generation).await
}

async fn register_routing_agent(f: &Fixture) {
    let pool = f.shared.pg_pool.as_ref().unwrap();
    sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','fixture',$1)")
        .bind(f.provider.as_str())
        .execute(pool)
        .await
        .unwrap();
}

async fn stage_message(
    f: &Fixture,
    sender: &str,
    message: &str,
    wait_generation: Option<i64>,
) -> i64 {
    use crate::services::cluster::intake_router_hook::owner_record::{custody, output};
    let mut payload = output::tests::payload(&f.channel.to_string(), message, sender);
    payload.provider = f.provider.as_str().into();
    custody::stage(
        f.shared.pg_pool.as_ref().unwrap(),
        custody::StageRequest {
            payload: &payload,
            home_revision: 0,
            wait_generation,
            grace_seconds: 0,
        },
    )
    .await
    .unwrap()
}

async fn receive_routed(f: &Fixture, sender: &str) -> crate::db::intake_outbox::IntakeOutboxRow {
    let id = stage_routed(f, sender, None).await;
    promote_and_receive(f, id).await
}

async fn promote_and_receive(f: &Fixture, id: i64) -> crate::db::intake_outbox::IntakeOutboxRow {
    deliver_to_owner(f, id, None).await
}

async fn deliver_to_owner(
    f: &Fixture,
    id: i64,
    generation: Option<i64>,
) -> crate::db::intake_outbox::IntakeOutboxRow {
    use crate::services::cluster::intake_router_hook::owner_record::custody;
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let expected = generation.map(|n| (local.as_str(), n));
    assert!(
        custody::promote(pool, id, &local, expected, custody::SwitchReadiness::Wait)
            .await
            .unwrap()
    );
    let row = receive_pending(f, &local).await;
    assert_eq!(row.id, id);
    row
}

async fn spawn_pending(f: &Fixture, local: &str) -> crate::db::intake_outbox::IntakeOutboxRow {
    use crate::db::intake_outbox as outbox;
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let row = outbox::claim_pending_for_target(pool, local, f.provider.as_str(), "worker")
        .await
        .unwrap()
        .unwrap();
    let id = row.id;
    assert!(outbox::mark_accepted(pool, id, "worker").await.unwrap());
    assert!(outbox::mark_spawned(pool, id, "worker").await.unwrap());
    f.writer
        .get_or_init(|| ready_delivery_writer(pool, &row))
        .await;
    row
}

async fn run_worker(
    f: &Fixture,
    row: &crate::db::intake_outbox::IntakeOutboxRow,
) -> IntakeExecution {
    use crate::services::cluster::intake_worker::test_executor::request;
    chat::input::start::execute_intake_turn_core(
        crate::services::chat::outbound::channel::turn_io(&f.http),
        &f.shared,
        "fixture",
        request(row),
        vec![],
    )
    .await
    .unwrap()
}

async fn receive_pending(f: &Fixture, local: &str) -> crate::db::intake_outbox::IntakeOutboxRow {
    use crate::db::intake_outbox as outbox;
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let row = spawn_pending(f, local).await;
    assert_eq!(run_worker(f, &row).await, IntakeExecution::Executed);
    assert!(outbox::mark_done(pool, row.id, "worker").await.unwrap());
    assert_eq!(
        run_worker(f, &row).await,
        IntakeExecution::ConsumedProtected
    );
    row
}

async fn drain_routed(f: &Fixture) {
    drain_one(f).await;
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

async fn attempt_one(f: &Fixture) -> (Result<IntakeExecution, Failure>, Result<(), Failure>) {
    let items = f.items().await;
    assert_eq!(items.len(), 1);
    let (owner, settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let at = (f.provider.clone(), f.channel);
    let result = start_owner_front(&f.deps(), at, &items[0], "operator".into(), owner).await;
    (result, settled.await.unwrap())
}

async fn drain_one(f: &Fixture) {
    let (result, settled) = attempt_one(f).await;
    assert_eq!(result, Ok(IntakeExecution::Executed));
    assert!(
        f.items().await.is_empty(),
        "handled message would be retried"
    );
    assert_eq!(settled, Ok(()));
}

#[tokio::test]
async fn missing_workspace_notifies_once_then_starts_the_next_message_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let mut f = Fixture::without_session(8_093_300, db, pool).await;
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let channel = f.channel;
    let workspace = f.root.path().join("missing-project");
    chat::agentdesk_config::write_bindings_for_test(
        f.root.path(),
        serde_json::json!([{
            "id":"project", "name":"Project", "provider":"codex",
            "channels":{"codex":{"id":channel.to_string(),"workspace":workspace}}
        }]),
    );
    let api = chat::admin_host_guard::tests::Recorder::start_with(Arc::new(move |_, path| {
        path.ends_with(&format!("/channels/{channel}")).then(|| {
            serde_json::json!({
                "id":channel.to_string(), "type":0, "name":"r1-test-cdx",
                "guild_id":"8000000", "position":0, "permission_overwrites":[]
            })
        })
    }))
    .await;
    f.http = api.http.clone();
    let _rest = crate::services::chat::state::test_rest::install(api.http.clone());
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    let waiting = vec!["held-file".into()];
    {
        let mut core = f.shared.core.lock().await;
        let session = core.session_entry(channel);
        session.pending_uploads = waiting.clone();
        session.cleared = true;
    }
    f.enqueue(item(8_093_301)).await;
    drain_one(&f).await;
    assert!(starts.try_recv().is_err());
    {
        let core = f.shared.core.lock().await;
        let session = &core.sessions[&channel];
        assert_eq!(
            (&session.pending_uploads, session.cleared),
            (&waiting, true)
        );
    }

    std::fs::create_dir(&workspace).unwrap();
    let next = item(8_093_302);
    f.enqueue(next.clone()).await;
    drain_routed(&f).await;
    assert_eq!(
        starts.try_recv().ok(),
        Some((channel.get(), next.message_id.get(), true))
    );
    assert!(starts.try_recv().is_err());
    let notices: Vec<_> = api
        .take()
        .into_iter()
        .filter(|call| {
            call.starts_with("POST ") && call.contains(&format!("/channels/{channel}/messages "))
        })
        .collect();
    assert_eq!(notices.len(), 1);
    assert!(notices[0].contains("missing-project"));
    assert!(notices[0].contains("다시 보내"));
}

#[tokio::test]
async fn late_routed_message_runs_before_a_newer_waiting_message_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::{custody, output};

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    for (index, verified) in [Some(true), Some(false), None].into_iter().enumerate() {
        let f = Fixture::new(8_092_810 + index as u64).await;
        let _generation =
            chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let generation = chat::runtime_store::process_generation();
        let first = 100_000_008_092_800;
        let late = first + 1;
        let newer = first + 2;
        for message in [first, newer] {
            let mut raw = item(message);
            raw.author_id = UserId::new(100);
            raw.queued_generation = generation;
            raw.source_message_queued_generations[0].queued_generation = generation;
            f.enqueue(raw.with_verified_human_origin(true)).await;
        }
        let pool = f.shared.pg_pool.as_ref().unwrap();
        sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','fixture',$1)")
            .bind(f.provider.as_str())
            .execute(pool)
            .await
            .unwrap();
        let mut payload =
            output::tests::payload(&f.channel.to_string(), &late.to_string(), "sender");
        payload.provider = f.provider.as_str().into();
        payload.verified_human = verified;
        let id = custody::stage(
            pool,
            custody::StageRequest {
                payload: &payload,
                home_revision: 0,
                wait_generation: None,
                grace_seconds: 0,
            },
        )
        .await
        .unwrap();
        let row = promote_and_receive(&f, id).await;
        assert_eq!(row.verified_human, verified);
        let order = if verified == Some(true) {
            [first, late, newer]
        } else {
            [first, newer, late]
        };
        let queued: Vec<_> = f
            .items()
            .await
            .iter()
            .map(|item| item.message_id.get())
            .collect();
        assert_eq!(queued, order);
        assert!(starts.try_recv().is_err());
        for message in order {
            let next = f.items().await.remove(0);
            let (owner, settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
            let at = (f.provider.clone(), f.channel);
            assert_eq!(
                start_owner_front(&f.deps(), at, &next, "operator".into(), owner).await,
                Ok(IntakeExecution::Executed)
            );
            assert_eq!(settled.await.unwrap(), Ok(()));
            assert_eq!(
                starts.try_recv().ok(),
                Some((f.channel.get(), message, true))
            );
            chat::mailbox_finish_turn(&f.shared, &f.provider, f.channel).await;
        }
        assert!(f.items().await.is_empty());
        assert!(starts.try_recv().is_err());
        assert_eq!(
            run_worker(&f, &row).await,
            IntakeExecution::ConsumedProtected
        );
        assert!(f.items().await.is_empty());
        f.shared.mailboxes.remove_fixture_for_test(f.channel);
    }
}

#[tokio::test]
async fn recovered_and_forwarded_inputs_start_in_the_attached_folder_pg() {
    use crate::services::session_host::hosted_turn_launch::tests::bind_resume::attach_conversation;
    use chat::shared_state::RestartWork;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    for (id, route) in [
        (8_093_311, "history"),
        (8_093_312, "queue"),
        (8_093_313, "worker"),
    ] {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let parent = (route != "worker").then_some(8_093_310);
        let f = Fixture::cold(id, db, pool.clone(), parent).await;
        let _generation =
            chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let folder = f.root.path().join("outside");
        std::fs::create_dir(&folder).unwrap();
        chat::agentdesk_config::write_bindings_for_test(
            f.root.path(),
            serde_json::json!([{
                "id":"parent", "name":"Parent", "provider":"codex",
                "channels":{"codex":{"id":"8093310","workspace":f.root.path(),"thread_inherit":true}}
            }]),
        );
        let _rest = crate::services::chat::state::test_rest::install(f.http.clone());
        let context = (&pool, &f.provider, f.shared.token_hash.as_str());
        attach_conversation(context, id, &folder).await;
        let channel = f.channel;
        let message = 8_092_801;
        match route {
            "history" => {
                f.shared
                    .register_restart_recovery([(channel, RestartWork::History)]);
                let observed = chat::mailbox_snapshot(&f.shared, channel)
                    .await
                    .claim_observation;
                let enqueue = chat::queue::mailbox_enqueue_observed_intervention;
                let raw = item(message);
                let result = enqueue(&f.shared, &f.provider, channel, raw, Some(observed)).await;
                assert!(result.enqueued && result.persistence_error.is_none());
                f.shared.finish_restart_work(channel, RestartWork::History);
            }
            "queue" => {
                f.enqueue(item(message)).await;
                f.shared.mailboxes.remove_fixture_for_test(channel);
                assert_eq!(
                    ingress::adopt(&f.shared, &f.provider, channel).await,
                    Ok(true)
                );
            }
            _ => {
                let delivery = stage_routed(&f, "sender", Some(1)).await;
                deliver_to_owner(&f, delivery, Some(1)).await;
            }
        }
        drain_routed(&f).await;
        assert_eq!(starts.try_recv().ok(), Some((id, message, true)), "{route}");
        assert!(starts.try_recv().is_err(), "{route} started twice");
        let (_, cwd) = chat::session_runtime::resume_launch_state_for_tests(&f.shared, channel)
            .await
            .unwrap();
        assert_eq!(std::path::Path::new(&cwd), folder, "{route}");
    }
}

#[tokio::test]
async fn routed_owner_starts_once_despite_catch_up_and_a_second_reader_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let mut f = Fixture::new(8_092_800).await;
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    let row = receive_routed(&f, "sender").await;
    let mut request = crate::services::cluster::intake_worker::test_executor::request(&row);
    request.intake_outbox_id = None;
    let raw = chat::input::input_payload::owned_original(&request, false, vec![], false);
    let observed = chat::mailbox_snapshot(&f.shared, f.channel)
        .await
        .claim_observation;
    let replay = chat::queue::mailbox_enqueue_observed_intervention(
        &f.shared,
        &f.provider,
        f.channel,
        raw.clone(),
        Some(observed),
    )
    .await;
    assert!(!replay.enqueued && replay.persistence_error.is_none());
    drain_routed(&f).await;
    assert_eq!(
        starts.try_recv().ok(),
        Some((f.channel.get(), request.user_msg_id.get(), true))
    );
    for reader in ["sender", "receiver"] {
        let _sender = (reader == "sender").then(|| {
            crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
                "AGENTDESK_INSTANCE_ID",
                reader.as_ref(),
            )
        });
        f.shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
            f.shared.pg_pool.clone(),
        );
        let other = Arc::get_mut(&mut f.shared).unwrap();
        other.provider = f.provider.clone();
        other.token_hash = reader.into();
        other.owner_wake = |_, _| {};
        f.shared.settings.write().await.provider = f.provider.clone();
        f.enqueue(raw.clone()).await;
        drain_routed(&f).await;
        assert!(starts.try_recv().is_err());
    }
}

#[tokio::test]
async fn routed_owner_cannot_start_after_its_generation_moves_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::{
        self, OwnerIdentity, TransferOutcome, custody, output,
    };
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    for moved in [false, true] {
        let mut f = Fixture::new(8_092_900 + u64::from(moved)).await;
        f.provider = ProviderKind::Antigravity;
        Arc::get_mut(&mut f.shared).unwrap().provider = f.provider.clone();
        f.shared.settings.write().await.provider = f.provider.clone();
        let _generation =
            chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
        let row = receive_routed(&f, &local).await;
        let pool = f.shared.pg_pool.as_ref().unwrap();
        if moved {
            let mut tx = pool.begin().await.unwrap();
            let id = OwnerIdentity::new(&row.provider, &row.channel_id);
            custody::lock(&mut tx, &id).await.unwrap();
            let moved = owner_record::transfer_owner_in_tx(
                &mut tx,
                &id,
                &local,
                row.owner_generation.unwrap(),
                "returned-home",
            )
            .await
            .unwrap();
            assert!(matches!(moved, TransferOutcome::Transferred { .. }));
            tx.commit().await.unwrap();
        }
        let (tx, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let _probe = chat::input::boot_probe::install_final_local_probe(move |input| {
            tx.send(input.request.intake_outbox_id).unwrap();
            Ok(IntakeExecution::Executed)
        });
        if moved {
            let (result, settled) = attempt_one(&f).await;
            assert!(result.unwrap_err().proof().surely_unsent());
            assert!(settled.unwrap_err().proof().surely_unsent());
            let waiting = f.items().await;
            assert_eq!(waiting.len(), 1);
            assert_eq!(waiting[0].message_id.to_string(), row.user_msg_id);
            assert_eq!(waiting[0].text, row.user_text);
        } else {
            drain_one(&f).await;
        }
        assert_eq!(starts.try_recv().ok(), (!moved).then_some(Some(row.id)));
        assert!(starts.try_recv().is_err(), "routed input started twice");
        let origin = output::source_origin(
            Some(pool),
            &row.provider,
            &row.channel_id,
            &row.user_msg_id,
            Some(row.id),
        )
        .await
        .unwrap();
        assert_eq!(origin.is_some(), !moved);
        f.shared.mailboxes.remove_fixture_for_test(f.channel);
    }
}

fn routed_original() -> Intervention {
    let mut raw = item(8_092_801);
    raw.author_id = UserId::new(100);
    raw.text = "original 8092801".into();
    raw.source_text_segments.clear();
    raw
}

async fn move_thread_back(f: &Fixture, parent: u64, local: &str) {
    use crate::domain::host_observation::HostKind::HerdrCore;
    use crate::services::chat::actions::control::IdleClear;
    use crate::services::chat::actions::move_node;
    use crate::services::chat::actions::node_choice::NodePickerPending;
    use crate::services::cluster::node_registry::force_kill::Authority;
    use crate::services::session_host::registry::session_core_rig_tests::boot_config;
    use crate::services::tui_o::{channel_policy::BootChannels, cutover};
    use serde_json::json;
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let mut config = boot_config((local, &parent.to_string(), &f.provider), HerdrCore, &[]);
    config.tui_o = serde_json::from_value(json!({"writer":{"channels":[parent]}})).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let _allow =
        crate::services::session_forwarding::loopback_seam::allow_loopback_for_test(address);
    let origin = format!("http://{address}");
    Authority::register_for_test(
        pool,
        "mac-b",
        false,
        json!({"agentdesk_api":{"base_url":origin,"session_forwarding":true}}),
    )
    .await;
    config.cluster.nodes.insert(
        "mac-b".into(),
        crate::config::ClusterNodeConfig {
            trusted_forward_origin: Some(origin),
            allow_private_forwarding: true,
            allow_insecure_http_forwarding: true,
        },
    );
    let _hosts = crate::config::session_hosts::force_config_for_test(&config);
    let _boot =
        cutover::test_override::force_boot(BootChannels::validate(&config).unwrap()).with_screen();
    crate::config_live_reload::install(config);
    let child = f.channel.get();
    assert!(cutover::record_thread_child(
        &crate::domain::channel::ChannelInfo::thread_for_test(child, parent)
    ));
    let peer = axum::Router::new().fallback(
        move |axum::Json(body): axum::Json<serde_json::Value>| async move {
            assert_eq!(body["idle_family"], json!([parent, child]));
            axum::Json(json!({"Ok":[null,null]}))
        },
    );
    let server = tokio::spawn(async move { axum::serve(listener, peer).await.unwrap() });
    let pick = NodePickerPending {
        owner: 42.into(),
        target_channel_id: parent.into(),
        revision: 0,
        operation: uuid::Uuid::new_v4(),
        provider: f.provider.as_str().into(),
        updated_at: Instant::now(),
    };
    let io = chat::outbound::channel::turn_io(&f.http);
    let result = move_node::apply(
        IdleClear(&io, &f.shared),
        &pick,
        Some(local),
        false,
        &mut false,
    )
    .await;
    server.abort();
    assert!(matches!(
        result.unwrap(),
        crate::db::channel_home_preferences::WriteOutcome::Applied(_)
    ));
}

#[tokio::test]
async fn remote_login_wait_survives_catch_up_without_local_retry_or_delay_card_pg() {
    use chat::catch_up::classification_order_tests::{
        injected_catch_up_tests::sweep_message_for_tests, message_id_with_age,
    };

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let parent = 8_093_390;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let f = Fixture::with_db(parent + 1, db, pool, Some(parent)).await;
    assert_eq!(
        chat::session_runtime::intake_parent_id(&f.deps().io, f.channel, false)
            .await
            .unwrap(),
        Some(ChannelId::new(parent))
    );
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    let message = message_id_with_age(73, Duration::from_secs(60));
    register_routing_agent(&f).await;
    let id = stage_message(&f, "source", &message.to_string(), None).await;
    let row = promote_and_receive(&f, id).await;
    let peer = f.shared.mailbox(f.channel);
    assert_eq!(
        peer.v2_request(move |slot| slot.as_mut().unwrap().wait_for_login(message.get(), 0))
            .await
            .unwrap(),
        Some(false)
    );
    let text = format!("original {message}");
    {
        let _source = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            "source".as_ref(),
        );
        let source_root = tempfile::tempdir().unwrap();
        let _source_files = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "AGENTDESK_ROOT_DIR",
            source_root.path(),
        );
        let mut source = chat::discord_fixture::make_shared_data_for_tests_with_storage(
            f.shared.pg_pool.clone(),
        );
        let other = Arc::get_mut(&mut source).unwrap();
        other.provider = f.provider.clone();
        other.token_hash = "source".into();
        other.owner_wake = |_, _| {};
        source.settings.write().await.provider = f.provider.clone();
        let mailbox = source.mailbox(f.channel);
        mailbox
            .v2_ensure_channel(&source.queue_persistence_context(&f.provider), f.channel)
            .await
            .unwrap();
        let queue = sweep_message_for_tests(
            source_root.path(),
            &source,
            &f.provider,
            f.channel,
            (message, 100, &text),
        )
        .await;
        assert!(queue.is_empty());
        assert_eq!(
            source.last_message_ids.get(&f.channel).map(|id| *id),
            Some(message.get())
        );
        assert!(!source.catch_up_retry_pending.contains_key(&f.channel));
        let after_two_minutes = chrono::Utc::now().timestamp_millis() as u64 + 120_001;
        assert!(
            mailbox
                .v2_request(move |slot| slot.as_mut().unwrap().claim_hold_notice(after_two_minutes))
                .await
                .unwrap()
                .is_none()
        );
        assert!(starts.try_recv().is_err());
    }
    let pending = f.items().await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].message_id, message);
    assert_eq!(pending[0].text, text);
    assert!(
        peer.v2_request(|slot| slot.as_mut().unwrap().resume_waiting())
            .await
            .unwrap()
    );
    drain_one(&f).await;
    assert_eq!(
        run_worker(&f, &row).await,
        IntakeExecution::ConsumedProtected
    );
    assert_eq!(
        starts.try_recv().ok(),
        Some((f.channel.get(), message.get(), true))
    );
    assert!(starts.try_recv().is_err());
}

#[tokio::test]
async fn held_thread_input_starts_once_when_returned_after_catch_up_pg() {
    use crate::db::intake_outbox as outbox;
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, acquire_owner_in_tx, cleanup, snapshot,
    };
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let local = "mac-a";
    let _local = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        local.as_ref(),
    );
    let parent = 8_093_340;
    let snapshot::tests::Fixture { db, pool, .. } =
        snapshot::tests::Fixture::new(&parent.to_string()).await;
    let f = Fixture::cold(parent + 1, db, pool.clone(), Some(parent)).await;
    let mut tx = pool.begin().await.unwrap();
    let identity = OwnerIdentity::new(f.provider.as_str(), &parent.to_string());
    acquire_owner_in_tx(&mut tx, &identity, "mac-b")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    f.shared
        .core
        .lock()
        .await
        .sessions
        .insert(f.channel, session(f.root.path()));
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    let raw = routed_original();
    let observed = chat::mailbox_snapshot(&f.shared, f.channel)
        .await
        .claim_observation;
    let recovered = chat::queue::mailbox_enqueue_observed_intervention(
        &f.shared,
        &f.provider,
        f.channel,
        raw.clone(),
        Some(observed),
    )
    .await;
    assert!(recovered.enqueued && recovered.persistence_error.is_none());
    let id = stage_message(&f, "mac-b", "8092801", None).await;
    drain_one(&f).await;
    assert!(starts.try_recv().is_err());

    move_thread_back(&f, parent, local).await;
    assert!(f.items().await.is_empty());
    assert!(
        cleanup::advance_pending(&pool, f.provider.as_str())
            .await
            .unwrap()
    );
    let first = outbox::claim_pending_for_target(&pool, local, f.provider.as_str(), "worker")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first.id, id);
    assert!(
        outbox::return_claimed_to_pending(&pool, id, "worker")
            .await
            .unwrap()
    );
    assert_eq!(receive_pending(&f, local).await.id, id);
    assert_eq!(f.items().await.len(), 1);
    drain_one(&f).await;
    assert_eq!(
        starts.try_recv().ok(),
        Some((f.channel.get(), raw.message_id.get(), true))
    );
    assert!(starts.try_recv().is_err());
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

#[tokio::test]
async fn front_start_before_the_worker_proof_leaves_no_open_delivery_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::custody;
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_093_200).await;
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    let raw = routed_original();
    f.enqueue(raw.clone()).await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let id = stage_routed(&f, &local, None).await;
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let wait = custody::SwitchReadiness::Wait;
    assert!(
        custody::promote(pool, id, &local, None, wait)
            .await
            .unwrap()
    );
    let row = spawn_pending(&f, &local).await;

    let (owner, settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let at = (f.provider.clone(), f.channel);
    start_owner_front(&f.deps(), at, &raw, "operator".into(), owner)
        .await
        .unwrap();
    assert_eq!(settled.await.unwrap(), Ok(()));
    assert_eq!(
        starts.try_recv().ok(),
        Some((f.channel.get(), raw.message_id.get(), true))
    );

    let followup = MessageId::new(8_092_802);
    let next = stage_message(&f, &local, &followup.to_string(), row.owner_generation).await;
    let expected = Some((local.as_str(), row.owner_generation.unwrap()));
    assert!(
        custody::promote(pool, next, &local, expected, wait)
            .await
            .unwrap()
    );
    run_worker(&f, &row).await;
    assert_eq!(receive_pending(&f, &local).await.id, next);
    let queued: Vec<_> = f.items().await.iter().map(|item| item.message_id).collect();
    assert_eq!(queued, [followup]);
    assert!(starts.try_recv().is_err());
    f.shared.mailboxes.remove_fixture_for_test(f.channel);
}

#[tokio::test]
async fn queued_before_self_delivery_starts_once_after_a_busy_turn_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let f = Fixture::new(8_093_000).await;
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    let raw = routed_original();
    f.enqueue(raw.clone()).await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let id = stage_routed(&f, &local, None).await;
    let (owner, _settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let at = (f.provider.clone(), f.channel);
    let _ = start_owner_front(&f.deps(), at, &raw, "operator".into(), owner).await;
    assert!(starts.try_recv().is_err());
    promote_and_receive(&f, id).await;

    let busy = f
        .shared
        .session_transition_locks
        .lock(f.channel)
        .lock_owned()
        .await;
    let (owner, settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let at = (f.provider.clone(), f.channel);
    start_owner_front(&f.deps(), at, &raw, "operator".into(), owner)
        .await
        .unwrap();
    drop(busy);
    let _ = settled.await.unwrap();
    assert!(starts.try_recv().is_err());
    drain_routed(&f).await;
    assert_eq!(
        starts.try_recv().ok(),
        Some((f.channel.get(), raw.message_id.get(), true))
    );
    assert!(starts.try_recv().is_err());
}

#[tokio::test]
async fn queued_before_self_delivery_routes_at_the_front_then_starts_once_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::snapshot;
    use crate::services::tui_o::{
        channel_policy::BootChannels, cutover::test_override::force_boot,
    };
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _instance = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "AGENTDESK_INSTANCE_ID",
        "mac-a".as_ref(),
    );
    let channel = 8_093_100;
    let home = snapshot::tests::Fixture::new(&channel.to_string()).await;
    let f = Fixture::with_db(channel, home.db, home.pool, None).await;
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let mut starts = chat::input::boot_probe::observe_turn_starts();
    let raw = item(8_093_101);
    f.enqueue(raw.clone()).await;
    let config = serde_json::from_value(serde_json::json!({
        "server": {},
        "cluster": {"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-b"},
        "agents":[{"id":"custody-agent","name":"fixture",
            "channels":{"codex":{"id":channel.to_string(),"runtime":"tui","o_home":"mac-a"}}}],
        "tui_o":{"writer":{"all_tui":true}}
    }))
    .unwrap();
    let boot = BootChannels::reboot_from_store_for_test(&config, f.root.path()).unwrap();
    let _boot = force_boot(boot).with_screen();
    let (owner, _settled) = OwnerTurn::claimed_for_test(&f.shared, f.channel).await;
    let at = (f.provider.clone(), f.channel);
    let _ = start_owner_front(&f.deps(), at, &raw, "operator".into(), owner).await;
    assert!(starts.try_recv().is_err());
    receive_pending(&f, "mac-a").await;
    drain_routed(&f).await;
    assert_eq!(
        starts.try_recv().ok(),
        Some((channel, raw.message_id.get(), true))
    );
    assert!(starts.try_recv().is_err());
}

#[derive(Clone, Copy, Debug)]
enum WatchedHoldKind {
    UnstartedReceipt,
    WriterBlocked,
    DeferredOpenRoute,
    StaleSessionOwners,
}

async fn assert_watched_hold_waits_for_route_change_pg(kind: WatchedHoldKind) {
    use crate::db::intake_outbox as outbox;
    use crate::services::chat::queue::cancel_backstop_test_support::{
        run_owner_wake_for_tests, set_owner_wake_for_tests,
    };
    use crate::services::chat::queue::input_owner::drive::{Drive, wake};
    use crate::services::cluster::intake_router_hook::owner_record::{custody, output};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct WakeReset(ChannelId);
    impl Drop for WakeReset {
        fn drop(&mut self) {
            set_owner_wake_for_tests(self.0, None);
        }
    }

    let (channel_id, raw) = match kind {
        WatchedHoldKind::UnstartedReceipt => (8_093_400, routed_original()),
        WatchedHoldKind::WriterBlocked => (8_093_450, item(8_093_451)),
        WatchedHoldKind::DeferredOpenRoute => (8_093_500, item(8_093_501)),
        WatchedHoldKind::StaleSessionOwners => (8_093_600, item(8_093_601)),
    };
    let mut f = Fixture::new(channel_id).await;
    let _routing = matches!(
        kind,
        WatchedHoldKind::DeferredOpenRoute | WatchedHoldKind::StaleSessionOwners
    )
    .then(|| {
        crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            "enforce".as_ref(),
        )
    });
    f.shared
        .http
        .cached_bot_token
        .set("r1-test-token".into())
        .unwrap();
    f.shared
        .restart
        .reconcile_done
        .store(true, Ordering::Relaxed);
    chat::finish::native_prepare::fixtures::activate(&f.shared, f.root.path());
    Arc::get_mut(&mut f.shared).unwrap().owner_wake = |_, channel| {
        run_owner_wake_for_tests(channel);
    };
    let _rest = chat::state::test_rest::install(f.http.clone());
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let hub = chat::pg_wakeup::listening_for_tests(f.shared.pg_pool.as_ref().unwrap()).await;
    let (started_tx, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let _probe = chat::input::boot_probe::install_final_local_probe(move |submission| {
        started_tx
            .send((
                submission.request.channel_id.get(),
                submission.request.user_msg_id.get(),
                submission.request.intake_outbox_id,
            ))
            .unwrap();
        Ok(IntakeExecution::Executed)
    });

    f.enqueue(raw.clone()).await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let pool = f.shared.pg_pool.as_ref().unwrap().clone();
    let mut staged_id = None;
    let mut foreign = None;
    let mut open_route_id = None;
    match kind {
        WatchedHoldKind::UnstartedReceipt => {
            staged_id = Some(stage_routed(&f, &local, None).await);
        }
        WatchedHoldKind::WriterBlocked => {
            foreign = Some(
                crate::services::tui_o::cutover::test_override::force_foreign(
                    &[(
                        channel_id,
                        crate::services::agent_protocol::RuntimeHandoffKind::CodexTui,
                    )],
                    "remote-node",
                ),
            );
        }
        WatchedHoldKind::DeferredOpenRoute => {
            register_routing_agent(&f).await;
            let mut payload = output::tests::payload(&f.channel.to_string(), "8093502", &local);
            payload.provider = f.provider.as_str().into();
            let id = outbox::insert_pending(&pool, &payload, 1, None)
                .await
                .unwrap();
            let open =
                outbox::claim_pending_for_target(&pool, &local, f.provider.as_str(), "worker")
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(open.id, id);
            assert!(
                outbox::mark_accepted(&pool, open.id, "worker")
                    .await
                    .unwrap()
            );
            assert!(
                outbox::mark_spawned(&pool, open.id, "worker")
                    .await
                    .unwrap()
            );
            open_route_id = Some(id);
        }
        WatchedHoldKind::StaleSessionOwners => {
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat)
                 VALUES ('stale-owner-8093600', 'codex', $1, 'stale-node', 'idle', NOW())",
            )
            .bind(f.channel.to_string())
            .execute(&pool)
            .await
            .unwrap();
        }
    }

    let attempts = Arc::new(AtomicUsize::new(0));
    let (pass_tx, mut pass_rx) = tokio::sync::mpsc::unbounded_channel();
    let shared = f.shared.clone();
    let channel = f.channel;
    let seen = attempts.clone();
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: f.shared.mailbox(channel),
        channel: channel.get(),
        settled: None,
        notice: None,
        handoff: Arc::new(move |front| {
            let shared = shared.clone();
            let seen = seen.clone();
            let pass_tx = pass_tx.clone();
            Box::pin(async move {
                let result = chat::input::start::start_idle_for_test(shared, channel, front).await;
                let count = seen.fetch_add(1, Ordering::SeqCst) + 1;
                let error = result.as_ref().err().map(|e| e.as_str().to_owned());
                let _ = pass_tx.send((count, error));
                result
            })
        }),
    });
    let woken = drive.clone();
    set_owner_wake_for_tests(channel, Some(Arc::new(move || wake(woken.clone()))));
    let _wake_reset = WakeReset(channel);

    wake(drive.clone());
    let (count, err) = tokio::time::timeout(Duration::from_secs(5), pass_rx.recv())
        .await
        .expect("first watched-hold pass completes")
        .expect("pass channel open");
    assert_eq!(count, 1, "{kind:?}");
    assert!(
        err.as_deref()
            .is_some_and(|detail| detail.contains("owner_front_not_admitted")),
        "{kind:?}: unexpected first pass outcome: {err:?}"
    );
    assert!(
        f.shared.restart.queue_release_waits.contains_key(&channel),
        "{kind:?}: release watch must be armed"
    );
    assert!(starts.try_recv().is_err(), "{kind:?}");
    assert_eq!(f.items().await.len(), 1, "{kind:?}");

    let repeated = tokio::time::timeout(Duration::from_secs(4), pass_rx.recv()).await;
    assert!(
        repeated.is_err(),
        "{kind:?}: unchanged watched hold must not recheck in a loop: {repeated:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1, "{kind:?}");

    match kind {
        WatchedHoldKind::UnstartedReceipt => {
            let id = staged_id.unwrap();
            assert!(
                custody::promote(&pool, id, &local, None, custody::SwitchReadiness::Wait)
                    .await
                    .unwrap()
            );
            let row =
                outbox::claim_pending_for_target(&pool, &local, f.provider.as_str(), "worker")
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(row.id, id);
            f.writer
                .get_or_init(|| ready_delivery_writer(&pool, &row))
                .await;
            assert!(
                outbox::mark_accepted(&pool, row.id, "worker")
                    .await
                    .unwrap()
            );
            assert!(outbox::mark_spawned(&pool, row.id, "worker").await.unwrap());
        }
        WatchedHoldKind::WriterBlocked => {
            drop(foreign.take());
            sqlx::query(
                "INSERT INTO sessions (session_key, channel_id, provider, status)
                 VALUES ('writer-released-8093450', $1, 'codex', 'idle')",
            )
            .bind(channel.to_string())
            .execute(&pool)
            .await
            .unwrap();
        }
        WatchedHoldKind::DeferredOpenRoute => {
            let id = open_route_id.unwrap();
            assert!(outbox::mark_done(&pool, id, "worker").await.unwrap());
        }
        WatchedHoldKind::StaleSessionOwners => {
            sqlx::query(
                "UPDATE sessions SET status = 'disconnected' WHERE session_key = 'stale-owner-8093600'",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
    }

    let started = tokio::time::timeout(Duration::from_secs(5), starts.recv())
        .await
        .expect("released route wakes and starts the queued front");
    assert_eq!(
        started,
        Some((channel.get(), raw.message_id.get(), staged_id)),
        "{kind:?}"
    );
    if !matches!(kind, WatchedHoldKind::UnstartedReceipt) {
        let (second_count, second_err) =
            tokio::time::timeout(Duration::from_secs(5), pass_rx.recv())
                .await
                .expect("second pass completes after route change")
                .expect("pass channel open");
        assert_eq!(second_count, 2, "{kind:?}");
        assert!(second_err.is_none(), "{kind:?}: {second_err:?}");
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "{kind:?}");
    }
    assert!(starts.try_recv().is_err(), "{kind:?}");
    let settled = tokio::time::timeout(Duration::from_secs(5), async {
        while !f.items().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(settled.is_ok(), "{kind:?}: started front leaves the queue");
    drop(hub);
    f.shared.mailboxes.remove_fixture_for_test(channel);
}

#[tokio::test(flavor = "current_thread")]
async fn unstarted_receipt_hold_waits_for_route_change_without_recheck_loop_pg() {
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    for kind in [
        WatchedHoldKind::UnstartedReceipt,
        WatchedHoldKind::WriterBlocked,
        WatchedHoldKind::DeferredOpenRoute,
        WatchedHoldKind::StaleSessionOwners,
    ] {
        assert_watched_hold_waits_for_route_change_pg(kind).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn unwatched_blocked_hold_keeps_recheck_without_release_watch() {
    use crate::services::chat::queue::input_owner::drive::{Drive, wake};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir().unwrap();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    let _routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        "enforce".as_ref(),
    );
    let _config = local_admission_config_after_shared_test_env_lock(root.path());
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let channel_id = 8_093_700;
    let _hosted = HostedReadyChannel::codex_on(channel_id, &local);
    let channel = ChannelId::new(channel_id);
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
    Arc::get_mut(&mut shared).unwrap().provider = ProviderKind::Codex;
    Arc::get_mut(&mut shared).unwrap().owner_wake = |_, _| {};
    shared.settings.write().await.provider = ProviderKind::Codex;
    shared
        .http
        .cached_bot_token
        .set("r1-test-token".into())
        .unwrap();
    shared.restart.reconcile_done.store(true, Ordering::Relaxed);
    chat::finish::native_prepare::fixtures::activate(&shared, root.path());
    shared
        .core
        .lock()
        .await
        .sessions
        .insert(channel, session(root.path()));
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let http = Arc::new(
        serenity::HttpBuilder::new("r1-test-token")
            .ratelimiter_disabled(true)
            .build(),
    );
    let _rest = chat::state::test_rest::install(http);

    let raw = item(8_093_701);
    let mailbox = shared.mailbox(channel);
    let persistence = chat::queue_persistence_context(&shared, &ProviderKind::Codex, channel);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .unwrap();
    let input = ingress::original(&ProviderKind::Codex, channel, None, &raw).unwrap();
    assert!(matches!(
        input.admit(&mailbox).await,
        chat::queue::input_owner::admission::Admission::Accepted(_)
    ));

    let attempts = Arc::new(AtomicUsize::new(0));
    let (pass_tx, mut pass_rx) = tokio::sync::mpsc::unbounded_channel();
    let drive_shared = shared.clone();
    let seen = attempts.clone();
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox,
        channel: channel.get(),
        settled: None,
        notice: None,
        handoff: Arc::new(move |front| {
            let shared = drive_shared.clone();
            let seen = seen.clone();
            let pass_tx = pass_tx.clone();
            Box::pin(async move {
                let result = chat::input::start::start_idle_for_test(shared, channel, front).await;
                let count = seen.fetch_add(1, Ordering::SeqCst) + 1;
                let error = result.as_ref().err().map(|e| e.as_str().to_owned());
                let _ = pass_tx.send((count, error));
                result
            })
        }),
    });

    wake(drive);
    let (first_count, first_err) = tokio::time::timeout(Duration::from_secs(5), pass_rx.recv())
        .await
        .expect("first unwatched-blocked pass completes")
        .expect("pass channel open");
    assert_eq!(first_count, 1);
    assert!(
        first_err
            .as_deref()
            .is_some_and(|detail| detail.contains("owner_front_not_admitted")),
        "unexpected first pass outcome: {first_err:?}"
    );
    assert!(
        !shared.restart.queue_release_waits.contains_key(&channel),
        "unwatched hold without a wake signal must not arm a duplicate release watch"
    );

    let (second_count, _) = tokio::time::timeout(Duration::from_secs(4), pass_rx.recv())
        .await
        .expect("unwatched hold must keep its recheck loop")
        .expect("pass channel open");
    assert_eq!(second_count, 2);
    assert!(attempts.load(Ordering::SeqCst) >= 2);
    shared.mailboxes.remove_fixture_for_test(channel);
}

#[tokio::test(flavor = "current_thread")]
async fn stale_pending_open_route_retires_after_timeout_without_recheck_loop_pg() {
    use crate::db::intake_outbox as outbox;
    use crate::services::chat::queue::cancel_backstop_test_support::{
        run_owner_wake_for_tests, set_owner_wake_for_tests,
    };
    use crate::services::chat::queue::input_owner::drive::{Drive, wake};
    use crate::services::cluster::intake_router_hook::owner_record::output;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct WakeReset(ChannelId);
    impl Drop for WakeReset {
        fn drop(&mut self) {
            set_owner_wake_for_tests(self.0, None);
        }
    }

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let channel_id = 8_093_550;
    let raw = item(8_093_551);
    let mut f = Fixture::new(channel_id).await;
    let mut live_config = crate::config::Config::default();
    live_config
        .cluster
        .intake_routing
        .forward_pre_claim_timeout_secs = 3;
    crate::config_live_reload::install(live_config);
    let _routing = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        "enforce".as_ref(),
    );
    f.shared
        .http
        .cached_bot_token
        .set("r1-test-token".into())
        .unwrap();
    f.shared
        .restart
        .reconcile_done
        .store(true, Ordering::Relaxed);
    chat::finish::native_prepare::fixtures::activate(&f.shared, f.root.path());
    Arc::get_mut(&mut f.shared).unwrap().owner_wake = |_, channel| {
        run_owner_wake_for_tests(channel);
    };
    let _rest = chat::state::test_rest::install(f.http.clone());
    let _generation = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
    let pool = f.shared.pg_pool.as_ref().unwrap().clone();
    let hub = chat::pg_wakeup::listening_for_tests(&pool).await;
    let mut setup_notify = chat::pg_wakeup::subscribe_queue_release(
        &pool,
        f.provider.as_str(),
        &f.channel.to_string(),
    );
    let (started_tx, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let _probe = chat::input::boot_probe::install_final_local_probe(move |submission| {
        started_tx
            .send((
                submission.request.channel_id.get(),
                submission.request.user_msg_id.get(),
                submission.request.intake_outbox_id,
            ))
            .unwrap();
        Ok(IntakeExecution::Executed)
    });

    f.enqueue(raw.clone()).await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    register_routing_agent(&f).await;
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat)
         VALUES ('live-local-8093550', 'codex', $1, $2, 'idle', NOW())",
    )
    .bind(f.channel.to_string())
    .bind(&local)
    .execute(&pool)
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), setup_notify.changed())
        .await
        .expect("sessions setup notification delivered");

    let mut payload = output::tests::payload(&f.channel.to_string(), "8093552", &local);
    payload.provider = f.provider.as_str().into();
    payload.target_instance_id = "remote-worker".into();
    let seeded_at = Instant::now();
    let pending_id = outbox::insert_pending(&pool, &payload, 1, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), setup_notify.changed())
        .await
        .expect("outbox setup notification delivered");

    let attempts = Arc::new(AtomicUsize::new(0));
    let (pass_tx, mut pass_rx) = tokio::sync::mpsc::unbounded_channel();
    let shared = f.shared.clone();
    let channel = f.channel;
    let seen = attempts.clone();
    let drive = Arc::new(Drive {
        shutdown: None,
        mailbox: f.shared.mailbox(channel),
        channel: channel.get(),
        settled: None,
        notice: None,
        handoff: Arc::new(move |front| {
            let shared = shared.clone();
            let seen = seen.clone();
            let pass_tx = pass_tx.clone();
            Box::pin(async move {
                let result = chat::input::start::start_idle_for_test(shared, channel, front).await;
                let count = seen.fetch_add(1, Ordering::SeqCst) + 1;
                let error = result.as_ref().err().map(|e| e.as_str().to_owned());
                let _ = pass_tx.send((count, error));
                result
            })
        }),
    });
    let woken = drive.clone();
    set_owner_wake_for_tests(channel, Some(Arc::new(move || wake(woken.clone()))));
    let _wake_reset = WakeReset(channel);

    wake(drive.clone());
    let (count, err) = tokio::time::timeout(Duration::from_secs(5), pass_rx.recv())
        .await
        .expect("first stale-pending pass completes")
        .expect("pass channel open");
    assert_eq!(count, 1);
    assert!(
        err.as_deref()
            .is_some_and(|detail| detail.contains("owner_front_not_admitted")),
        "unexpected first pass outcome: {err:?}"
    );
    assert!(
        f.shared.restart.queue_release_waits.contains_key(&channel),
        "stale-pending open route must arm a timed release watch"
    );
    assert!(starts.try_recv().is_err());
    assert_eq!(f.items().await.len(), 1);

    let quiet = Duration::from_millis(1800).saturating_sub(seeded_at.elapsed());
    assert!(
        quiet >= Duration::from_secs(1),
        "quiet window before timeout must span past the 1s recheck interval: {quiet:?}"
    );
    let repeated = tokio::time::timeout(quiet, pass_rx.recv()).await;
    assert!(
        repeated.is_err(),
        "unexpired pending open route must not recheck before timeout: {repeated:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    let started = tokio::time::timeout(Duration::from_secs(5), starts.recv())
        .await
        .expect("unclaimed pending open route must retire and start once after timeout");
    assert_eq!(started, Some((channel.get(), raw.message_id.get(), None)));
    let (second_count, second_err) = tokio::time::timeout(Duration::from_secs(5), pass_rx.recv())
        .await
        .expect("second pass completes after timeout")
        .expect("pass channel open");
    assert_eq!(second_count, 2);
    assert!(second_err.is_none(), "{second_err:?}");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(starts.try_recv().is_err());

    let retired_status: String =
        sqlx::query_scalar("SELECT status FROM intake_outbox WHERE id = $1")
            .bind(pending_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(retired_status, "failed_pre_accept");

    let settled = tokio::time::timeout(Duration::from_secs(5), async {
        while !f.items().await.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(settled.is_ok(), "started front leaves the queue");
    drop(hub);
    f.shared.mailboxes.remove_fixture_for_test(channel);
}
