use super::*;
use crate::config::snapshot_reader_support::{Fixture, isolated};
use crate::services::channel_roles::config_projection::channel_has_agent_binding;

const A: &str = "agents:\n  - {id: self, name: Self, provider: claude}\n  - {id: peer-a, name: Peer A, provider: claude}\n";
const B: &str = "agents:\n  - {id: disk-b, name: Disk B, provider: claude}\n";

#[test]
fn shared_config_uses_snapshot_and_editor_keeps_fresh_disk() {
    isolated(|| {
        let fixture = Fixture::new();
        fixture.install(A, B);
        let config = load_agentdesk_config().unwrap();
        assert_eq!(
            config.agents.len(),
            2,
            "the published config retains both agents"
        );
        assert_eq!(config.agents[1].id, "peer-a");
        assert_eq!(
            load_agent_setup_config(fixture.root()).unwrap().0.agents[0].id,
            "disk-b"
        );
        fixture.reload();
        assert_eq!(load_agentdesk_config().unwrap().agents[0].id, "disk-b");
    });
}

#[test]
fn shared_config_keeps_standalone_missing_and_invalid_file_contract() {
    isolated(|| {
        let fixture = Fixture::new();
        assert!(load_agentdesk_config().is_none());
        fixture.write(B);
        assert_eq!(load_agentdesk_config().unwrap().agents[0].id, "disk-b");
        std::fs::write(&fixture.path, "agents: [").unwrap();
        assert!(load_agentdesk_config().is_none());
    });
}

#[test]
fn card_channel_binding_tracks_validated_reload() {
    isolated(|| {
        let fixture = Fixture::new();
        let initial = "agents:\n  - id: relay\n    name: Relay\n    provider: claude\n    channel: {id: '42'}\n  - id: second\n    name: second\n    provider: codex\n    channel: '43'\n";
        let renamed = initial.replace("name: Relay", "name: Relay2");
        fixture.install(initial, &renamed);

        let bound = |id| channel_has_agent_binding(ChannelId::new(id), None);
        assert!(bound(42));
        assert!(bound(43));
        assert!(!bound(44));
        let reload = |restart_required| {
            let outcome = crate::config_live_reload::reload_from_path(
                &fixture.path,
                crate::services::tui_o::channel_policy::writer_boot,
            );
            assert_eq!(
                outcome,
                crate::config_live_reload::ReloadOutcome::Applied { restart_required }
            );
        };
        reload(vec!["agents.*.name"]);
        let updated = renamed.replace("id: '42'", "id: '42', owner_id: 7");
        fixture.write(&updated);
        reload(vec![]);
        assert!(bound(42));
        assert!(bound(43));
        assert!(!bound(44));
        fixture.write(&updated.replace("'42'", "'44'"));
        assert!(bound(42));
        assert!(!bound(44));
        fixture.reload();
        assert!(!bound(42));
        assert!(bound(43));
        assert!(bound(44));
    });
}

#[test]
fn remote_reply_slot_cannot_start_a_gateway() {
    let config: Config = serde_json::from_value(serde_json::json!({
        "server": {},
        "agents": [{"id":"local","name":"Local","provider":"claude","channel":"123"}],
        "discord":{"bots":{"reply_only":{},"claude":{},"provider":{"provider":"claude"}}},
        "remote_agents":{"bindings":[{"channel_id":321,"ingress_bot_user_id":789,"service":"pilot","reply_bot":"reply_only"}]}
    })).unwrap();
    let mut rebound = config.clone();
    rebound.remote_agents.bindings.clear();
    let expected = HashSet::from(["claude".to_owned(), "provider".to_owned()]);
    assert_eq!(agent_bot_names(&config), expected);
    assert_eq!(agent_bot_names(&rebound), expected);
}
