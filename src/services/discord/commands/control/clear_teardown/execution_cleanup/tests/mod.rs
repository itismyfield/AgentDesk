use super::*;
use crate::services::cluster::intake_router_hook::owner_record::cleanup::tests::Fixture;
use serde_json::json;

#[tokio::test]
async fn owner_cleanup_missing_hosted_execution_needs_operator_pg() {
    let channel = 73369304;
    let binding = json!({"host":"herdr_core","endpoint":"local","owner":"cleanup-hosted-fixture","root":"fixture","execution_nonce":"0123456789abcdef0123456789abcdef"});
    let fx = Fixture::with_native(channel, Some(binding)).await;
    let shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
    let row = cleanup::claim(&fx.pool, &fx.row().await)
        .await
        .unwrap()
        .unwrap();
    let response = run(&shared, &row).await;
    assert_eq!(response, Response::NeedsOperator);
    assert!(cleanup::respond(&fx.pool, &row, response).await.unwrap());
    assert_eq!(fx.row().await.routing_cleanup_state, "needs_operator");
}

#[cfg(unix)]
#[tokio::test]
async fn owner_cleanup_process_preserves_execution_files_and_conversation_pg() {
    use crate::services::provider::cancel_token_cleanup::executor::take_requested_intents_for_test;
    use crate::services::session_host;
    use crate::services::tui_o::cutover;
    use crate::services::tui_o::ownership::execution::{tests::native_for, validate_local};

    if !cutover::test_override::isolated_binding_case(concat!(
        module_path!(),
        "::owner_cleanup_process_preserves_execution_files_and_conversation_pg"
    )) {
        return;
    }

    let _root = crate::config::TestRuntimeRootGuard::new();
    for (channel, provider) in [(73369305, "codex"), (73369306, "claude")] {
        let mut binding = native_for(channel, provider);
        validate_local(provider, channel, "mac-a", &binding).unwrap();
        binding["host"] = json!("process");
        let owner = binding["owner"].as_str().unwrap();
        let marker = session_host::session_temp_path(owner, "spawn_nonce");
        let fx = Fixture::with_native_provider(channel, provider, Some(binding.clone())).await;
        let mut shared = discord::make_shared_data_for_tests_with_storage(Some(fx.pool.clone()));
        if provider == "codex" {
            Arc::get_mut(&mut shared).unwrap().provider =
                crate::services::provider::ProviderKind::Codex;
        }
        let id = ChannelId::new(channel);
        discord::rebind_channel_session(&shared, id, "/tmp", "successor").await;
        let row = cleanup::claim(&fx.pool, &fx.row().await)
            .await
            .unwrap()
            .unwrap();
        let response = run(&shared, &row).await;
        assert!(cleanup::respond(&fx.pool, &row, response).await.unwrap());
        let retained = fx.row().await;
        assert_eq!(response, Response::NeedsOperator);
        assert_eq!(retained.routing_cleanup_attempts, 0);
        assert!(take_requested_intents_for_test().is_empty());
        assert_eq!(
            std::fs::read_to_string(marker).unwrap(),
            binding["execution_nonce"].as_str().unwrap()
        );
        assert_eq!(
            shared.core.lock().await.sessions[&id].session_id.as_deref(),
            Some("successor")
        );
        assert_eq!(retained.routing_cleanup_state, "needs_operator");
        assert_eq!(retained.routing_cleanup.native.as_ref(), Some(&binding));
        fx.pool.close().await;
    }
}

#[cfg(unix)]
pub(crate) mod hosted_postlude;
