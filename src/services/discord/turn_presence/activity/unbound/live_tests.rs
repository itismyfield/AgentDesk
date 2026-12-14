use super::*;
use crate::config::TestRuntimeRootGuard;
use crate::services::discord::make_shared_data_for_tests;

#[tokio::test(flavor = "current_thread")]
async fn s1_unbound_old_publication_is_rejected_after_a_new_read() {
    let _root = TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let channel = ChannelId::new(69_181_601);
    let watch = Arc::new(Mutex::new(Watch::default()));
    let (_, first) = read(&shared, &ProviderKind::Claude, channel, watch.clone()).await;
    assert!(first.publish(&watch, || ()).await.is_some());
    let (_, second) = read(&shared, &ProviderKind::Claude, channel, watch.clone()).await;
    assert!(first.publish(&watch, || ()).await.is_none());
    assert!(second.publish(&watch, || ()).await.is_some());
    let core = shared.core.lock().await;
    assert!(
        second.publish(&watch, || ()).await.is_none(),
        "unverifiable core must fail closed"
    );
    drop(core);
    assert!(second.publish(&watch, || ()).await.is_some());
}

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
    let legacy = crate::runtime_layout::legacy_config_file_path(&root);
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
    assert_eq!(
        channels(),
        vec![69_181_701],
        "legacy-only root keeps its file"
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
