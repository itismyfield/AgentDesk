use super::*;
use crate::db::dispatched_sessions::provider_resume_fence as fence;
use crate::db::test_postgres_db::TestPostgresDb;
use std::sync::Arc;

fn api_state(
    pool: &sqlx::PgPool,
    config: crate::config::Config,
    cluster_instance_id: Option<String>,
) -> AppState<()> {
    let broadcast_tx = crate::eventbus::new_broadcast();
    AppState {
        pg_pool: Some(pool.clone()),
        config: Arc::new(config),
        batch_buffer: crate::eventbus::spawn_batch_flusher(broadcast_tx.clone()),
        broadcast_tx,
        health_registry: None,
        cluster_instance_id,
    }
}

async fn selector(state: &AppState<()>, key: &str, provider: &str) -> AppResult<serde_json::Value> {
    let params = DeleteSessionQuery {
        session_key: key.into(),
        provider: Some(provider.into()),
    };
    let (_, Json(body)) = get_claude_session_id(State(state.clone()), Query(params)).await?;
    Ok(body)
}

#[tokio::test]
async fn resume_after_clear_and_idle_exit_uses_only_the_new_conversation_pg() {
    use dispatched_sessions_db::hosted_execution::{
        self as host, HostedCasOutcome::Written, HostedLookup::Found, HostedState,
        test_support as fx,
    };
    use dispatched_sessions_db::rotation_selector::{
        SelectorClear, capture_selector_pg, clear_selector_pg, store_provider_selector_pg as store,
    };

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let state = api_state(&pool, Default::default(), None);
    for (provider, channel, restart) in [
        ("antigravity", "41", false),
        ("claude", "42", false),
        ("codex", "44", false),
        ("codex", "43", true),
    ] {
        let mut owner = fx::owner(channel);
        owner.provider = provider.into();
        let mut bound = fx::record(&owner, "first", HostedState::Bound);
        bound.expected.as_mut().unwrap().binding_provider = provider.into();
        fx::insert_session(&pool, &bound).await;
        let key = format!("{provider}/{}/test-node:fixture-{channel}", fx::TOKEN);
        let lookup =
            || host::load_hosted_execution_pg(&pool, host::HostedLookupKey::SessionKey(&key));
        let Found(row) = lookup().await else { panic!() };
        let id = row.session_id();
        let get =
            || async { selector(&state, &key, provider).await.unwrap()["session_id"].clone() };
        let old = uuid::Uuid::new_v4().to_string();
        let new = uuid::Uuid::new_v4().to_string();
        let started = chrono::Utc::now();
        let save = |sid, at| store(&pool, &key, sid, channel, at);
        assert!(save(&old, started).await.unwrap());
        assert_eq!(get().await, old);
        let exit = async || {
            if provider != "antigravity" {
                for (status, start, end) in [
                    ("turn_active", Some("t1"), None),
                    ("idle", None, Some("t1")),
                ] {
                    let body = json!({"session_key": key, "provider": provider, "channel_id": channel,
                                      "status": status, "turn_start_nonce": start});
                    let query = HookSessionQuery {
                        expected_turn_nonce: end.map(str::to_owned),
                    };
                    let hook = hook_session_with_query(
                        State(state.clone()),
                        Query(query),
                        Json(serde_json::from_value(body).unwrap()),
                    );
                    assert_eq!(hook.await.unwrap().0, StatusCode::OK);
                }
            }
            let retired = host::retire_pg(&pool, &row, &owner, "first").await;
            let status = sqlx::query_scalar::<_, String>("SELECT status FROM sessions WHERE id=$1");
            let actual = status.bind(id).fetch_one(&pool).await.unwrap();
            assert_eq!(actual, "disconnected", "{provider}");
            retired
        };
        if provider == "antigravity" {
            assert_eq!(exit().await.unwrap(), Written);
            let clear = host::http_force::clear_after_retirement_pg;
            assert!(clear(&pool, id, &bound).await.unwrap());
        } else {
            let entry = Some(("first", Some(old.as_str())));
            let capture = capture_selector_pg(&pool, id, provider, fx::TOKEN, channel, entry);
            let snapshot = capture.await.unwrap().unwrap();
            let request = uuid::Uuid::new_v4();
            for _ in 0..2 {
                let cleared = clear_selector_pg(&pool, &snapshot, request).await.unwrap();
                assert_eq!(cleared, SelectorClear::Cleared);
            }
            assert!(!save(&old, started).await.unwrap());
        }
        if provider == "codex" {
            assert!(!save(&old, chrono::Utc::now()).await.unwrap());
        }
        if restart {
            assert_eq!(exit().await.unwrap(), Written);
            assert!(get().await.is_null());
            let Found(retired) = lookup().await else {
                panic!()
            };
            let install = host::install_pending_pg(&pool, &retired, fx::pending(&owner, "second"));
            assert_eq!(install.await.unwrap(), Written);
        }
        assert!(get().await.is_null());
        if provider == "claude" {
            let token = fence::load_for_owner_pg(&pool, &owner)
                .await
                .unwrap()
                .unwrap();
            assert!(fence::release_pg(&pool, &token, &new).await.unwrap());
        } else {
            assert!(save(&new, chrono::Utc::now()).await.unwrap());
        }
        if !restart && provider != "antigravity" {
            assert_eq!(exit().await.unwrap(), Written);
        }
        assert_eq!(get().await, new, "{provider} {channel}");
        if provider == "codex" && !restart {
            let captured = fence::load_for_owner_pg(&pool, &owner)
                .await
                .unwrap()
                .unwrap();
            assert!(fence::release_pg(&pool, &captured, &old).await.unwrap());
            assert_eq!(get().await, old);
            assert!(save(&old, chrono::Utc::now()).await.unwrap());
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn selector_get_hides_fenced_ids_and_returns_the_new_id_after_release_pg() {
    let root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let _home = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "CLAUDE_CONFIG_DIR",
        root.path(),
    );
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let old = uuid::Uuid::new_v4().to_string();
    let new = uuid::Uuid::new_v4().to_string();
    let key = "claude/discord_0123456789abcdef/fixture:AgentDesk-claude-fence-api";
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
             channel_id, status, claude_session_id, raw_provider_session_id,
             claude_session_id_recorded_at, provider_resume_fence)
         VALUES ($1, 'claude', 'discord_channel', 'discord_0123456789abcdef',
             '42', 'idle', $2, $2, NOW(), $3)",
    )
    .bind(key)
    .bind(&old)
    .bind(fence::new_payload())
    .execute(&pool)
    .await
    .unwrap();
    let state = api_state(&pool, Default::default(), None);
    let get = || selector(&state, key, "claude");
    let hidden = get().await.unwrap();
    assert_eq!(
        hidden,
        json!({"claude_session_id":null,"session_id":null,"raw_provider_session_id":null})
    );
    let captured = fence::load_by_resolved_key_pg(&pool, key)
        .await
        .unwrap()
        .unwrap();
    assert!(fence::release_pg(&pool, &captured, &new).await.unwrap());
    sqlx::query(
        "UPDATE sessions SET status = 'turn_active',
             active_turn_nonce = 'fixture-successor', last_heartbeat = NOW() - INTERVAL '7 hours'
         WHERE session_key = $1",
    )
    .bind(key)
    .execute(&pool)
    .await
    .unwrap();
    let row = || {
        sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT to_jsonb(s) FROM sessions s WHERE session_key = $1",
        )
        .bind(key)
        .fetch_one(&pool)
    };
    let before_get = row().await.unwrap();
    let visible = get().await.unwrap();
    assert_eq!(visible["claude_session_id"], new);
    assert_eq!(visible["session_id"], new);
    assert_eq!(visible["raw_provider_session_id"], new);
    assert_eq!(row().await.unwrap(), before_get);
    sqlx::query("UPDATE sessions SET provider_resume_fence='{}'::jsonb WHERE session_key=$1")
        .bind(key)
        .execute(&pool)
        .await
        .unwrap();
    assert!(get().await.is_err());
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn o_home_move_starts_fresh_instead_of_resuming_the_previous_node_pg() {
    use crate::services::tui_o::{channel_policy::BootChannels, cutover::test_override};

    let _root = crate::config::TestRuntimeRootGuard::with_env_lock();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let key = "codex/discord_0123456789abcdef/fixture:AgentDesk-codex-home";
    let session = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash,
            channel_id, status, instance_id, claude_session_id, raw_provider_session_id)
         VALUES ($1, 'codex', 'discord_channel', 'discord_0123456789abcdef',
            '42', 'idle', 'gateway', $2, $2)",
    )
    .bind(key)
    .bind(&session)
    .execute(&pool)
    .await
    .unwrap();
    for home in ["gateway", "worker"] {
        let config = serde_json::from_value(json!({
            "server": {},
            "cluster": {"enabled": true, "instance_id": home, "gateway_preferred_instance_id": "gateway"},
            "agents": [{"id": "one", "name": "One", "o_home": home,
                "channels": {"codex": {"id": "42", "runtime": "tui"}}}],
            "tui_o": {"writer": {"channels": [42]}}
        })).unwrap();
        let _boot = test_override::force_boot(BootChannels::validate(&config).unwrap());
        let state = api_state(&pool, config, Some(home.into()));
        let ids = selector(&state, key, "codex").await.unwrap();
        for field in ["session_id", "claude_session_id", "raw_provider_session_id"] {
            assert_eq!(
                ids[field].as_str(),
                (home == "gateway").then_some(session.as_str())
            );
        }
    }
    pool.close().await;
    db.drop().await;
}
