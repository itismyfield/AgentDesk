use super::*;
use crate::config::load_from_path;

const BINDINGS: &str = "claude: {id: '41', runtime: tui}\n      codex: {id: '42', runtime: tui}\n      gemini: {id: '43'}";

/// An endpoint whose paths are written as YAML strings; a temp dir path is absolute everywhere.
fn endpoint(node: &str, socket: &str, home: &str) -> String {
    format!(
        "{{mode: user_default, execution_node: {node}, socket_path: {socket}, herdr_home: {home}, herdr_session: agentdesk}}"
    )
}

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

fn herdr(endpoints: &str, channels: &str) -> String {
    format!("session_hosts: {{herdr: {{endpoints: {endpoints}, channels: {channels}}}}}")
}

// The boot loader takes a complete endpoint for registered Claude or Codex TUI channels, refuses
// every other shape, and an empty section serializes to nothing and changes no restart verdict.
#[test]
fn session_hosts_boot_loader_takes_tui_channels_on_complete_endpoints_and_refuses_the_rest() {
    let root = tempfile::tempdir().unwrap();
    let socket_path = root.path().join("herdr").join("agentdesk.sock");
    let socket = serde_json::to_string(&socket_path).unwrap();
    let home = serde_json::to_string(&root.path().join("herdr")).unwrap();
    let node = if cfg!(unix) { "mac-mini" } else { "mac-book" };
    let mini = format!("{{mini: {}}}", endpoint(node, &socket, &home));
    let config = load(root.path(), &herdr(&mini, "{'41': mini, '42': mini}")).unwrap();
    let boot = BootSessionHosts::from_config(&config).unwrap();
    assert_eq!(boot.local_node(), Some("mac-mini"));
    assert_eq!(
        boot.channels().keys().copied().collect::<Vec<_>>(),
        [41, 42]
    );
    let bound = boot.herdr_endpoint(41).unwrap();
    assert_eq!(
        (bound.key.as_str(), bound.execution_node.as_str()),
        ("mini", node)
    );
    assert_eq!(bound.socket_path, socket_path);
    assert!(boot.herdr_endpoint(43).is_none());

    let relative = endpoint("mac-mini", "herdr.sock", &home);
    let no_node = endpoint("' '", &socket, &home);
    let cases = [
        ("channel 0", herdr(&mini, "{'0': mini}")),
        ("not a channel id", herdr(&mini, "{dash: mini}")),
        ("unknown endpoint", herdr(&mini, "{'41': book}")),
        ("unregistered", herdr(&mini, "{'99': mini}")),
        ("non-TUI provider", herdr(&mini, "{'43': mini}")),
        (
            "relative socket",
            herdr(&format!("{{mini: {relative}}}"), "{}"),
        ),
        ("empty node", herdr(&format!("{{mini: {no_node}}}"), "{}")),
        (
            "unknown key",
            "session_hosts: {herdr: {endpoint: {}}}".into(),
        ),
        (
            "retired submit guard setting",
            "session_hosts: {claude_guard_channels: [41]}".into(),
        ),
        (
            "misspelled submit guard setting",
            "session_hosts: {claude_guard_channelz: [41]}".into(),
        ),
    ];
    for (case, section) in cases {
        assert!(
            load(root.path(), &section).is_err(),
            "{case} must refuse boot"
        );
    }

    let empty = load(root.path(), "").unwrap();
    assert!(crate::config::is_default(&empty.session_hosts));
    let serialized = serde_json::to_value(&empty).unwrap();
    assert!(
        serialized.get("session_hosts").is_none(),
        "nothing is written for an empty section"
    );
    let boot = BootSessionHosts::from_config(&empty).unwrap();
    assert!(boot.channels().is_empty());
    let changed = |old: &Config, new: &Config| {
        crate::config_live_reload::restart_required_changes(old, new).contains(&"session_hosts")
    };
    assert!(!changed(&empty, &empty.clone()));
    assert!(
        changed(&empty, &config),
        "a session_hosts edit needs a restart"
    );
}

// Provider keys match as the installed hosting resolver matches them (trimmed, case-folded, last
// entry in key order wins), so the boot check and the resolver give the same TUI verdict.
#[test]
fn herdr_check_reads_provider_keys_as_the_installed_resolver_does() {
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
    let herdr_endpoint = EndpointConfig {
        mode: EndpointMode::UserDefault,
        execution_node: "mac-mini".into(),
        socket_path: root.path().join("herdr.sock"),
        herdr_home: root.path().join("herdr"),
        herdr_session: "agentdesk".into(),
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
        let herdr = &mut config.session_hosts.herdr;
        herdr
            .endpoints
            .insert("mini".into(), herdr_endpoint.clone());
        herdr.channels.insert(channel.to_string(), "mini".into());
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
        let validated = validate(&config).is_ok();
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

/// Both session cores take registered TUI channels. A channel has one host, a node one core of a
/// kind, and one section at most names the default.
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
    let config = load(format!("{hc}, {rex}")).unwrap();
    let boot = BootSessionHosts::from_config(&config).unwrap();
    assert!(boot.channels().is_empty());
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
    let changed = crate::config_live_reload::restart_required_changes(&alone, &config);
    assert!(changed.contains(&"session_hosts"));

    let home = serde_json::to_string(&root.path().join("herdr")).unwrap();
    let book = endpoint("mac-book", &socket, &home);
    let twice = core("mac-mini", &socket);
    for (case, hosts) in [
        (
            "two cores for a channel",
            format!("{hc}, rex: {{endpoints: {here}, channels: {{'41': here}}}}"),
        ),
        (
            "Herdr and a core for a channel",
            format!("{hc}, herdr: {{endpoints: {{book: {book}}}, channels: {{'41': book}}}}"),
        ),
        (
            "two defaults",
            format!("{rex}, herdr_core: {{endpoints: {here}, default_endpoint: here}}"),
        ),
        (
            "Herdr and a core as the default",
            format!("{rex}, herdr: {{endpoints: {{book: {book}}}, default_endpoint: book}}"),
        ),
        (
            "an unknown endpoint",
            format!("rex: {{endpoints: {here}, channels: {{'41': there}}}}"),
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
            "an unregistered channel",
            format!("rex: {{endpoints: {here}, channels: {{'99': here}}}}"),
        ),
        (
            "a channel without a TUI",
            format!("rex: {{endpoints: {here}, channels: {{'43': here}}}}"),
        ),
        ("an unknown key", "rex: {endpoint: {}}".to_owned()),
    ] {
        assert!(load(hosts).is_err(), "{case} must refuse boot");
    }
}
