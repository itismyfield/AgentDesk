use super::*;
use crate::services::tui_o::cutover::intake_route::{IntakeRoute, for_input_placement};

#[cfg(unix)]
#[path = "park_missing_tests.rs"]
mod park_missing_tests;
#[cfg(unix)]
#[path = "thread_child_retirement_tests.rs"]
mod thread_child_retirement_tests;
#[cfg(unix)]
#[path = "thread_child_tests.rs"]
mod thread_child_tests;

async fn closed_pool() -> sqlx::PgPool {
    let pool = sqlx::PgPool::connect_lazy("postgres://invalid@127.0.0.1:1/unused").unwrap();
    pool.close().await;
    pool
}

#[cfg(unix)]
async fn assert_released_on_boot(shared: &SharedData, config: &crate::config::Config, id: u64) {
    use crate::services::chat::external_sessions::binding;
    let root = crate::config::runtime_root().unwrap();
    let boot = BootChannels::reboot_from_store_for_test(config, &root).unwrap();
    let _boot = cutover::test_override::force_boot(boot.clone());
    let pool = shared.pg_pool.as_ref().unwrap();
    binding::retire_released(pool).await.unwrap();
    crate::services::chat::recovery::boot::owner_execution::prepare(&shared.provider, Some(pool))
        .await;
    assert!(boot.child_retired(id));
    assert!(boot.execution(id).is_none());
}

#[cfg(unix)]
const BOOT_GATEWAY: &str = "boot-gateway";

#[cfg(unix)]
async fn gateway_context(shared: &SharedData, channel: u64) -> tokio::task::JoinHandle<()> {
    use crate::services::chat::terminal::relay_e2e::discord_mock;
    let state = discord_mock::DiscordMockState::new();
    state.allow_guild_channel(channel, BOOT_GATEWAY);
    let (proxy, gateway, server) = discord_mock::start(state).await;
    let context = discord_mock::serenity_context(proxy, gateway).await;
    assert!(
        shared
            .http
            .gateway
            .set(crate::services::chat::outbound::bot_http::connection(
                context
            ))
            .is_ok()
    );
    server
}

#[cfg(unix)]
async fn unregistered_gateway(
    pool: &sqlx::PgPool,
    registry: &Arc<status::HealthRegistry>,
    channel: u64,
) -> Arc<SharedData> {
    let mut shared =
        crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(Some(
            pool.clone(),
        ));
    let data = Arc::get_mut(&mut shared).unwrap();
    data.provider = ProviderKind::Claude;
    data.health_registry = Arc::downgrade(registry);
    shared.settings.write().await.allowed_channel_ids = vec![channel];
    shared
        .http
        .cached_bot_token
        .set("test-token".into())
        .unwrap();
    shared
}

#[cfg(unix)]
#[tokio::test]
async fn owner_cleanup_gateway_starts_unmanaged_writer_after_first_prepare_failure_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_gateway_starts_unmanaged_writer_after_first_prepare_failure_pg"
    )) {
        return;
    }
    use crate::services::tui_o::channel_policy::Adoption;
    use crate::services::tui_o::store::{Initialized, OStore, StoreConfig};
    let root = crate::config::runtime_root().unwrap();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 73369496;
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &root)
        .unwrap()
        .unwrap();
    store
        .begin_fixture_era(&[channel], chrono::Utc::now(), |channel| {
            Ok(Initialized {
                initial_binding_seq: None,
                policy_parent: None,
                channel,
                sources: vec![],
                initial_anchor: 100,
                build_digest: "test".into(),
                at: chrono::Utc::now(),
            })
        })
        .unwrap();
    let config = serde_json::from_value(json!({"server":{},"cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"custody-agent","name":"fixture","channels":{"claude":{"id":channel.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[channel]}}})).unwrap();
    let _selected = cutover::test_override::force_boot(
        BootChannels::validate(&config)
            .unwrap()
            .adopted(Adoption::Committed),
    );
    let snapshot = cutover::boot_snapshot().unwrap();
    let (registry, shared) = runtime(&pool, ProviderKind::Claude, channel, "gateway").await;
    let server = gateway_context(&shared, channel).await;
    let gate = crate::services::tui_o::ownership::gate("claude");
    gate.acquired();
    let ready = host::process_readiness();
    let config = TuiOConfig::default();
    let broken = closed_pool().await;
    crate::services::chat::recovery::boot::owner_execution::prepare(
        &ProviderKind::Claude,
        Some(&broken),
    )
    .await;
    assert!(snapshot.execution(channel).unwrap().permit.is_err());
    spawn(&shared, &ProviderKind::Claude, None, true);
    assert!(!ready.is_hosted(channel));
    assert!(matches!(
        for_input_placement("claude", channel).await,
        IntakeRoute::Hold(_)
    ));
    let (_broken_registry, broken_shared) =
        runtime(&broken, ProviderKind::Claude, channel, "gateway").await;
    assert!(
        broken_shared
            .http
            .gateway
            .set(crate::services::chat::outbound::bot_http::connection(
                crate::services::chat::outbound::bot_http::context(&shared.http)
                    .unwrap()
                    .clone()
            ))
            .is_ok()
    );
    crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
        &broken_shared,
        &ProviderKind::Claude,
        Some(&config),
    )
    .await;
    assert!(
        !ready.is_hosted(channel),
        "a temporary observation cannot start the skipped unmanaged host"
    );
    assert!(matches!(
        for_input_placement("claude", channel).await,
        IntakeRoute::Hold(_)
    ));
    crate::services::chat::recovery::boot::owner_execution::refresh(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    assert!(snapshot.execution(channel).is_none());
    gate.uncertain_for_test();
    crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
        &shared,
        &ProviderKind::Claude,
        Some(&config),
    )
    .await;
    assert!(
        !ready.is_hosted(channel),
        "Unknown lease cannot start a host"
    );
    gate.lost();
    crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
        &shared,
        &ProviderKind::Claude,
        Some(&config),
    )
    .await;
    assert!(!ready.is_hosted(channel), "Lost lease cannot start a host");
    gate.acquired();
    for role in ["worker", "standby"] {
        let (_registry, other) = runtime(&pool, ProviderKind::Claude, channel, role).await;
        crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
            &other,
            &ProviderKind::Claude,
            Some(&config),
        )
        .await;
        assert!(
            !ready.is_hosted(channel),
            "{role} cannot start an unmanaged host"
        );
    }
    {
        let (ambiguous, first) = runtime(&pool, ProviderKind::Claude, channel, "gateway").await;
        let second = unregistered_gateway(&pool, &ambiguous, channel).await;
        ambiguous.register("claude".into(), second.clone()).await;
        for candidate in [&first, &second] {
            crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
                candidate,
                &ProviderKind::Claude,
                Some(&config),
            )
            .await;
            assert!(
                !ready.is_hosted(channel),
                "ambiguous gateway runtimes cannot start an unmanaged host"
            );
        }
    }
    let unregistered = unregistered_gateway(&pool, &registry, channel).await;
    crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
        &unregistered,
        &ProviderKind::Claude,
        Some(&config),
    )
    .await;
    assert!(
        !ready.is_hosted(channel),
        "an unregistered runtime cannot use another runtime's gateway registration"
    );
    for (name, flag) in [
        ("shutting_down", &shared.restart.shutting_down),
        ("restart_pending", &shared.restart.restart_pending),
    ] {
        flag.store(true, Ordering::SeqCst);
        crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
            &shared,
            &ProviderKind::Claude,
            Some(&config),
        )
        .await;
        assert!(
            !ready.is_hosted(channel),
            "{name} cannot start an unmanaged host"
        );
        flag.store(false, Ordering::SeqCst);
    }
    shared.settings.write().await.allowed_channel_ids = vec![channel + 1];
    crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
        &shared,
        &ProviderKind::Claude,
        Some(&config),
    )
    .await;
    assert!(
        !ready.is_hosted(channel),
        "a gateway cannot start a channel outside its allowlist"
    );
    shared.settings.write().await.allowed_channel_ids = vec![channel];
    crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
        &shared,
        &ProviderKind::Claude,
        None,
    )
    .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while for_input_placement("claude", channel).await != IntakeRoute::Gateway {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("live input must resume after the gateway starts the skipped writer");
    let hosted = ready
        .hosted_by(channel)
        .expect("the recovered writer exists");
    for _ in 0..2 {
        crate::services::chat::recovery::boot::owner_cleanup::refresh_writers(
            &shared,
            &ProviderKind::Claude,
            Some(&config),
        )
        .await;
        assert_eq!(ready.hosted_by(channel), Some(hosted));
        assert_eq!(
            for_input_placement("claude", channel).await,
            IntakeRoute::Gateway
        );
    }
    server.abort();
    pool.close().await;
}

#[tokio::test]
async fn owner_host_resident_refresh_keeps_admission_during_slow_post_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_host_resident_refresh_keeps_admission_during_slow_post_pg"
    )) {
        return;
    }
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 73369490;
    let _selected = select(&ProviderKind::Claude, channel, "mac-b", "mac-a");
    let delivery = execution::tests::admission(&pool, "claude", channel, "mac-b").await;
    let snapshot = cutover::boot_snapshot().unwrap();
    let permit = execution::read(&pool, "claude", channel, "mac-b")
        .await
        .unwrap()
        .unwrap();
    let gate = permit.gate();
    snapshot.install_execution(channel, Some(Ok(permit)));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let discord = Discord::with_hold(Some((entered.clone(), release.clone()))).await;
    let (_registry, shared) = runtime(&pool, ProviderKind::Claude, channel, "standby").await;
    let ready = host::process_readiness();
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
        false,
        cutover::boot_ownership(),
        || prepared,
    );
    assert_eq!(handles.len(), 1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready.accepts(channel) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let hosted = ready.hosted_by(channel).unwrap();
    let original = origin(&pool, "claude", channel, "mac-b", delivery).await;
    snapshot.install_execution(
        channel,
        Some(Ok(execution::read(&pool, "claude", channel, "mac-b")
            .await
            .unwrap()
            .unwrap())),
    );
    let port = io.port_for(channel).await.unwrap();
    let first_port = port.clone();
    let first_origin = original.clone();
    let post = tokio::spawn(async move {
        first_port
            .post_origin(channel, "first".into(), Some(first_origin.seal("first")))
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert_eq!(discord.posts.lock().unwrap().len(), 1);
    crate::services::chat::recovery::boot::owner_execution::refresh(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    let observed = snapshot.execution(channel).unwrap().permit.unwrap();
    assert!(Arc::ptr_eq(&gate, &observed.gate()));
    assert!(ready.accepts(channel));
    assert_eq!(ready.hosted_by(channel), Some(hosted));
    assert_eq!(
        for_input_placement("claude", channel).await,
        IntakeRoute::Gateway
    );
    use sqlx::Connection;
    let mut probe = sqlx::PgConnection::connect(&db.database_url).await.unwrap();
    let available: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(observed.identity.advisory_key())
        .fetch_one(&mut probe)
        .await
        .unwrap();
    assert!(!available, "raw POST must still hold custody after refresh");
    probe.close().await.unwrap();
    release.add_permits(1);
    assert!(matches!(post.await.unwrap(), PostOutcome::Created(_)));
    crate::services::chat::recovery::boot::owner_execution::refresh(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    let recovered = snapshot.execution(channel).unwrap().permit.unwrap();
    assert!(
        Arc::ptr_eq(&gate, &recovered.gate()),
        "the same tuple must resume the actor's original gate"
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready.accepts(channel) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the existing actor must publish resumed readiness");
    assert_eq!(ready.hosted_by(channel), Some(hosted));
    assert_eq!(
        for_input_placement("claude", channel).await,
        IntakeRoute::Gateway,
        "the same verified permit must readmit live input"
    );
    assert!(matches!(
        port.post_origin(channel, "second".into(), Some(original.seal("second")))
            .await,
        PostOutcome::Created(_)
    ));
    assert_eq!(discord.posts.lock().unwrap().len(), 2);
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE intake_session_owners SET status='superseded' WHERE provider='claude' AND raw_channel_id=$1 AND status='active'").bind(channel.to_string()).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO intake_session_owners(provider,raw_channel_id,owner_instance_id,generation,status) VALUES('claude',$1,'mac-b',1,'active')").bind(channel.to_string()).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    crate::services::chat::recovery::boot::owner_execution::refresh(
        &ProviderKind::Claude,
        Some(&pool),
    )
    .await;
    assert!(
        !ready.is_hosted(channel),
        "a changed identity must stop the old host and return its claim"
    );
    assert!(matches!(
        port.post_origin(channel, "stale".into(), Some(original.seal("stale")))
            .await,
        PostOutcome::Withheld(_)
    ));
    assert_eq!(discord.posts.lock().unwrap().len(), 2);
    handles.pop().unwrap().stop_and_join().await.unwrap();
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_refresh_unmanaged_resident_readmits_after_transient_pg_failure_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_refresh_unmanaged_resident_readmits_after_transient_pg_failure_pg"
    )) {
        return;
    }
    use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, custody};
    use crate::services::tui_o::channel_policy::Adoption;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 73369493;
    let config = serde_json::from_value(json!({"server":{},"cluster":{"enabled":true,"instance_id":"mac-a","gateway_preferred_instance_id":"mac-a"},
        "agents":[{"id":"custody-agent","name":"fixture","channels":{"claude":{"id":channel.to_string(),"runtime":"tui"}}}],
        "tui_o":{"writer":{"channels":[channel]}}})).unwrap();
    let _selected = cutover::test_override::force_boot(
        BootChannels::validate(&config)
            .unwrap()
            .adopted(Adoption::Pending),
    );
    let snapshot = cutover::boot_snapshot().unwrap();
    let source_root = tempfile::tempdir().unwrap();
    let transcript = source_root.path().join("live.jsonl");
    std::fs::write(&transcript, b"").unwrap();
    let source =
        crate::services::tui_o::shadow::binding_reader::source_id_for("live", &transcript).unwrap();
    let io = host::test_io::TestHost::new([(channel, source)]);
    let (entered, inside) = tokio::sync::oneshot::channel();
    let (release, waiting) = std::sync::mpsc::channel();
    *io.on_facts.lock().unwrap() = Some(Box::new(move || {
        entered.send(()).unwrap();
        let _ = waiting.recv();
    }));
    let gate = crate::services::tui_o::ownership::gate("claude");
    gate.acquired();
    let ready = host::process_readiness();
    let (runtime_root, readiness) = (source_root.path().to_path_buf(), ready.clone());
    let mut handles = host::start_managed(
        ShadowProvider::Claude,
        true,
        cutover::boot_ownership(),
        move || host::HostParts {
            io,
            runtime_root: Some(runtime_root),
            gate,
            readiness,
        },
    );
    assert_eq!(handles.len(), 1);
    tokio::time::timeout(Duration::from_secs(5), inside)
        .await
        .unwrap()
        .unwrap();
    let hosted = ready.hosted_by(channel);
    assert!(hosted.is_some());
    assert!(!ready.hosted_under(channel, &crate::services::tui_o::ownership::gate("claude")));
    let refresh = || {
        crate::services::chat::recovery::boot::owner_execution::refresh(
            &ProviderKind::Claude,
            Some(&pool),
        )
    };
    let identity = OwnerIdentity::new("claude", &channel.to_string());
    let mut competing = pool.begin().await.unwrap();
    custody::lock(&mut competing, &identity).await.unwrap();
    refresh().await;
    assert!(snapshot.execution(channel).is_none());
    assert_eq!(ready.hosted_by(channel), hosted);
    assert!(!ready.accepts(channel));
    competing.rollback().await.unwrap();
    let broken = closed_pool().await;
    crate::services::chat::recovery::boot::owner_execution::refresh(
        &ProviderKind::Claude,
        Some(&broken),
    )
    .await;
    assert!(snapshot.execution(channel).unwrap().verified().is_none());
    assert!(matches!(
        for_input_placement("claude", channel).await,
        IntakeRoute::Hold(_)
    ));
    refresh().await;
    assert!(snapshot.execution(channel).is_none());
    assert_eq!(ready.hosted_by(channel), hosted);
    assert!(
        !ready.accepts(channel),
        "startup is still held by the fixture"
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ready.accepts(channel) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(ready.hosted_under(channel, &crate::services::tui_o::ownership::gate("claude")));
    assert_eq!(
        for_input_placement("claude", channel).await,
        IntakeRoute::Gateway
    );
    assert_eq!(ready.hosted_by(channel), hosted);
    for failures in [1, 2] {
        let mut competing = pool.begin().await.unwrap();
        custody::lock(&mut competing, &identity).await.unwrap();
        refresh().await;
        assert!(snapshot.execution(channel).is_none());
        assert!(ready.accepts(channel));
        assert_eq!(
            for_input_placement("claude", channel).await,
            IntakeRoute::Gateway
        );
        for _ in 0..failures {
            crate::services::chat::recovery::boot::owner_execution::refresh(
                &ProviderKind::Claude,
                Some(&broken),
            )
            .await;
            let view = snapshot.execution(channel).unwrap();
            assert!(view.permit.as_ref().unwrap_err().contains("closed pool"));
            assert!(view.verified().is_none());
            assert!(matches!(
                for_input_placement("claude", channel).await,
                IntakeRoute::Hold(_)
            ));
            assert_eq!(ready.hosted_by(channel), hosted);
        }
        competing.rollback().await.unwrap();
        refresh().await;
        assert!(
            snapshot.execution(channel).is_none(),
            "Ok(None) must clear the temporary hold immediately"
        );
        assert_eq!(
            for_input_placement("claude", channel).await,
            IntakeRoute::Gateway
        );
        assert_eq!(ready.hosted_by(channel), hosted);
    }
    handles.pop().unwrap().stop_and_join().await.unwrap();
    pool.close().await;
}

#[tokio::test]
async fn owner_refresh_foreign_executor_after_transient_failure_stays_suspended_pg() {
    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_refresh_foreign_executor_after_transient_failure_stays_suspended_pg"
    )) {
        return;
    }
    use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, custody};
    use crate::services::tui_o::ownership::GatewayOwnership;
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 73369494;
    let _selected = select(&ProviderKind::Claude, channel, "mac-b", "mac-a");
    execution::tests::admission(&pool, "claude", channel, "mac-b").await;
    let snapshot = cutover::boot_snapshot().unwrap();
    let permit = execution::read(&pool, "claude", channel, "mac-b")
        .await
        .unwrap()
        .unwrap();
    let gate = permit.gate();
    snapshot.install_execution(channel, Some(Ok(permit)));
    let refresh = || {
        crate::services::chat::recovery::boot::owner_execution::refresh(
            &ProviderKind::Claude,
            Some(&pool),
        )
    };
    let mut competing = pool.begin().await.unwrap();
    custody::lock(
        &mut competing,
        &OwnerIdentity::new("claude", &channel.to_string()),
    )
    .await
    .unwrap();
    refresh().await;
    assert!(snapshot.execution(channel).unwrap().permit.is_ok());
    assert!(matches!(
        gate.current(),
        GatewayOwnership::ExecutionOwned { .. }
    ));
    competing.rollback().await.unwrap();
    let broken = closed_pool().await;
    crate::services::chat::recovery::boot::owner_execution::refresh(
        &ProviderKind::Claude,
        Some(&broken),
    )
    .await;
    assert_eq!(gate.current(), GatewayOwnership::Unknown);
    assert!(snapshot.execution(channel).unwrap().verified().is_some());
    let mut competing = pool.begin().await.unwrap();
    custody::lock(
        &mut competing,
        &OwnerIdentity::new("claude", &channel.to_string()),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE intake_session_owners SET owner_instance_id='mac-c',generation=generation+1 WHERE provider='claude' AND raw_channel_id=$1 AND status='active'")
        .bind(channel.to_string()).execute(&mut *competing).await.unwrap();
    competing.commit().await.unwrap();
    for _ in 0..2 {
        refresh().await;
        let view = snapshot.execution(channel).unwrap();
        assert!(
            view.permit
                .as_ref()
                .unwrap_err()
                .contains("channel execution owner is mac-c")
        );
        assert!(
            view.verified().is_none(),
            "a foreign owner must discard retained authority"
        );
        assert_eq!(gate.current(), GatewayOwnership::Lost);
        assert!(matches!(
            for_input_placement("claude", channel).await,
            IntakeRoute::Hold(_)
        ));
    }
    assert!(
        gate.reacquired().is_none(),
        "the old owner gate must remain fenced"
    );
    pool.close().await;
}

#[cfg(unix)]
#[path = "boot_input_tests.rs"]
mod boot_input_tests;

#[cfg(unix)]
mod bind_window {
    use super::*;
    use crate::services::session_host::hosted::external_probe;
    use std::path::{Path, PathBuf};

    const SID: &str = "82650000-0000-4000-8000-000000000061";

    pub(super) struct Window {
        shell: std::process::Child,
        tool: u32,
    }

    impl Window {
        fn open(cwd: &Path, envs: &[(&str, &Path)]) -> Self {
            let home = cwd.join("home");
            let config = envs
                .iter()
                .find(|(key, _)| *key == "CLAUDE_CONFIG_DIR")
                .map_or_else(|| home.join(".claude"), |(_, path)| path.to_path_buf());
            let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
                cwd,
                SID,
                Some(&config),
            )
            .unwrap();
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            std::fs::write(&transcript, "{}\n").unwrap();
            let cli = cwd.join("claude");
            Self::spawn(cwd, &home, envs, cli, "")
        }

        pub(super) fn codex(cwd: &Path, session: &str) -> (Self, PathBuf) {
            let home = cwd.join("clean-home");
            let path = home.join(format!(".codex/sessions/rollout-{session}.jsonl"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let meta =
                json!({"type":"session_meta","payload":{"id":session,"source":"cli","cwd":cwd}});
            std::fs::write(&path, format!("{meta}\n")).unwrap();
            let window = Self::spawn(
                cwd,
                &home,
                &[],
                cwd.join("codex"),
                &format!(r#"exec 3<"$HOME/.codex/sessions/rollout-{session}.jsonl""#),
            );
            let (provider, intent) = external_probe::caller(window.tool).unwrap();
            assert_eq!(provider, ProviderKind::Codex);
            assert_eq!(intent.native_session, session);
            let original = intent.original.unwrap();
            assert!(original.home.is_none());
            (window, original.path)
        }

        fn spawn(
            cwd: &Path,
            home: &Path,
            envs: &[(&str, &Path)],
            cli: PathBuf,
            open: &str,
        ) -> Self {
            use std::io::{BufRead, BufReader};
            use std::os::unix::fs::PermissionsExt;
            if !cli.exists() {
                std::fs::write(
                    &cli,
                    format!("#!/bin/sh\n{open}\n/bin/sleep 300 &\necho $!\nwait\n"),
                )
                .unwrap();
                std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let mut command = std::process::Command::new(&cli);
            if open.is_empty() {
                command.args(["--session-id", SID]);
            }
            let mut shell = command
                .current_dir(cwd)
                .env_clear()
                .env("HOME", home)
                .envs(envs.iter().copied())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut pid = String::new();
            BufReader::new(shell.stdout.as_mut().unwrap())
                .read_line(&mut pid)
                .unwrap();
            Self {
                shell,
                tool: pid.trim().parse().unwrap(),
            }
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            let _ = std::process::Command::new("/bin/kill")
                .arg(self.tool.to_string())
                .status();
            let _ = self.shell.wait();
        }
    }

    #[tokio::test]
    async fn an_agy_window_is_found_by_its_open_conversation_and_waited_for() {
        use crate::services::session_host::{HostKind, thread_host};
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _node = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
        let home = crate::config::runtime_root()
            .unwrap()
            .canonicalize()
            .unwrap();
        let cli = home.join(".gemini/antigravity-cli");
        let logs = cli.join(format!("brain/{SID}/.system_generated/logs"));
        let lock = cli.join(format!("presence/{SID}.lock"));
        let second = uuid::Uuid::new_v4().to_string();
        let brain = cli.join("brain").join(&second);
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        std::fs::write(logs.join("transcript.jsonl"), "{}\n").unwrap();
        let window = || {
            Window::spawn(
                &home,
                &home,
                &[],
                home.join("agy"),
                &format!(
                    r#"root="$HOME/.gemini/antigravity-cli"
if test -f "$root/presence/{SID}.lock"; then exec 3<"$root/presence/{SID}.lock"; fi
if test -d "$root/brain/{second}"; then exec 4<"$root/brain/{second}"; fi"#
                ),
            )
        };
        let empty = window();
        assert_eq!(
            external_probe::caller(empty.tool).unwrap_err(),
            external_probe::ProbeRefusal::TranscriptUnproven
        );
        drop(empty);
        std::fs::write(&lock, "").unwrap();
        let first = window();
        let (provider, intent) = external_probe::caller(first.tool).unwrap();
        assert_eq!(provider, ProviderKind::Antigravity);
        assert_eq!(intent.native_session, SID);
        let channel = 73_369_729;
        thread_host::begin_switch(channel, HostKind::Rex, Some(intent));
        let available = || external_probe::available(channel, provider.as_str());
        assert!(!available().await);
        let other = window();
        drop(first);
        assert!(!available().await);
        drop(other);
        let ready = available().await;
        thread_host::end_switch(channel, false);
        assert!(ready && lock.exists());
        let logs = brain.join(".system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("transcript.jsonl"), "{}\n").unwrap();
        let both = window();
        assert_eq!(
            external_probe::caller(both.tool).unwrap_err(),
            external_probe::ProbeRefusal::TranscriptUnproven
        );
        drop(both);
        std::fs::rename(&lock, cli.join("previous")).unwrap();
        let directory = window();
        let (_, intent) = external_probe::caller(directory.tool).unwrap();
        assert_eq!(intent.native_session, second);
    }

    #[tokio::test]
    async fn default_claude_login_is_not_pinned_to_a_config_dir() {
        use crate::services::chat::org_schema::overlay_from_tmux_session;
        use crate::services::session_host::{HostKind, thread_host};
        let root = crate::config::runtime_root().unwrap();
        let _hosts = crate::config::session_hosts::force_for_test(Some("mac-a"), &[]);
        let cwd = root.canonicalize().unwrap();
        let named = cwd.join("work-login");
        let channel = 73_369_701_u64;
        let session = ProviderKind::Claude.build_tmux_session_name(&channel.to_string());
        for (envs, pinned) in [
            (vec![], None),
            (vec![("CLAUDE_CONFIG_DIR", named.as_path())], Some(&named)),
        ] {
            let window = Window::open(&cwd, &envs);
            let (_, intent) = external_probe::caller(window.tool).unwrap();
            thread_host::begin_switch(channel, HostKind::Rex, Some(intent));
            let overlay = overlay_from_tmux_session(ProviderKind::Claude, &session);
            thread_host::end_switch(channel, false);
            assert_eq!(
                overlay
                    .unwrap()
                    .env
                    .get("CLAUDE_CONFIG_DIR")
                    .map(PathBuf::from),
                pinned.cloned()
            );
        }
    }

    #[tokio::test]
    async fn a_released_window_can_be_bound_again_and_a_managed_one_cannot_pg() {
        if !cutover::test_override::isolated_binding_case(concat!(
            module_path!(),
            "::a_released_window_can_be_bound_again_and_a_managed_one_cannot_pg"
        )) {
            return;
        }
        use crate::db::channel_home_preferences as homes;
        use crate::db::dispatched_sessions::hosted_execution::{external, test_support};
        use crate::services::chat::actions::node_choice;
        use crate::services::chat::external_sessions::{self, AdoptRequest, binding};
        use crate::services::chat::runtime_store::channel_prefs::end_terminal_move;
        use crate::services::cluster::intake_router_hook::owner_record::OwnerIdentity;
        use crate::services::cluster::node_registry;
        use crate::services::tui_prompt_dedupe::binding_context::PreparedIncarnation;
        let _runtime = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let root = crate::config::runtime_root().unwrap();
        crate::config::session_hosts::install_for_test(Some("mac-a"), &[]);
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (parent, thread) = (73_369_711_u64, 733_697_120_000_001_u64);
        let provider = ProviderKind::Claude;
        let (health, shared) = runtime(&pool, provider.clone(), parent, "gateway").await;
        let (cwd, id) = (root.canonicalize().unwrap(), thread.to_string());
        let register = async |target: u64| {
            let mut owner = test_support::owner(&target.to_string());
            owner.owner_node = "mac-a".into();
            owner.discord_token_hash = shared.token_hash.clone();
            let mut tx = pool.begin().await.unwrap();
            let key = format!("claude/{}/mac-a:{target}", owner.discord_token_hash);
            let dir = cwd.to_str().unwrap();
            external::register(&mut tx, &owner, &key, dir, SID, async { Ok(()) })
                .await
                .unwrap()?;
            tx.commit().await.unwrap();
            Ok::<_, external::AdoptRefusal>(())
        };
        super::thread_child_tests::booted(&root, parent, thread);
        register(thread).await.unwrap();
        let name = provider.build_tmux_session_name(&id);
        let context =
            PreparedIncarnation::prepare("claude", &name, Some(thread), Some(SID), true).unwrap();
        let window = Window::open(&cwd, &[("AGENTDESK_BINDING_CONTEXT", &context.path)]);
        let original = Window::open(&cwd, &[]);
        let bind = async |pid| {
            let request = AdoptRequest {
                pid,
                ..Default::default()
            };
            let refused = external_sessions::adopt(health.as_ref(), &pool, request).await;
            refused.unwrap_err().code
        };
        assert_eq!(bind(window.tool).await, "agentdesk_session");
        assert_eq!(bind(original.tool).await, "session_already_bound");
        assert_eq!(
            register(thread + 1).await,
            Err(external::AdoptRefusal::SessionBound)
        );
        end_terminal_move(&pool, thread, Some("rex")).await.unwrap();
        assert_eq!(bind(original.tool).await, "session_already_bound");
        binding::request(&pool, &id).await.unwrap().unwrap();
        assert_eq!(bind(window.tool).await, "agentdesk_session");
        assert_eq!(bind(original.tool).await, "session_already_bound");
        external_sessions::settle_ended(&shared, &pool, &provider, None).await;
        assert_eq!(bind(window.tool).await, "parent_not_unique");
        assert_eq!(bind(original.tool).await, "parent_not_unique");
        let away = parent + 1;
        let mut config = super::thread_child_tests::config(parent);
        let mut agent = config.agents[0].clone();
        agent.id = "away-agent".into();
        agent.channels = serde_json::from_value(
            json!({"claude":{"id":away.to_string(),"name":"away","runtime":"tui"}}),
        )
        .unwrap();
        config.agents.push(agent);
        config.cluster.instance_id = Some("mac-b".into());
        node_registry::register_boot_for_tests(&pool, &config, config.cluster.role)
            .await
            .unwrap();
        config.cluster.instance_id = Some("mac-a".into());
        let path = crate::runtime_layout::config_file_path(&root);
        crate::config::save_to_path(&path, &config).unwrap();
        let refused = async |asked: Option<&str>| {
            let request = AdoptRequest {
                pid: original.tool,
                parent_channel_id: asked.map(Into::into),
            };
            let refused = external_sessions::adopt(health.as_ref(), &pool, request).await;
            let refused = refused.unwrap_err();
            (refused.code, refused.detail)
        };
        let nodes = node_choice::registry_nodes(Some(&pool)).await.unwrap();
        let computer = format!(
            "{} (mac-b)",
            node_choice::computer_name("mac-b", Some(&nodes))
        );
        let hosts = crate::config::session_hosts::force_for_test;
        let elsewhere = hosts(Some("mac-a"), &[(away, "mac-b")]);
        for asked in [None, Some(away.to_string()), Some("#away".into())] {
            let (code, detail) = refused(asked.as_deref()).await;
            assert_eq!(code, "parent_not_unique");
            assert!(detail.contains("채널이 없습니다") && !detail.contains("후보"));
            assert_eq!(detail.contains(&computer), asked.is_some(), "{detail}");
        }
        drop(elsewhere);
        let mixed = hosts(Some("mac-a"), &[(away, "mac-b"), (parent, "mac-a")]);
        let (code, detail) = refused(Some(&away.to_string())).await;
        assert_eq!(code, "parent_not_unique");
        assert!(detail.contains(&computer) && detail.contains(&format!("후보: - ({parent})")));
        let identity = OwnerIdentity::new("claude", &parent.to_string());
        let home = Some("mac-b");
        homes::write(&pool, &identity, 0, uuid::Uuid::new_v4(), home)
            .await
            .unwrap();
        let (code, detail) = refused(Some(&parent.to_string())).await;
        assert_eq!(code, "parent_not_served");
        assert!(detail.contains(&computer), "{detail}");
        homes::write(&pool, &identity, 1, uuid::Uuid::new_v4(), None)
            .await
            .unwrap();
        drop(mixed);
        register(thread + 1).await.unwrap();
        assert!(cutover::child_dormant(thread));
        let config = super::thread_child_tests::config(parent);
        assert_released_on_boot(&shared, &config, thread).await;
        assert_eq!(bind(original.tool).await, "session_already_bound");
        pool.close().await;
    }
}
