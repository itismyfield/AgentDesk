use super::*;

#[cfg(test)]
mod restored_session_cwd_channel_isolation_pg_tests {
    //! #3207 (part 2) P0-b: watcher restart recovery resolves a restored
    //! session's cwd via `load_restored_session_cwd` and injects it into the
    //! restored runtime state (`session.current_path` via
    //! `select_restored_session_path`). The lookup must be scoped by the unique
    //! Discord channel id: two channels whose sanitized/truncated names collide
    //! share one `session_key`, and without the `channel_id = $2` predicate the
    //! recovering channel would recover into the OTHER channel's working tree.
    //! RED before the predicate was added, GREEN after.
    use super::{add_configured_channel_bindings, load_restored_session_cwd};
    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::adk_session::build_namespaced_session_key;
    use crate::services::provider::ProviderKind;

    async fn seed_session(
        pool: &sqlx::PgPool,
        session_key: &str,
        channel_id: Option<&str>,
        cwd: &str,
    ) {
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, status, cwd, channel_id, last_heartbeat)
             VALUES ($1, 'claude', 'idle', $2, $3, NOW())",
        )
        .bind(session_key)
        .bind(cwd)
        .bind(channel_id)
        .execute(pool)
        .await
        .expect("seed sessions row");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watcher_recovery_cwd_does_not_cross_channels() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3207-watcher";
        let collide_name = "shared-watcher-name";
        let tmux_name = provider.build_tmux_session_name(collide_name);
        let session_key = build_namespaced_session_key(token_hash, &provider, &tmux_name);
        let session_keys = vec![session_key.clone()];
        let channel_a: u64 = 777_777_777_777_777_777;
        let channel_b: u64 = 888_888_888_888_888_888;

        // `load_restored_session_cwd` only returns a path that exists on disk
        // (`is_dir()`), so seed the owner's cwd as a real temp directory.
        let owner_dir =
            std::env::temp_dir().join(format!("adk-3207-watcher-{}", std::process::id()));
        std::fs::create_dir_all(&owner_dir).expect("create owner cwd dir");
        let owner_cwd = owner_dir.to_string_lossy().to_string();

        seed_session(
            &pool,
            &session_key,
            Some(&channel_a.to_string()),
            &owner_cwd,
        )
        .await;

        // Owner channel recovers its own cwd.
        let owner = load_restored_session_cwd(Some(&pool), &session_keys, channel_a).await;
        assert_eq!(
            owner.as_deref(),
            Some(owner_cwd.as_str()),
            "the owning channel must recover its own persisted cwd"
        );

        // The colliding (different-id) channel must NOT recover channel A's cwd
        // (RED before the P0-b `channel_id = $2` fix).
        let cross = load_restored_session_cwd(Some(&pool), &session_keys, channel_b).await;
        assert_eq!(
            cross, None,
            "a different channel sharing the same session_key must NOT recover \
             another channel's working tree"
        );

        let _ = std::fs::remove_dir_all(&owner_dir);
        pool.close().await;
        pg_db.drop().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watcher_recovery_cwd_legacy_null_channel_id_not_reused() {
        let pg_db = TestPostgresDb::create().await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let token_hash = "tok-3207-watcher-legacy";
        let channel_name = "legacy-watcher-chan";
        let tmux_name = provider.build_tmux_session_name(channel_name);
        let session_key = build_namespaced_session_key(token_hash, &provider, &tmux_name);
        let session_keys = vec![session_key.clone()];
        let channel_id: u64 = 999_999_999_999_999_999;

        let dir =
            std::env::temp_dir().join(format!("adk-3207-watcher-legacy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create legacy cwd dir");
        let cwd = dir.to_string_lossy().to_string();

        // A row written before the channel_id column existed has NULL channel_id.
        seed_session(&pool, &session_key, None, &cwd).await;

        let resolved = load_restored_session_cwd(Some(&pool), &session_keys, channel_id).await;
        assert_eq!(
            resolved, None,
            "a legacy NULL-channel_id row must not be reused for watcher recovery"
        );

        let _ = std::fs::remove_dir_all(&dir);
        pool.close().await;
        pg_db.drop().await;
    }

    #[test]
    fn configured_channel_binding_is_last_resort_and_provider_scoped() {
        let provider = ProviderKind::Codex;
        let session_name = provider.build_tmux_session_name("yaml-channel");
        let yaml_only_session = provider.build_tmux_session_name("yaml-only");
        let agent_sessions = vec![session_name.as_str(), yaml_only_session.as_str()];
        let mut name_to_channel = std::collections::HashMap::new();
        name_to_channel.insert(
            session_name.clone(),
            (
                poise::serenity_prelude::ChannelId::new(99),
                "higher-priority".to_string(),
            ),
        );

        add_configured_channel_bindings(
            &agent_sessions,
            &provider,
            vec![
                crate::services::channel_roles::RegisteredChannelBinding {
                    channel_id: 42,
                    owner_provider: provider.clone(),
                    fallback_name: Some("yaml-only".to_string()),
                },
                crate::services::channel_roles::RegisteredChannelBinding {
                    channel_id: 43,
                    owner_provider: ProviderKind::Claude,
                    fallback_name: Some("yaml-only".to_string()),
                },
            ],
            &mut name_to_channel,
        );

        assert_eq!(
            name_to_channel.get(&session_name),
            Some(&(
                poise::serenity_prelude::ChannelId::new(99),
                "higher-priority".to_string(),
            )),
            "config fallback must not overwrite an earlier mapping",
        );
        assert_eq!(
            name_to_channel.get(&yaml_only_session),
            Some(&(
                poise::serenity_prelude::ChannelId::new(42),
                "yaml-only".to_string(),
            )),
            "config fallback must resolve an otherwise-unmapped configured session",
        );
    }
}
