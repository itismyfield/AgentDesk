use crate::config::AgentDef;
use crate::services::channel_roles::config_projection::role_projection_from_channel;
use crate::services::discord::settings::RoleBinding;

#[test]
fn memory_group_reaches_channel_bindings() {
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::config::set_agentdesk_root_for_test(root.path());
    let agent: AgentDef = serde_yaml::from_str(
        "id: ch-td\nname: Test\nmemory_group: cookingheart\nchannels:\n  claude:\n    id: '4242'\n",
    )
    .unwrap();
    let binding = RoleBinding::from(role_projection_from_channel(
        &agent,
        "claude",
        agent.channels.get("claude").unwrap(),
    ));
    assert_eq!(binding.memory.memory_group.as_deref(), Some("cookingheart"));
}
