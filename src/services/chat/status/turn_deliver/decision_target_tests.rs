use super::super::MailboxHolder;
use super::super::decision_ports::deliver_once;
use super::*;
use crate::db::decisions::EventKind;
use crate::db::test_postgres_db::TestPostgresDb;
use crate::domain::human_input::ExternalHold;
#[cfg(unix)]
use crate::domain::ids::ChannelId;
#[cfg(unix)]
use crate::services::session_host::registry::session_core_rig_tests::FakeCore;
use futures::future::BoxFuture;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

const TEXT: &str = "[사용자 결정 ref=r1] 질문 → 선택: A";

#[derive(Default)]
struct Ports {
    owner: bool,
    hold: Option<ExternalHold>,
    starts: Mutex<VecDeque<StartAttempt>>,
    enqueue_refusal: Option<&'static str>,
    started: AtomicUsize,
    enqueued: AtomicUsize,
}

impl DeliveryPorts for &Ports {
    fn external_hold(&self) -> BoxFuture<'_, Option<ExternalHold>> {
        Box::pin(async move { self.hold })
    }

    fn try_start(&self) -> BoxFuture<'_, StartAttempt> {
        Box::pin(async move {
            self.started.fetch_add(1, SeqCst);
            self.starts.lock().unwrap().pop_front().expect("a start")
        })
    }

    fn mailbox_holder(&self) -> BoxFuture<'_, MailboxHolder> {
        Box::pin(async move { MailboxHolder::Nothing })
    }

    fn enqueue(&self) -> BoxFuture<'_, Result<String, String>> {
        Box::pin(async move {
            self.enqueued.fetch_add(1, SeqCst);
            match self.enqueue_refusal {
                Some(refusal) => Err(refusal.into()),
                None => Ok("discord:7:queued".into()),
            }
        })
    }

    fn owner_takes(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.owner })
    }
}

fn ports(starts: impl IntoIterator<Item = StartAttempt>) -> Ports {
    Ports {
        starts: Mutex::new(starts.into_iter().collect()),
        ..Default::default()
    }
}

struct Pg {
    db: TestPostgresDb,
    pool: PgPool,
}

impl Pg {
    async fn new() -> Self {
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        Self { db, pool }
    }

    async fn event(&self) -> Uuid {
        let event = (EventKind::Selection, 7, 200);
        crate::db::decisions::test_support::insert_event(&self.pool, event, TEXT, "not_started")
            .await
    }

    async fn attempt(&self, fake: &Ports, event: Uuid) -> FirstAttempt {
        let resolve = |_: &DecisionProvenance| async move { Ok(fake) };
        first_attempt(&self.pool, (event, TEXT), resolve)
            .await
            .unwrap()
    }

    async fn row(&self, event: Uuid) -> (String, bool, Option<String>, Option<String>) {
        let row = crate::db::decisions::test_support::row(&self.pool, event).await;
        (row.0, row.1, row.2, row.3)
    }

    async fn close(self) {
        self.pool.close().await;
        self.db.drop().await;
    }
}

fn started(turn: &str) -> StartAttempt {
    StartAttempt::Started(turn.into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decision_event_resubmitted_is_reserved_once_and_injected_once_pg() {
    let pg = Pg::new().await;
    let event = pg.event().await;
    let fake = ports([started("discord:7:1"), started("discord:7:2")]);
    let (first, second) = tokio::join!(pg.attempt(&fake, event), pg.attempt(&fake, event));
    let third = pg.attempt(&fake, event).await;
    let mut outcomes = [first, second, third];
    outcomes.sort_by_key(|outcome| *outcome == FirstAttempt::AlreadyReserved);
    let started = FirstAttempt::Started {
        turn_id: "discord:7:1".into(),
    };
    assert_eq!(
        outcomes,
        [
            started,
            FirstAttempt::AlreadyReserved,
            FirstAttempt::AlreadyReserved
        ]
    );
    assert_eq!(fake.started.load(SeqCst), 1, "one injection for one event");
    let (state, normalized, ticket, turn) = pg.row(event).await;
    assert_eq!((state.as_str(), normalized), ("may_have_sent", false));
    assert_eq!(turn.as_deref(), Some("discord:7:1"));
    let metadata = serde_json::json!({"human_input": {"origin_id": format!("decision:{event}")}});
    let identity = InputOrigin::decision_identity(7, Some("decision"), Some(&metadata)).unwrap();
    assert_eq!(ticket, Some(identity.1));
    pg.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_start_answer_is_not_a_delivery_and_is_never_repeated_pg() {
    let pg = Pg::new().await;
    for (owner, answer) in [
        (false, started("discord:7:1")),
        (false, StartAttempt::Accepted("discord:7:1".into())),
        (true, started("discord:7:1")),
    ] {
        let idle = Ports {
            owner,
            ..ports([answer])
        };
        let event = pg.event().await;
        let outcome = pg.attempt(&idle, event).await;
        let turn_id = "discord:7:1".to_string();
        assert_eq!(outcome, FirstAttempt::Started { turn_id }, "owner={owner}");
        let (state, _, _, turn) = pg.row(event).await;
        assert_eq!(state, "may_have_sent", "a start alone proves no delivery");
        assert_eq!(turn.as_deref(), Some("discord:7:1"));
        assert_eq!(
            pg.attempt(&idle, event).await,
            FirstAttempt::AlreadyReserved
        );
        assert_eq!(
            (idle.started.load(SeqCst), idle.enqueued.load(SeqCst)),
            (1, 0)
        );
    }
    pg.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_only_a_confirmed_unsent_refusal_is_tried_once_more_pg() {
    let pg = Pg::new().await;
    let recovers = ports([
        StartAttempt::Unavailable("no session".into()),
        started("discord:7:2"),
    ]);
    let event = pg.event().await;
    let turn_id = "discord:7:2".to_string();
    assert_eq!(
        pg.attempt(&recovers, event).await,
        FirstAttempt::Started { turn_id }
    );
    assert_eq!(recovers.started.load(SeqCst), 2);
    let refuses = Ports {
        enqueue_refusal: Some("full"),
        hold: Some(ExternalHold::Busy),
        ..ports([])
    };
    let event = pg.event().await;
    let failed = FirstAttempt::Failed("queue_refused: full".into());
    assert_eq!(pg.attempt(&refuses, event).await, failed);
    assert_eq!(refuses.enqueued.load(SeqCst), 2);
    let (state, normalized, _, _) = pg.row(event).await;
    assert_eq!((state.as_str(), normalized), ("failed", true));
    let unproven = [
        (true, StartAttempt::Busy),
        (true, StartAttempt::Unavailable("owner error".into())),
        (false, StartAttempt::InvalidTarget("no such channel".into())),
    ];
    for (owner, refusal) in unproven {
        let fake = Ports {
            owner,
            ..ports([refusal])
        };
        let event = pg.event().await;
        let outcome = pg.attempt(&fake, event).await;
        assert!(matches!(outcome, FirstAttempt::Failed(_)), "{outcome:?}");
        assert_eq!(fake.started.load(SeqCst), 1);
        let (state, normalized, _, _) = pg.row(event).await;
        assert_eq!((state.as_str(), normalized), ("failed", false));
    }
    pg.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_unapproved_or_unready_event_reserves_and_sends_nothing_pg() {
    let pg = Pg::new().await;
    let fake = ports([]);
    let event = pg.event().await;
    let resolve = |_: &DecisionProvenance| async { Ok(&fake) };
    for (id, text) in [(event, "다른 문장"), (Uuid::new_v4(), TEXT)] {
        let outcome = first_attempt(&pg.pool, (id, text), resolve).await;
        assert_eq!(outcome.unwrap(), FirstAttempt::NotApproved);
    }
    let gone = |_: &DecisionProvenance| async {
        Err::<&Ports, _>(HumanInputError::RuntimeUnavailable("no runtime".into()))
    };
    let outcome = first_attempt(&pg.pool, (event, TEXT), gone).await;
    assert_eq!(outcome.unwrap(), FirstAttempt::Unready("no runtime".into()));
    assert_eq!(pg.row(event).await.0, "not_started");
    assert_eq!(fake.started.load(SeqCst) + fake.enqueued.load(SeqCst), 0);
    let denied =
        |_: &DecisionProvenance| async { Err::<&Ports, _>(HumanInputError::AuthorNotAllowed) };
    let outcome = first_attempt(&pg.pool, (event, TEXT), denied).await;
    assert_eq!(
        outcome.unwrap(),
        FirstAttempt::Failed("author_not_allowed".into())
    );
    pg.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_cold_thread_starts_once_with_the_approved_input_pg() {
    cold_thread_starts_once(8211000902, false).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn decision_reaches_a_thread_whose_idle_store_was_retired_pg() {
    cold_thread_starts_once(8211000903, true).await;
}

#[cfg(unix)]
#[test]
fn decision_reaches_a_live_thread_after_the_server_restarted_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::chat;
    use crate::services::chat::status::test_support::admit_child_thread;
    use crate::services::session_host::HostKind;
    use crate::services::session_host::registry::session_core_rig_tests::boot_config;

    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
    let parent = ChannelId::new(8211000901);
    let child = ChannelId::new(8211000904);
    let provider = ProviderKind::Claude;
    let core = FakeCore::start(HostKind::HerdrCore);
    let id = parent.to_string();
    let at = ("test-node", id.as_str(), &provider);
    let mut config = boot_config(at, core.kind(), &[&core]);
    let channels = &mut config.agents[0].channels;
    let mut binding = channels.get("claude").unwrap().clone();
    binding.workspace = Some(root.path().display().to_string());
    channels.insert("claude", binding);
    let _hosts = crate::config::session_hosts::force_config_for_test(&config).with_screen();
    crate::config_live_reload::install(config);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(core.thread_installer(at, &[]))
        .build()
        .unwrap();
    runtime.block_on(async {
        let pg = Pg::new().await;
        let _ready = admit_child_thread(parent, child, ClaudeTui);
        let previous =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
                pg.pool.clone(),
            ));
        let hash = &previous.token_hash;
        let mut owner = test_support::owner(&child.to_string());
        owner.discord_token_hash = hash.clone();
        owner.logical_key = provider.build_tmux_session_name(&format!("decision-agent-t{child}"));
        owner.runtime_root = root.path().display().to_string();
        let key =
            chat::adk_session::build_namespaced_session_key(hash, &provider, &owner.logical_key);
        let nonce = Uuid::new_v4().simple().to_string();
        let mut execution = test_support::record(&owner, &nonce, HostedState::Bound);
        test_support::seed_session_row_hashed(&pg.pool, &key, child.get(), hash, None).await;
        drop(core.take_over_stored(&pg.pool, &mut execution, &[]).await);
        drop(previous);
        let _boot = chat::runtime_store::allocate_and_publish_process_generation_for_tests(true);
        thread_starts_once(pg, parent, child, Some((&core, root.path()))).await;
    });
}

#[cfg(unix)]
async fn cold_thread_starts_once(child: u64, retired: bool) {
    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let pg = Pg::new().await;
    let parent = ChannelId::new(8211000901);
    let child = ChannelId::new(child);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(parent.get(), "test-node")],
    );
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::tui_o::channel_policy::BootChannels;
    use crate::services::tui_o::cutover::{intake_route::test_probe, test_override};
    let _boot = test_override::force_channels(&[(parent.get(), ClaudeTui)]).with_screen();
    let root = crate::config::runtime_root().unwrap();
    let (store, era) = crate::services::hosted_launch::o_store_for_test(&root, &[parent.get()]);
    store
        .open_channel(&era, parent.get())
        .unwrap()
        .unwrap()
        .set_binding_checkpoint(1)
        .unwrap();
    let _retired = retired.then(|| {
        use crate::services::session_host::surface_policy::VerifiedSurface;
        use crate::services::tui_o::store::InitOrigin;
        let guild = crate::domain::channel::ChannelInfo::thread_for_test(child.get(), parent.get());
        let surface = VerifiedSurface::from_discord_for_test(&guild, ClaudeTui).unwrap();
        let mut init = store.read_init(parent.get()).unwrap().unwrap();
        init.channel = child.get();
        init.policy_parent = Some(parent.get());
        let config = serde_json::from_value(serde_json::json!({
            "server": {}, "tui_o": {"writer": {"channels": [parent.get()]}},
            "agents": [{"id": "decision-agent", "name": "Decision", "channels": {
                "claude": {"id": parent.to_string(), "runtime": "tui"}}}],
        }))
        .unwrap();
        let scope = BootChannels::validate(&config)
            .unwrap()
            .init_scope_view_for_test();
        store
            .begin_era_as_for_test(&init, InitOrigin::Fresh, &scope, Some(&surface))
            .unwrap();
        let boot = || BootChannels::reboot_from_store_for_test(&config, &root).unwrap();
        let child_store = store.open_channel(&era, child.get()).unwrap().unwrap();
        test_override::bind_and_retire_child(&boot(), child_store);
        test_override::force_boot(boot()).with_screen()
    });
    let _intake = test_probe::answer_with(move |id| id == child.get() || id == parent.get());
    let _writer = crate::services::hosted_launch::force_writer_accepts(Some(true));
    use crate::services::hosted_admission::{Admission, force_for_test};
    let _admission = force_for_test(Admission::new(
        true,
        Some(root.join("hosted/admission-off")),
    ));
    thread_starts_once(pg, parent, child, None).await;
}

#[cfg(unix)]
async fn thread_starts_once(
    pg: Pg,
    parent: ChannelId,
    child: ChannelId,
    live: Option<(&FakeCore, &std::path::Path)>,
) {
    use super::super::inject::test_hook;
    use crate::services::chat::{
        self, status::ThreadTurnRuntime, terminal::relay_e2e::discord_mock,
    };

    let shared = crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(
        Some(pg.pool.clone()),
    );
    {
        let mut settings = shared.settings.write().await;
        settings.allowed_channel_ids = vec![parent.get()];
        settings.owner_user_id = Some(200);
    }
    let mock = discord_mock::DiscordMockState::new();
    mock.name_channel(parent.get(), "decision-agent");
    mock.add_thread(child.get(), parent.get());
    let (proxy, gateway, server) = discord_mock::start(mock).await;
    let ctx = discord_mock::serenity_context(proxy, gateway).await;
    chat::ready_gateway_for_test(&shared, ctx);
    shared.bot_connected.store(true, SeqCst);
    let registry = crate::services::chat::outbound::registry::new_registry();
    registry.register("claude".into(), shared).await;
    let provider = ProviderKind::Claude;
    let (observed, thread) = ThreadTurnRuntime::read(&registry, parent, &provider, child)
        .await
        .unwrap();
    assert_eq!(observed, Some(parent.get()));
    let text = "첫 줄  \r\n둘째 🙂\r끝 ";
    let event = crate::db::decisions::test_support::insert_event(
        &pg.pool,
        (EventKind::Opinion, child.get(), 200),
        text,
        "not_started",
    )
    .await;
    let _start = test_hook::start_without_gateway(child.get());
    let _parent_start = test_hook::start_without_gateway(parent.get());
    let attempt = || deliver_once(&registry, &pg.pool, (event, text), &provider, Some(&thread));
    if let Some((core, workspace)) = live {
        assert_eq!(
            attempt().await.unwrap(),
            FirstAttempt::Unready("thread_boot_unverified".into())
        );
        core.world().sessions[0].cwd = serde_json::json!(workspace);
    }
    let outcome = attempt().await.unwrap();
    let FirstAttempt::Started { turn_id } = outcome else {
        panic!("thread {child} start: {outcome:?}");
    };
    assert!(turn_id.starts_with(&format!("discord:{child}:")));
    assert_eq!(attempt().await.unwrap(), FirstAttempt::AlreadyReserved);
    assert_eq!(test_hook::started_inputs(child.get()), [text]);
    assert!(test_hook::started_inputs(parent.get()).is_empty());
    test_hook::clear(child.get());
    test_hook::clear(parent.get());
    let (state, normalized, _, turn) = pg.row(event).await;
    assert_eq!(
        (state.as_str(), normalized, turn),
        ("may_have_sent", false, Some(turn_id))
    );
    if live.is_some() {
        use chat::status::queue_texts;
        let next = crate::db::decisions::test_support::insert_event(
            &pg.pool,
            (EventKind::Selection, child.get(), 200),
            TEXT,
            "not_started",
        )
        .await;
        let send = || deliver_once(&registry, &pg.pool, (next, TEXT), &provider, Some(&thread));
        let queued = send().await.unwrap();
        assert!(
            matches!(queued, FirstAttempt::NormalWait { .. }),
            "{queued:?}"
        );
        assert_eq!(send().await.unwrap(), FirstAttempt::AlreadyReserved);
        assert_eq!(queue_texts(&thread.shared, child.get()).await, [TEXT]);
        assert!(queue_texts(&thread.shared, parent.get()).await.is_empty());
    }
    server.abort();
    pg.close().await;
}
