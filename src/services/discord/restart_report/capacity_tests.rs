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
    use crate::config::{TestEnvVarGuard, TestRuntimeRootGuard};
    use crate::services::discord::make_shared_data_for_tests;
    use crate::services::discord::runtime_store::bot_settings_path;
    use crate::services::discord::settings::{load_bot_settings, load_discord_bot_launch_configs};
    use crate::services::provider::ProviderKind;
    use crate::utils::discord::discord_token_hash;
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode, header::AUTHORIZATION},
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
        posts: Mutex<Vec<(String, Value)>>,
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

    async fn mock_discord(channel_name: &'static str) -> (Arc<serenity::Http>, Arc<FlushMock>) {
        let (proxy, mock) =
            mock_discord_with_rejection(channel_name, StatusCode::SERVICE_UNAVAILABLE, None).await;
        (mock_http(&proxy, "restart-report-fixture"), mock)
    }

    async fn mock_discord_with_rejection(
        channel_name: &'static str,
        rejection: StatusCode,
        status_override: Option<(&'static str, StatusCode)>,
    ) -> (String, Arc<FlushMock>) {
        let mock = Arc::<FlushMock>::default();
        let app = Router::new()
            .route(
                "/api/v10/channels/42",
                get(move |State(mock): State<Arc<FlushMock>>| async move {
                    mock.gets.fetch_add(1, Relaxed);
                    if mock.second.load(Relaxed) == 1802 {
                        mock.second.store(1804, Relaxed);
                    }
                    if channel_name == "retired-dm" {
                        return Json(json!({"id":"42","type":1,"recipients":[{"id":"1","username":"fixture","discriminator":"0001"}]}));
                    }
                    Json(json!({"id": "42", "type": 0, "guild_id": "1", "name": channel_name}))
                }),
            )
            .route(
                "/api/v10/channels/42/messages",
                post(
                    move |State(mock): State<Arc<FlushMock>>, headers: HeaderMap, Json(body): Json<Value>| async move {
                            let auth = headers[AUTHORIZATION].to_str().unwrap();
                            mock.posts.lock().unwrap().push((auth.to_owned(), body));
                            mock.second.store(mock.post_finishes_at.load(Relaxed), Relaxed);
                            let status = status_override
                                .filter(|(token, _)| auth.strip_prefix("Bot ") == Some(*token))
                                .map_or(rejection, |(_, status)| status);
                            if status == StatusCode::OK {
                                return (StatusCode::OK, Json(json!({
                                    "id": "123", "channel_id": "42", "content": "",
                                    "author": {"id": "1", "username": "bot", "discriminator": "0001"},
                                    "timestamp": "2026-08-01T00:00:00+00:00",
                                    "tts": false, "mention_everyone": false, "mentions": [],
                                    "mention_roles": [], "attachments": [], "embeds": [],
                                    "pinned": false, "type": 0,
                                })));
                            }
                            (status, Json(json!({"code": 0, "message": "fixture rejection"})))
                    },
                ),
            )
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (proxy, mock)
    }

    fn mock_http(proxy: &str, token: &str) -> Arc<serenity::Http> {
        Arc::new(
            serenity::HttpBuilder::new(token)
                .proxy(proxy.to_owned())
                .ratelimiter_disabled(true)
                .build(),
        )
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
            let (http, mock) = mock_discord("adk-cc").await;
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
                for (_, request) in requests.iter() {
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

    const FIRST_BOT_TOKEN: &str = "restart-report-fixture-first";
    const SECOND_BOT_TOKEN: &str = "restart-report-fixture-second";
    const PERMANENT_WARNING: &str = "restart report delivery permanently rejected";

    fn seed_legacy_bot(key: &str) {
        write_legacy_settings(&json!({(key): {"token": FIRST_BOT_TOKEN}}));
    }

    fn write_legacy_settings(settings: &Value) {
        let path = bot_settings_path().unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, settings.to_string()).unwrap();
    }

    async fn shared_for_bot(token: &str) -> Arc<SharedData> {
        let mut shared = make_shared_data_for_tests();
        Arc::get_mut(&mut shared)
            .unwrap()
            .set_token_hash_for_test(&discord_token_hash(token));
        *shared.settings.write().await = load_bot_settings(token);
        shared
    }

    async fn flush_at(
        http: &Arc<serenity::Http>,
        shared: &Arc<SharedData>,
        mock: &FlushMock,
        tick: i64,
    ) {
        mock.second.store(tick, Relaxed);
        mock.post_finishes_at.store(tick, Relaxed);
        flush_restart_reports_with_clock(http, shared, &ProviderKind::Claude, || mock.now()).await;
    }

    #[tokio::test]
    async fn flush_consumes_confirmed_retired_dm_report_without_posting() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let (http, mock) = mock_discord("retired-dm").await;
        let shared = make_shared_data_for_tests();
        flush_at(&http, &shared, &mock, 0).await;
        assert_eq!(mock.gets.load(Relaxed), 1);
        assert!(mock.posts.lock().unwrap().is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn flush_drops_permanently_rejected_report_after_one_post() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        write_legacy_settings(&json!({
            (discord_token_hash(FIRST_BOT_TOKEN)): {"token": FIRST_BOT_TOKEN},
            (discord_token_hash(SECOND_BOT_TOKEN)): {"channel_model_overrides": {"42": "opus"}},
            "suffix_map": {"-cc": "claude"},
        }));
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let logs = capture_flush_logs(async {
            let (proxy, mock) =
                mock_discord_with_rejection("adk-cc", StatusCode::FORBIDDEN, None).await;
            let http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            flush_at(&http, &shared, &mock, 0).await;
            assert_eq!(mock.posts.lock().unwrap().len(), 1);
            assert!(!path.exists(), "the first 403 must consume the report");
            flush_at(&http, &shared, &mock, 1).await;
            assert_eq!(mock.posts.lock().unwrap().len(), 1);
        });
        assert_eq!(warning_count(&logs, PERMANENT_WARNING), 1, "{logs}");
    }

    #[test]
    fn flush_keeps_permanent_rejection_for_sibling_bot_that_can_deliver() {
        let root = TestRuntimeRootGuard::new();
        let _isolated_config =
            TestEnvVarGuard::remove_after_shared_test_env_lock("AGENTDESK_CONFIG");
        let _config = configure_two_bots(root.path());

        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let logs = capture_flush_logs(async {
            let (proxy, mock) = mock_discord_with_rejection(
                "adk-cc",
                StatusCode::FORBIDDEN,
                Some((SECOND_BOT_TOKEN, StatusCode::OK)),
            )
            .await;
            let first_http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let first_shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            for tick in [0, 1] {
                flush_at(&first_http, &first_shared, &mock, tick).await;
                assert!(
                    path.exists(),
                    "403 must keep the sibling's report at c={tick}"
                );
            }
            let after_rejections = load_report(&path).unwrap().unwrap();
            assert_eq!(after_rejections.delivery_failure_count, 0);
            assert!(after_rejections.next_delivery_at.is_none());
            let second_http = mock_http(&proxy, SECOND_BOT_TOKEN);
            let second_shared = shared_for_bot(SECOND_BOT_TOKEN).await;
            flush_at(&second_http, &second_shared, &mock, 1).await;
            assert_posts(&mock, &[FIRST_BOT_TOKEN, SECOND_BOT_TOKEN]);
            assert!(!path.exists());
        });
        assert_eq!(warning_count(&logs, PERMANENT_WARNING), 0, "{logs}");
    }

    #[test]
    fn flush_expires_rejected_report_when_sibling_never_flushes() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let _config = configure_two_bots(root.path());
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let logs = capture_flush_logs(async {
            let (proxy, mock) =
                mock_discord_with_rejection("adk-cc", StatusCode::FORBIDDEN, None).await;
            let http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            for tick in [0, 1799] {
                flush_at(&http, &shared, &mock, tick).await;
                assert!(path.exists(), "the sibling may still deliver at t={tick}");
            }
            flush_at(&http, &shared, &mock, 1800).await;
            assert!(!path.exists(), "an idle sibling must not keep the report");
            assert_posts(&mock, &[FIRST_BOT_TOKEN]);
        });
        assert_eq!(
            warning_count(&logs, "restart report delivery retry window expired"),
            1,
            "{logs}"
        );
    }

    fn configure_two_bots(root: &Path) -> TestEnvVarGuard {
        let (_, config_guard) = configure_bots(
            root,
            &format!("    command: {{token: {SECOND_BOT_TOKEN}, provider: claude}}"),
        );
        let configs = load_discord_bot_launch_configs();
        assert_eq!(configs.len(), 2);
        assert!(
            configs
                .iter()
                .all(|config| config.provider == ProviderKind::Claude)
        );
        config_guard
    }

    fn write_bot_config(path: &Path, extra_bots: &str) {
        fs::write(
            path,
            format!(
                r#"server: {{}}
agents:
  - id: fixture
    name: Fixture
    channels:
      claude: {{id: '42'}}
discord:
  bots:
    claude: {{token: {FIRST_BOT_TOKEN}, provider: claude}}
{extra_bots}
"#
            ),
        )
        .unwrap();
    }

    fn configure_bots(root: &Path, extra_bots: &str) -> (PathBuf, TestEnvVarGuard) {
        let config = root.join("restart-report-fixture.yaml");
        write_bot_config(&config, extra_bots);
        let config_guard =
            TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_CONFIG", &config);
        (config, config_guard)
    }

    fn assert_posts(mock: &FlushMock, expected: &[&str]) {
        let posts = mock.posts.lock().unwrap();
        let bots: Vec<_> = posts
            .iter()
            .map(|(auth, _)| auth.strip_prefix("Bot ").unwrap())
            .collect();
        assert_eq!(bots, expected);
    }

    #[test]
    fn flush_multiple_candidates_stops_after_all_are_permanently_rejected() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let _config = configure_two_bots(root.path());
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let logs = capture_flush_logs(async {
            let (proxy, mock) =
                mock_discord_with_rejection("adk-cc", StatusCode::FORBIDDEN, None).await;
            let first_http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let first_shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            flush_at(&first_http, &first_shared, &mock, 0).await;
            assert!(path.exists(), "the second candidate must get a chance");
            let second_http = mock_http(&proxy, SECOND_BOT_TOKEN);
            let second_shared = shared_for_bot(SECOND_BOT_TOKEN).await;
            flush_at(&second_http, &second_shared, &mock, 1).await;
            assert_posts(&mock, &[FIRST_BOT_TOKEN, SECOND_BOT_TOKEN]);
            let retained_after_all_rejections = path.exists();

            flush_at(&first_http, &first_shared, &mock, 2).await;
            flush_at(&second_http, &second_shared, &mock, 3).await;
            assert_posts(&mock, &[FIRST_BOT_TOKEN, SECOND_BOT_TOKEN]);
            assert!(!retained_after_all_rejections);
        });
        assert_eq!(warning_count(&logs, PERMANENT_WARNING), 1, "{logs}");
    }

    #[test]
    fn flush_multiple_candidates_retries_transient_candidate() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let _config = configure_two_bots(root.path());
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let logs = capture_flush_logs(async {
            let (proxy, mock) = mock_discord_with_rejection(
                "adk-cc",
                StatusCode::FORBIDDEN,
                Some((SECOND_BOT_TOKEN, StatusCode::SERVICE_UNAVAILABLE)),
            )
            .await;
            let first_http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let first_shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            let second_http = mock_http(&proxy, SECOND_BOT_TOKEN);
            let second_shared = shared_for_bot(SECOND_BOT_TOKEN).await;

            flush_at(&first_http, &first_shared, &mock, 0).await;
            flush_at(&second_http, &second_shared, &mock, 1).await;
            flush_at(&second_http, &second_shared, &mock, 2).await;
            assert_posts(&mock, &[FIRST_BOT_TOKEN, SECOND_BOT_TOKEN]);
            let report = load_report(&path).unwrap().unwrap();
            assert_eq!(report.delivery_failure_count, 1);
            assert_eq!(
                report.next_delivery_at,
                Some(mock.now() + chrono::Duration::seconds(1))
            );

            flush_at(&first_http, &first_shared, &mock, 3).await;
            flush_at(&second_http, &second_shared, &mock, 3).await;
            assert_posts(
                &mock,
                &[FIRST_BOT_TOKEN, SECOND_BOT_TOKEN, SECOND_BOT_TOKEN],
            );
            assert_eq!(
                load_report(&path).unwrap().unwrap().delivery_failure_count,
                2
            );
        });
        assert_eq!(warning_count(&logs, PERMANENT_WARNING), 0, "{logs}");
    }

    #[test]
    fn flush_retains_report_when_sibling_credential_is_temporarily_unavailable() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (_, _config) = configure_bots(root.path(), "    command: {provider: claude}");
        let credential = crate::runtime_layout::credential_token_path(root.path(), "command");
        fs::create_dir_all(credential.parent().unwrap()).unwrap();
        fs::write(&credential, SECOND_BOT_TOKEN).unwrap();
        assert_eq!(load_discord_bot_launch_configs().len(), 2);
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");

        let logs = capture_flush_logs(async {
            let (proxy, mock) = mock_discord_with_rejection(
                "adk-cc",
                StatusCode::FORBIDDEN,
                Some((SECOND_BOT_TOKEN, StatusCode::SERVICE_UNAVAILABLE)),
            )
            .await;
            let first_http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let first_shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            let second_http = mock_http(&proxy, SECOND_BOT_TOKEN);
            let second_shared = shared_for_bot(SECOND_BOT_TOKEN).await;
            flush_at(&second_http, &second_shared, &mock, 0).await;
            let first_failure = load_report(&path)
                .unwrap()
                .unwrap()
                .first_delivery_failure_at;
            assert_eq!(first_failure, Some(mock.now()));

            fs::remove_file(&credential).unwrap();
            let configs = load_discord_bot_launch_configs();
            assert_eq!(configs.len(), 1);
            assert_eq!(configs[0].token, FIRST_BOT_TOKEN);
            flush_at(&first_http, &first_shared, &mock, 2).await;
            assert_posts(&mock, &[SECOND_BOT_TOKEN, FIRST_BOT_TOKEN]);
            let retained = load_report(&path)
                .unwrap()
                .expect("a temporarily missing sibling credential must preserve the report");
            assert_eq!(retained.first_delivery_failure_at, first_failure);
            assert!(
                retained
                    .permanently_rejected_bot_hashes
                    .contains(&discord_token_hash(FIRST_BOT_TOKEN))
            );

            fs::write(&credential, SECOND_BOT_TOKEN).unwrap();
            assert_eq!(load_discord_bot_launch_configs().len(), 2);
            let (proxy, recovered) =
                mock_discord_with_rejection("adk-cc", StatusCode::OK, None).await;
            let second_http = mock_http(&proxy, SECOND_BOT_TOKEN);
            flush_at(&second_http, &second_shared, &recovered, 67).await;
            assert_posts(&recovered, &[SECOND_BOT_TOKEN]);
            assert!(!path.exists());
        });
        assert_eq!(warning_count(&logs, PERMANENT_WARNING), 0, "{logs}");
    }

    #[test]
    fn flush_retains_report_when_legacy_sibling_token_field_is_missing() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let mut settings = json!({
            "first": {"token": FIRST_BOT_TOKEN, "provider": "claude"},
            "second": {"token": SECOND_BOT_TOKEN, "provider": "claude"},
        });
        write_legacy_settings(&settings);
        assert_eq!(load_discord_bot_launch_configs().len(), 2);
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");

        let logs = capture_flush_logs(async {
            let (proxy, mock) = mock_discord_with_rejection(
                "adk-cc",
                StatusCode::FORBIDDEN,
                Some((SECOND_BOT_TOKEN, StatusCode::SERVICE_UNAVAILABLE)),
            )
            .await;
            let first_http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let first_shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            let second_http = mock_http(&proxy, SECOND_BOT_TOKEN);
            let second_shared = shared_for_bot(SECOND_BOT_TOKEN).await;
            flush_at(&second_http, &second_shared, &mock, 0).await;
            let first_failure = load_report(&path)
                .unwrap()
                .unwrap()
                .first_delivery_failure_at;
            assert_eq!(first_failure, Some(mock.now()));

            settings["second"].as_object_mut().unwrap().remove("token");
            write_legacy_settings(&settings);
            assert_eq!(load_discord_bot_launch_configs().len(), 1);
            flush_at(&first_http, &first_shared, &mock, 2).await;
            assert_posts(&mock, &[SECOND_BOT_TOKEN, FIRST_BOT_TOKEN]);
            let retained = load_report(&path)
                .unwrap()
                .expect("a missing legacy sibling token field must preserve the report");
            assert_eq!(retained.first_delivery_failure_at, first_failure);
            assert!(
                retained
                    .permanently_rejected_bot_hashes
                    .contains(&discord_token_hash(FIRST_BOT_TOKEN))
            );

            settings["second"]["token"] = json!(SECOND_BOT_TOKEN);
            write_legacy_settings(&settings);
            assert_eq!(load_discord_bot_launch_configs().len(), 2);
            let (proxy, recovered) =
                mock_discord_with_rejection("adk-cc", StatusCode::OK, None).await;
            let second_http = mock_http(&proxy, SECOND_BOT_TOKEN);
            flush_at(&second_http, &second_shared, &recovered, 67).await;
            assert_posts(&recovered, &[SECOND_BOT_TOKEN]);
            assert!(!path.exists());
        });
        assert_eq!(warning_count(&logs, PERMANENT_WARNING), 0, "{logs}");
    }

    #[test]
    fn flush_settles_stored_rejection_after_candidate_is_removed() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (config_path, _config) = configure_bots(
            root.path(),
            &format!("    command: {{token: {SECOND_BOT_TOKEN}, provider: claude}}"),
        );
        assert_eq!(load_discord_bot_launch_configs().len(), 2);
        let (path, _) = seed_terminal_report(root.path(), "adk-cc");

        let logs = capture_flush_logs(async {
            let (proxy, mock) =
                mock_discord_with_rejection("adk-cc", StatusCode::FORBIDDEN, None).await;
            let http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            flush_at(&http, &shared, &mock, 0).await;
            assert_posts(&mock, &[FIRST_BOT_TOKEN]);
            let saved = load_report(&path).unwrap().unwrap();
            assert_eq!(saved.first_delivery_failure_at, Some(mock.now()));
            assert_eq!(
                saved.permanently_rejected_bot_hashes,
                std::collections::BTreeSet::from([discord_token_hash(FIRST_BOT_TOKEN)])
            );

            write_bot_config(&config_path, "");
            let configs = load_discord_bot_launch_configs();
            assert_eq!(configs.len(), 1);
            assert_eq!(configs[0].token, FIRST_BOT_TOKEN);
            drop(shared);
            let restarted = shared_for_bot(FIRST_BOT_TOKEN).await;
            flush_at(&http, &restarted, &mock, 1).await;
            assert_posts(&mock, &[FIRST_BOT_TOKEN]);
            assert!(
                !path.exists(),
                "the remaining candidate already rejected delivery"
            );
            flush_at(&http, &restarted, &mock, 2).await;
            assert_posts(&mock, &[FIRST_BOT_TOKEN]);
        });
        assert_eq!(warning_count(&logs, PERMANENT_WARNING), 1, "{logs}");
    }

    #[test]
    fn flush_expires_report_when_candidates_cannot_be_confirmed() {
        let partial_legacy = json!({
            "first": {"token": FIRST_BOT_TOKEN},
            "second": {"token": null},
        })
        .to_string();
        for legacy_settings in [None, Some("{}"), Some("["), Some(partial_legacy.as_str())] {
            let root = TestRuntimeRootGuard::with_isolated_config();
            if let Some(settings) = legacy_settings {
                let path = bot_settings_path().unwrap();
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, settings).unwrap();
            }
            let (path, _) = seed_terminal_report(root.path(), "adk-cc");
            let logs = capture_flush_logs(async {
                let (proxy, mock) =
                    mock_discord_with_rejection("adk-cc", StatusCode::FORBIDDEN, None).await;
                let http = mock_http(&proxy, FIRST_BOT_TOKEN);
                let shared = shared_for_bot(FIRST_BOT_TOKEN).await;
                flush_at(&http, &shared, &mock, 0).await;
                let report = load_report(&path).unwrap().unwrap();
                assert_eq!(report.first_delivery_failure_at, Some(mock.now()));
                assert_eq!(report.delivery_failure_count, 1);

                flush_at(&http, &shared, &mock, 1799).await;
                assert!(path.exists());
                flush_at(&http, &shared, &mock, 1800).await;
                assert!(!path.exists());
                assert_posts(&mock, &[FIRST_BOT_TOKEN]);
            });
            assert_eq!(warning_count(&logs, PERMANENT_WARNING), 0, "{logs}");
            assert_eq!(
                warning_count(&logs, "restart report delivery retry window expired"),
                1,
                "{logs}"
            );
        }
    }

    #[test]
    fn flush_does_not_count_self_with_legacy_settings_key_as_sibling() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        seed_legacy_bot("legacy-claude");
        let configs = load_discord_bot_launch_configs();
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].provider, ProviderKind::Claude);
        assert_ne!(configs[0].hash_key, discord_token_hash(FIRST_BOT_TOKEN));

        let (path, _) = seed_terminal_report(root.path(), "adk-cc");
        let logs = capture_flush_logs(async {
            let (proxy, mock) =
                mock_discord_with_rejection("adk-cc", StatusCode::FORBIDDEN, None).await;
            let http = mock_http(&proxy, FIRST_BOT_TOKEN);
            let shared = shared_for_bot(FIRST_BOT_TOKEN).await;
            flush_at(&http, &shared, &mock, 0).await;
            assert_eq!(mock.posts.lock().unwrap().len(), 1);
            assert!(!path.exists(), "the rejecting bot is the only owner");
        });
        assert_eq!(warning_count(&logs, PERMANENT_WARNING), 1, "{logs}");
    }

    #[test]
    fn flush_warns_once_when_provider_routing_drops_report() {
        let root = TestRuntimeRootGuard::with_isolated_config();
        let (path, _) = seed_terminal_report(root.path(), "adk-cdx");
        let logs = capture_flush_logs(async {
            let (http, mock) = mock_discord("adk-cdx").await;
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
            let (http, mock) = mock_discord("adk-cc").await;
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
        let (http, mock) = mock_discord("adk-cc").await;
        let first_bot = make_shared_data_for_tests();
        let second_bot = make_shared_data_for_tests();
        mock.post_finishes_at.store(3, Relaxed);
        flush_restart_reports_with_clock(&http, &first_bot, &ProviderKind::Claude, || mock.now())
            .await;
        assert_eq!(mock.posts.lock().unwrap().len(), 1, "first bot sent a POST");

        mock.second.store(4, Relaxed);
        let result = send_report(&http, &second_bot, &path, "restart report", &stale, &|| {
            mock.now()
        })
        .await;
        assert_eq!(
            mock.posts.lock().unwrap().len(),
            1,
            "second bot sent an early POST"
        );
        assert!(result.is_none());
    }
}
