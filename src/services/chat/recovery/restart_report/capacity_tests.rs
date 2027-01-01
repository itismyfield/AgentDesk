#[path = "capacity_tests/tests"]
mod tests {
    use super::super::*;
    use crate::config::TestRuntimeRootGuard;
    use crate::services::chat::discord_fixture::make_shared_data_for_tests;
    use axum::{
        Json, Router,
        extract::Path as RoutePath,
        routing::{get, post},
    };
    use poise::serenity_prelude as serenity;
    use std::sync::atomic::{AtomicUsize, Ordering};

    async fn mock_discord() -> (Arc<serenity::Http>, Arc<AtomicUsize>) {
        let posts = Arc::new(AtomicUsize::new(0));
        let requests = posts.clone();
        let app = Router::new().route(
            "/api/v10/channels/{channel}",
            get(|RoutePath(channel): RoutePath<String>| async move {
                Json(serde_json::json!({"id": channel, "type": 0, "guild_id": "1", "name": "adk-cc"}))
            }),
        ).route(
            "/api/v10/channels/{channel}/messages",
            post(move || {
                let requests = requests.clone();
                async move {
                    requests.fetch_add(1, Ordering::SeqCst);
                    axum::http::StatusCode::SERVICE_UNAVAILABLE
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = Arc::new(
            serenity::HttpBuilder::new("restart-report-fixture")
                .proxy(proxy)
                .ratelimiter_disabled(true)
                .build(),
        );
        (http, posts)
    }

    #[tokio::test]
    async fn flush_success_and_rollback_settle_without_discord_posts() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (http, posts) = mock_discord().await;
        let _rest = crate::services::chat::state::test_rest::install(http);
        let shared = make_shared_data_for_tests();
        let reports = root.path().join("runtime/discord_restart_reports");
        for (channel_id, state) in [
            (42, RestartReportState::Succeeded),
            (43, RestartReportState::Failed(RestartFailure::RolledBack)),
        ] {
            let context = RestartReportContext {
                provider: ProviderKind::Claude,
                channel_id,
                current_msg_id: None,
                channel_name: Some("adk-cc".into()),
            };
            let attempt = announce_restart_in_root(&reports, &context).unwrap();
            assert_eq!(
                settle_restart_in_root(&reports, &context, &attempt, state).unwrap(),
                SettleOutcome::Settled
            );
        }
        let provider = ProviderKind::Claude;
        let attempts = || {
            [42, 43].map(|channel| {
                let report = load_restart_report(&provider, channel).expect("v2 report");
                assert_eq!(report.user_msg_id, None);
                report.attempt
            })
        };
        let original = attempts();
        let sibling = make_shared_data_for_tests();
        for (allowed, agent) in [(vec![44], None), (vec![42, 43], Some("utility".into()))] {
            {
                let mut settings = sibling.settings.write().await;
                settings.allowed_channel_ids = allowed;
                settings.agent = agent;
            }
            flush_restart_reports(&sibling, &provider).await;
            assert_eq!(
                attempts(),
                original,
                "another bot must preserve both attempts"
            );
            assert_eq!(posts.load(Ordering::SeqCst), 0);
        }
        shared.settings.write().await.allowed_channel_ids = vec![42, 43];
        flush_restart_reports(&shared, &provider).await;
        assert!(load_restart_reports(&provider).is_empty());
        assert_eq!(posts.load(Ordering::SeqCst), 0);
    }
}
