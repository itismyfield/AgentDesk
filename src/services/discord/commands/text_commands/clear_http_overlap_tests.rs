use crate::services::discord::health::test_support::queued_for_process;
use crate::services::turn_orchestrator::{Intervention, test_support::admit_v2_fixture};

fn input(id: u64, text: &str) -> Intervention {
    Intervention {
        text: text.into(),
        ..queued_for_process(id)
    }
}

mod channel_clear_api {
    use std::sync::atomic::Ordering;

    use axum::http::StatusCode;
    use poise::serenity_prelude::ChannelId;
    use serde_json::{Value, json};

    use crate::db::test_postgres_db::TestPostgresDb;
    use crate::services::discord::commands::SESSION_CLEARED_RESPONSE;
    use crate::services::discord::host_defer_gate::tests::map_channel;
    use crate::services::discord::session_termination::test_turn;
    use crate::services::discord::shared_state::test_rest;
    use crate::services::provider_hosting::ForcedHosting;

    const CHANNEL: u64 = 8_979_001;
    const AUTH: &str = "i8979-channel-clear";

    async fn post_clear(app: &axum::Router, body: Value) -> (StatusCode, Value) {
        let bearer = format!("Bearer {AUTH}");
        let headers = [
            ("authorization", bearer.as_str()),
            ("content-type", "application/json"),
            ("x-agent-id", "project-agentdesk"),
        ];
        let uri = format!("/channels/{CHANNEL}/clear");
        crate::server::routes::cancel_route_test_post(app, &uri, &headers, &body.to_string()).await
    }

    fn assert_notice_posted(log: &std::sync::Mutex<Vec<(String, u64)>>, outcome: &Value) {
        let id: u64 = outcome["notice_message_id"]
            .as_str()
            .and_then(|id| id.parse().ok())
            .unwrap_or_else(|| panic!("notice posted: {outcome}"));
        assert!(log.lock().unwrap().contains(&("POST".to_string(), id)));
    }

    #[tokio::test]
    async fn http_clear_runs_the_text_clear_path_on_running_and_idle_channels_pg() {
        let _root = crate::config::TestRuntimeRootGuard::new();
        let _hosting = ForcedHosting::non_terminal("claude");
        let db = TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let (shared, registry) =
            crate::services::discord::host_teardown_fixture_test_host::runtime(&pool).await;
        let channel = ChannelId::new(CHANNEL);
        map_channel(&shared, channel, "i8979").await;
        let token = test_turn::start(&shared, channel, 51, "turn-a").await;
        let provider = crate::services::provider::ProviderKind::Claude;
        let context =
            crate::services::discord::queue_persistence_context(&shared, &provider, channel);
        let waiting = super::input(61, "waiting behind the turn");
        super::admit_v2_fixture(&shared.mailbox(channel), channel, waiting, &context)
            .await
            .unwrap();
        let (rest_log, _rest) = test_rest::recording_mock(7_000, CHANNEL).await;
        let mut config = crate::config::Config::default();
        config.server.auth_token = Some(AUTH.into());
        let app = crate::server::routes::cancel_route_test_app(
            config,
            Some(pool.clone()),
            Some(registry.clone()),
            "node-i8979",
        );

        let (status, running) = post_clear(
            &app,
            json!({"reason": "stuck adoption", "provider": "claude"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{running}");
        assert_eq!(
            (
                &running["cleared"],
                &running["refused"],
                &running["channel_id"]
            ),
            (&json!(true), &json!(false), &json!(CHANNEL.to_string())),
            "a running turn is stopped and cleared as !clear does, not refused: {running}"
        );
        assert_eq!(
            (
                &running["turn_stopped"],
                &running["discarded_count"],
                &running["failed"]
            ),
            (&json!(true), &json!(1), &json!([])),
            "{running}"
        );
        assert!(
            running["notice"]
                .as_str()
                .is_some_and(|notice| notice.contains(SESSION_CLEARED_RESPONSE)),
            "{running}"
        );
        assert_notice_posted(&rest_log, &running);
        assert!(
            token.cancelled.load(Ordering::SeqCst),
            "running turn stopped"
        );
        assert!(
            shared
                .mailbox(channel)
                .snapshot()
                .await
                .cancel_token
                .is_none()
        );

        let (status, idle) = post_clear(&app, json!({"reason": "fresh start"})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{idle}");
        let (status, idle) =
            post_clear(&app, json!({"reason": "fresh start", "provider": "claude"})).await;
        assert_eq!(status, StatusCode::OK, "{idle}");
        assert_eq!(
            (&idle["cleared"], &idle["refused"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(
            (&idle["turn_stopped"], &idle["discarded_count"]),
            (&json!(false), &json!(0)),
            "{idle}"
        );
        assert_notice_posted(&rest_log, &idle);

        let rows: Vec<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT actor, detail->>'command', detail->>'reason'
             FROM audit_logs WHERE action = 'reset' ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let command = Some("POST /api/channels/{id}/clear".to_string());
        let actor = "api:project-agentdesk".to_string();
        assert_eq!(
            rows,
            [
                (
                    actor.clone(),
                    command.clone(),
                    Some("stuck adoption".into())
                ),
                (actor, command, Some("fresh start".into())),
            ]
        );

        let key = crate::services::discord::adk_session::build_adk_session_key;
        let key = key(
            &shared,
            channel,
            &crate::services::provider::ProviderKind::Claude,
            None,
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (session_key, provider, claude_session_id) VALUES ($1, 'claude', 'selector-8979') ON CONFLICT (session_key) DO UPDATE SET claude_session_id = EXCLUDED.claude_session_id",
        )
        .bind(&key)
        .execute(&pool)
        .await
        .unwrap();
        for refuse in [
            "CREATE FUNCTION refuse_session_update() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'selector clear refused'; END $$",
            "CREATE TRIGGER refuse_session_update BEFORE UPDATE ON sessions FOR EACH STATEMENT EXECUTE FUNCTION refuse_session_update()",
        ] {
            sqlx::query(refuse).execute(&pool).await.unwrap();
        }
        let (status, unconfirmed) = post_clear(
            &app,
            json!({"reason": "selector kept", "provider": "claude"}),
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{unconfirmed}");
        assert_eq!(
            (
                &unconfirmed["cleared"],
                &unconfirmed["refused"],
                &unconfirmed["channel_id"],
                &unconfirmed["failed"]
            ),
            (
                &json!(false),
                &json!(false),
                &json!(CHANNEL.to_string()),
                &json!(["session_selector"])
            ),
            "a kept selector is not reported as cleared: {unconfirmed}"
        );
        assert!(
            unconfirmed["reason"]
                .as_str()
                .is_some_and(|reason| reason.starts_with("⚠️")),
            "{unconfirmed}"
        );
        assert_notice_posted(&rest_log, &unconfirmed);
        let kept: Option<String> =
            sqlx::query_scalar("SELECT claude_session_id FROM sessions WHERE session_key = $1")
                .bind(&key)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(kept.as_deref(), Some("selector-8979"));
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn api_docs_lists_channel_clear_under_clear_and_reset() {
        let axum::Json(docs) = crate::server::routes::docs::api_docs(axum::extract::Query(
            crate::server::routes::docs::ApiDocsQuery {
                format: Some("flat".into()),
                category: None,
            },
        ))
        .await
        .1;
        let endpoint = docs["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .find(|endpoint| {
                endpoint["method"] == "POST" && endpoint["path"] == "/api/channels/{id}/clear"
            })
            .expect("POST /api/channels/{id}/clear documented");
        let description = endpoint["description"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase();
        assert!(
            description.contains("clear") && description.contains("reset"),
            "{description}"
        );
        assert_eq!(endpoint["params"]["reason"]["required"], json!(true));
    }
}
