use super::*;
use crate::config::TestRuntimeRootGuard;

#[test]
fn unbound_registrations_read_only_the_resolved_config_file() {
    let _root = TestRuntimeRootGuard::new();
    let root = crate::config::runtime_root().unwrap();
    let canonical = crate::runtime_layout::config_file_path(&root);
    let legacy = root.join("agentdesk.yaml");
    let explicit = root.join("explicit.yaml");
    let write = |path: &std::path::Path, channel: u64| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let yaml = format!(
            "server: {{}}\nagents:\n  - id: a\n    name: a\n    provider: codex\n    channels:\n      codex: {{id: '{channel}', name: c}}\n"
        );
        std::fs::write(path, yaml).unwrap();
    };
    let channels = || -> Vec<u64> {
        registrations()
            .unwrap()
            .iter()
            .map(|binding| binding.channel_id)
            .collect()
    };
    let env =
        crate::config::TestEnvVarGuard::capture_after_shared_test_env_lock("AGENTDESK_CONFIG");
    unsafe { std::env::remove_var("AGENTDESK_CONFIG") };

    write(&legacy, 69_181_701);
    assert!(
        channels().is_empty(),
        "the retired path must not register a channel"
    );
    write(&canonical, 69_181_702);
    assert_eq!(channels(), vec![69_181_702]);

    unsafe { std::env::set_var("AGENTDESK_CONFIG", &explicit) };
    write(&explicit, 69_181_703);
    std::fs::write(&canonical, "agents: [\n").unwrap();
    assert_eq!(channels(), vec![69_181_703], "only the env file counts");

    write(&canonical, 69_181_702);
    std::fs::write(&explicit, "agents: [\n").unwrap();
    let others = [&canonical, &legacy].map(|path| std::fs::read(path).unwrap());
    assert!(
        registrations().is_err(),
        "a broken env file must not fall back to another file"
    );
    assert_eq!(
        [&canonical, &legacy].map(|path| std::fs::read(path).unwrap()),
        others
    );
    drop(env);
}

use crate::services::session_host::surface_policy::{self, Relation, VerifiedSurface};
use crate::services::tui_o::channel_policy::{Adoption, BootChannels};
use crate::services::tui_o::cutover::test_override::force_boot;
use crate::services::tui_o::store::{
    InitOrigin, Initialized, LEDGER_FILE, OStore, STORE_DIR_NAME, StoreConfig,
};
use crate::services::tui_o::turn_mode::TestConfirmation;

fn thread_boot(config: &Config) -> BootChannels {
    BootChannels::validate(config)
        .unwrap()
        .adopted(Adoption::Committed)
}

async fn pristine_thread(
    parent: u64,
    child: u64,
) -> (fixture_tests::Rig, Config, Initialized, serde_json::Value) {
    pristine_thread_for(parent, child, &ProviderKind::Claude).await
}

async fn pristine_thread_for(
    parent: u64,
    child: u64,
    provider: &ProviderKind,
) -> (fixture_tests::Rig, Config, Initialized, serde_json::Value) {
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use serde_json::json;

    let rig = fixture_tests::Rig::new(parent, true, false).await;
    let config = serde_json::from_value(json!({
        "server": {},
        "agents": [{"id":"fixture","name":"Fixture","channels":{
            (provider.as_str()):{"id":parent.to_string(),"runtime":"tui"}
        }}],
        "tui_o": {"writer":{"channels":[parent]}}
    }))
    .unwrap();
    let thread = serde_json::from_value(json!({
        "id":child.to_string(),"parent_id":parent.to_string(),"type":11,"name":"fixture"
    }))
    .unwrap();
    let runtime = match provider {
        ProviderKind::Claude => ClaudeTui,
        ProviderKind::Codex => CodexTui,
        _ => unreachable!(),
    };
    let surface = VerifiedSurface::from_discord_for_test(&thread, runtime).unwrap();
    let init = Initialized {
        channel: child,
        policy_parent: Some(parent),
        initial_binding_seq: Some(0),
        initial_anchor: 0,
        sources: Vec::new(),
        build_digest: "fixture".into(),
        at: chrono::Utc::now(),
    };
    OStore::open_if_enabled(&StoreConfig { enabled: true }, rig.root.path())
        .unwrap()
        .unwrap()
        .begin_era_as_for_test(
            &init,
            InitOrigin::Fresh,
            &thread_boot(&config).init_scope_view_for_test(),
            Some(&surface),
        )
        .unwrap();
    let migration = json!({
        "at": init.at,
        "entry": {"type": "input_notice", "entry": {
            "kind": "migration_started",
            "snapshot": {
                "sources": [],
                "binding_checkpoint": 0,
                "history": {"kind": "fixed", "lower": 0, "upper": child}
            }
        }}
    });
    (rig, config, init, migration)
}

#[tokio::test(flavor = "current_thread")]
async fn pristine_claude_child_prelaunch_reads_idle_across_reboot_without_hiding_custody_pg() {
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::discord::turn_presence::supervisor::{
        tests::LiveSupervisor, unknown_snapshots,
    };
    use serde_json::json;

    let (parent, child) = (69_185_423, 69_185_424);
    let (rig, config, init, migration) = pristine_thread(parent, child).await;
    let channel = ChannelId::new(child);
    let provider = ProviderKind::Claude;
    remember_thread_parent_for_tests(channel, rig.channel);
    let dir = rig.root.path().join(STORE_DIR_NAME).join(child.to_string());
    let original = std::fs::read(dir.join("init")).unwrap();
    let init_json: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert!(init_json.get("origin").is_none());
    let ledger = dir.join(LEDGER_FILE);
    let migration_line = format!("{migration}\n");
    let reopened = || {
        let stored = OStore::existing(rig.root.path())
            .unwrap()
            .read_init(child)
            .unwrap()
            .unwrap();
        let boot = thread_boot(&config);
        boot.record_child_fixture(&stored);
        force_boot(boot)
    };
    let _confirmation = TestConfirmation::new(child);
    for copies in 0..=2 {
        if copies != 0 {
            let store = OStore::existing(rig.root.path()).unwrap();
            let era = store.read_era().unwrap().unwrap();
            store
                .open_channel(&era, child)
                .unwrap()
                .unwrap()
                .set_binding_checkpoint(0)
                .unwrap();
            std::fs::write(&ledger, migration_line.repeat(copies)).unwrap();
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 5);
            assert_eq!(store.read_init_origin(child).unwrap(), InitOrigin::Fresh);
            assert_eq!(
                store.pristine_child_prelaunch(child, parent),
                Some(init.clone())
            );
        }
        let _boot = reopened();
        assert_eq!(surface_policy::relation(child), Relation::Child { parent });
        let watch = rig.watch();
        let (answer, stamp) = read(&rig.shared, &provider, channel, watch.clone()).await;
        assert_eq!(answer, observed(Activity::Idle, "no_session"));
        assert_eq!(stamp.notice.hold_leaf, None);
        let snapshot = stamp.snapshot.as_ref().unwrap();
        assert_eq!(snapshot.scope(&rig.shared).result, Scope::HostedFirstCreate);
        assert_eq!(
            snapshot.verdict(&rig.shared),
            Verdict::Absent(Absence::HostedFirstCreate)
        );
        assert!(stamp.publish(&watch, || ()).await.is_some());
        let supervisor = LiveSupervisor::new(rig.shared.clone(), provider.clone(), child);
        supervisor.tick().await;
        assert_eq!(supervisor.state()["activity"], "idle");
        assert!(
            !unknown_snapshots()
                .iter()
                .any(|notice| notice.channel_id == child)
        );
        assert_eq!(std::fs::read(dir.join("init")).unwrap(), original);
    }
    let _boot = reopened();
    for relation in [Relation::Unresolved, Relation::Child { parent: parent + 8 }] {
        let _unresolved = surface_policy::force_relation_for_test(child, relation);
        let (answer, stamp) = read(&rig.shared, &provider, channel, rig.watch()).await;
        assert_eq!(
            answer,
            observed(Activity::Unknown, "session_identity_unresolved")
        );
        assert_eq!(stamp.notice.hold_leaf, Some("current_unresolved"));
    }
    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let saved_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, thread_channel_id, claude_session_id)
         VALUES ('pristine-child-legacy', 'claude', 'idle', $1, $2) RETURNING id",
    )
    .bind(child.to_string())
    .bind(uuid::Uuid::new_v4().to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    let (_, stamp) = read(&rig.shared, &provider, channel, rig.watch()).await;
    assert_eq!(
        stamp.snapshot.as_ref().unwrap().canonical,
        HostedLookup::Missing
    );
    assert_eq!(stamp.notice.hold_leaf, Some("current_unresolved"));
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(saved_id)
        .execute(pool)
        .await
        .unwrap();

    let watch = rig.watch();
    let (_, empty) = read(&rig.shared, &provider, channel, watch.clone()).await;
    let mut with_source = migration.clone();
    with_source["entry"]["entry"]["snapshot"]["sources"] = json!([{
        "source": {"path": "prior.jsonl", "session_id": "fixture", "dev": 1, "ino": 1},
        "lower": 0, "upper": 1, "prefix_hash": "a".repeat(64)
    }]);
    std::fs::write(&ledger, format!("{migration_line}{with_source}\n")).unwrap();
    assert!(empty.publish(&watch, || ()).await.is_none());
    let mut with_checkpoint = migration.clone();
    with_checkpoint["entry"]["entry"]["snapshot"]["binding_checkpoint"] = json!(1);
    let posted = json!({"at": init.at, "entry": {"type": "posted", "serial": 0, "msg_id": child}});
    let history_line = |history| {
        let mut entry = migration.clone();
        entry["entry"]["entry"]["snapshot"]["history"] = history;
        format!("{entry}\n")
    };
    let conflicting = history_line(json!({"kind": "fixed", "lower": 0, "upper": child + 1}));
    for (case, dirty) in [
        ("source", format!("{migration_line}{with_source}\n")),
        ("checkpoint", format!("{migration_line}{with_checkpoint}\n")),
        ("posted", format!("{migration_line}{posted}\n")),
        ("malformed JSON", format!("{migration_line}{{\n")),
        ("unfinished line", format!("{migration_line}{migration}")),
        (
            "reversed history",
            history_line(json!({"kind": "fixed", "lower": 2, "upper": 1})),
        ),
        (
            "nonzero history floor",
            history_line(json!({"kind": "fixed", "lower": 1, "upper": child})),
        ),
        (
            "unavailable history",
            history_line(json!({"kind": "unavailable", "reason": "fixture"})),
        ),
        (
            "conflicting histories",
            format!("{migration_line}{conflicting}"),
        ),
    ] {
        std::fs::write(&ledger, &dirty).unwrap();
        let (answer, stamp) = read(&rig.shared, &provider, channel, rig.watch()).await;
        assert_eq!(answer, observed(Activity::Idle, "no_session"), "{case}");
        assert_eq!(stamp.notice.hold_leaf, None, "{case}");
        assert_eq!(std::fs::read(&ledger).unwrap(), dirty.as_bytes(), "{case}");
    }
    assert_eq!(std::fs::read(dir.join("init")).unwrap(), original);
}

#[tokio::test(flavor = "current_thread")]
async fn i9307_codex_thread_is_idle_after_node_detach_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        http_force::detach_retired, test_support,
    };
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    use crate::services::hosted_launch::runtime_marker;

    let (parent, child) = (69_193_070, 69_193_071);
    let provider = ProviderKind::Codex;
    let (rig, mut config, init, _) = pristine_thread_for(parent, child, &provider).await;
    let boot = thread_boot(&config);
    boot.record_child_fixture(&init);
    let _boot = force_boot(boot);
    let _confirmation = TestConfirmation::new(child);
    config.session_hosts = rig.config.session_hosts.clone();
    crate::config_live_reload::install(config);
    let channel = ChannelId::new(child);
    remember_thread_parent_for_tests(channel, ChannelId::new(parent));
    let name = provider.build_tmux_session_name("returning-thread");
    let hash = &rig.shared.token_hash;
    let key = adk_session::build_namespaced_session_key(hash, &provider, &name);
    let owner = HostedOwner {
        provider: provider.as_str().into(),
        discord_token_hash: hash.clone(),
        logical_key: name.clone(),
        runtime_root: rig.root.path().display().to_string(),
        ..test_support::owner(&child.to_string())
    };
    let nonce = tmux_common::spawn_markers::write_spawn_nonce(&name).unwrap();
    let mut execution = test_support::record(&owner, &nonce, HostedState::Retired);
    execution.expected.as_mut().unwrap().binding_provider = owner.provider.clone();
    std::fs::write(marker_path(&name, "host_kind"), "herdr_core").unwrap();
    std::fs::write(
        marker_path(&name, tmux_common::TMUX_RUNTIME_KIND_TEMP_EXT),
        "codex_tui",
    )
    .unwrap();
    let row = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, channel_id, thread_channel_id,
         discord_token_hash, identity_kind, hosted_execution)
         VALUES ($1, 'codex', 'idle', $2, $2, $3, 'discord_channel', $4) RETURNING id",
    )
    .bind(&key)
    .bind(child.to_string())
    .bind(hash)
    .bind(test_support::wire(&execution))
    .fetch_one(rig.pool())
    .await
    .unwrap();
    runtime_marker::release(&execution, runtime_marker::Release::Detaching)
        .await
        .unwrap();
    let mut tx = rig.pool().begin().await.unwrap();
    assert!(
        detach_retired(&mut tx, row, &key, &execution)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();

    let (answer, stamp) = read(&rig.shared, &provider, channel, rig.watch()).await;
    assert_eq!(
        (answer, stamp.notice.hold_leaf),
        (observed(Activity::Idle, "no_session"), None),
        "{:?}",
        local_trace(&name)
    );
    std::fs::write(marker_path(&name, "host_kind"), "herdr_core").unwrap();
    let (held, stamp) = read(&rig.shared, &provider, channel, rig.watch()).await;
    assert_eq!(held.activity, Activity::Unknown);
    assert_eq!(stamp.notice.hold_leaf, Some("hosted_active_or_unknown"));
    runtime_marker::release(&execution, runtime_marker::Release::Detached)
        .await
        .unwrap();
    let (restored, _) = read(&rig.shared, &provider, channel, rig.watch()).await;
    assert_eq!(restored, answer);
}
