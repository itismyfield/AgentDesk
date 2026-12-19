use super::{ChannelId, ProviderKind, Restore, restore_cached};
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::previous_provider_session::{ExpiryTarget, expire_before_resume};
use crate::services::discord::session_runtime::restore_cwd::restore_session_cwd_from_db;
use crate::services::discord::{
    adk_session, internal_api, make_shared_data_for_tests_with_storage,
};
use crate::services::tui_prompt_dedupe as bindings;

async fn selector_api(pool: &sqlx::PgPool) -> (u16, tokio::task::JoinHandle<()>) {
    let broadcast_tx = crate::eventbus::new_broadcast();
    let state = crate::app_state::AppState::<()> {
        pg_pool: Some(pool.clone()),
        config: Default::default(),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id: None,
    };
    let app = axum::Router::new()
        .route(
            "/api/dispatched-sessions/claude-session-id",
            axum::routing::get(crate::services::dispatched_sessions::get_claude_session_id::<()>),
        )
        .route(
            "/api/dispatched-sessions/webhook",
            axum::routing::post(
                crate::services::dispatched_sessions::hook_session_with_query::<()>,
            ),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (
        port,
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() }),
    )
}

#[test]
fn restore_and_expiry_keep_colliding_channels_and_bindings_separate_pg() {
    enum Source {
        Primary,
        Legacy,
        Binding,
    }
    use Source::*;
    let host = crate::config::pin_runtime_host_for_test();
    let cwd = host.root.path();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", cwd);
    let _tmux = crate::services::provider_teardown::test_support::FakeTmux::install("-");
    bindings::run_serial_test(async {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let shared = make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let (port, server) = selector_api(&pool).await;
        let provider = ProviderKind::Claude;
        let hash = shared.token_hash.as_str();
        let other = ChannelId::new(9_804_011);
        let stored_cwd = cwd.join("stored");
        std::fs::create_dir(&stored_cwd).unwrap();
        let stored_path = stored_cwd.to_str().unwrap();
        let mut failures = Vec::new();
        let cases = [
            ("owner", None, hash, "claude", Primary, true),
            ("legacy", None, hash, "claude", Legacy, true),
            ("channel", Some(other), hash, "claude", Primary, false),
            ("fallback", Some(other), hash, "claude", Legacy, false),
            ("token", None, "other-bot", "claude", Primary, false),
            ("provider", None, hash, "codex", Binding, false),
            ("binding", Some(other), hash, "claude", Binding, false),
            ("live", None, hash, "claude", Binding, true),
        ];
        for (i, (case, requester, token, stored_provider, source, owned)) in
            cases.into_iter().enumerate()
        {
            let owner = ChannelId::new(9_804_020 + i as u64);
            let channel = requester.unwrap_or(owner);
            let name = format!("expiry-{case}");
            let logical = provider.build_tmux_session_name(&name);
            let key = adk_session::build_namespaced_session_key(token, &provider, &logical);
            let row_key = if matches!(source, Legacy) {
                adk_session::build_legacy_session_key(&logical)
            } else {
                key.clone()
            };
            let native = uuid::Uuid::new_v4().to_string();
            let selector = (!matches!(source, Binding)).then_some(native.as_str());
            sqlx::query(
                "INSERT INTO sessions (session_key, provider, status, discord_token_hash, channel_id, cwd, claude_session_id)
                 VALUES ($1, $2, 'idle', $3, $4, $5, $6)",
            )
            .bind(&row_key)
            .bind(stored_provider)
            .bind(token)
            .bind(owner.to_string())
            .bind(stored_path)
            .bind(selector)
            .execute(&pool)
            .await
            .unwrap();
            if matches!(source, Binding) {
                let path = stored_cwd.join(format!("{native}.jsonl"));
                std::fs::write(&path, "{}\n").unwrap();
                bindings::register_tmux_runtime_binding(
                    &logical,
                    bindings::TuiRuntimeBinding {
                        runtime_kind: RuntimeHandoffKind::ClaudeTui,
                        output_path: path.display().to_string(),
                        relay_output_path: None,
                        input_fifo_path: None,
                        session_id: Some(native.clone()),
                        last_offset: 0,
                        relay_last_offset: None,
                    },
                );
            }
            let row = || {
                sqlx::query_scalar::<_, serde_json::Value>(
                    "SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1",
                )
                .bind(&row_key)
                .fetch_one(&pool)
            };
            let before = row().await.unwrap();
            let restored_cwd = restore_session_cwd_from_db(
                Some(&pool),
                hash,
                &provider,
                &name,
                channel.get(),
                None,
            )
            .await;
            let transition = shared
                .session_transition_locks
                .acquire(channel)
                .await
                .unwrap();
            let (mut session, mut memento, mut reason) = (None, false, "resume");
            let mut state = Restore {
                selector_generation: None,
                session_id: &mut session,
                memento_context_loaded: &mut memento,
                reason: &mut reason,
                cleared: false,
                session_key: Some(&key),
                tmux: Some(&logical),
            };
            internal_api::with_scoped_for_tests(
                port,
                Some(pool.clone()),
                restore_cached(&shared, &provider, channel, &mut state),
            )
            .await;
            let expired = expire_before_resume(
                &shared,
                &provider,
                channel,
                ExpiryTarget {
                    cwd: cwd.to_str().unwrap(),
                    key: Some(&key),
                    logical: Some(&logical),
                    transition: &transition,
                    current: None,
                    queued: None,
                },
                (&mut session, &mut memento, &mut reason),
            )
            .await;
            if matches!(source, Binding) {
                bindings::clear_tmux_runtime_binding(&logical);
            }
            if !owned {
                assert_eq!(row().await.unwrap(), before, "{case}");
            }
            assert_eq!(
                restored_cwd.as_ref().map(|c| c.path.as_str()),
                owned.then_some(stored_path),
                "{case}"
            );
            if session != owned.then_some(native) || expired != Ok(false) {
                failures.push((case, session, expired));
            }
        }
        server.abort();
        pool.close().await;
        db.drop().await;
        assert!(
            failures.is_empty(),
            "unexpected resume outcomes: {failures:?}"
        );
    });
}
