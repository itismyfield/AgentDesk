use super::*;
use crate::services::chat::discord_fixture::make_shared_data_for_tests;

#[tokio::test]
async fn membership_change_rejects_old_callback_and_current_callback_holds_lock() {
    let registry = crate::services::chat::outbound::registry::new_registry();
    registry
        .register("codex".into(), make_shared_data_for_tests())
        .await;
    let old = registry.unbound_runtime_snapshot().await;
    registry
        .register("codex".into(), make_shared_data_for_tests())
        .await;
    let mut calls = 0;
    assert_eq!(
        registry.with_unbound_membership(old.generation, || calls += 1),
        Err("membership")
    );
    assert_eq!(calls, 0);

    let current = registry.unbound_runtime_snapshot().await;
    assert_eq!(
        registry.with_unbound_membership(current.generation, || {
            assert!(registry.providers.try_lock().is_err());
            calls += 1;
            7
        }),
        Ok(7)
    );
    assert_eq!(calls, 1);
    assert!(registry.providers.try_lock().is_ok());
}
