use super::*;
use crate::config::TestRuntimeRootGuard;

#[test]
fn s1_unbound_registration_reads_preserve_precedence_and_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let _root = TestRuntimeRootGuard::new();
    let role = crate::config::runtime_root()
        .unwrap()
        .join("config/role_map.json");
    std::fs::create_dir_all(role.parent().unwrap()).unwrap();
    std::fs::write(&role, br#"{"byChannelId":{"69181602":{"roleId":"role","promptFile":"p","provider":"claude"},"69181604":{"roleId":"role","promptFile":"p","provider":"codex"}}}"#).unwrap();
    let org = runtime_store::org_schema_path().unwrap();
    std::fs::create_dir_all(org.parent().unwrap()).unwrap();
    std::fs::write(&org, "version: 1\nagents:\n  role:\n    display_name: Role\n    provider: codex\nchannels:\n  by_id:\n    '69181602':\n      agent: role\n").unwrap();
    let mut config = Config::default();
    config.agents = serde_json::from_value(serde_json::json!([{
        "id": "yaml-role", "name": "YAML role", "provider": "codex",
        "channels": {"codex": {"id": "69181603"}}
    }]))
    .unwrap();
    let path = crate::runtime_layout::config_file_path(&crate::config::runtime_root().unwrap());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_yaml::to_string(&config).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let bindings = registrations().unwrap();
    assert_eq!(bindings.len(), 2);
    assert_eq!(bindings[0].channel_id, 69_181_602);
    assert_eq!(bindings[0].owner_provider, ProviderKind::Codex);
    assert_eq!(bindings[1].channel_id, 69_181_603);
    assert_eq!(bindings[1].owner_provider, ProviderKind::Codex);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o644
    );
    std::fs::write(&org, "corrupt: [").unwrap();
    assert!(
        registrations().is_err(),
        "a corrupt registration must not become empty absence"
    );
}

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

#[test]
fn unbound_registration_cache_shares_immutable_bindings_but_revalidates_profile_home() {
    use crate::config::snapshot_reader_support::{Fixture, isolated};
    use std::cell::Cell;
    use std::os::unix::fs::symlink;

    isolated(|| {
        let fixture = Fixture::new();
        let runtime = crate::config::TestEnvVarGuard::remove_after_shared_test_env_lock(
            "AGENTDESK_TEST_RUNTIME",
        );
        let home_override = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
            "HOME",
            fixture.root(),
        );
        let parent = fixture.root().join(".adk/profiles/codex");
        let home = parent.join("cache-test");
        std::fs::create_dir_all(&home).unwrap();
        let org = runtime_store::org_schema_path().unwrap();
        std::fs::create_dir_all(org.parent().unwrap()).unwrap();
        let schema = format!(
            concat!(
                "version: 1\nprovider_auth_profiles:\n  cache-test: {{ provider: codex, home: {} }}\n",
                "agents:\n  role: {{ display_name: Role, provider: codex }}\nchannels:\n  by_id:\n",
                "    '69181701': {{ agent: role }}\n    '69181702': {{ agent: role }}\n",
            ),
            serde_json::to_string(&home).unwrap()
        );
        std::fs::write(&org, &schema).unwrap();
        let config = |id: u64| {
            format!(
                concat!(
                    "agents:\n  - id: a\n    name: a\n    provider: codex\n    channels:\n",
                    "      codex: {{id: '{id}', name: c}}\n",
                ),
                id = id
            )
        };
        let initial = config(69_181_703);
        fixture.install(&initial, &initial);
        let cache = registration_cache::Cache::default();
        let decodes = Cell::new(0);
        let collect = |config: &Arc<Config>| {
            let raw = std::fs::read(&org).unwrap();
            cache.collect(fixture.root(), &org, Some(&raw), config, |bytes| {
                decodes.set(decodes.get() + 1);
                registration_cache::decode(bytes)
            })
        };
        let snapshot = crate::config::snapshot().unwrap();
        let cached = collect(&snapshot).unwrap();
        for channel in [69_181_701, 69_181_702, 69_181_703] {
            let next = collect(&snapshot).unwrap();
            assert!(Arc::ptr_eq(&cached, &next));
            assert!(next.iter().any(|binding| binding.channel_id == channel));
        }
        assert_eq!(decodes.get(), 1);
        assert!(Arc::ptr_eq(
            &registrations().unwrap(),
            &registrations().unwrap()
        ));

        fixture.write(&config(69_181_705));
        fixture.reload();
        let replacement = crate::config::snapshot().unwrap();
        let reloaded = collect(&replacement).unwrap();
        assert!(!Arc::ptr_eq(&cached, &reloaded));
        assert!(
            reloaded
                .iter()
                .any(|binding| binding.channel_id == 69_181_705)
        );

        let changed = schema.replace("69181702", "69181704");
        assert_eq!(changed.len(), schema.len());
        std::fs::write(&org, &changed).unwrap();
        let changed_bindings = collect(&replacement).unwrap();
        assert!(
            changed_bindings
                .iter()
                .any(|binding| binding.channel_id == 69_181_704)
        );
        assert_eq!(decodes.get(), 3);
        let target = fixture.root().join("actual-org.yaml");
        std::fs::rename(&org, &target).unwrap();
        symlink(&target, &org).unwrap();
        assert!(!Arc::ptr_eq(
            &changed_bindings,
            &collect(&replacement).unwrap()
        ));
        assert_eq!(decodes.get(), 4);
        std::fs::write(&org, "version: [").unwrap();
        assert!(collect(&replacement).is_err());
        assert!(registrations().is_err());
        assert_eq!(decodes.get(), 5);
        std::fs::write(&org, changed).unwrap();

        let moved = fixture.root().join("profile-parent");
        std::fs::rename(&parent, &moved).unwrap();
        symlink(&moved, &parent).unwrap();
        assert!(collect(&replacement).unwrap_err().contains("symlink"));
        assert!(registrations().unwrap_err().contains("symlink"));
        assert_eq!(decodes.get(), 5);
        drop(home_override);
        drop(runtime);
    });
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
async fn archived_claude_child_requires_pristine_store_and_no_parent_conflict_pg() {
    use crate::services::discord::session_runtime::{
        known_thread_parent, remember_thread_parent_for_tests,
    };

    let (parent, child) = (69_185_425, 69_185_426);
    let (rig, config, _, migration) = pristine_thread(parent, child).await;
    let channel = ChannelId::new(child);
    let provider = ProviderKind::Claude;
    let store = OStore::existing(rig.root.path()).unwrap();
    let era = store.read_era().unwrap().unwrap();
    let mut child_store = store.open_channel(&era, child).unwrap().unwrap();
    child_store.set_binding_checkpoint(0).unwrap();
    let dir = rig.root.path().join(STORE_DIR_NAME).join(child.to_string());
    std::fs::write(dir.join(LEDGER_FILE), format!("{migration}\n")).unwrap();
    let boot = thread_boot(&config);
    boot.record_child_fixture(&store.read_init(child).unwrap().unwrap());
    let _boot = force_boot(boot);
    let _confirmation = TestConfirmation::new(child);
    assert_eq!(surface_policy::relation(child), Relation::Child { parent });
    assert_eq!(known_thread_parent(channel), None);
    let held = async || {
        let (answer, stamp) = read(&rig.shared, &provider, channel, rig.watch()).await;
        assert_eq!(
            answer,
            observed(Activity::Unknown, "session_identity_unresolved")
        );
        assert_eq!(stamp.notice.hold_leaf, Some("current_unresolved"));
        stamp
    };
    let pending = runtime_store::runtime_root()
        .unwrap()
        .join(format!("discord_pending_o_deliveries/claude/{child}.json"));
    std::fs::create_dir_all(pending.parent().unwrap()).unwrap();
    std::fs::write(&pending, b"{").unwrap();
    let blocked = held().await;
    assert!(blocked.local_poll_unchanged());
    std::fs::write(&pending, b"[]").unwrap();
    assert!(!blocked.local_poll_unchanged());
    let watch = rig.watch();
    let (answer, stamp) = read(&rig.shared, &provider, channel, watch.clone()).await;
    assert_eq!(answer, observed(Activity::Idle, "no_session"));
    assert!(stamp.publish(&watch, || ()).await.is_some());
    assert_eq!(known_thread_parent(channel), None);
    child_store.set_binding_checkpoint(1).unwrap();
    held().await;
    child_store.set_binding_checkpoint(0).unwrap();
    remember_thread_parent_for_tests(channel, ChannelId::new(parent + 8));
    held().await;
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
        assert_eq!(snapshot.scope(&rig.shared).result, Scope::HerdrFirstCreate);
        assert_eq!(
            snapshot.verdict(&rig.shared),
            Verdict::Absent(Absence::HerdrFirstCreate)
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
    let pending = runtime_store::runtime_root()
        .unwrap()
        .join("discord_pending_o_deliveries/claude")
        .join(format!("{child}.json"));
    std::fs::create_dir_all(pending.parent().unwrap()).unwrap();
    std::fs::write(&pending, b"{").unwrap();
    assert!(empty.publish(&watch, || ()).await.is_none());
    let (_, stamp) = read(&rig.shared, &provider, channel, rig.watch()).await;
    assert_eq!(stamp.notice.hold_leaf, Some("current_unresolved"));
    assert_eq!(std::fs::read(&pending).unwrap(), b"{");
    std::fs::remove_file(pending).unwrap();
    let mut with_source = migration.clone();
    with_source["entry"]["entry"]["snapshot"]["sources"] = json!([{
        "source": {"path": "prior.jsonl", "session_id": "fixture", "dev": 1, "ino": 1},
        "lower": 0, "upper": 1, "prefix_hash": "a".repeat(64)
    }]);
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
        assert_eq!(
            answer,
            observed(Activity::Unknown, "session_identity_unresolved"),
            "{case}"
        );
        assert_eq!(stamp.notice.hold_leaf, Some("current_unresolved"), "{case}");
        assert_eq!(std::fs::read(&ledger).unwrap(), dirty.as_bytes(), "{case}");
    }
    assert_eq!(std::fs::read(dir.join("init")).unwrap(), original);
}

#[tokio::test(flavor = "current_thread")]
async fn pristine_codex_child_is_idle_but_legacy_canonical_row_holds_pg() {
    use crate::services::discord::session_runtime::remember_thread_parent_for_tests;
    let (parent, child) = (69_185_427, 69_185_428);
    let provider = ProviderKind::Codex;
    let (rig, mut config, init, _) = pristine_thread_for(parent, child, &provider).await;
    let boot = thread_boot(&config);
    boot.record_child_fixture(&init);
    let _boot = force_boot(boot);
    let _confirmation = TestConfirmation::new(child);
    config.session_hosts =
        crate::config::session_hosts::with_boot(|boot| boot.unwrap().config().clone());
    crate::config_live_reload::install(config.clone());
    let path = crate::runtime_layout::config_file_path(rig.root.path());
    std::fs::write(path, serde_yaml::to_string(&config).unwrap()).unwrap();
    let channel = ChannelId::new(child);
    remember_thread_parent_for_tests(channel, ChannelId::new(parent));
    assert_eq!(surface_policy::relation(child), Relation::Child { parent });

    let pool = rig.shared.pg_pool.as_ref().unwrap();
    let child_text = child.to_string();

    let watch = rig.watch();
    let (pristine, pristine_stamp) = read(&rig.shared, &provider, channel, watch.clone()).await;
    let saved_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (session_key, provider, status, thread_channel_id, raw_provider_session_id)
         VALUES ('pristine-codex-child-saved', 'codex', 'idle', $1, $2) RETURNING id",
    )
    .bind(&child_text)
    .bind(uuid::Uuid::new_v4().to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    let with_saved = read(&rig.shared, &provider, channel, rig.watch()).await.0;
    let saved_publication = pristine_stamp.publish(&watch, || ()).await;
    sqlx::query("UPDATE sessions SET raw_provider_session_id = NULL WHERE id = $1")
        .bind(saved_id)
        .execute(pool)
        .await
        .unwrap();

    let pending = runtime_store::runtime_root()
        .unwrap()
        .join(format!("discord_pending_o_deliveries/codex/{child}.json"));
    std::fs::create_dir_all(pending.parent().unwrap()).unwrap();
    std::fs::write(
        &pending,
        br#"[{"version":1,"id":1,"nonce":"prior","input":"input","body":"reply","captured_ms":0}]"#,
    )
    .unwrap();
    let with_pending = read(&rig.shared, &provider, channel, rig.watch()).await.0;
    std::fs::remove_file(pending).unwrap();

    let name = provider.build_tmux_session_name("bindingless-ended-thread");
    let key = adk_session::build_namespaced_session_key(&rig.shared.token_hash, &provider, &name);
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, channel_id, discord_token_hash, identity_kind)
         VALUES ($1, 'codex', 'idle', $2, $3, 'discord_channel')",
    )
    .bind(&key)
    .bind(&child_text)
    .bind(&rig.shared.token_hash)
    .execute(pool)
    .await
    .unwrap();
    assert!(matches!(
        thread_host::parent_policy(child),
        PolicyHost::Hosted { via_parent: Some(id), .. } if id == parent
    ));
    let watch = rig.watch();
    let (ended, ended_stamp) = read(&rig.shared, &provider, channel, watch.clone()).await;
    let ended_publication = ended_stamp.publish(&watch, || ()).await;
    sqlx::query("UPDATE sessions SET status = 'turn_active' WHERE session_key = $1")
        .bind(&key)
        .execute(pool)
        .await
        .unwrap();
    let active_publication = ended_stamp.publish(&watch, || ()).await;
    let active = read(&rig.shared, &provider, channel, rig.watch()).await.0;
    sqlx::query("UPDATE sessions SET status = 'idle' WHERE session_key = $1")
        .bind(&key)
        .execute(pool)
        .await
        .unwrap();
    let idle = observed(Activity::Idle, "no_session");
    assert_eq!(pristine, idle);
    assert_eq!(
        ended_stamp.notice.hold_leaf,
        Some("hosted_active_or_unknown")
    );
    assert_eq!(ended_publication, Some(()));
    assert_eq!(saved_publication, None);
    assert_eq!(active_publication, None);
    let unresolved = observed(Activity::Unknown, "session_identity_unresolved");
    assert_eq!(
        (with_saved, with_pending, ended, active),
        (unresolved, unresolved, unresolved, unresolved),
    );
}

#[test]
fn agy_child_requires_matching_parent_for_unbound_observation() {
    let (parent, channel) = (8118560, ChannelId::new(8118561));
    let _relation =
        surface_policy::force_relation_for_test(channel.get(), Relation::Child { parent });
    let resolve = |registration| {
        scope::checked_child_parent(&ProviderKind::Antigravity, channel, registration)
    };
    assert_eq!(resolve(Some(parent)), Some(parent));
    assert_eq!(resolve(Some(parent + 1)), None);
}

#[tokio::test(flavor = "current_thread")]
async fn unreadable_retained_custody_keeps_restored_head_pg() {
    let (parent, child) = (69_185_435, 69_185_436);
    let (rig, config, init, migration) = pristine_thread(parent, child).await;
    let channel = ChannelId::new(child);
    let provider = ProviderKind::Claude;
    let store = OStore::existing(rig.root.path()).unwrap();
    let era = store.read_era().unwrap().unwrap();
    store
        .open_channel(&era, child)
        .unwrap()
        .unwrap()
        .set_binding_checkpoint(0)
        .unwrap();
    let dir = rig.root.path().join(STORE_DIR_NAME).join(child.to_string());
    std::fs::write(dir.join(LEDGER_FILE), format!("{migration}\n")).unwrap();
    let boot = thread_boot(&config);
    boot.record_child_fixture(&init);
    let _boot = force_boot(boot);
    let _confirmation = TestConfirmation::new(child);
    assert_eq!(
        read(&rig.shared, &provider, channel, rig.watch()).await.0,
        observed(Activity::Idle, "no_session")
    );

    let runtime = runtime_store::runtime_root().unwrap();
    let custody = runtime.join("discord_terminal_delivery_custody/unreadable.json");
    let bytes = b"unreadable retained terminal record";
    std::fs::create_dir_all(custody.parent().unwrap()).unwrap();
    std::fs::write(&custody, bytes).unwrap();
    let mut item =
        crate::services::discord::turn_presence::activity::tests::effects::queued(child + 1);
    item.queued_generation = runtime_store::load_generation();
    item.source_message_ids.push(item.message_id);
    let message = item.message_id;
    let context =
        crate::services::discord::queue_persistence_context(&rig.shared, &provider, channel);
    rig.shared
        .mailbox(channel)
        .replace_queue(vec![item], context)
        .await;

    assert_eq!(
        read(&rig.shared, &provider, channel, rig.watch()).await.0,
        observed(Activity::Unknown, "session_identity_unresolved")
    );
    let held = crate::services::discord::queue_dispatch::mailbox_take_next_automatic_intervention(
        &rig.shared,
        &provider,
        channel,
    )
    .await;
    assert!(held.intervention.is_none());
    assert!(held.dispatch_lease.is_none());
    assert!(held.persistence_error.is_none());
    let (pending, _) = crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
        &provider,
        &rig.shared.token_hash,
        channel,
    );
    assert_eq!(
        pending
            .iter()
            .map(|item| item.message_id)
            .collect::<Vec<_>>(),
        [message],
    );
    assert_eq!(std::fs::read(custody).unwrap(), bytes);
}
