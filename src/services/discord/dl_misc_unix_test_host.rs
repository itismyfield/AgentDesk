//! DL 나머지 영역 시험 중 `all(test, unix)` 사슬인 것을 ROOT binary에서 돌리는 host. `#[path]` 선언만 둔다.

#[path = "session_idle_cleanup_tests.rs"]
mod session_idle_cleanup_tests;

#[path = "host_defer_gate_tests.rs"]
mod host_defer_readiness_tests;

#[path = "session_locator_pg_tests.rs"]
mod session_locator_pg_tests;

mod restore_cwd_locator_tests {
    use crate::services::discord::session_runtime::restore_cwd::restore_session_cwd_from_db;

    #[cfg(all(test, unix))]
    #[tokio::test]
    async fn key_promotion_cwd_restore_uses_canonical_actual_locator_pg() {
        use crate::services::discord::session_locator_fixture_test_support::PromotionRig;
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let rig = PromotionRig::new(81190308).await;
        sqlx::query("UPDATE sessions SET cwd=$1 WHERE id=$2")
            .bind(rig.root.path().to_string_lossy().as_ref())
            .bind(rig.id)
            .execute(&rig.pool)
            .await
            .unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let opened = connections.clone();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_connect(move |_, _| {
                opened.fetch_add(1, Ordering::Relaxed);
                Box::pin(async { Ok(()) })
            })
            .connect_with((*rig.pool.connect_options()).clone())
            .await
            .unwrap();
        let initial = connections.load(Ordering::Relaxed);
        assert_eq!(initial, 1);
        let cwd = restore_session_cwd_from_db(
            Some(&pool),
            &rig.shared.token_hash,
            &crate::services::provider::ProviderKind::Claude,
            "unrelated-preferred-name",
            rig.channel.get(),
            None,
        )
        .await;
        let additional = connections.load(Ordering::Relaxed) - initial;
        pool.close().await;
        let cwd = cwd.unwrap();
        assert_eq!(cwd.path, rig.root.path().to_string_lossy());
        assert!(cwd.channel_scoped);
        rig.finish().await;
        assert_eq!(additional, 0, "new PG connections during cwd restoration");
    }
}

#[path = "live_bridge/guard_tests.rs"]
mod live_bridge_guard_tests;

#[path = "../claude_tui/hook_server/codex_ingress_tests.rs"]
mod claude_tui_hook_server_codex_ingress_tests;
