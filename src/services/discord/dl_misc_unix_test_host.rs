//! DL 나머지 영역 시험 중 `all(test, unix)` 사슬인 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "session_idle_cleanup_tests.rs"]
mod session_idle_cleanup_tests;

#[path = "host_defer_gate_tests.rs"]
mod host_defer_readiness_tests;

#[path = "session_locator_pg_tests.rs"]
mod session_locator_pg_tests;

#[cfg(test)]
mod restore_cwd_locator_tests {
    use crate::services::discord::session_runtime::restore_cwd::restore_session_cwd_from_db;

    #[cfg(all(test, unix))]
    #[tokio::test]
    async fn key_promotion_cwd_restore_uses_canonical_actual_locator_pg() {
        use crate::services::discord::session_locator_fixture_test_support::PromotionRig;
        let rig = PromotionRig::new(81190308).await;
        sqlx::query("UPDATE sessions SET cwd=$1 WHERE id=$2")
            .bind(rig.root.path().to_string_lossy().as_ref())
            .bind(rig.id)
            .execute(&rig.pool)
            .await
            .unwrap();
        let cwd = restore_session_cwd_from_db(
            Some(&rig.pool),
            &rig.shared.token_hash,
            &crate::services::provider::ProviderKind::Claude,
            "unrelated-preferred-name",
            rig.channel.get(),
        )
        .unwrap();
        assert_eq!(cwd.path, rig.root.path().to_string_lossy());
        rig.finish().await;
    }
}

#[path = "live_bridge/guard_tests.rs"]
mod live_bridge_guard_tests;

#[path = "../claude_tui/hook_server/codex_ingress_tests.rs"]
mod claude_tui_hook_server_codex_ingress_tests;
