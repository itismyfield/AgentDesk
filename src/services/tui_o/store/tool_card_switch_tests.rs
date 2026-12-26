use super::*;
use crate::services::tui_o::shadow::tap::{ToolCardsConfig, TuiOConfig};

fn reader(root: &Path) -> Arc<dyn Fn() -> Level + Send + Sync> {
    ToolCardSwitch::Tool.for_root(root, 123, Arc::new(|| true))
}

#[test]
fn absent_config_and_missing_channel_override_default_on() {
    let config: TuiOConfig = serde_yaml::from_str("{}").unwrap();
    assert!(config.tool_cards.enabled);
    assert!(ToolCardsConfig::default().enabled);
    let root = tempfile::tempdir().unwrap();
    assert_eq!(reader(root.path())(), Level::Detail);
    assert_eq!(ToolCardSwitch::Tool.status(root.path(), 123), Ok(None));
    assert!(
        !root.path().join(DIR_NAME).exists(),
        "reading creates no files"
    );
}

#[test]
fn malformed_wrong_schema_and_oversized_preferences_fail_closed() {
    for bytes in [
        b"broken".to_vec(),
        br#"{"schema":2,"enabled":"detail","by":1,"at":"2026-10-19T00:00:00Z"}"#.to_vec(),
        br#"{"schema":1,"enabled":true,"by":1,"at":"2026-10-19T00:00:00Z"}"#.to_vec(),
        br#"{"schema":1,"enabled":"other","by":1,"at":"2026-10-19T00:00:00Z"}"#.to_vec(),
        vec![b' '; MAX_BYTES as usize + 1],
    ] {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join(DIR_NAME)).unwrap();
        fs::write(path(root.path(), 123, ToolCardSwitch::Tool), bytes).unwrap();
        assert_eq!(reader(root.path())(), Level::Off);
        assert!(ToolCardSwitch::Tool.status(root.path(), 123).is_err());
    }
}

#[test]
fn production_channel_reader_observes_live_config_without_reconstruction() {
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        root.path(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
    ToolCardSwitch::Tool
        .set(root.path(), 123, true, 456)
        .unwrap();
    let live = ToolCardSwitch::Tool.for_channel(123);
    assert!(live());
    let mut config = crate::config::Config::default();
    config.tui_o = Some(TuiOConfig::default());
    config.tui_o.as_mut().unwrap().tool_cards.enabled = false;
    crate::config_live_reload::install(config.clone());
    assert!(!live());
    config.tui_o.as_mut().unwrap().tool_cards.enabled = true;
    crate::config_live_reload::install(config);
    assert!(live());
}

#[test]
fn roots_are_isolated_and_old_config_shape_accepts_the_new_key() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    ToolCardSwitch::Tool
        .set(first.path(), 123, false, 456)
        .unwrap();
    assert_eq!(reader(first.path())(), Level::Off);
    assert_eq!(reader(second.path())(), Level::Detail);
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct OldConfig {
        writer: super::super::super::shadow::tap::WriterChannelsConfig,
    }
    let old: OldConfig = serde_yaml::from_str("tool_cards:\n  enabled: true\n").unwrap();
    assert!(old.writer.channels.is_empty());
    let future: ToolCardsConfig =
        serde_yaml::from_str("enabled: true\nfuture_option: true\n").unwrap();
    assert!(future.enabled);
}

#[test]
fn a_thread_follows_its_parents_switch_until_it_has_its_own() {
    use crate::services::channel_roles::config_projection::remember_thread_parent;

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let install = |inherit: bool| {
        let yaml = format!(
            "server: {{}}\nagents:\n  - id: lane\n    name: Lane\n    provider: codex\n    channels:\n      codex: {{id: '10926001', thread_inherit: {inherit}}}\n"
        );
        crate::config_live_reload::install(serde_yaml::from_str(&yaml).unwrap());
    };
    let (parent, thread) = (10_926_001, 10_926_002);
    remember_thread_parent(ChannelId::new(thread), ChannelId::new(parent));
    for kind in [ToolCardSwitch::Tool, ToolCardSwitch::Thinking] {
        let root = tempfile::tempdir().unwrap();
        let live = kind.for_root(root.path(), thread, Arc::new(|| true));
        let shown = || {
            let status = effective(true, &kind.status(root.path(), thread));
            assert_eq!(live(), status, "{kind:?}");
            status != Level::Off
        };
        install(true);
        assert!(shown());
        if kind == ToolCardSwitch::Tool {
            kind.set(root.path(), parent, Level::Minimal, 456).unwrap();
            assert_eq!(live(), Level::Minimal);
        }
        kind.set(root.path(), parent, false, 456).unwrap();
        assert!(!shown());
        install(false);
        assert!(shown());
        install(true);
        kind.set(root.path(), thread, true, 456).unwrap();
        assert!(shown());
    }
}

#[test]
fn an_agy_thread_found_after_a_restart_follows_its_parents_switch() {
    use crate::services::tui_o::channel_policy::BootChannels;

    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    let (parent, thread) = (10_926_021_u64, 10_926_022_u64);
    let config: crate::config::Config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id": "lane", "name": "Lane", "channels": {
            "antigravity": {"id": parent.to_string(), "runtime": "tui"}
        }}],
        "tui_o": {"writer": {"channels": [parent], "all_tui": false}},
    }))
    .unwrap();
    let boot = BootChannels::validate(&config).unwrap();
    crate::config_live_reload::install(config);
    let read = serde_json::from_value(serde_json::json!({
        "id": thread.to_string(), "parent_id": parent.to_string(), "type": 11, "name": "fixture"
    }))
    .unwrap();
    assert!(boot.record_agy_thread(&read));
    for kind in [ToolCardSwitch::Tool, ToolCardSwitch::Thinking] {
        let root = tempfile::tempdir().unwrap();
        kind.set(root.path(), parent, false, 456).unwrap();
        assert!(
            effective(true, &kind.status(root.path(), thread)) == Level::Off,
            "{kind:?}"
        );
    }
}

#[test]
fn level_persists_across_cache_restart_and_thinking_keeps_the_boolean_schema() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let mut live = reader(root);
    for (level, name) in [
        (Level::Detail, "detail"),
        (Level::Off, "off"),
        (Level::Minimal, "minimal"),
    ] {
        ToolCardSwitch::Tool.set(root, 123, level, 456).unwrap();
        assert_eq!(live(), level);
        let file = path(root, 123, ToolCardSwitch::Tool);
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(json["enabled"], name);
        assert_eq!(json["schema"], 1);
        let _ = VERSIONS.lock().unwrap().remove(&file);
        live = reader(root);
        assert_eq!(live(), level);
    }
    let thinking = path(root, 123, ToolCardSwitch::Thinking);
    fs::write(
        &thinking,
        br#"{"schema":1,"enabled":true,"by":456,"at":"2026-10-19T00:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(
        effective(true, &ToolCardSwitch::Thinking.status(root, 123)),
        Level::Detail
    );
    ToolCardSwitch::Thinking.set(root, 123, false, 456).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&thinking).unwrap()).unwrap();
    assert_eq!(json["enabled"], false);
    assert_eq!(json["schema"], 1);
    assert_eq!(reader(root)(), Level::Minimal);
}
