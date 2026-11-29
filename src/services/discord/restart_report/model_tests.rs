use super::{RestartAttempt, RestartFailure, RestartReportState};
thread_local! {
    static DECISIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}
fn decision_count() -> u64 {
    DECISIONS.with(std::cell::Cell::get)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Association<E> {
    RowEpisode(RowBinding<E>),
    RestartOnly,
    LegacyUnassociated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RowContext {
    pub nonce: Option<String>,
    pub actor_cutoff: Option<(u64, u64)>,
    pub turn_id: u64,
    pub turn_start_offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RowBinding<E> {
    full_pin: E,
    row_revision: u64,
    context: RowContext,
}

impl<E> RowBinding<E> {
    pub(super) fn capture(full_pin: E, row_revision: u64, context: RowContext) -> Option<Self> {
        if context
            .nonce
            .as_ref()
            .is_none_or(|nonce| nonce.trim().is_empty())
            || context
                .actor_cutoff
                .is_none_or(|(actor, cutoff)| actor == 0 || cutoff == 0)
            || (context.turn_id == 0 && context.turn_start_offset.is_none())
        {
            return None;
        }
        Some(Self {
            full_pin,
            row_revision,
            context,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReportPin<E> {
    pub provider: String,
    pub channel_id: u64,
    pub attempt: RestartAttempt,
    pub association: Association<E>,
    pub state: RestartReportState,
}

// E is the existing full episode pin. Evidence verification belongs to the future entry.
pub(super) enum Evidence<E> {
    RowCompleted(RowBinding<E>),
    ExplicitRestartSettle {
        attempt: RestartAttempt,
        state: RestartReportState,
    },
    RestartDelivery {
        attempt: RestartAttempt,
        accepted: Result<(), ()>,
    },
    Unverified,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Preserve,
    ConsumeRowReport,
    SettleRestart(RestartReportState),
    ConsumeRestartReport,
}

pub(super) fn decide<E: PartialEq>(
    expected: &ReportPin<E>,
    current: &ReportPin<E>,
    evidence: Evidence<E>,
) -> Decision {
    DECISIONS.with(|count| count.set(count.get().saturating_add(1)));
    if expected != current {
        return Decision::Preserve;
    }
    match (&current.association, evidence) {
        (Association::RowEpisode(binding), Evidence::RowCompleted(proof)) if *binding == proof => {
            Decision::ConsumeRowReport
        }
        (Association::RestartOnly, Evidence::ExplicitRestartSettle { attempt, state })
            if attempt == current.attempt
                && current.state == RestartReportState::Awaiting
                && proven_terminal(&state) =>
        {
            Decision::SettleRestart(state)
        }
        (Association::RestartOnly, Evidence::RestartDelivery { attempt, accepted })
            if attempt == current.attempt
                && accepted.is_ok()
                && proven_terminal(&current.state) =>
        {
            Decision::ConsumeRestartReport
        }
        _ => Decision::Preserve,
    }
}

fn proven_terminal(state: &RestartReportState) -> bool {
    matches!(
        state,
        RestartReportState::Succeeded
            | RestartReportState::Failed(RestartFailure::Cancelled | RestartFailure::RolledBack)
    )
}

#[cfg(test)]
#[path = "model/entry_tests.rs"]
mod entry_tests;
#[cfg(test)]
#[path = "model/tests.rs"]
mod tests;

mod delivery_tests {
    use super::super::*;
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
    use tempfile::tempdir;

    fn context() -> RestartReportContext {
        RestartReportContext {
            provider: ProviderKind::Claude,
            channel_id: 42,
            current_msg_id: Some(7),
            channel_name: None,
        }
    }
    #[rustfmt::skip]
    fn report(root: &Path, attempt: &RestartAttempt) -> RestartCompletionReport {
        load_restart_reports_in_root(root, &ProviderKind::Claude).into_iter().map(|(_, report)| report).find(|report| report.attempt == *attempt).unwrap()
    }
    fn proof(root: &Path, stem: &str, attempt: &RestartAttempt) {
        fs::write(
            root.join(format!("{stem}.{}", attempt.as_str())),
            format!("nonce={}\n", attempt.as_str()),
        )
        .unwrap();
    }

    #[rustfmt::skip]
    #[test]
    fn production_path_preserves_attempt_and_fresh_bridge_channel() {
        let root = tempdir().unwrap(); let ctx = context();
        let claim = announce_restart_in_root(root.path(), &ctx).unwrap();
        let execution = prepare_restart_handoff_in_root(root.path(), root.path(), &ctx, Some(&claim)).unwrap();
        let outcome = crate::cli::dcserver::run_quick_restart_with_production_effects_for_test(root.path(), "test", execution.as_str(), |nonce| {
            let attempt = RestartAttempt(nonce.into()); assert!(restart_attempt_report_path(root.path(), &ctx, &attempt).exists()); proof(root.path(), "restart_persisted", &attempt);
        });
        assert_ne!(claim, execution); assert!(outcome.is_persisted()); let successor = announce_restart_in_root(root.path(), &ctx).unwrap();
        assert_eq!(report(root.path(), &execution).predecessor, Some(claim)); assert_eq!(restart_terminal_state(root.path(), &execution), Some(RestartReportState::Succeeded)); assert_eq!(report(root.path(), &successor).attempt, successor);
        settle_restart_in_root(root.path(), &ctx, &successor, RestartReportState::Succeeded).unwrap();
        let old = RestartReportContext::from_bridge(ProviderKind::Claude, 42, Some(8), Some("adk-old".into())); let old_attempt = announce_restart_in_root(root.path(), &old).unwrap(); settle_restart_in_root(root.path(), &old, &old_attempt, RestartReportState::Succeeded).unwrap();
        let fresh = RestartReportContext::from_bridge(ProviderKind::Claude, 42, Some(9), Some("adk-fresh".into())); let fresh_attempt = announce_restart_in_root(root.path(), &fresh).unwrap(); assert_eq!(report(root.path(), &fresh_attempt).channel_name.as_deref(), Some("adk-fresh"));
    }

    #[rustfmt::skip]
    #[test]
    fn exact_fencing_nonce_and_acceptance_survive_a_b_c_overlap() {
        let root = tempdir().unwrap(); let ctx = context(); let path = restart_report_path(root.path(), &ctx.provider, ctx.channel_id);
        let initial = announce_restart_in_root(root.path(), &ctx).unwrap(); let mut wrong_generation = report(root.path(), &initial); wrong_generation.generation = wrong_generation.generation.wrapping_add(1); save_report(&path, &wrong_generation).unwrap();
        assert_eq!(restart_claim_for_context_in_root(root.path(), root.path(), &ctx), None); assert!(!path.exists());
        let proven = announce_restart_in_root(root.path(), &ctx).unwrap(); proof(root.path(), "restart_persisted", &proven); assert_eq!(restart_claim_for_context_in_root(root.path(), root.path(), &ctx), None); assert!(!path.exists());
        let attempt_a = announce_restart_in_root(root.path(), &ctx).unwrap(); let attempt_b = announce_restart_in_root(root.path(), &ctx).unwrap(); assert_eq!(compare_delete(&path, &attempt_a).unwrap(), SettleOutcome::Stale);
        let scanned_b = report(root.path(), &attempt_b); consume_after_send_acceptance(&path, &attempt_b, false); assert!(path.exists());
        let attempt_c = announce_restart_in_root(root.path(), &ctx).unwrap(); assert_eq!(current_report_delivery_nonce(&path, &scanned_b), None); consume_after_send_acceptance(&path, &attempt_b, true);
        let scanned_c = report(root.path(), &attempt_c); let nonce_c = current_report_delivery_nonce(&path, &scanned_c).unwrap(); assert_eq!(nonce_c, restart_delivery_nonce(&attempt_c)); assert_ne!(nonce_c, restart_delivery_nonce(&attempt_b)); assert!(nonce_c.is_ascii() && nonce_c.len() <= 25);
        let mut wrong_state = scanned_c.clone(); wrong_state.state = RestartReportState::Failed(RestartFailure::Unverified); assert_eq!(current_report_delivery_nonce(&path, &wrong_state), None);
        assert_eq!(restart_delivery_nonce(&RestartAttempt("00112233-4455-6677-8899-aabbccddeeff".into())), "adkrre7257951ac8d944a"); consume_after_send_acceptance(&path, &attempt_c, true); assert!(!path.exists());
        let cancelled = RestartAttempt::new(); proof(root.path(), "restart_cancelled", &cancelled); assert_eq!(restart_terminal_state(root.path(), &cancelled), Some(RestartReportState::Failed(RestartFailure::Cancelled)));
    }

    #[rustfmt::skip]
    #[test]
    fn pending_awaiting_and_corrupt_reports_are_conservative() {
        let root = tempdir().unwrap(); let ctx = context(); let path = restart_report_path(root.path(), &ctx.provider, ctx.channel_id); fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, r#"{"version":1,"provider":"claude","channel_id":42,"status":"pending","completed_at":"2026-08-01 00:00:00"}"#).unwrap(); let mut migrated = load_report(&path).unwrap().unwrap(); assert!(matches!(migrated.state, RestartReportState::Awaiting));
        let now = chrono::NaiveDateTime::parse_from_str("2026-08-01 00:06:00", "%Y-%m-%d %H:%M:%S").unwrap(); assert!(settle_awaiting_for_flush(&path, &mut migrated, Some(root.path()), now)); assert!(matches!(report(root.path(), &migrated.attempt).state, RestartReportState::Failed(RestartFailure::Unverified)));
        fs::write(&path, "{").unwrap(); assert!(load_restart_reports_in_root(root.path(), &ctx.provider).is_empty()); assert!(path.with_extension("json.invalid").exists());
        let fresh = announce_restart_in_root(root.path(), &ctx).unwrap(); consume_report_for_routing_failure(&path, &report(root.path(), &fresh), BotChannelRoutingGuardFailure::ChannelNotAllowed); assert_eq!(report(root.path(), &fresh).attempt, fresh); settle_restart_in_root(root.path(), &ctx, &fresh, RestartReportState::Succeeded).unwrap(); consume_report_for_routing_failure(&path, &report(root.path(), &fresh), BotChannelRoutingGuardFailure::ProviderMismatch); assert!(!path.exists());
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

    async fn mock_discord(channel_name: &'static str) -> (Arc<serenity::Http>, Arc<FlushMock>) {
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
                    |State(mock): State<Arc<FlushMock>>, Json(body): Json<Value>| async move {
                        mock.posts.lock().unwrap().push(body);
                        mock.second
                            .store(mock.post_finishes_at.load(Relaxed), Relaxed);
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({"code": 0, "message": "fixture unavailable"})),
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
