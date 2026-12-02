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
    use crate::services::provider::ProviderKind;
    use axum::{
        Json, Router,
        extract::State,
        http::StatusCode,
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering::Relaxed};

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

    #[derive(Default)]
    struct FlushMock {
        second: AtomicI64,
        post_finishes_at: AtomicI64,
        gets: AtomicUsize,
        posts: Mutex<Vec<Value>>,
    }

    impl FlushMock {
        fn now(&self) -> NaiveDateTime {
            let epoch = NaiveDateTime::parse_from_str("2026-08-01 00:00:00", "%F %T").unwrap();
            epoch + chrono::Duration::seconds(self.second.load(Relaxed))
        }
    }

    fn capture_flush_logs(future: impl std::future::Future<Output = ()>) -> String {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        crate::logging::tests::capture_logs_with_default_filter(|| runtime.block_on(future))
    }

    fn warning_count(logs: &str, message: &str) -> usize {
        logs.lines()
            .filter(|line| line.contains("WARN") && line.contains(message))
            .count()
    }

    async fn mock_discord(
        channel_name: &'static str,
        post_status: StatusCode,
    ) -> (Arc<serenity::Http>, Arc<FlushMock>) {
        let mock = Arc::<FlushMock>::default();
        let app = Router::new()
            .route(
                "/api/v10/channels/42",
                get(move |State(mock): State<Arc<FlushMock>>| async move {
                    mock.gets.fetch_add(1, Relaxed);
                    if mock.second.load(Relaxed) == 1802 {
                        mock.second.store(1804, Relaxed);
                    }
                    Json(json!({"id": "42", "type": 0, "guild_id": "1", "name": channel_name}))
                }),
            )
            .route(
                "/api/v10/channels/42/messages",
                post(
                    move |State(mock): State<Arc<FlushMock>>, Json(body): Json<Value>| async move {
                        mock.posts.lock().unwrap().push(body);
                        mock.second
                            .store(mock.post_finishes_at.load(Relaxed), Relaxed);
                        (
                            post_status,
                            Json(json!({"code": 0, "message": "fixture rejection"})),
                        )
                    },
                ),
            )
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = serenity::HttpBuilder::new("restart-report-fixture")
            .proxy(format!("http://{}", listener.local_addr().unwrap()))
            .ratelimiter_disabled(true)
            .build();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (Arc::new(http), mock)
    }

    fn seed_terminal_report(root: &Path, channel_name: &str) -> (PathBuf, RestartAttempt) {
        let reports = root.join("runtime").join("discord_restart_reports");
        let path = restart_report_path(&reports, &ProviderKind::Claude, 42);
        let attempt = RestartAttempt::new();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            json!({
                "version": 2, "provider": "claude", "channel_id": 42, "attempt": attempt,
                "state": {"state": "succeeded"}, "created_at": "2026-08-01 00:00:00",
                "channel_name": channel_name,
            })
            .to_string(),
        )
        .unwrap();
        (path, attempt)
    }

    #[test]
    fn flush_backs_off_transient_failures_from_failure_time_and_stops_at_cap() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, attempt) = seed_terminal_report(root.path(), "adk-cc");
        let nonce = restart_delivery_nonce(&attempt);
        let logs = capture_flush_logs(async {
            let (http, mock) = mock_discord("adk-cc", StatusCode::SERVICE_UNAVAILABLE).await;
            let mut shared = make_shared_data_for_tests();
            for (tick, post_finishes_at, gets, posts) in [
                (0, 3, 1, 1),
                (4, 4, 1, 1),
                (5, 8, 2, 2),
                (10, 10, 2, 2),
                (12, 15, 3, 3),
                (22, 22, 3, 3),
                (23, 26, 4, 4),
                (41, 41, 4, 4),
                (42, 45, 5, 5),
                (76, 76, 5, 5),
                (77, 80, 6, 6),
                (139, 139, 6, 6),
                (140, 143, 7, 7),
                (202, 202, 7, 7),
                (203, 206, 8, 8),
                (1802, 1804, 9, 8),
                (1805, 1805, 9, 8),
            ] {
                if matches!(tick, 10 | 1802) {
                    shared = make_shared_data_for_tests();
                }
                mock.second.store(tick, Relaxed);
                mock.post_finishes_at.store(post_finishes_at, Relaxed);
                flush_restart_reports_with_clock(&http, &shared, &ProviderKind::Claude, || {
                    mock.now()
                })
                .await;
                let requests = mock.posts.lock().unwrap();
                assert_eq!(requests.len(), posts, "POST count at c={tick}");
                assert_eq!(mock.gets.load(Relaxed), gets, "GET count at c={tick}");
                assert_eq!(path.exists(), tick < 1802, "file at c={tick}");
                for request in requests.iter() {
                    assert_eq!(request["nonce"], nonce);
                    assert_eq!(request["enforce_nonce"], true);
                }
            }
        });
        assert_eq!(
            warning_count(&logs, "restart report delivery retry window expired"),
            1,
            "{logs}"
        );
    }

    #[test]
    fn flush_drops_permanently_rejected_report_after_one_post() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let logs = capture_flush_logs(async {
            let (http, mock) = mock_discord("adk-cc", StatusCode::FORBIDDEN).await;
            let shared = make_shared_data_for_tests();
            for tick in [0, 1, 2] {
                mock.second.store(tick, Relaxed);
                flush_restart_reports_with_clock(&http, &shared, &ProviderKind::Claude, || {
                    mock.now()
                })
                .await;
                assert_eq!(
                    mock.posts.lock().unwrap().len(),
                    1,
                    "POST count at c={tick}"
                );
                assert!(!path.exists(), "report must be deleted at c={tick}");
            }
        });
        assert_eq!(
            warning_count(&logs, "restart report delivery permanently rejected"),
            1,
            "{logs}"
        );
    }

    #[test]
    fn flush_warns_once_when_provider_routing_drops_report() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, _) = seed_terminal_report(root.path(), "adk-cdx");
        let logs = capture_flush_logs(async {
            let (http, mock) = mock_discord("adk-cdx", StatusCode::SERVICE_UNAVAILABLE).await;
            let shared = make_shared_data_for_tests();
            for _ in 0..2 {
                flush_restart_reports(&http, &shared, &ProviderKind::Claude).await;
                assert!(!path.exists());
            }
            assert_eq!(mock.gets.load(Relaxed), 1);
            assert!(mock.posts.lock().unwrap().is_empty());
        });
        assert_eq!(
            warning_count(&logs, "restart report provider mismatch"),
            1,
            "{logs}"
        );
    }

    #[test]
    fn flush_expires_transient_report_after_cross_bot_routing_skip() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let logs = capture_flush_logs(async {
            let (http, mock) = mock_discord("adk-cc", StatusCode::SERVICE_UNAVAILABLE).await;
            let shared = make_shared_data_for_tests();
            shared.settings.write().await.allowed_channel_ids = vec![42];
            mock.post_finishes_at.store(3, Relaxed);
            for (tick, gets, retained) in [
                (0, 1, true),
                (5, 2, true),
                (1803, 2, false),
                (1804, 2, false),
            ] {
                if tick == 5 {
                    shared.settings.write().await.allowed_channel_ids = vec![43];
                }
                mock.second.store(tick, Relaxed);
                flush_restart_reports_with_clock(&http, &shared, &ProviderKind::Claude, || {
                    mock.now()
                })
                .await;
                assert_eq!(path.exists(), retained, "file at c={tick}");
                assert_eq!(mock.gets.load(Relaxed), gets, "GET count at c={tick}");
                assert_eq!(
                    mock.posts.lock().unwrap().len(),
                    1,
                    "POST count at c={tick}"
                );
            }
        });
        assert_eq!(
            warning_count(&logs, "restart report delivery retry window expired"),
            1,
            "{logs}"
        );
    }

    #[tokio::test]
    async fn send_report_rechecks_backoff_after_another_flush_settles_transient_failure() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let stale = load_report(&path).unwrap().unwrap();
        let (http, mock) = mock_discord("adk-cc", StatusCode::SERVICE_UNAVAILABLE).await;
        let first_bot = make_shared_data_for_tests();
        let second_bot = make_shared_data_for_tests();
        mock.post_finishes_at.store(3, Relaxed);
        flush_restart_reports_with_clock(&http, &first_bot, &ProviderKind::Claude, || mock.now())
            .await;
        assert_eq!(mock.posts.lock().unwrap().len(), 1, "first bot sent a POST");

        mock.second.store(4, Relaxed);
        let result = send_report(
            &http,
            &second_bot,
            &path,
            serenity::ChannelId::new(42),
            "restart report",
            &stale,
            &|| mock.now(),
        )
        .await;
        assert_eq!(
            mock.posts.lock().unwrap().len(),
            1,
            "second bot sent an early POST"
        );
        assert!(result.is_none());
    }
}
