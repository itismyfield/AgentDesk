use super::*;
use crate::services::discord::{
    runtime_store, status_panel_orphan_store as orphans,
    status_panel_singleton_store as singletons,
};
use crate::services::provider::ProviderKind;

fn seed(provider: &ProviderKind, token: &str, channel: u64, panel: u64) -> std::path::PathBuf {
    let path = runtime_store::discord_status_panel_singletons_root()
        .unwrap()
        .join(provider.as_str())
        .join(token)
        .join(format!("{channel}.json"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        serde_json::to_vec(&singletons::StatusPanelSingletonBinding {
            panel_message_id: panel,
            generation: 3,
        })
        .unwrap(),
    )
    .unwrap();
    path
}

#[tokio::test]
async fn boot_retirement_queues_only_this_bot_completed_singletons_idempotently() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let shared = crate::services::discord::make_shared_data_for_tests();
    let token = &shared.token_hash;
    let binding = seed(&provider, token, 586_301, 101);
    let other_token = seed(&provider, "other-token", 586_302, 102);
    let other_provider = seed(&ProviderKind::Codex, token, 586_303, 103);
    assert_eq!(enqueue_completed_singletons(&provider, token), 1);
    assert_eq!(orphans::load_pending(&provider, token), [(586_301, 101)]);

    let discord = crate::services::discord::test_fixtures::discord_http::MockDiscord::start().await;
    assert_eq!(
        orphans::drain(&discord.http, &shared, &provider, token).await,
        1
    );
    assert!(orphans::load_pending(&provider, token).is_empty());
    assert_eq!(enqueue_completed_singletons(&provider, token), 0);
    assert!(orphans::load_pending(&provider, token).is_empty());
    assert!(!binding.exists());
    assert!(other_token.exists());
    assert!(other_provider.exists());
    assert!(orphans::load_pending(&provider, "other-token").is_empty());
    assert!(orphans::load_pending(&ProviderKind::Codex, token).is_empty());
}

#[test]
fn boot_retirement_skips_malformed_zero_and_synthetic_panel_bindings() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let bad = seed(&provider, "mine", 586_307, 107);
    std::fs::write(bad, "malformed").unwrap();
    seed(&provider, "mine", 586_308, 0);
    seed(&provider, "mine", 586_309, 9_100_000_000_000_000_123);
    let directory = runtime_store::discord_status_panel_singletons_root()
        .unwrap()
        .join(provider.as_str())
        .join("mine");
    std::fs::write(
        directory.join("not-a-channel.json"),
        r#"{"panel_message_id":108,"generation":3}"#,
    )
    .unwrap();
    assert_eq!(enqueue_completed_singletons(&provider, "mine"), 0);
    assert!(orphans::load_pending(&provider, "mine").is_empty());
}

#[test]
fn boot_retirement_keeps_binding_when_orphan_queue_cannot_be_written() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let binding = seed(&provider, "mine", 586_310, 110);
    let orphan_root = runtime_store::discord_status_panel_orphans_root().unwrap();
    std::fs::create_dir_all(orphan_root.parent().unwrap()).unwrap();
    std::fs::write(orphan_root, "not a directory").unwrap();
    assert_eq!(enqueue_completed_singletons(&provider, "mine"), 0);
    assert!(binding.exists());
}

#[test]
fn boot_retirement_keeps_binding_when_same_message_is_a_protected_subagent_card() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let binding = seed(&provider, "mine", 586_311, 111);
    let original = std::fs::read(&binding).unwrap();
    orphans::record_subagent_card("mine", 586_311, 111, None);
    assert_eq!(orphans::subagent_cards("mine"), [(586_311, 111)]);

    assert_eq!(enqueue_completed_singletons(&provider, "mine"), 0);
    assert_eq!(orphans::subagent_cards("mine"), [(586_311, 111)]);
    assert_eq!(std::fs::read(binding).unwrap(), original);
}
