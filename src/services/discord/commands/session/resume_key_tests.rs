use crate::domain::ids::{ChannelId, UserId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::actions::cancel_backstop_tests::{
    ActionTransport, invoke_real_slash_action,
};
use crate::services::chat::terminal::relay_e2e::discord_mock;

#[test]
fn resume_without_a_channel_name_does_not_blame_the_workspace() {
    let (root, workspace) = workspace_fixture();
    let _env = crate::config::set_agentdesk_root_for_test(root.path());
    let channel = ChannelId::new(discord_mock::CHANNEL_ID);
    assert!(
        crate::services::chat::settings::resolve_workspace(channel, None).as_deref()
            == workspace.to_str(),
        "the fixture binds a workspace"
    );

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("resume action runtime");
    runtime.block_on(async {
        let shared =
            crate::services::chat::discord_fixture::make_shared_data_for_tests_with_storage(None);
        let owner = UserId::new(42);
        shared.settings.write().await.owner_user_id = Some(owner.get());
        let data = crate::services::chat::Data {
            shared,
            token: "test-token".into(),
            provider: ProviderKind::Claude,
        };
        let transport = ActionTransport::new(discord_mock::DiscordMockState::new()).await;
        let answered = invoke_real_slash_action(
            &transport.ctx,
            &data,
            channel,
            owner,
            super::cmd_resume(),
            "resume",
        )
        .await;
        assert!(answered);
        let replies = transport.followup_contents();
        let [reply] = replies.as_slice() else {
            panic!("one reply: {replies:?}");
        };
        assert!(reply.contains("이어 갈 대화"), "{reply}");
        assert!(!reply.contains("session_key"), "{reply}");
        assert!(!reply.contains("workspace"), "{reply}");
    });
}

fn workspace_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().expect("command runtime root");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace dir");
    let config = crate::runtime_layout::config_file_path(root.path());
    std::fs::create_dir_all(config.parent().unwrap()).expect("config dir");
    let yaml = format!(
        "server: {{}}\nagents:\n  - id: resume-fixture\n    name: Resume Fixture\n    provider: claude\n    channels:\n      claude:\n        id: '{}'\n        workspace: {}\n",
        discord_mock::CHANNEL_ID,
        serde_json::to_string(&workspace).unwrap(),
    );
    std::fs::write(&config, yaml).expect("fixture config");
    (root, workspace)
}
