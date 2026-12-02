mod session_control_tests {
    use crate::services::discord::health::routine_ports::build_routine_session_controller;
    use crate::services::provider::ProviderKind;
    use crate::services::routines::agent_executor::routine_agent_session_name;
    use crate::services::routines::session_control::test_support::routine_with_thread;
    use crate::services::routines::session_control::{
        RoutineSessionCommand, fresh_teardown_agent_id, fresh_teardown_fallback_tmux_session_name,
        seed_started_control_session,
    };
    use serde_json::Value;
    use serde_json::json;
    use std::sync::Arc;

    async fn routine_truth_result(remote: bool) {
        let temp = tempfile::tempdir().unwrap();
        let _root = crate::config::TestEnvVarGuard::set_path("AGENTDESK_ROOT_DIR", temp.path());
        let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::query("INSERT INTO agents (id, name, provider, discord_channel_cc) VALUES ('agent-1', 'queue truth', 'claude', '6038771')").execute(&pool).await.unwrap();
        let controller = build_routine_session_controller(Arc::new(pool.clone()), None);
        let routine = routine_with_thread(if remote { "fresh" } else { "persistent" }, None);
        let result = if remote {
            controller
                .teardown_fresh_session_by_name(
                    &routine,
                    "other-host:AgentDesk-queue-truth",
                    "test",
                )
                .await
                .unwrap()
        } else {
            let key = "fixture-host:queue-truth";
            sqlx::query("INSERT INTO sessions (session_key, agent_id, provider, status) VALUES ($1,'agent-1','claude','idle')")
                .bind(key).execute(&pool).await.unwrap();
            seed_started_control_session(&pool, &routine, "claude", "6038771", key).await;
            controller
                .control_persistent_session(&routine, RoutineSessionCommand::Reset, "test", None)
                .await
                .unwrap()
        };
        if remote {
            assert_eq!(result.lifecycle_path, "skipped_remote_owned_session");
        }
        let body = serde_json::to_value(result).unwrap();
        assert_eq!(body.get("queue_preserved"), Some(&Value::Null));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn queue_truth_routine_reset_reports_unknown_pg() {
        routine_truth_result(false).await;
    }

    #[test]
    fn fresh_teardown_fallback_tmux_name_matches_spawn_time_routine_label() {
        let provider = ProviderKind::Claude;
        let mut routine = routine_with_thread("fresh", Some("1485506232256168011"));
        routine.name = "Token Daily Report".to_string();
        routine.agent_id = Some("claude".to_string());

        let result_json = json!({ "agent_id": "claude" });
        let agent_id = fresh_teardown_agent_id(&routine, Some(&result_json)).expect("agent id");
        let spawn_time =
            provider.build_tmux_session_name(&routine_agent_session_name(&routine.name, &agent_id));
        let teardown_time =
            fresh_teardown_fallback_tmux_session_name(&routine, &agent_id, &provider);

        assert_eq!(teardown_time, spawn_time);

        let old_channel_thread_fallback =
            provider.build_tmux_session_name("1481478222-t1485506232256168011");
        assert_ne!(teardown_time, old_channel_thread_fallback);
    }
}
