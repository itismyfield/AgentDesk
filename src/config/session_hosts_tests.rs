use super::*;
use crate::config::{is_default, load_from_path};

const BINDINGS: &str = "claude: {id: '41', runtime: tui}\n      codex: {id: '42', runtime: tui}\n      gemini: {id: '43'}";

fn load(root: &std::path::Path, session_hosts: &str) -> Result<Config> {
    let path = root.join("agentdesk.yaml");
    let data_dir = serde_json::to_string(&root.join("data")).unwrap();
    std::fs::write(
        &path,
        format!(
            "server: {{}}\ndata:\n  dir: {data_dir}\ncluster: {{instance_id: ' mac-mini '}}\n\
             agents:\n  - id: hosts-fixture\n    name: Hosts fixture\n    channels:\n      {BINDINGS}\n\
             {session_hosts}\n"
        ),
    )?;
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    load_from_path(&path)
}

#[test]
fn retired_host_settings_are_ignored_without_accepting_unknown_engines() {
    let root = tempfile::tempdir().unwrap();
    let config = load(root.path(), concat!(
        "session_hosts: {herdr: {default_endpoint: gone, channels: {'41': gone}}, default_endpoint: gone}\n",
        "runtime: {herdr_turn_enabled: true, herdr_codex_turn_enabled: true, ",
        "herdr_cancel_enabled: true, herdr_terminate_enabled: true}"
    )).unwrap();
    assert!(is_default(&config.session_hosts));
    assert!(is_default(&config.runtime));
    assert!(onboarding_default(&config).is_none());
    assert!(load(root.path(), "session_hosts: {unknown: {}}").is_err());
    let vetoed = load(
        root.path(),
        "runtime: {herdr_cancel_enabled: false, herdr_terminate_enabled: false}",
    )
    .unwrap();
    assert_eq!(vetoed.runtime.session_cancel_enabled, Some(false));
    assert_eq!(vetoed.runtime.session_terminate_enabled, Some(false));
    let active = load(
        root.path(),
        "runtime: {session_cancel_enabled: true, herdr_cancel_enabled: false, herdr_terminate_enabled: true, session_terminate_enabled: false}",
    )
    .unwrap();
    assert_eq!(active.runtime.session_cancel_enabled, Some(true));
    assert_eq!(active.runtime.session_terminate_enabled, Some(false));
    let empty = load(root.path(), "").unwrap();
    assert!(crate::config::is_default(&empty.session_hosts));
    let serialized = serde_json::to_value(&empty).unwrap();
    assert!(
        serialized.get("session_hosts").is_none(),
        "nothing is written for an empty section"
    );
    let changed = |old: &Config, new: &Config| {
        crate::config_live_reload::restart_required_changes(
            old,
            new,
            crate::services::tui_o::channel_policy::writer_boot,
        )
        .contains(&"session_hosts")
    };
    assert!(!changed(&empty, &empty.clone()));
    assert!(!changed(&empty, &config));
}

#[test]
fn core_check_reads_provider_keys_as_the_installed_resolver_does() {
    use crate::services::provider::ProviderKind;
    use crate::services::provider_hosting as hosting;
    let root = tempfile::tempdir().unwrap();
    let load = |providers: &str| {
        let path = root.path().join("agentdesk.yaml");
        let data_dir = serde_json::to_string(&root.path().join("data")).unwrap();
        std::fs::write(
            &path,
            format!(
                "server: {{}}\ndata:\n  dir: {data_dir}\ncluster: {{instance_id: 'mac-book'}}\nproviders: {providers}\n\
                 agents:\n  - id: keys-fixture\n    name: Keys fixture\n    channels:\n      claude: {{id: '41'}}\n      codex: {{id: '42'}}\n"
            ),
        )
        .unwrap();
        let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
        load_from_path(&path).unwrap()
    };
    let endpoint = CoreConfig {
        execution_node: "mac-mini".into(),
        socket_path: root.path().join("core.sock"),
    };
    let mut mismatched = Vec::new();
    for (providers, provider, channel, tui) in [
        (
            "{Codex: {tui_hosting: true}}",
            ProviderKind::Codex,
            42,
            true,
        ),
        (
            "{Claude: {tui_hosting: false}}",
            ProviderKind::Claude,
            41,
            false,
        ),
        (
            "{' CLAUDE ': {tui_hosting: false}}",
            ProviderKind::Claude,
            41,
            false,
        ),
        (
            "{' CLAUDE ': {runtime: '', tui_hosting: true}}",
            ProviderKind::Claude,
            41,
            true,
        ),
        (
            "{Claude: {tui_hosting: false}, claude: {runtime: tui}}",
            ProviderKind::Claude,
            41,
            true,
        ),
        (
            "{claude: {tui_hosting: true}, Claude: {tui_hosting: false}}",
            ProviderKind::Claude,
            41,
            true,
        ),
    ] {
        let mut config = load(providers);
        let core = &mut config.session_hosts.rex;
        core.endpoints.insert("mini".into(), endpoint.clone());
        core.channels.insert(channel.to_string(), "mini".into());
        let installed = {
            let _lock = hosting::TEST_CONFIG_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            hosting::install_provider_hosting_config(&config);
            let selection = hosting::resolve_provider_session_selection_with_channel(
                &provider,
                true,
                Some(channel),
            );
            hosting::install_provider_hosting_config(&Config::default());
            selection.requested_tui_hosting
        };
        validate(&config).unwrap();
        let validated = BootSessionHosts::from_config(&config)
            .unwrap()
            .core_endpoint(channel)
            .is_some();
        if (validated, installed) != (tui, tui) {
            mismatched.push(format!(
                "{providers}: validated={validated} installed={installed}"
            ));
        }
    }
    assert!(mismatched.is_empty(), "{mismatched:#?}");
}

#[test]
fn tmux_session_assignments_reject_nonempty_legacy_config() {
    for raw in ["{}", r#"{"tmux_channels":[]}"#] {
        let hosts = serde_json::from_str::<SessionHostsConfig>(raw).unwrap();
        assert!(configured_assignments(&hosts).is_ok());
    }
    let hosts = serde_json::from_str::<SessionHostsConfig>(r#"{"tmux_channels":["41"]}"#).unwrap();
    let error = configured_assignments(&hosts).err().unwrap();
    assert!(
        error
            .to_string()
            .contains("tmux session hosting has been retired")
    );
}

#[test]
fn session_cores_take_their_channels_and_refuse_a_second_host() {
    let root = tempfile::tempdir().unwrap();
    let socket_path = root.path().join("core.sock");
    let socket = serde_json::to_string(&socket_path).unwrap();
    let core =
        |node: &str, socket: &str| format!("{{execution_node: {node}, socket_path: {socket}}}");
    let here = format!("{{here: {}}}", core("mac-mini", &socket));
    let load = |hosts: String| load(root.path(), &format!("session_hosts: {{{hosts}}}"));
    let hc = format!("herdr_core: {{endpoints: {here}, channels: {{'41': here}}}}");
    let rex = format!("rex: {{endpoints: {here}, default_endpoint: here}}");
    let config = load(format!(
        "{hc}, {rex}, herdr: {{default_endpoint: gone, channels: {{'41': gone}}}}"
    ))
    .unwrap();
    let boot = BootSessionHosts::from_config(&config).unwrap();
    let placed = |channel| {
        boot.cores
            .get(&channel)
            .map(|core| (core.host, core.key.as_str()))
    };
    assert_eq!(placed(41), Some((HostKind::HerdrCore, "here")));
    assert_eq!(placed(42), Some((HostKind::Rex, "here")));
    assert_eq!(placed(43), None);
    audit_tui_hosts(&config).unwrap();
    {
        let _forced = force_config_for_test(&config);
        let local = local_cores();
        let kinds: Vec<_> = local.iter().map(|core| core.host).collect();
        assert_eq!(kinds, [HostKind::HerdrCore, HostKind::Rex]);
        assert!(local.iter().all(|core| core.socket_path == socket_path));
        assert_eq!(core_endpoint(42).map(|core| core.host), Some(HostKind::Rex));
        assert_eq!(core_endpoint(43), None);
    }

    let alone = load(hc.clone()).unwrap();
    assert!(audit_tui_hosts(&alone).is_err(), "42 has no host");
    let changed = crate::config_live_reload::restart_required_changes(
        &alone,
        &config,
        crate::services::tui_o::channel_policy::writer_boot,
    );
    assert!(changed.contains(&"session_hosts"));

    let twice = core("mac-mini", &socket);
    for (case, hosts) in [
        (
            "two defaults",
            format!("{rex}, herdr_core: {{endpoints: {here}, default_endpoint: here}}"),
        ),
        (
            "an unknown endpoint",
            format!("rex: {{endpoints: {here}, channels: {{'41': there}}}}"),
        ),
        (
            "unknown endpoint on an unregistered channel",
            format!("rex: {{endpoints: {here}, channels: {{'41': here, '99': there}}}}"),
        ),
        (
            "an unknown default",
            format!("rex: {{endpoints: {here}, default_endpoint: there}}"),
        ),
        (
            "two cores of a kind on a node",
            format!("rex: {{endpoints: {{here: {twice}, again: {twice}}}}}"),
        ),
        (
            "a relative socket",
            format!(
                "rex: {{endpoints: {{here: {}}}}}",
                core("mac-mini", "core.sock")
            ),
        ),
        (
            "no node",
            format!("rex: {{endpoints: {{here: {}}}}}", core("' '", &socket)),
        ),
        (
            "not a channel id",
            format!("rex: {{endpoints: {here}, channels: {{dash: here}}}}"),
        ),
        (
            "zero channel id",
            format!("rex: {{endpoints: {here}, channels: {{'0': here}}}}"),
        ),
        ("an unknown key", "rex: {endpoint: {}}".to_owned()),
    ] {
        assert!(load(hosts).is_err(), "{case} must refuse boot");
    }
}

#[test]
fn a_bad_channel_assignment_holds_only_that_channel() {
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host::{self, PolicyHost};
    let root = tempfile::tempdir().unwrap();
    let socket = serde_json::to_string(&root.path().join("host.sock")).unwrap();
    let endpoint = format!("{{here: {{execution_node: test-node, socket_path: {socket}}}}}");
    let hosts = |assignments: &str| {
        load(root.path(), &format!("session_hosts: {{{assignments}}}")).unwrap()
    };
    let hc = format!("herdr_core: {{endpoints: {endpoint}, channels: {{'41': here}}}}");
    let cases = [
        (
            format!("{hc}, rex: {{endpoints: {endpoint}, channels: {{'42': here, '99': here}}}}"),
            99,
            vec![41, 42],
            "is not registered",
        ),
        (
            format!(
                "herdr_core: {{endpoints: {endpoint}, channels: {{'41': here, ' 41 ': here}}}}, rex: {{endpoints: {endpoint}, default_endpoint: here, channels: {{'41': here}}}}"
            ),
            41,
            vec![42],
            "is listed twice",
        ),
        (
            format!(
                "{hc}, rex: {{endpoints: {endpoint}, default_endpoint: here, channels: {{'43': here}}}}"
            ),
            43,
            vec![41, 42],
            "cannot use this session host",
        ),
    ];
    for (raw, held_id, good, reason) in cases {
        let mut config = hosts(&raw);
        config.cluster.instance_id = Some("test-node".into());
        let boot = BootSessionHosts::from_config(&config).unwrap();
        assert_eq!(boot.cores.keys().copied().collect::<Vec<_>>(), good);
        assert_eq!(boot.held.keys().copied().collect::<Vec<_>>(), [held_id]);
        assert!(boot.held[&held_id].contains(reason));
        assert!(
            audit_tui_hosts(&config)
                .unwrap_err()
                .to_string()
                .contains(reason)
        );
        let _forced = force_config_for_test(&config);
        for id in good {
            assert!(core_endpoint(id).is_some());
        }
        let _relation = force_relation_for_test(held_id, Relation::NotChild);
        assert!(core_endpoint(held_id).is_none());
        assert!(matches!(
            thread_host::parent_policy(held_id),
            PolicyHost::Unknown(_)
        ));
        let child = 9_800_758_303;
        let _child = force_relation_for_test(child, Relation::Child { parent: held_id });
        thread_host::begin_switch(child, HostKind::Rex, None);
        let child_policy = thread_host::parent_policy(child);
        thread_host::end_switch(child, false);
        assert!(matches!(child_policy, PolicyHost::Unknown(_)));
    }
    let duplicate = hosts(&format!(
        "{hc}, rex: {{endpoints: {endpoint}, channels: {{'41': here}}}}"
    ));
    assert!(
        super::projection::Projection {
            hosts: duplicate.session_hosts,
            local_node: None
        }
        .into_hosts()
        .is_err()
    );
}
