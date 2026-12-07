use crate::services::discord::health::routine_ports::build_routine_session_controller;
use crate::services::provider::ProviderKind;
use crate::services::routines::provider_choice::ProviderChoice;
use crate::services::routines::store::{NewRoutine, RoutinePatch, RoutineStore};
use std::sync::Arc;

#[tokio::test(flavor = "current_thread")]
async fn recovery_target_keeps_the_claimed_provider_after_definition_patch_pg() {
    let db = crate::db::auto_queue::test_support::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents(id,name,provider,discord_channel_cc,discord_channel_cdx) VALUES('duo','Duo','claude','8219101','8219102')")
        .execute(&pool).await.unwrap();
    let store =
        RoutineStore::new_with_timezone_and_checkpoint_limit(Arc::new(pool.clone()), "UTC", 4096);
    let routine = store
        .attach_routine(NewRoutine {
            agent_id: Some("duo".into()),
            fallback_agent_id: None,
            max_retries: Some(0),
            script_ref: "provider.js".into(),
            name: "provider".into(),
            status: None,
            execution_strategy: "fresh".into(),
            schedule: None,
            next_due_at: None,
            checkpoint: None,
            discord_thread_id: None,
            timeout_secs: None,
        })
        .await
        .unwrap();
    let claimed = store.claim_run_now(&routine.id).await.unwrap().unwrap();
    let tmux = "AgentDesk-routine-provider-fixture";
    let token = format!("other-host:{tmux}");
    assert!(
        store
            .set_run_owned_tmux_session(&claimed.run_id, &token)
            .await
            .unwrap()
    );
    store
        .patch_routine(
            &routine.id,
            RoutinePatch {
                provider_choice: Some(ProviderChoice {
                    provider: Some("codex".into()),
                    model: None,
                }),
                ..RoutinePatch::default()
            },
        )
        .await
        .unwrap();
    let claimed_routine = store
        .routine_as_claimed(&routine.id, &claimed.run_id)
        .await
        .unwrap()
        .unwrap();
    let controller = build_routine_session_controller(Arc::new(pool.clone()), None);
    let target = controller
        .resolve_fresh_target_for_name(&claimed_routine, &token, tmux)
        .await
        .unwrap();
    assert_eq!(target.provider, ProviderKind::Claude);
    assert_eq!(target.channel_id.get(), 8_219_101);
    pool.close().await;
    db.drop().await;
}

mod session_control_tests {
    use crate::services::discord::health::routine_ports::build_routine_session_controller;
    use crate::services::provider::ProviderKind;
    use crate::services::routines::agent_executor::routine_agent_session_name;
    use crate::services::routines::session_control::test_support::routine_with_thread;
    use crate::services::routines::session_control::{
        RoutineSessionCommand, ensure_fresh_routine, fresh_teardown_agent_id,
        fresh_teardown_fallback_tmux_session_name, fresh_teardown_thread_channel_id,
        provider_clear_behavior, seed_started_control_session, session_key_is_remote_owned,
        tmux_name_from_session_key,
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

    #[tokio::test]
    async fn queue_truth_routine_remote_teardown_reports_unknown_pg() {
        routine_truth_result(true).await;
    }

    #[test]
    fn tmux_name_from_session_key_uses_suffix_after_host() {
        assert_eq!(
            tmux_name_from_session_key("host:AgentDesk-codex-sandbox-cdx"),
            Some("AgentDesk-codex-sandbox-cdx")
        );
        assert_eq!(tmux_name_from_session_key("missing-separator"), None);
        assert_eq!(tmux_name_from_session_key("host:"), None);
    }

    #[test]
    fn session_key_remote_owned_gates_local_tmux_kill() {
        // Full key whose host differs from this node → remote-owned, skip kill.
        assert!(session_key_is_remote_owned(
            "other-node:AgentDesk-codex-sandbox-cdx",
            "this-node"
        ));
        // Full key written by this node → local, kill proceeds.
        assert!(!session_key_is_remote_owned(
            "this-node:AgentDesk-codex-sandbox-cdx",
            "this-node"
        ));
        // Bare token (no host prefix) is treated as local.
        assert!(!session_key_is_remote_owned(
            "AgentDesk-codex-sandbox-cdx",
            "this-node"
        ));
        // Empty host prefix is not a remote namespace claim.
        assert!(!session_key_is_remote_owned(":AgentDesk-bare", "this-node"));
        // Hostname comparison ignores surrounding whitespace.
        assert!(!session_key_is_remote_owned(
            "this-node:AgentDesk-x",
            " this-node "
        ));
    }

    #[test]
    fn provider_clear_behavior_documents_supported_reset_paths() {
        assert!(provider_clear_behavior(&ProviderKind::Claude).contains("/clear"));
        assert!(provider_clear_behavior(&ProviderKind::Codex).contains("managed process"));
        assert!(provider_clear_behavior(&ProviderKind::Antigravity).contains("mailbox clear only"));
    }

    #[test]
    fn fresh_teardown_fallback_tmux_name_matches_spawn_time_routine_label() {
        const FIXTURE_THREAD_ID: &str = "100000000000000073";

        let provider = ProviderKind::Claude;
        let mut routine = routine_with_thread("fresh", Some(FIXTURE_THREAD_ID));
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
            provider.build_tmux_session_name(&format!("1481478222-t{FIXTURE_THREAD_ID}"));
        assert_ne!(teardown_time, old_channel_thread_fallback);
    }

    #[test]
    fn fresh_teardown_prefers_routine_thread_and_never_primary_channel() {
        let routine = routine_with_thread("fresh", Some("300"));
        let result = json!({
            "channel_id": "200",
            "parent_channel_id": "100",
            "discord_thread_id": "200"
        });
        assert_eq!(
            fresh_teardown_thread_channel_id(&routine, Some(&result)),
            Some(300)
        );

        let routine = routine_with_thread("fresh", None);
        let primary_result = json!({
            "channel_id": "100",
            "parent_channel_id": "100"
        });
        assert_eq!(
            fresh_teardown_thread_channel_id(&routine, Some(&primary_result)),
            None
        );

        let thread_result = json!({
            "channel_id": "200",
            "parent_channel_id": "100"
        });
        assert_eq!(
            fresh_teardown_thread_channel_id(&routine, Some(&thread_result)),
            Some(200)
        );

        let metadata_fallback = json!({
            "channel_id": "100",
            "parent_channel_id": "100",
            "discord_thread_id": "400"
        });
        assert_eq!(
            fresh_teardown_thread_channel_id(&routine, Some(&metadata_fallback)),
            Some(400)
        );
    }

    #[test]
    fn fresh_teardown_rejects_persistent_routine() {
        let routine = routine_with_thread("persistent", Some("300"));
        assert!(ensure_fresh_routine(&routine).is_err());
    }
}
