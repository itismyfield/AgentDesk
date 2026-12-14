use adk_discord::services::discord::session_runtime::{
    DiscordSession, create_git_worktree, reconstruct_managed_worktree_metadata,
};
use adk_runtime::config::set_agentdesk_root_for_test;
use adk_runtime::services::{git::GitCommand, provider::ProviderKind};
use agentdesk::router_test_support::reconstruct_unowned_managed_worktree;
use poise::serenity_prelude::ChannelId;

#[test]
fn managed_linked_worktree_skips_provider_reisolation_without_session_state() {
    let root = tempfile::tempdir().unwrap();
    let _env = set_agentdesk_root_for_test(root.path());
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo).unwrap();

    let git = |args: &[&str]| {
        GitCommand::new()
            .repo(&repo)
            .args(args)
            .run_output()
            .unwrap();
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "provider-isolation@test.invalid"]);
    git(&["config", "user.name", "Provider Isolation Test"]);
    std::fs::write(repo.join("README"), "test").unwrap();
    git(&["add", "README"]);
    git(&["commit", "-m", "initial"]);

    let (worktree_path, _) = create_git_worktree(
        repo.to_str().unwrap(),
        "restart-reisolation",
        "test-provider",
    )
    .unwrap();

    let mut session = DiscordSession {
        session_id: Some("preserved-session".to_string()),
        memento_context_loaded: true,
        memento_reflected: false,
        current_path: Some(worktree_path.clone()),
        history: Vec::new(),
        pending_uploads: Vec::new(),
        cleared: false,
        channel_id: Some(43_170_001),
        channel_name: Some("restart-reisolation".to_string()),
        category_name: None,
        last_active: tokio::time::Instant::now(),
        worktree: None,
        born_generation: 0,
    };
    reconstruct_managed_worktree_metadata(
        &mut session,
        &ProviderKind::Claude,
        ChannelId::new(43_170_001),
        &worktree_path,
    );

    assert!(session.worktree.is_some());
    assert_eq!(session.session_id.as_deref(), Some("preserved-session"));

    let mut conflicted_session = DiscordSession {
        worktree: None,
        ..session.clone()
    };
    assert!(!reconstruct_unowned_managed_worktree(
        &mut conflicted_session,
        Some("owner-channel"),
        &ProviderKind::Claude,
        ChannelId::new(43_170_003),
        &worktree_path,
    ));
    assert!(conflicted_session.worktree.is_none());

    git(&["-C", &worktree_path, "checkout", "--detach"]);
    let mut detached_session = DiscordSession {
        worktree: None,
        ..session.clone()
    };
    reconstruct_managed_worktree_metadata(
        &mut detached_session,
        &ProviderKind::Claude,
        ChannelId::new(43_170_002),
        &worktree_path,
    );
    assert!(detached_session.worktree.is_none());
}
