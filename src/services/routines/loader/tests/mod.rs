use super::*;
use std::io::{self, Write};
use tracing_subscriber::fmt::writer::MakeWriter;

#[derive(Clone)]
struct CapturingWriter {
    buffer: Arc<Mutex<Vec<u8>>>,
}

impl Write for CapturingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buffer.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for CapturingWriter {
    type Writer = CapturingWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

pub(super) fn capture_debug_logs<F>(emit: F) -> String
where
    F: FnOnce(),
{
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .with_writer(CapturingWriter {
            buffer: buffer.clone(),
        })
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let dispatch = tracing::Dispatch::new(subscriber);
    tracing::dispatcher::with_default(&dispatch, emit);
    String::from_utf8(buffer.lock().unwrap().clone()).unwrap()
}

fn fixture_routines_root() -> PathBuf {
    std::path::Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests")
        .join("fixtures")
        .join("routines")
}

#[test]
fn failed_script_backoff_skips_eval_until_due_and_content_change_bypasses_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("recoverable.js");
    std::fs::write(
        &path,
        "throw new Error('broken'); agentdesk.routines.register({});",
    )
    .unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    assert_eq!(loader.load_dir(dir.path()).unwrap(), 0);
    assert_eq!(
        loader
            .state
            .evaluation_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(loader.load_dir(dir.path()).unwrap(), 0);
    assert_eq!(
        loader
            .state
            .evaluation_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "unchanged script must not be evaluated during backoff"
    );

    loader
        .state
        .failed_scripts
        .lock()
        .unwrap()
        .get_mut(&candidate_failure_key(&path))
        .unwrap()
        .retry_at = Instant::now();
    assert_eq!(loader.load_dir(dir.path()).unwrap(), 0);
    assert_eq!(
        loader
            .state
            .evaluation_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        2,
        "script must be retried after backoff expires"
    );

    std::fs::write(
        &path,
        "agentdesk.routines.register({ name: 'Recovered', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();
    assert_eq!(loader.load_dir(dir.path()).unwrap(), 1);
    assert!(
        loader
            .state
            .failed_scripts
            .lock()
            .unwrap_or_else(recover_poisoned_lock)
            .is_empty()
    );
    assert_eq!(
        loader.get_script("recoverable.js").unwrap().unwrap().name,
        "Recovered"
    );
}

#[test]
fn read_failure_emits_one_error_during_backoff() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unreadable.js");
    std::fs::write(
        &path,
        "agentdesk.routines.register({ name: 'Unreadable', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    let read_attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let observed_attempts = Arc::clone(&read_attempts);
    *loader
        .source_reader
        .lock()
        .unwrap_or_else(recover_poisoned_lock) = Some(Arc::new(move |_| {
        observed_attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "test read failure",
        ))
    }));

    let logs = capture_debug_logs(|| {
        assert_eq!(loader.load_dir(dir.path()).unwrap(), 0);
        assert_eq!(loader.load_dir(dir.path()).unwrap(), 0);
    });
    assert_eq!(
        logs.matches("failed to read routine script; keeping last-known-good registry")
            .count(),
        1,
        "logs={logs}"
    );
    assert_eq!(
        loader
            .state
            .load_error_emissions
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "only the first failed read may emit an ERROR during backoff"
    );
    assert_eq!(read_attempts.load(std::sync::atomic::Ordering::Relaxed), 2);
    let failure = loader
        .state
        .failed_scripts
        .lock()
        .unwrap()
        .get(&candidate_failure_key(&path))
        .unwrap()
        .clone();
    assert_eq!(failure.source_version, None);
    assert_eq!(failure.consecutive_failures, 1);
}

#[test]
fn bundled_sample_routines_load_and_validate() {
    // Operator routines live in gitignored `routines/` in real deployments.
    // Keep this battery hermetic by validating the tracked fixture contract.
    let root = fixture_routines_root();
    let loader = RoutineScriptLoader::new().unwrap();
    assert_eq!(loader.load_dir(&root).unwrap(), 8);
    assert_eq!(
        loader.script_refs().unwrap(),
        vec![
            "agent-checkpoint-review.js".to_string(),
            "family-profile-probe-obujang.js".to_string(),
            "family-profile-probe-yohoejang.js".to_string(),
            "migrated-launchd/cookingheart-daily-briefing.js".to_string(),
            "migrated-launchd/queue-stability-batch.js".to_string(),
            "monitoring/automation-candidate-recommender.js".to_string(),
            "monitoring/working-watchdog.js".to_string(),
            "script-summary.js".to_string(),
        ]
    );

    let context_for = |script_ref: &str, name: &str| RoutineTickContext {
        routine: RoutineTickRoutine {
            id: "routine-1".to_string(),
            agent_id: Some("maker".to_string()),
            script_ref: script_ref.to_string(),
            name: name.to_string(),
            execution_strategy: "fresh".to_string(),
            fresh_context_guaranteed: false,
        },
        run: RoutineTickRun {
            id: "run-1".to_string(),
            lease_expires_at: chrono::Utc::now(),
        },
        agent: None,
        checkpoint: None,
        now: chrono::Utc::now(),
        observations: None,
        automation_inventory: None,
        limits: ObservationLimits::default(),
    };

    assert!(matches!(
        loader
            .execute_tick(
                "script-summary.js",
                context_for("script-summary.js", "script-only-summary")
            )
            .unwrap(),
        crate::services::routines::RoutineAction::Complete { .. }
    ));
    assert!(matches!(
        loader
            .execute_tick(
                "monitoring/automation-candidate-recommender.js",
                context_for(
                    "monitoring/automation-candidate-recommender.js",
                    "automation-candidate-recommender"
                )
            )
            .unwrap(),
        crate::services::routines::RoutineAction::Complete { .. }
    ));
    assert!(matches!(
        loader
            .execute_tick(
                "monitoring/working-watchdog.js",
                context_for(
                    "monitoring/working-watchdog.js",
                    "monitoring-working-watchdog"
                )
            )
            .unwrap(),
        crate::services::routines::RoutineAction::Complete { .. }
    ));
    assert!(matches!(
        loader
            .execute_tick(
                "agent-checkpoint-review.js",
                context_for("agent-checkpoint-review.js", "agent-checkpoint-review")
            )
            .unwrap(),
        crate::services::routines::RoutineAction::Agent { .. }
    ));
    // Spot-check one of the migrated launchd routines: must return Agent.
    assert!(matches!(
        loader
            .execute_tick(
                "migrated-launchd/cookingheart-daily-briefing.js",
                context_for(
                    "migrated-launchd/cookingheart-daily-briefing.js",
                    "cookingheart-daily-briefing"
                )
            )
            .unwrap(),
        crate::services::routines::RoutineAction::Agent { .. }
    ));
    assert!(matches!(
        loader
            .execute_tick(
                "migrated-launchd/queue-stability-batch.js",
                context_for(
                    "migrated-launchd/queue-stability-batch.js",
                    "queue-stability-batch"
                )
            )
            .unwrap(),
        crate::services::routines::RoutineAction::Agent { .. }
    ));
}

#[test]
fn family_profile_probe_agent_action_defers_daily_marker_until_delivery() {
    let root = fixture_routines_root();
    let loader = RoutineScriptLoader::new().unwrap();
    loader
        .load_script(&root, &root.join("family-profile-probe-obujang.js"))
        .unwrap();

    let now = chrono::DateTime::parse_from_rfc3339("2026-05-30T03:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let action = loader
        .execute_tick(
            "family-profile-probe-obujang.js",
            RoutineTickContext {
                routine: RoutineTickRoutine {
                    id: "routine-family-profile".to_string(),
                    agent_id: Some("family-counsel".to_string()),
                    script_ref: "family-profile-probe-obujang.js".to_string(),
                    name: "family-profile-probe-obujang".to_string(),
                    execution_strategy: "fresh".to_string(),
                    fresh_context_guaranteed: false,
                },
                run: RoutineTickRun {
                    id: "run-family-profile".to_string(),
                    lease_expires_at: now,
                },
                agent: None,
                checkpoint: Some(serde_json::json!({
                    "plan": {"date": "2026-05-30", "hour": 12, "minute": 0}
                })),
                now,
                observations: None,
                automation_inventory: None,
                limits: ObservationLimits::default(),
            },
        )
        .unwrap();

    match action {
        crate::services::routines::RoutineAction::Agent {
            dm_user_id,
            checkpoint,
            ..
        } => {
            assert_eq!(dm_user_id.as_deref(), Some("343742347365974026"));
            let checkpoint = checkpoint.expect("agent checkpoint");
            assert!(
                checkpoint.get("lastTriggeredDate").is_none(),
                "generated-but-undelivered DM must not consume today's marker"
            );
            assert_eq!(
                checkpoint
                    .pointer("/pendingDelivery/kind")
                    .and_then(serde_json::Value::as_str),
                Some("family-profile-probe")
            );
            assert_eq!(
                checkpoint
                    .pointer("/pendingDelivery/triggerDate")
                    .and_then(serde_json::Value::as_str),
                Some("2026-05-30")
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

fn routine_observation(signature: &str, weight: u8, timestamp: &str) -> serde_json::Value {
    serde_json::json!({
        "timestamp": timestamp,
        "source": "routine_result",
        "category": "routine-candidate",
        "signature": signature,
        "summary": "routine completed with repeated evidence",
        "weight": weight,
        "evidence_ref": format!("routine_run:{signature}:{timestamp}"),
    })
}
