use super::*;
use crate::services::tui_o::ownership::OwnershipGate;
use std::pin::Pin;

struct Fixture {
    shared: Arc<SharedData>,
    channel: u64,
    message: u64,
    global: Arc<OwnershipGate>,
    local: Option<Arc<OwnershipGate>>,
    release: Arc<tokio::sync::Semaphore>,
    handles: Vec<host::ManagedWriterHandle>,
    discord: Discord,
    gateway_posts:
        crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock::DiscordMockState,
    effects: Arc<AtomicUsize>,
    checkpoints: Arc<AtomicUsize>,
}
impl Fixture {
    fn gateway_data(&self) -> crate::services::discord::Data {
        crate::services::discord::Data {
            shared: self.shared.clone(),
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        }
    }
    fn checkpoint(&self) -> Option<u64> {
        let id = serenity::ChannelId::new(self.channel);
        self.shared.last_message_ids.get(&id).map(|v| *v)
    }
    fn request(&self) -> IntakeRequest {
        IntakeRequest {
            intake_outbox_id: None,
            channel_id: serenity::ChannelId::new(self.channel),
            user_msg_id: serenity::MessageId::new(self.message),
            source_message_ids: vec![],
            request_owner: serenity::UserId::new(7),
            request_owner_name: "boot-user".into(),
            user_text: "one boot original".into(),
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            merge_consecutive: false,
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: Some(false),
            turn_kind: TurnKind::Foreground,
            prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
            preserve_on_cancel: true,
        }
    }
    async fn live(&self, provider: ProviderKind) -> Result<(), crate::services::discord::Error> {
        let checkpoint = self.checkpoints.clone();
        let deps = crate::services::discord::router::IntakeDeps {
            http: &self.discord.http,
            cache: None,
            ctx_for_chained_dispatch: None,
            shared: &self.shared,
            token: "test-token",
        };
        boot_probe::dispatch_boot_with_provider_for_tests(
            &deps,
            provider,
            self.request(),
            move || {
                checkpoint.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await
    }
    fn disk(&self) -> Vec<crate::services::turn_orchestrator::PendingQueueItem> {
        crate::services::turn_orchestrator::read_channel_queue(
            &self.shared.provider,
            &self.shared.token_hash,
            serenity::ChannelId::new(self.channel),
        )
        .unwrap()
        .map(|snapshot| snapshot.into_items())
        .unwrap_or_default()
    }
    fn assert_refused(&self) {
        assert_eq!(self.checkpoints.load(Ordering::SeqCst), 0);
        assert_eq!(self.effects.load(Ordering::SeqCst), 0);
        assert!(
            self.discord
                .posts
                .lock()
                .unwrap()
                .iter()
                .any(|body| body["content"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("⛔"))),
            "an actual Discord refusal ACK is recorded"
        );
    }
}

async fn assert_route_reason(
    message: u64,
    result: &str,
    reason: &str,
    dispatch: impl std::future::Future<Output = ()>,
) {
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let capture = tracing::subscriber::set_default(subscriber);
    dispatch.await;
    drop(capture);
    let evidence = std::fs::read_to_string(log.path()).unwrap();
    let route = format!("msg_id={message} stage=route ");
    let lines: Vec<_> = evidence
        .lines()
        .filter(|line| line.contains(&route))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    for field in [format!("result={result}"), format!("reason={reason}")] {
        assert!(
            lines[0].split_whitespace().any(|item| item == field),
            "missing {field} in {lines:?}"
        );
    }
}

fn assert_one_custody(f: &Fixture) {
    let disk = f.disk();
    assert_eq!(
        disk.len(),
        1,
        "one durable original, including after redelivery/recovery"
    );
    assert_eq!(disk[0].message_id, f.message);
    assert_eq!(disk[0].source_message_ids, vec![f.message]);
    assert_eq!(disk[0].text, f.request().user_text);
    assert_eq!(
        f.effects.load(Ordering::SeqCst),
        0,
        "the writer is still paused"
    );
    assert_eq!(
        f.checkpoint(),
        Some(f.message),
        "the actual gateway checkpoint follows its custody commit"
    );
}

async fn release_and_assert_one_effect(f: &Fixture) {
    run_once_when_ready(f).await;
    assert_eq!(f.checkpoint(), Some(f.message));
}

async fn run_once_when_ready(f: &Fixture) {
    f.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while f.effects.load(Ordering::SeqCst) == 0 || !f.disk().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("only the real readiness callback drains the saved original");
    assert!(host::channel_accepts(f.channel));
    assert_eq!(
        f.effects.load(Ordering::SeqCst),
        1,
        "one input effect after readiness"
    );
}

async fn during_preflight(change: impl Future<Output = ()>, intake: impl Future<Output = ()>) {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let pause = boot_probe::pause_boot_preflight_for_tests(entered.clone(), release.clone());
    tokio::pin!(intake);
    tokio::select! {
        () = &mut intake => panic!("gateway skipped the deferred writer admission"),
        () = entered.notified() => {}
    }
    change.await;
    release.add_permits(1);
    intake.await;
    drop(pause);
}

async fn change_owner(f: &Fixture, owner: Option<&str>) {
    use crate::services::cluster::intake_router_hook::owner_record;
    let mut tx = f.shared.pg_pool.as_ref().unwrap().begin().await.unwrap();
    let id = owner_record::OwnerIdentity::new("claude", &f.channel.to_string());
    owner_record::custody::lock(&mut tx, &id).await.unwrap();
    let current = owner_record::read_latest_owner_in_tx(&mut tx, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.owner_instance_id, "mac-a");
    assert_eq!(current.status, "active");
    match owner {
        Some("mac-a") => {}
        Some(target) => assert!(matches!(
            owner_record::transfer_owner_in_tx(&mut tx, &id, "mac-a", current.generation, target)
                .await
                .unwrap(),
            owner_record::TransferOutcome::Transferred { .. }
        )),
        None => {
            sqlx::query("UPDATE intake_session_owners SET status='released' WHERE provider='claude' AND raw_channel_id=$1 AND status='active' RETURNING generation")
                .bind(id.raw_channel_id()).fetch_one(&mut *tx).await.unwrap();
        }
    }
    tx.commit().await.unwrap();
}

async fn assert_no_custody(f: &Fixture) {
    assert!(f.discord.posts.lock().unwrap().is_empty());
    assert_eq!(f.effects.load(Ordering::SeqCst), 0);
    assert!(f.disk().is_empty());
    let mailbox =
        crate::services::discord::mailbox_snapshot(&f.shared, f.request().channel_id).await;
    assert!(!mailbox.holds_input());
    assert_eq!(mailbox.queue_depth(), 0);
}

async fn check_skill_custody(f: &Fixture, owner: Option<&str>, registered: bool) {
    use crate::services::discord::commands::slash_skill_for_test;
    change_owner(f, owner).await;
    let request = f.request();
    let before = f.checkpoint();
    let replies = slash_skill_for_test(
        &f.gateway_data(),
        request.channel_id,
        request.request_owner,
        f.gateway_posts.clone(),
        registered,
    )
    .await;
    let retry = replies
        .iter()
        .filter_map(|reply| reply["data"]["content"].as_str())
        .find(|text| text.contains("다시 실행"));
    if owner == Some("mac-a") {
        assert!(retry.is_none(), "{replies:?}");
        assert!(
            f.disk()
                .iter()
                .any(|item| item.text.contains("custody-check"))
        );
    } else {
        let retry = retry.expect("slash input has no catch-up source and needs a retry response");
        assert!(retry.contains("실행되지 않"));
        let private = serenity::MessageFlags::EPHEMERAL.bits();
        assert!(replies.iter().all(|reply| {
            reply["data"]["flags"]
                .as_u64()
                .is_some_and(|flags| flags & private != 0)
        }));
        assert_eq!(f.gateway_posts.post_count(f.channel, retry), 0);
        assert!(
            !f.gateway_posts
                .written_texts()
                .iter()
                .any(|text| text.starts_with("⛔"))
        );
        assert_eq!(f.checkpoint(), before);
        assert_no_custody(f).await;
    }
}

async fn scenario(
    test: &'static str,
    channel: u64,
    owner: &'static str,
    run: impl for<'a> FnOnce(&'a mut Fixture) -> Pin<Box<dyn Future<Output = ()> + 'a>>,
) {
    scenario_with(test, channel, owner, None, true, run).await;
}

fn enforce_intake_routing_on(instance: &str) -> [crate::config::TestEnvVarGuard; 2] {
    [
        crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "ADK_INTAKE_ROUTING_MODE",
            std::ffi::OsStr::new("enforce"),
        ),
        crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
            "AGENTDESK_INSTANCE_ID",
            std::ffi::OsStr::new(instance),
        ),
    ]
}

async fn scenario_with(
    test: &'static str,
    channel: u64,
    owner: &'static str,
    lock_timeout: Option<&str>,
    native: bool,
    run: impl for<'a> FnOnce(&'a mut Fixture) -> Pin<Box<dyn Future<Output = ()> + 'a>>,
) {
    provider_scenario(
        test,
        channel,
        None,
        (ProviderKind::Claude, &[owner]),
        lock_timeout,
        native,
        run,
    )
    .await;
}

async fn provider_scenario(
    test: &'static str,
    channel: u64,
    parent: Option<u64>,
    (provider, owners): (ProviderKind, &[&str]),
    lock_timeout: Option<&str>,
    native: bool,
    run: impl for<'a> FnOnce(&'a mut Fixture) -> Pin<Box<dyn Future<Output = ()> + 'a>>,
) {
    if !cutover::test_override::isolated_binding_case(&format!("{}::{test}", module_path!())) {
        return;
    }
    let root = crate::config::TestRuntimeRootGuard::new();
    let routing_mode = crate::config::TestEnvVarGuard::set_value_after_shared_test_env_lock(
        "ADK_INTAKE_ROUTING_MODE",
        std::ffi::OsStr::new("disabled"),
    );
    let config_path = root.path().join("isolated-boot.json");
    let policy = parent.unwrap_or(channel);
    let config = json!({
        "server": {},
        "cluster": {"enabled": true, "instance_id": "mac-a", "gateway_preferred_instance_id": "mac-a"},
        "agents": [{"id": "custody-agent", "name": "fixture", "channels": {(provider.as_str()): {"id": policy.to_string(), "runtime": "tui"}}}],
        "tui_o": {"writer": {"channels": [policy]}}
    });
    std::fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
    let config = serde_json::from_value(config).unwrap();
    let config_guard = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_CONFIG",
        &config_path,
    );
    let host_mapping = crate::config::session_hosts::force_for_test(Some("mac-a"), &[]);
    let db = TestPostgresDb::create().await;
    let migrated = db.connect_and_migrate().await;
    let pool = if let Some(lock_timeout) = lock_timeout {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect_with(
                (*migrated.connect_options())
                    .clone()
                    .options([("lock_timeout", lock_timeout)]),
            )
            .await
            .unwrap();
        migrated.close().await;
        pool
    } else {
        migrated
    };
    use crate::services::cluster::intake_router_hook::owner_record;
    let name = provider.as_str();
    for channel in parent.into_iter().chain([channel]) {
        if let Some(owner) = owners.first() {
            execution::tests::admission(&pool, name, channel, owner).await;
        }
        let id = owner_record::OwnerIdentity::new(name, &channel.to_string());
        for (generation, pair) in owners.windows(2).enumerate() {
            let mut tx = pool.begin().await.unwrap();
            owner_record::custody::lock(&mut tx, &id).await.unwrap();
            assert!(matches!(
                owner_record::transfer_owner_in_tx(
                    &mut tx,
                    &id,
                    pair[0],
                    generation as i64,
                    pair[1]
                )
                .await
                .unwrap(),
                owner_record::TransferOutcome::Transferred { .. }
            ));
            tx.commit().await.unwrap();
        }
    }
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, root.path())
        .unwrap()
        .unwrap();
    let boot = BootChannels::validate(&config).unwrap();
    let surface = parent.map(|parent| {
        use crate::services::session_host::surface_policy::VerifiedSurface;
        let thread = serde_json::from_value(json!({
            "id":channel.to_string(), "parent_id":parent.to_string(), "type":11, "name":"thread"
        }))
        .unwrap();
        VerifiedSurface::from_discord_for_test(&thread, boot.kind(parent).unwrap()).unwrap()
    });
    store
        .begin_era_as_for_test(
            &Initialized {
                initial_binding_seq: None,
                policy_parent: parent,
                channel,
                sources: vec![],
                initial_anchor: 100,
                build_digest: "boot-more-test".into(),
                at: chrono::Utc::now(),
            },
            Default::default(),
            &boot.init_scope_view_for_test(),
            surface.as_ref(),
        )
        .unwrap();
    let selection = if provider == ProviderKind::Codex {
        crate::services::tui_o::channel_policy::install(&config).unwrap();
        None
    } else {
        let boot = if parent.is_some() || owners.is_empty() {
            BootChannels::reboot_from_store_for_test(&config, root.path()).unwrap()
        } else {
            boot
        };
        Some(cutover::test_override::force_boot(boot))
    };
    assert_eq!(cutover::writer_policy_channel(channel), policy);
    let result = execution::read(&pool, name, channel, "mac-a").await;
    let local = result
        .as_ref()
        .ok()
        .and_then(|permit| permit.as_ref())
        .map(|p| p.gate());
    let snapshot = cutover::boot_snapshot().unwrap();
    match result {
        Ok(Some(permit)) => snapshot.install_execution(channel, Some(Ok(permit))),
        Err(reason) => snapshot.install_execution(channel, Some(Err(reason))),
        Ok(None) => assert!(owners.is_empty()),
    }
    let global = crate::services::tui_o::ownership::gate(name);
    global.acquired();
    if let Some(local) = &local {
        assert!(!Arc::ptr_eq(local, &global));
        assert!(local.current().epoch().is_some());
    }
    let (registry, shared) = runtime(&pool, provider.clone(), channel, "gateway").await;
    if native {
        #[cfg(unix)]
        native_boot(&shared);
    }
    use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock;
    let gateway_posts = discord_mock::DiscordMockState::new();
    gateway_posts.allow_guild_channel(policy, BOOT_GATEWAY);
    if let Some(parent) = parent {
        gateway_posts.add_thread(channel, parent);
    }
    let (proxy, gateway, server) = discord_mock::start(gateway_posts.clone()).await;
    let context = crate::services::discord::test_fixtures::gateway_context_for_test(
        Arc::new(
            serenity::HttpBuilder::new("test-token")
                .client(adk_runtime::services::discord_http::build_discord_reqwest_client())
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        ),
        gateway,
    )
    .await;
    assert!(shared.http.cached_serenity_ctx.set(context).is_ok());
    let discord = Discord::new().await;
    let ready = host::process_readiness();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    struct Release(Arc<tokio::sync::Semaphore>);
    impl Drop for Release {
        fn drop(&mut self) {
            self.0.add_permits(1);
        }
    }
    let release_on_panic = Release(release.clone());
    let parts = parts_with_rest(&shared, &provider, None, Some(discord.http.clone()));
    let handles = host::start_managed(
        ShadowProvider::parse(name).unwrap(),
        true,
        cutover::boot_ownership()
            .into_iter()
            .filter(|(id, _, _)| *id == channel)
            .collect(),
        || host::HostParts {
            io: Arc::new(Paused {
                io: parts.io,
                entered: entered.clone(),
                release: release.clone(),
                once: AtomicBool::new(false),
            }),
            runtime_root: parts.runtime_root,
            gate: parts.gate,
            readiness: ready.clone(),
        },
    );
    if local.is_some() || owners.is_empty() {
        assert_eq!(handles.len(), 1);
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        assert!(!ready.accepts(channel));
    } else {
        assert!(
            handles.is_empty(),
            "remote PG owner cannot start a local host"
        );
    }
    let effects = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(tokio::sync::Notify::new());
    let effect_probe =
        boot_probe::boot_input_effect_probe_for_tests(effects.clone(), completed.clone());
    let pane_probe = crate::services::discord::router::set_hosted_tui_promote_busy_for_tests(false);
    let mut f = Fixture {
        shared,
        channel,
        message: ((chrono::Utc::now().timestamp_millis() as u64 - 1_420_070_400_000) << 22) | 1,
        global,
        local,
        release,
        handles,
        discord,
        gateway_posts,
        effects,
        checkpoints: Arc::new(AtomicUsize::new(0)),
    };
    run(&mut f).await;
    f.release.add_permits(1);
    for handle in f.handles.drain(..) {
        handle.stop_and_join().await.unwrap();
    }
    server.abort();
    drop((
        pane_probe,
        effect_probe,
        selection,
        host_mapping,
        routing_mode,
        config_guard,
        release_on_panic,
        registry,
    ));
    pool.close().await;
}

async fn first_after_clear(f: &mut Fixture) {
    use crate::db::dispatched_sessions::hosted_execution::{
        self as hosted, test_support as fixture,
    };
    use crate::services::discord::runtime_bootstrap::owner_execution;
    let provider = &f.shared.provider;
    let pool = f.shared.pg_pool.as_ref().unwrap();
    let mut owner = fixture::owner(&f.channel.to_string());
    owner.provider = provider.as_str().into();
    owner.owner_node = "mac-a".into();
    let mut bound = fixture::record(&owner, "before-clear", hosted::HostedState::Bound);
    bound.location.as_mut().unwrap().execution_node = owner.owner_node.clone();
    bound.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
    fixture::insert_session(pool, &bound).await;
    owner_execution::refresh(provider, Some(pool)).await;
    let rows = hosted::load_channel_hosted_executions_pg(
        pool,
        provider.as_str(),
        fixture::TOKEN,
        &[f.channel],
    )
    .await;
    let hosted::HostedLookup::Found(row) = &rows[&f.channel] else {
        panic!("missing session")
    };
    assert_eq!(
        hosted::retire_pg(pool, row, &owner, &bound.execution_nonce)
            .await
            .unwrap(),
        hosted::HostedCasOutcome::Written
    );
    owner_execution::refresh(provider, Some(pool)).await;
    f.live(provider.clone()).await.unwrap();
    assert!(f.discord.posts.lock().unwrap().is_empty());
    assert_eq!(f.effects.load(Ordering::SeqCst), 0);
    assert_eq!(f.disk().len(), 1);
    assert_eq!(f.disk()[0].message_id, f.message);
    run_once_when_ready(f).await;
    assert_eq!(f.checkpoints.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn i9307_codex_first_input_after_return_and_clear_runs_once_pg() {
    provider_scenario(
        "i9307_codex_first_input_after_return_and_clear_runs_once_pg",
        crate::services::codex_tui::canary::CANARY_CHANNEL,
        None,
        (ProviderKind::Codex, &["mac-a", "mac-b", "mac-a"]),
        None,
        true,
        |f| Box::pin(first_after_clear(f)),
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn i9307_claude_first_input_after_clear_runs_once_with_or_without_move_pg() {
    const CASE: &str = "i9307_claude_first_input_after_clear_runs_once_with_or_without_move_pg";
    if !cutover::test_override::isolated_binding_case(&format!("{}::{CASE}", module_path!())) {
        return;
    }
    let moved = &["mac-a", "mac-b", "mac-a"][..];
    for (channel, parent, owners) in [
        (73_369_591, None, moved),
        (73_369_592, None, &[][..]),
        (73_369_593, Some(73_369_594), moved),
    ] {
        provider_scenario(
            CASE,
            channel,
            parent,
            (ProviderKind::Claude, owners),
            None,
            true,
            |f| Box::pin(first_after_clear(f)),
        )
        .await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_lease_lost_refuses_live_without_custody_or_checkpoint_pg() {
    scenario(
        "writer_boot_lease_lost_refuses_live_without_custody_or_checkpoint_pg",
        73_369_521,
        "mac-a",
        |f| {
            Box::pin(async move {
                f.global.lost();
                assert_route_reason(f.message, "writer_blocked", "gateway_lost", async {
                    f.live(ProviderKind::Claude).await.unwrap();
                })
                .await;
                f.assert_refused();
                assert!(f.disk().is_empty());
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_provider_mismatch_refuses_live_without_custody_or_checkpoint_pg() {
    scenario(
        "writer_boot_provider_mismatch_refuses_live_without_custody_or_checkpoint_pg",
        73_369_523,
        "mac-a",
        |f| {
            Box::pin(async move {
                let other = crate::services::tui_o::ownership::gate("codex");
                other.acquired();
                f.live(ProviderKind::Codex).await.unwrap();
                f.assert_refused();
                let posts = f.discord.posts.lock().unwrap();
                let notice = posts[0]["content"].as_str().unwrap();
                assert_eq!(notice.lines().count(), 1);
                assert!(!notice.contains(&f.channel.to_string()));
                assert!(
                    !notice.contains("writer")
                        && !notice.contains("turn")
                        && !notice.contains("provider")
                );
                assert!(f.disk().is_empty());
                other.lost();
            })
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn writer_boot_failed_custody_sends_refusal_and_keeps_checkpoint_pg() {
    scenario(
        "writer_boot_failed_custody_sends_refusal_and_keeps_checkpoint_pg",
        73_369_524,
        "mac-a",
        |f| {
            Box::pin(async move {
                let path =
                    crate::services::discord::input_queue_path_for_test(&f.shared, f.channel);
                std::fs::create_dir_all(&path).unwrap();
                for refused in 1..=2 {
                    assert!(f.live(ProviderKind::Claude).await.is_err());
                    assert_eq!(f.checkpoints.load(Ordering::SeqCst), 0);
                    assert_eq!(f.effects.load(Ordering::SeqCst), 0);
                    let posts = f.discord.posts.lock().unwrap().clone();
                    assert_eq!(posts.len(), refused, "{posts:?}");
                    let notice = posts[refused - 1]["content"].as_str().unwrap();
                    assert!(
                        notice.contains("실행하지 않았") && notice.contains("다시 보내 주세요"),
                        "the sender learns the input did not run and when to resend: {notice}"
                    );
                    f.release.add_permits(1);
                    tokio::time::timeout(Duration::from_secs(5), async {
                        while !host::channel_accepts(f.channel) {
                            tokio::task::yield_now().await;
                        }
                    })
                    .await
                    .expect("the writer accepts the channel");
                    f.message += 1;
                }
                std::fs::remove_dir(path).unwrap();
                assert!(f.disk().is_empty());
            })
        },
    )
    .await;
}

#[path = "boot_input_gateway_tests.rs"]
mod boot_input_gateway_tests;
#[path = "boot_input_race_tests.rs"]
mod race_tests;

#[path = "boot_input_owner_ready_tests.rs"]
mod boot_input_owner_ready_tests;

#[path = "boot_input_placement_tests.rs"]
mod boot_input_placement_tests;

#[path = "owner_change_output_tests.rs"]
mod owner_change;

#[tokio::test]
async fn i9307_owner_change_thread_posts_once_on_each_return_pg() {
    const CASE: &str = "i9307_owner_change_thread_posts_once_on_each_return_pg";
    if !cutover::test_override::isolated_binding_case(&format!("{}::{CASE}", module_path!())) {
        return;
    }
    for (provider, parent) in [
        (ProviderKind::Claude, 73369940),
        (ProviderKind::Codex, 73369942),
    ] {
        provider_scenario(
            CASE,
            parent + 1,
            Some(parent),
            (provider, &[]),
            None,
            false,
            |f| Box::pin(owner_change::returns(f, parent)),
        )
        .await;
    }
}
