use super::{Config, load_from_path};

const BINDINGS: &str = "claude: {id: '41', runtime: tui}\n      codex: {id: '42', runtime: tui}";

#[test]
fn agent_channel_binding_preserves_yaml_contract() {
    use crate::config::{AgentChannelConfig, AgentChannels};

    let targets: AgentChannels =
        serde_yaml::from_str("qwen: 원창-qw\ncodex: ' 42 '\nclaude: {id: '43'}").unwrap();
    let saved = serde_yaml::to_string(&targets).unwrap();
    assert_eq!(
        serde_yaml::from_str::<AgentChannels>(&saved).unwrap(),
        targets
    );
    let named = targets.get("qwen").unwrap();
    assert_eq!(named.target().as_deref(), Some("원창-qw"));
    assert_eq!(named.channel_id(), None);
    assert_eq!(named.aliases(), ["원창-qw"]);
    assert_eq!(named.runtime_mode_raw(), None);
    assert!(named.thread_inherit);
    let numeric = targets.get("codex").unwrap();
    assert_eq!(numeric.channel_id().as_deref(), Some("42"));
    assert_eq!(numeric.channel_name(), None);
    assert_eq!(
        targets.get("claude").unwrap().channel_id().as_deref(),
        Some("43")
    );

    let detailed_yaml = "id: ' 42 '\nname: review\naliases: [' review ', ' triage ', ' ']\n\
                         runtime: ' tui '";
    let detailed: AgentChannelConfig = serde_yaml::from_str(detailed_yaml).unwrap();
    assert_eq!(
        serde_yaml::to_value(&detailed).unwrap(),
        serde_yaml::from_str::<serde_yaml::Value>(detailed_yaml).unwrap()
    );
    assert_eq!(detailed.target().as_deref(), Some("42"));
    assert_eq!(detailed.channel_id().as_deref(), Some("42"));
    assert_eq!(detailed.aliases(), ["review", "triage"]);
    assert_eq!(detailed.runtime_mode_raw().as_deref(), Some("tui"));
}

fn load_fixture(
    root: &std::path::Path,
    writer: &str,
    bindings: &str,
    providers: &str,
) -> anyhow::Result<Config> {
    let path = root.join("agentdesk.yaml");
    let data_dir = serde_json::to_string(&root.join("data")).unwrap();
    std::fs::write(
        &path,
        format!(
            "server: {{}}\ndata:\n  dir: {data_dir}\nproviders: {providers}\n\
             agents:\n  - id: writer-fixture\n    name: Writer fixture\n    channels:\n      {bindings}\n\
             {writer}\n"
        ),
    )?;
    // Loading resolves paths against AGENTDESK_ROOT_DIR, which parallel tests set under this lock.
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    load_from_path(&path)
}

// The disk loader rejects malformed membership and targets without one valid TUI identity.
#[test]
fn writer_channels_disk_loader_rejects_invalid_membership_and_identity() {
    let root = tempfile::tempdir_in(crate::runtime_layout::REPO_ROOT).unwrap();
    load_fixture(
        root.path(),
        "tui_o: {writer: {channels: [41]}}",
        BINDINGS,
        "{}",
    )
    .expect("valid TUI channel fixture");
    let cases = [
        ("zero", "[0]", BINDINGS, "{}"),
        ("string", "['41']", BINDINGS, "{}"),
        ("negative", "[-1]", BINDINGS, "{}"),
        ("float", "[41.0]", BINDINGS, "{}"),
        ("overflow", "[18446744073709551616]", BINDINGS, "{}"),
        ("unregistered", "[99]", BINDINGS, "{}"),
        (
            "non_tui_runtime",
            "[41]",
            "claude: {id: '41', tui_hosting: false}",
            "{}",
        ),
        (
            "non_tui_provider",
            "[41]",
            "gemini: {id: '41', runtime: tui}",
            "{}",
        ),
        (
            "provider_kind_conflict",
            "[41]",
            "claude: {id: '41', runtime: tui}\n      codex: {id: '41', runtime: tui}",
            "{}",
        ),
        (
            "invalid_channel_runtime",
            "[41]",
            "claude: {id: '41', runtime: typographical-error}",
            "{}",
        ),
        (
            "invalid_provider_runtime",
            "[41]",
            "claude: {id: '41'}",
            "{claude: {runtime: typographical-error, tui_hosting: true}}",
        ),
        (
            "normalized_provider_non_tui",
            "[41]",
            "claude: {id: '41'}",
            "{' CLAUDE ': {tui_hosting: false}}",
        ),
        (
            "ambiguous_provider_aliases",
            "[41]",
            "claude: {id: '41', runtime: tui}",
            "{claude: {runtime: tui}, ' CLAUDE ': {tui_hosting: false}}",
        ),
    ];
    let mut accepted = Vec::new();
    for (name, channels, bindings, providers) in cases {
        let writer = format!("tui_o: {{writer: {{channels: {channels}}}}}");
        match load_fixture(root.path(), &writer, bindings, providers) {
            Ok(_) => accepted.push(name),
            Err(error) => assert!(
                format!("{error:#}").contains("tui_o.writer.channels"),
                "{name}: rejection must identify writer membership: {error:#}"
            ),
        }
    }
    assert!(
        accepted.is_empty(),
        "invalid writer settings accepted: {accepted:?}"
    );
}

// `all_tui` selects the TUI bindings and skips the rest, never sits beside a non-empty list, and
// applies at restart; the list mode serializes as before.
#[test]
fn writer_all_tui_selects_only_tui_bindings_and_applies_on_restart() {
    use crate::config_live_reload::restart_required_changes;
    use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
    use crate::services::tui_o::channel_policy::BootChannels;
    // Loading resolves paths against AGENTDESK_ROOT_DIR, which parallel tests set under this lock.
    let _env = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let root = tempfile::tempdir_in(crate::runtime_layout::REPO_ROOT).unwrap();
    let path = root.path().join("agentdesk.yaml");
    let data_dir = serde_json::to_string(&root.path().join("data")).unwrap();
    let load = |cluster: &str, writer: &str| {
        let agents = "agents:\n  - id: tui\n    name: TUI\n    channels:\n      \
            claude: {id: '41', runtime: tui}\n      codex: {id: '42', runtime: tui}\n      \
            gemini: {id: '43'}\n  - id: pipe\n    name: Pipe\n    channels:\n      \
            claude: {id: '44', tui_hosting: false}\n      codex: {id: '45', tui_hosting: false}\n";
        let yaml = format!("server: {{}}\ndata:\n  dir: {data_dir}\n{cluster}{agents}{writer}\n");
        std::fs::write(&path, yaml).unwrap();
        load_from_path(&path)
    };
    let all = load("", "tui_o: {writer: {all_tui: true}}").unwrap();
    let boot = BootChannels::validate(&all).unwrap();
    assert_eq!(
        boot.channels().iter().copied().collect::<Vec<_>>(),
        [41, 42]
    );
    assert_eq!(
        (boot.kind(41), boot.kind(42)),
        (Some(ClaudeTui), Some(CodexTui))
    );
    let pointer = |config: &Config| {
        let value = serde_json::to_value(config).unwrap();
        value.pointer("/tui_o/writer/all_tui").cloned()
    };
    assert_eq!(pointer(&all), Some(serde_json::json!(true)));

    let listed = load("", "tui_o: {writer: {channels: [41, 42]}}").unwrap();
    assert_eq!(pointer(&listed), None);
    assert!(restart_required_changes(&listed, &all).is_empty());
    let one = load("", "tui_o: {writer: {channels: [41]}}").unwrap();
    for (old, new) in [(&one, &all), (&all, &one)] {
        let changes = restart_required_changes(old, new);
        assert!(changes.contains(&"tui_o.writer.channels"), "{changes:?}");
    }

    let both = load("", "tui_o: {writer: {all_tui: true, channels: [41]}}").unwrap_err();
    assert!(
        format!("{both:#}").contains("cannot be combined"),
        "{both:#}"
    );
    load("", "tui_o: {writer: {all_tui: true, channels: []}}").unwrap();
    let unnamed = "cluster: {enabled: true, instance_id: a}\n";
    let home = load(unnamed, "tui_o: {writer: {all_tui: true}}").unwrap_err();
    assert!(
        format!("{home:#}").contains("cluster.gateway_preferred_instance_id"),
        "{home:#}"
    );
    load(unnamed, "tui_o: {writer: {all_tui: false}}").unwrap();
}

#[test]
fn readers_s1b_dormant_disk_loader_rejects_zero_invalid_and_unselected_ids() {
    let root = tempfile::tempdir_in(crate::runtime_layout::REPO_ROOT).unwrap();
    load_fixture(
        root.path(),
        "tui_o: {writer: {channels: [41], dormant_channels: [41]}}",
        BINDINGS,
        "{}",
    )
    .expect("rejection cases must not pass merely because the key is unknown");
    for dormant in [
        "[0]",
        "['41']",
        "[-1]",
        "[41.0]",
        "[18446744073709551616]",
        "[42]",
        "[99]",
    ] {
        let writer = format!("tui_o: {{writer: {{channels: [41], dormant_channels: {dormant}}}}}");
        let error = load_fixture(root.path(), &writer, BINDINGS, "{}").unwrap_err();
        assert!(
            format!("{error:#}").contains("dormant_channels"),
            "{dormant}: rejection must identify dormant membership: {error:#}"
        );
    }
    assert!(
        load_fixture(
            root.path(),
            "tui_o: {writer: {all_tui: false, dormant_channels: [41]}}",
            BINDINGS,
            "{}",
        )
        .is_err(),
        "a dormant list alone must not select an O writer"
    );
}

#[test]
fn readers_s1b_dormant_disk_loader_validates_actual_all_tui_selection() {
    let root = tempfile::tempdir_in(crate::runtime_layout::REPO_ROOT).unwrap();
    let bindings = "claude: {id: '41', runtime: tui}\n      codex: {id: '42', tui_hosting: false}";
    let config = load_fixture(
        root.path(),
        "tui_o: {writer: {all_tui: true, dormant_channels: [41, 41]}}",
        bindings,
        "{}",
    )
    .expect("all_tui dormant membership uses the resolved TUI selection");
    let value = serde_json::to_value(config).unwrap();
    assert_eq!(
        value.pointer("/tui_o/writer/dormant_channels"),
        Some(&serde_json::json!([41]))
    );
    for dormant in ["[0]", "[42]", "[99]"] {
        let writer = format!("tui_o: {{writer: {{all_tui: true, dormant_channels: {dormant}}}}}");
        assert!(
            load_fixture(root.path(), &writer, bindings, "{}").is_err(),
            "all_tui must reject non-selected dormant IDs: {dormant}"
        );
    }
}

/// What the boot selection hands the writer and turn mode: selected channels, late adoption, and
/// the owned channels turn confirmation would offer to retirement.
fn boot_selection(config: &Config) -> (Vec<u64>, bool, Vec<u64>) {
    use crate::services::tui_o::channel_policy::BootChannels;
    let boot = BootChannels::validate(config).unwrap();
    let channels: Vec<u64> = boot.channels().iter().copied().collect();
    let turn = crate::services::tui_o::channel_policy::tui_o_of(config)
        .turn
        .clone();
    assert_eq!(&turn, boot.turn());
    let offered = channels
        .iter()
        .copied()
        .filter(|&id| turn.selects(id))
        .collect();
    (channels, boot.late_adopt_capable(), offered)
}

// Unset writer and turn flags select every TUI binding; a list or an explicit false keeps its mode.
#[test]
fn tui_o_defaults_select_every_tui_binding_unless_a_list_or_false_says_otherwise() {
    let root = tempfile::tempdir_in(crate::runtime_layout::REPO_ROOT).unwrap();
    let bindings = "claude: {id: '41', runtime: tui}\n      codex: {id: '42', runtime: tui}\n      \
                    gemini: {id: '43'}";
    let select =
        |writer: &str| boot_selection(&load_fixture(root.path(), writer, bindings, "{}").unwrap());
    let all = (vec![41, 42], true, vec![41, 42]);
    for writer in [
        "",
        "tui_o: {tool_cards: {enabled: false}}",
        "tui_o: {writer: {channels: []}}",
    ] {
        assert_eq!(select(writer), all, "{writer:?}");
    }
    let cases = [
        ("tui_o: {writer: {all_tui: false}}", (vec![], true, vec![])),
        (
            "tui_o: {writer: {channels: [41]}}",
            (vec![41], true, vec![41]),
        ),
        (
            "tui_o: {writer: {late_adopt: false}}",
            (vec![41, 42], false, vec![41, 42]),
        ),
        (
            "tui_o: {turn: {all_owned: false}}",
            (vec![41, 42], true, vec![]),
        ),
        (
            "tui_o: {turn: {channels: [42]}}",
            (vec![41, 42], true, vec![42]),
        ),
    ];
    for (writer, expected) in cases {
        assert_eq!(select(writer), expected, "{writer:?}");
    }
}

// A cluster node without both ids keeps booting with the default selection off; an explicit
// selection still refuses the boot.
#[test]
fn tui_o_default_selection_turns_off_on_a_cluster_node_without_ids() {
    let root = tempfile::tempdir_in(crate::runtime_layout::REPO_ROOT).unwrap();
    let cluster = "cluster: {enabled: true, instance_id: a}\ntui_o:";
    let load =
        |writer: &str| load_fixture(root.path(), &format!("{cluster} {writer}"), BINDINGS, "{}");
    let (channels, _, offered) = boot_selection(&load("{}").expect("default selection boots"));
    assert_eq!((channels, offered), (vec![], vec![]));
    for writer in ["{writer: {all_tui: true}}", "{writer: {channels: [41]}}"] {
        let error = load(writer).unwrap_err();
        assert!(
            format!("{error:#}").contains("cluster.gateway_preferred_instance_id"),
            "{writer}: {error:#}"
        );
    }
}
