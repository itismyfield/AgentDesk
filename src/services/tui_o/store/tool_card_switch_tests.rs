use super::*;
use std::fs;

fn reader(root: &Path) -> Arc<dyn Fn() -> Level + Send + Sync> {
    ToolCardSwitch::Tool.for_root(root, 123)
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
        let live = kind.for_root(root.path(), thread);
        let shown = || {
            let status = kind.policy().effective(&kind.status(root.path(), thread));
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
fn display_defaults_reload_on_open_threads_without_overriding_channel_choices() {
    use crate::config_live_reload::{ReloadOutcome, reload_from_path, test_live_guard};
    use crate::services::channel_roles::config_projection::remember_thread_parent;
    use ToolCardSwitch::{Thinking, Tool};

    let _live = test_live_guard(crate::config::test_env_lock::acquire_shared_test_env_lock());
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("agentdesk.yaml");
    fs::write(&path, "server: {}\ntui_o: {tool_cards: {}}\n").unwrap();
    crate::config_live_reload::install(crate::config::load_from_path(&path).unwrap());
    let reload = |fields: &str| {
        fs::write(
            &path,
            format!("server: {{}}\ntui_o:\n  tool_cards: {{{fields}}}\n"),
        )
        .unwrap();
        let outcome = reload_from_path(&path, || None);
        assert!(
            matches!(&outcome, ReloadOutcome::Applied { restart_required } if restart_required.is_empty()),
            "{outcome:?}"
        );
    };
    let (parent, thread, other) = (10_926_031, 10_926_032, 10_926_033);
    remember_thread_parent(ChannelId::new(thread), ChannelId::new(parent));
    let levels = |channel| {
        let tool = Tool.for_root(root, channel);
        let thinking = Thinking.for_root(root, channel);
        move || (tool(), thinking())
    };
    let subscribed = levels(thread);
    assert_eq!(subscribed(), (Level::Detail, Level::Detail));
    reload("default_level: off, default_thinking: false");
    assert_eq!(subscribed(), (Level::Off, Level::Off));
    assert_eq!(levels(parent)(), (Level::Off, Level::Off));
    Tool.set(root, parent, Level::Detail, 456).unwrap();
    Thinking.set(root, parent, true, 456).unwrap();
    assert_eq!(subscribed(), (Level::Detail, Level::Detail));
    assert_eq!(levels(other)(), (Level::Off, Level::Off));
    reload("enabled: false");
    assert_eq!(subscribed(), (Level::Off, Level::Detail));
    reload("default_level: minimal");
    assert_eq!(levels(other)(), (Level::Minimal, Level::Detail));
    assert_eq!(subscribed(), (Level::Detail, Level::Detail));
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
    let read = crate::domain::channel::ChannelInfo::thread_for_test(thread, parent);
    assert!(boot.record_agy_thread(&read));
    for kind in [ToolCardSwitch::Tool, ToolCardSwitch::Thinking] {
        let root = tempfile::tempdir().unwrap();
        kind.set(root.path(), parent, false, 456).unwrap();
        assert!(
            kind.policy().effective(&kind.status(root.path(), thread)) == Level::Off,
            "{kind:?}"
        );
    }
}

#[test]
fn level_persists_across_cache_restart_and_thinking_keeps_the_boolean_schema() {
    let _live = crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    );
    crate::config_live_reload::install(crate::config::Config::default());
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
        ToolCardSwitch::Thinking
            .policy()
            .effective(&ToolCardSwitch::Thinking.status(root, 123)),
        Level::Detail
    );
    ToolCardSwitch::Thinking.set(root, 123, false, 456).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&fs::read(&thinking).unwrap()).unwrap();
    assert_eq!(json["enabled"], false);
    assert_eq!(json["schema"], 1);
    assert_eq!(reader(root)(), Level::Minimal);
}
