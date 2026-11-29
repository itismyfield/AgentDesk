// Tenure gate tests, included into `gateway_lease::tests` so their paths stay in that module.

use crate::services::discord::catch_up::classification_order_tests::injected_catch_up_tests as sweep;
use crate::services::discord::catch_up::tenure_gate;

fn idle_shard_manager() -> Arc<serenity::gateway::ShardManager> {
    let (shard_manager, _) =
        serenity::gateway::ShardManager::new(serenity::gateway::ShardManagerOptions {
            data: Arc::new(serenity::prelude::RwLock::new(
                serenity::prelude::TypeMap::new(),
            )),
            event_handlers: vec![],
            raw_event_handlers: vec![],
            framework: Arc::new(std::sync::OnceLock::new()),
            shard_index: 0,
            shard_init: 0,
            shard_total: 1,
            ws_url: Arc::new(tokio::sync::Mutex::new("ws://127.0.0.1:1".into())),
            cache: Arc::new(serenity::Cache::new()),
            http: Arc::new(serenity::Http::new("unused-token")),
            intents: serenity::GatewayIntents::empty(),
            presence: None,
        });
    shard_manager
}

async fn set_preferred(pool: &sqlx::PgPool, status: &str, heartbeat_secs: i64, waiting: &[&str]) {
    sqlx::query(
        "INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,capabilities)
         VALUES ('tenure-preferred',$1,NOW()-make_interval(secs => $2),$3)
         ON CONFLICT (instance_id) DO UPDATE SET status=EXCLUDED.status,
           last_heartbeat_at=EXCLUDED.last_heartbeat_at, capabilities=EXCLUDED.capabilities",
    )
    .bind(status)
    .bind(heartbeat_secs as f64)
    .bind(json!({"discord_gateway": {"waiting_providers": waiting}}))
    .execute(pool)
    .await
    .unwrap();
}

/// An armed non-preferred tenure: lease taken for `provider` and the keepalive owns its gate.
fn armed_tenure(shared: &SharedData, provider: &ProviderKind) {
    tenure_gate::begin(shared, Some("tenure-preferred"));
    crate::services::tui_o::ownership::gate(provider.as_str()).acquired();
    tenure_gate::armed(shared);
}

/// The real hand-back order: release closes the gate, then the self-fence persists the queue.
async fn hand_back(shared: &Arc<SharedData>, provider: &ProviderKind, channel: u64) -> String {
    let gate = crate::services::tui_o::ownership::gate(provider.as_str());
    release_gateway(&gate, async {}).await;
    self_fence_gateway(shared, provider, &idle_shard_manager()).await;
    let file = crate::services::discord::runtime_store::discord_pending_queue_root()
        .expect("queue root")
        .join(provider.as_str())
        .join(&shared.token_hash)
        .join(format!("{channel}.json"));
    std::fs::read_to_string(file).unwrap_or_default()
}

/// One deploy restart: P's heartbeat passes the 30 s TTL (the GC already stored it offline), N's
/// first sweep runs, P re-registers and asks back, N hands back. No catch-up item is persisted.
#[tokio::test(flavor = "current_thread")]
async fn preferred_restart_crossing_heartbeat_ttl_leaves_no_catch_up_residue_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let (provider, channel) = (ProviderKind::Grok, serenity::ChannelId::new(8_518_101));
    set_preferred(&pool, "offline", 45, &[]).await;
    armed_tenure(&shared, &provider);
    let (message, queued) =
        sweep::history_sweep_for_tests(root.path(), &shared, &provider, channel).await;
    set_preferred(&pool, "online", 0, &["grok"]).await;
    let asked_back = !tenure_gate::sweep_allowed(&shared, &provider).await;
    let persisted = hand_back(&shared, &provider, channel.get()).await;
    pool.close().await;
    fixture.drop().await;
    assert!(
        root.path().join("restart_pending").exists(),
        "premise: the self-fence ran"
    );
    assert_eq!(
        (
            queued,
            asked_back,
            persisted.contains(&message.get().to_string())
        ),
        (Vec::new(), true, false)
    );
}

/// Each case is a fresh tenure. Settles: P silent for T, or T without a waiter. Holds: P past the
/// TTL but under T (stored offline by the GC), P waiting, an unreadable pool, a closed gate.
#[tokio::test(flavor = "current_thread")]
async fn fresh_tenures_settle_only_for_a_refused_or_offline_preferred_node_pg() {
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Unsupported("tenure-settle".into());
    let waited = tenure_gate::SETTLE_AFTER + Duration::from_secs(1);
    let mut observed = Vec::new();
    for (status, heartbeat, waiting, age) in [
        ("online", 5, &[][..], waited),
        ("online", 200, &[][..], Duration::ZERO),
        ("offline", 45, &[][..], Duration::ZERO),
        ("online", 5, &["tenure-settle"][..], waited),
    ] {
        set_preferred(&pool, status, heartbeat, waiting).await;
        tenure_gate::begin(&shared, Some("tenure-preferred"));
        tenure_gate::age_for_test(&shared, age);
        observed.push(tenure_gate::sweep_allowed(&shared, &provider).await);
    }
    set_preferred(&pool, "online", 200, &[]).await;
    armed_tenure(&shared, &provider);
    let open = tenure_gate::sweep_allowed(&shared, &provider).await;
    crate::services::tui_o::ownership::gate(provider.as_str()).close();
    observed.push(open && !tenure_gate::sweep_allowed(&shared, &provider).await);
    pool.close().await;
    tenure_gate::begin(&shared, Some("tenure-preferred"));
    tenure_gate::age_for_test(&shared, waited);
    observed.push(!tenure_gate::sweep_allowed(&shared, &provider).await);
    fixture.drop().await;
    assert_eq!(observed, [true, true, false, false, true, true]);
}

/// A brief tenure (P online, not yet asking) hands back through release and self-fence: the live
/// input is persisted, no catch-up item is.
#[tokio::test(flavor = "current_thread")]
async fn brief_tenure_self_fence_persists_no_catch_up_item_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let (provider, channel) = (ProviderKind::Qwen, serenity::ChannelId::new(8_518_111));
    set_preferred(&pool, "online", 5, &[]).await;
    armed_tenure(&shared, &provider);
    let (message, _) =
        sweep::history_sweep_for_tests(root.path(), &shared, &provider, channel).await;
    let live = serenity::MessageId::new(message.get() + 7);
    let intervention = sweep::live_intervention_for_tests(live);
    crate::services::discord::mailbox_enqueue_intervention(
        &shared,
        &provider,
        channel,
        intervention,
    )
    .await;
    let persisted = hand_back(&shared, &provider, channel.get()).await;
    pool.close().await;
    fixture.drop().await;
    let has = |id: u64| persisted.contains(&id.to_string());
    assert_eq!(
        (has(message.get()), has(live.get())),
        (false, true),
        "{persisted}"
    );
}

/// A settle answer read while PG was held does not open the tenure a restart or a closed gate left.
#[tokio::test(flavor = "current_thread")]
async fn stale_settle_answer_does_not_open_a_restarted_or_closed_tenure_pg() {
    let fixture = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let provider = ProviderKind::Unsupported("tenure-stale".into());
    set_preferred(&pool, "online", 200, &[]).await;
    let mut observed = Vec::new();
    for close in [false, true] {
        armed_tenure(&shared, &provider);
        let mut held = pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE worker_nodes IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *held)
            .await
            .unwrap();
        let (s, p) = (shared.clone(), provider.clone());
        let pending = tokio::spawn(async move { tenure_gate::sweep_allowed(&s, &p).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        if close {
            crate::services::tui_o::ownership::gate(provider.as_str()).close();
        } else {
            tenure_gate::restart(&shared);
        }
        held.rollback().await.unwrap();
        observed.push(pending.await.unwrap());
    }
    // Control: the same row settles an untouched fresh tenure.
    armed_tenure(&shared, &provider);
    observed.push(tenure_gate::sweep_allowed(&shared, &provider).await);
    pool.close().await;
    fixture.drop().await;
    assert_eq!(observed, [false, false, true]);
}
