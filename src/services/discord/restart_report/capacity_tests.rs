const REPORT_LIMIT: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Admission {
    Allowed,
    CapacityDeferred,
}

pub(super) struct Capacity {
    pub canonical: usize,
    pub archived: usize,
    pub invalid: usize,
    pub complete: bool,
}

impl Capacity {
    pub(super) fn total(&self) -> usize {
        self.canonical
            .saturating_add(self.archived)
            .saturating_add(self.invalid)
    }

    // Reservation includes both a new attempt and any archive required before replacement.
    pub(super) fn new_attempt(&self, additional_files: usize) -> Admission {
        let total = self.total();
        if !self.complete || total >= REPORT_LIMIT || additional_files > REPORT_LIMIT - total {
            Admission::CapacityDeferred
        } else {
            Admission::Allowed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::{Admission, Capacity};
    use crate::config::TestRuntimeRootGuard;
    use crate::services::discord::make_shared_data_for_tests;
    use axum::{
        Json, Router,
        extract::Path as RoutePath,
        routing::{get, post},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn capacity_counts_every_kind_and_preserves_r0() {
        let mut count = Capacity {
            canonical: 2000,
            archived: 2000,
            invalid: 95,
            complete: true,
        };
        assert_eq!(count.total(), 4095);
        assert_eq!(count.new_attempt(1), Admission::Allowed);
        assert_eq!(count.new_attempt(2), Admission::CapacityDeferred);
        count.invalid += 1;
        assert_eq!(count.new_attempt(0), Admission::CapacityDeferred);
        assert_eq!(count.new_attempt(1), Admission::CapacityDeferred);
        count.canonical = 6000;
        let before = count.total();
        assert_eq!(count.new_attempt(0), Admission::CapacityDeferred);
        assert_eq!(count.total(), before);
        count.canonical = usize::MAX;
        assert_eq!(count.total(), usize::MAX);
        assert_eq!(count.new_attempt(usize::MAX), Admission::CapacityDeferred);
        count = Capacity {
            canonical: 0,
            archived: 0,
            invalid: 0,
            complete: false,
        };
        assert_eq!(count.new_attempt(1), Admission::CapacityDeferred);
    }

    async fn mock_discord() -> (Arc<serenity::Http>, Arc<AtomicUsize>) {
        let posts = Arc::new(AtomicUsize::new(0));
        let requests = posts.clone();
        let app = Router::new().route(
            "/api/v10/channels/{channel}",
            get(|RoutePath(channel): RoutePath<String>| async move {
                if channel == "44" {
                    return Json(serde_json::json!({"id":channel,"type":1,"recipients":[{"id":"1","username":"fixture","discriminator":"0001"}]}));
                }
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
    async fn flush_consumes_confirmed_retired_dm_report_without_posting() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (http, posts) = mock_discord().await;
        let shared = make_shared_data_for_tests();
        shared.settings.write().await.allowed_channel_ids = vec![42];
        let reports = root.path().join("runtime/discord_restart_reports");
        let context = RestartReportContext {
            provider: ProviderKind::Claude,
            channel_id: 44,
            current_msg_id: None,
            channel_name: Some("adk-cc".into()),
        };
        let attempt = announce_restart_in_root(&reports, &context).unwrap();
        assert_eq!(
            settle_restart_in_root(&reports, &context, &attempt, RestartReportState::Succeeded)
                .unwrap(),
            SettleOutcome::Settled
        );
        flush_restart_reports(&http, &shared, &context.provider).await;
        assert!(load_restart_report(&context.provider, 44).is_none());
        assert_eq!(posts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn flush_success_and_rollback_settle_without_discord_posts() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (http, posts) = mock_discord().await;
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
            flush_restart_reports(&http, &sibling, &provider).await;
            assert_eq!(
                attempts(),
                original,
                "another bot must preserve both attempts"
            );
            assert_eq!(posts.load(Ordering::SeqCst), 0);
        }
        shared.settings.write().await.allowed_channel_ids = vec![42, 43];
        flush_restart_reports(&http, &shared, &provider).await;
        assert!(load_restart_reports(&provider).is_empty());
        assert_eq!(posts.load(Ordering::SeqCst), 0);
    }
}
