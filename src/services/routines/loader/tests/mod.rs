use super::discovery::stable_absolute_path;
use super::*;
use adk_test_support::test_support::wait::{WAIT_CAP, join_within};
use std::io::{self, Write};
use std::sync::Barrier;
use std::thread;
use tracing_subscriber::fmt::writer::MakeWriter;

impl RoutineScriptLoader {
    pub(crate) fn has_script(&self, script_ref: &str) -> Result<bool> {
        Ok(lock(&self.state.scripts).contains_key(script_ref))
    }

    fn execute_tick(
        &self,
        script_ref: &str,
        tick_context: RoutineTickContext,
    ) -> Result<crate::services::routines::RoutineAction> {
        let script = self
            .get_script(script_ref)?
            .ok_or_else(|| anyhow!("routine script {script_ref} is not loaded"))?;
        self.execute_loaded_tick(&script, tick_context)
    }
}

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
fn rejects_cyclic_registered_routine_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metadata-cycle.js");
    std::fs::write(
        &path,
        r#"
            const metadata = { migrated_launchd: { entrypoint: "bin/check.sh" } };
            metadata.self = metadata;
            agentdesk.routines.register({
              name: "Metadata Cycle",
              metadata,
              tick(ctx) {
                return { action: "complete", result: { ok: true } };
              }
            });
            "#,
    )
    .unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    let error = loader.load_script(dir.path(), &path).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("routine metadata cycle check failed")
            || message.contains("cyclic object graph"),
        "{message}"
    );
}

#[test]
fn failed_load_keeps_last_known_good_registry() {
    let dir = tempfile::tempdir().unwrap();
    let good = dir.path().join("good.js");
    let bad = dir.path().join("bad.js");
    std::fs::write(
        &good,
        "agentdesk.routines.register({ name: 'Good', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();
    std::fs::write(&bad, "agentdesk.routines.register({ name: 'Bad' });").unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir.path(), &good).unwrap();
    let err = loader.load_script(dir.path(), &bad).unwrap_err();

    assert!(err.to_string().contains("missing tick"));
    assert_eq!(loader.script_refs().unwrap(), vec!["good.js"]);
}

#[test]
fn isolates_global_bindings_between_scripts() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("first.js");
    let second = dir.path().join("second.js");
    let source = |name: &str| {
        format!(
            "const config = {{ name: '{name}' }}; agentdesk.routines.register({{ name: config.name, tick() {{ return {{ action: 'skip' }}; }} }});"
        )
    };
    std::fs::write(&first, source("First")).unwrap();
    std::fs::write(&second, source("Second")).unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    assert_eq!(loader.load_dir(dir.path()).unwrap(), 2);
    assert_eq!(
        loader.script_refs().unwrap(),
        vec!["first.js".to_string(), "second.js".to_string()]
    );
}

#[test]
fn load_dir_hashes_and_evaluates_the_same_source_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("atomic-source.js");
    let original = "throw new Error('broken snapshot'); agentdesk.routines.register({});";
    let replacement = "agentdesk.routines.register({ name: 'Replacement', tick() { return { action: 'skip' }; } });";
    std::fs::write(&path, original).unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    let loaded = loader
        .load_dirs_with_reader(&[dir.path().to_path_buf()], |candidate| {
            let source = std::fs::read_to_string(candidate)?;
            std::fs::write(candidate, replacement)?;
            Ok(source)
        })
        .unwrap();

    assert_eq!(loaded, 0);
    assert_eq!(
        loader
            .state
            .failed_scripts
            .lock()
            .unwrap()
            .get(&candidate_failure_key(&path))
            .unwrap()
            .source_version,
        Some(full_source_version(original))
    );
    assert!(!loader.has_script("atomic-source.js").unwrap());
}

#[test]
fn request_loader_reuses_runtime_lkg_during_backoff_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let roots = vec![dir.path().to_path_buf()];
    let path = dir.path().join("request-routine.js");
    std::fs::write(
        &path,
        "agentdesk.routines.register({ name: 'Last Known Good', tick() { return { action: 'skip', reason: 'lkg' }; } });",
    )
    .unwrap();

    let runtime = RoutineScriptLoader::new_shared(&roots).unwrap();
    assert_eq!(runtime.load_dirs(&roots).unwrap(), 1);
    std::fs::write(&path, "throw new Error('transient request failure');").unwrap();
    assert_eq!(runtime.load_dirs(&roots).unwrap(), 0);
    assert_eq!(
        runtime
            .state
            .evaluation_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );

    let request = RoutineScriptLoader::new_shared(&roots).unwrap();
    assert!(Arc::ptr_eq(&runtime.state, &request.state));
    assert_eq!(request.load_dirs(&roots).unwrap(), 0);
    assert_eq!(
        request
            .state
            .evaluation_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        2,
        "a request during backoff must not re-evaluate the transient failure"
    );
    assert_eq!(
        request
            .get_script("request-routine.js")
            .unwrap()
            .unwrap()
            .name,
        "Last Known Good"
    );

    std::fs::write(
        &path,
        "agentdesk.routines.register({ name: 'Recovered Request', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();
    let recovered = RoutineScriptLoader::new_shared(&roots).unwrap();
    assert_eq!(recovered.load_dirs(&roots).unwrap(), 1);
    assert_eq!(
        recovered
            .get_script("request-routine.js")
            .unwrap()
            .unwrap()
            .name,
        "Recovered Request"
    );
}

#[test]
fn concurrent_shared_loaders_singleflight_one_failure() {
    let dir = tempfile::tempdir().unwrap();
    let roots = vec![dir.path().to_path_buf()];
    let path = dir.path().join("concurrent.js");
    std::fs::write(
        &path,
        "throw new Error('singleflight failure'); agentdesk.routines.register({});",
    )
    .unwrap();

    let loaders = (0..8)
        .map(|_| Arc::new(RoutineScriptLoader::new_shared(&roots).unwrap()))
        .collect::<Vec<_>>();
    let state = Arc::clone(&loaders[0].state);
    let barrier = Arc::new(Barrier::new(loaders.len()));
    let handles = loaders
        .into_iter()
        .map(|loader| {
            let roots = roots.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                barrier.wait();
                loader.load_dirs(&roots).unwrap()
            })
        })
        .collect::<Vec<_>>();

    for handle in handles {
        assert_eq!(join_within(handle, WAIT_CAP), 0);
    }
    assert_eq!(
        state
            .evaluation_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    let failure = state
        .failed_scripts
        .lock()
        .unwrap()
        .get(&candidate_failure_key(&path))
        .unwrap()
        .clone();
    assert_eq!(failure.consecutive_failures, 1);
    let retry_delay = failure.retry_at.saturating_duration_since(Instant::now());
    assert!(retry_delay <= ROUTINE_LOAD_RETRY_BASE);
    assert!(retry_delay > Duration::ZERO);
}

#[test]
fn missing_relative_root_keeps_shared_authority_after_creation() {
    let relative = PathBuf::from("target").join(format!("routine-root-{}", uuid::Uuid::new_v4()));
    let absolute = stable_absolute_path(&relative);
    let configured = vec![relative.clone()];
    let before = RoutineScriptLoader::new_shared(&configured).unwrap();

    std::fs::create_dir_all(&absolute).unwrap();
    std::fs::write(
        absolute.join("created.js"),
        "agentdesk.routines.register({ name: 'Created Later', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();
    let after = RoutineScriptLoader::new_shared(std::slice::from_ref(&absolute)).unwrap();

    assert!(Arc::ptr_eq(&before.state, &after.state));
    assert_eq!(after.load_dirs(std::slice::from_ref(&absolute)).unwrap(), 1);
    assert!(before.has_script("created.js").unwrap());
    std::fs::remove_dir_all(absolute).unwrap();
}

#[cfg(unix)]
#[test]
fn real_and_symlink_alias_candidate_records_one_failure() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let alias_parent = tempfile::tempdir().unwrap();
    let path = root.path().join("broken.js");
    std::fs::write(
        &path,
        "throw new Error('alias failure'); agentdesk.routines.register({});",
    )
    .unwrap();
    let alias = alias_parent.path().join("root-alias");
    symlink(root.path(), &alias).unwrap();
    let roots = vec![root.path().to_path_buf(), alias];

    let loader = RoutineScriptLoader::new().unwrap();
    assert_eq!(loader.load_dirs(&roots).unwrap(), 0);
    assert_eq!(
        loader
            .state
            .evaluation_attempts
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        loader
            .state
            .failed_scripts
            .lock()
            .unwrap_or_else(recover_poisoned_lock)
            .len(),
        1
    );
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
fn load_dirs_keeps_last_known_good_operator_override() {
    let bundled = tempfile::tempdir().unwrap();
    let operator = tempfile::tempdir().unwrap();
    std::fs::write(
        bundled.path().join("shared.js"),
        "agentdesk.routines.register({ name: 'Bundled Shared', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();
    let operator_script = operator.path().join("shared.js");
    std::fs::write(
        &operator_script,
        "agentdesk.routines.register({ name: 'Operator Shared', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    let roots = [bundled.path().to_path_buf(), operator.path().to_path_buf()];
    assert_eq!(loader.load_dirs(&roots).unwrap(), 1);
    assert_eq!(
        loader.get_script("shared.js").unwrap().unwrap().name,
        "Operator Shared"
    );

    std::fs::write(
        &operator_script,
        "agentdesk.routines.register({ name: 'Broken Operator' });",
    )
    .unwrap();

    assert_eq!(loader.load_dirs(&roots).unwrap(), 0);
    assert_eq!(
        loader.get_script("shared.js").unwrap().unwrap().name,
        "Operator Shared"
    );
}

#[test]
fn load_dirs_preserves_cached_override_when_root_scan_fails() {
    let temp = tempfile::tempdir().unwrap();
    let bundled = temp.path().join("bundled");
    let operator = temp.path().join("operator");
    std::fs::create_dir_all(&bundled).unwrap();
    std::fs::create_dir_all(&operator).unwrap();
    std::fs::write(
        bundled.join("shared.js"),
        "agentdesk.routines.register({ name: 'Bundled Shared', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();
    std::fs::write(
        operator.join("shared.js"),
        "agentdesk.routines.register({ name: 'Operator Shared', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    let roots = [bundled.clone(), operator.clone()];
    assert_eq!(loader.load_dirs(&roots).unwrap(), 1);
    assert_eq!(
        loader.get_script("shared.js").unwrap().unwrap().name,
        "Operator Shared"
    );

    std::fs::remove_dir_all(&operator).unwrap();
    std::fs::write(&operator, "not a directory").unwrap();

    assert_eq!(loader.load_dirs(&roots).unwrap(), 0);
    assert_eq!(
        loader.get_script("shared.js").unwrap().unwrap().name,
        "Operator Shared"
    );

    std::fs::remove_file(&operator).unwrap();

    assert_eq!(loader.load_dirs(&roots).unwrap(), 0);
    assert_eq!(
        loader.get_script("shared.js").unwrap().unwrap().name,
        "Operator Shared"
    );
}

#[test]
fn load_dir_prunes_removed_scripts_and_keeps_failed_seen_script() {
    let dir = tempfile::tempdir().unwrap();
    let removed = dir.path().join("removed.js");
    let retained = dir.path().join("retained.js");
    std::fs::write(
        &removed,
        "agentdesk.routines.register({ name: 'Removed', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();
    std::fs::write(
        &retained,
        "agentdesk.routines.register({ name: 'Retained', tick() { return { action: 'skip' }; } });",
    )
    .unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    assert_eq!(loader.load_dir(dir.path()).unwrap(), 2);

    std::fs::remove_file(&removed).unwrap();
    std::fs::write(
        &retained,
        "agentdesk.routines.register({ name: 'Broken' });",
    )
    .unwrap();

    assert_eq!(loader.load_dir(dir.path()).unwrap(), 0);
    assert_eq!(loader.script_refs().unwrap(), vec!["retained.js"]);
    assert_eq!(
        loader
            .state
            .failed_scripts
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        vec![candidate_failure_key(&retained)]
    );

    std::fs::remove_file(&retained).unwrap();
    assert_eq!(loader.load_dir(dir.path()).unwrap(), 0);
    assert!(
        loader
            .state
            .failed_scripts
            .lock()
            .unwrap_or_else(recover_poisoned_lock)
            .is_empty()
    );
}

#[test]
fn executes_tick_and_validates_action() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("complete.js");
    std::fs::write(
        &path,
        r#"
            agentdesk.routines.register({
              name: "Complete",
              tick(ctx) {
                return {
                  action: "complete",
                  result: { routineId: ctx.routine.id, runId: ctx.run.id },
                  lastResult: "ok"
                };
              }
            });
            "#,
    )
    .unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir.path(), &path).unwrap();
    let action = loader
        .execute_tick(
            "complete.js",
            RoutineTickContext {
                routine: RoutineTickRoutine {
                    id: "routine-1".to_string(),
                    agent_id: None,
                    script_ref: "complete.js".to_string(),
                    name: "Complete".to_string(),
                },
                run: RoutineTickRun {
                    id: "run-1".to_string(),
                    lease_expires_at: chrono::Utc::now(),
                },
                agent: None,
                trigger: None,
                checkpoint: None,
                now: chrono::Utc::now(),
                observations: None,
                automation_inventory: None,
                limits: ObservationLimits::default(),
            },
        )
        .unwrap();

    match action {
        crate::services::routines::RoutineAction::Complete {
            result_json,
            last_result,
            ..
        } => {
            assert_eq!(last_result.as_deref(), Some("ok"));
            assert_eq!(
                result_json.unwrap(),
                serde_json::json!({"routineId": "routine-1", "runId": "run-1"})
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn rejects_cyclic_action_result_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cycle.js");
    std::fs::write(
        &path,
        r#"
            agentdesk.routines.register({
              name: "Cycle",
              tick() {
                const result = { ok: true };
                result.self = result;
                return { action: "complete", result };
              }
            });
            "#,
    )
    .unwrap();

    let loader = RoutineScriptLoader::new().unwrap();
    loader.load_script(dir.path(), &path).unwrap();
    let error = loader
        .execute_tick(
            "cycle.js",
            RoutineTickContext {
                routine: RoutineTickRoutine {
                    id: "routine-1".to_string(),
                    agent_id: None,
                    script_ref: "cycle.js".to_string(),
                    name: "Cycle".to_string(),
                },
                run: RoutineTickRun {
                    id: "run-1".to_string(),
                    lease_expires_at: chrono::Utc::now(),
                },
                agent: None,
                trigger: None,
                checkpoint: None,
                now: chrono::Utc::now(),
                observations: None,
                automation_inventory: None,
                limits: ObservationLimits::default(),
            },
        )
        .unwrap_err();

    let message = error.to_string();
    assert!(
        message.contains("cycle check failed") || message.contains("cyclic object graph"),
        "{message}"
    );
}

#[test]
fn bundled_sample_routines_load_and_validate() {
    let root = fixture_routines_root();
    let loader = RoutineScriptLoader::new().unwrap();
    assert_eq!(loader.load_dir(&root).unwrap(), 8);
    assert_eq!(
        loader.script_refs().unwrap(),
        vec![
            "agent-checkpoint-review.js".to_string(),
            "migrated-launchd/queue-stability-batch.js".to_string(),
            "migrated-launchd/sample-project-digest.js".to_string(),
            "monitoring/automation-candidate-recommender.js".to_string(),
            "monitoring/working-watchdog.js".to_string(),
            "sample-delivery-probe-peer.js".to_string(),
            "sample-delivery-probe.js".to_string(),
            "script-summary.js".to_string(),
        ]
    );

    let context_for = |script_ref: &str, name: &str| RoutineTickContext {
        routine: RoutineTickRoutine {
            id: "routine-1".to_string(),
            agent_id: Some("maker".to_string()),
            script_ref: script_ref.to_string(),
            name: name.to_string(),
        },
        run: RoutineTickRun {
            id: "run-1".to_string(),
            lease_expires_at: chrono::Utc::now(),
        },
        agent: None,
        trigger: None,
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
    assert!(matches!(
        loader
            .execute_tick(
                "migrated-launchd/sample-project-digest.js",
                context_for(
                    "migrated-launchd/sample-project-digest.js",
                    "sample-project-digest"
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
fn family_profile_probe_agent_action_cannot_fall_back_to_a_channel() {
    let root = fixture_routines_root();
    let loader = RoutineScriptLoader::new().unwrap();
    loader
        .load_script(&root, &root.join("sample-delivery-probe.js"))
        .unwrap();

    let now = chrono::DateTime::parse_from_rfc3339("2026-05-30T03:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let error = loader
        .execute_tick(
            "sample-delivery-probe.js",
            RoutineTickContext {
                routine: RoutineTickRoutine {
                    id: "routine-delivery-example".to_string(),
                    agent_id: Some("sample-agent".to_string()),
                    script_ref: "sample-delivery-probe.js".to_string(),
                    name: "sample-delivery-probe".to_string(),
                },
                run: RoutineTickRun {
                    id: "run-delivery-example".to_string(),
                    lease_expires_at: now,
                },
                agent: None,
                checkpoint: Some(serde_json::json!({
                    "plan": {"date": "2026-05-30", "hour": 12, "minute": 0}
                })),
                trigger: None,
                now,
                observations: None,
                automation_inventory: None,
                limits: ObservationLimits::default(),
            },
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "unsupported RoutineAction field 'dmUserId'"
    );
}

fn automation_recommender_context(
    checkpoint: Option<serde_json::Value>,
    observations: Vec<serde_json::Value>,
    automation_inventory: Vec<serde_json::Value>,
    now: chrono::DateTime<chrono::Utc>,
) -> RoutineTickContext {
    RoutineTickContext {
        routine: RoutineTickRoutine {
            id: "routine-automation".to_string(),
            agent_id: Some("maker".to_string()),
            script_ref: "monitoring/automation-candidate-recommender.js".to_string(),
            name: "automation-candidate-recommender".to_string(),
        },
        run: RoutineTickRun {
            id: "run-automation".to_string(),
            lease_expires_at: now,
        },
        agent: None,
        checkpoint,
        trigger: None,
        now,
        observations: Some(observations),
        automation_inventory: Some(automation_inventory),
        limits: ObservationLimits::default(),
    }
}

fn automation_recommender_loader() -> RoutineScriptLoader {
    let root = fixture_routines_root();
    let loader = RoutineScriptLoader::new().unwrap();
    loader
        .load_script(
            &root,
            &root.join("monitoring/automation-candidate-recommender.js"),
        )
        .unwrap();
    loader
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

fn routine_observations(signature: &str, weight: u8, count: usize) -> Vec<serde_json::Value> {
    (0..count)
        .map(|index| {
            routine_observation(signature, weight, &format!("2026-04-30T06:59:{index:02}Z"))
        })
        .collect()
}

#[test]
fn automation_recommender_inventory_wildcard_suppresses_matching_observations() {
    let loader = automation_recommender_loader();
    let now = chrono::DateTime::parse_from_rfc3339("2026-04-30T07:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let observations = (0..6)
        .map(|_| {
            routine_observation(
                "monitoring/working-watchdog.js:complete",
                2,
                "2026-04-30T06:59:00Z",
            )
        })
        .collect::<Vec<_>>();
    let inventory = vec![serde_json::json!({
        "pattern_id": "monitoring/working-watchdog.js:*",
        "status": "implemented",
        "reason": "registered routine",
        "source_ref": "routine:monitoring-working-watchdog",
        "updated_at": "2026-04-30T06:00:00Z"
    })];

    let action = loader
        .execute_tick(
            "monitoring/automation-candidate-recommender.js",
            automation_recommender_context(None, observations, inventory, now),
        )
        .unwrap();

    match action {
        crate::services::routines::RoutineAction::Complete {
            result_json,
            checkpoint,
            last_result,
            ..
        } => {
            assert_eq!(
                last_result.as_deref(),
                Some("성공 요약: 새 자동화 추천 후보 없음 (관찰=6, 후보=0, 오늘 추천=0)")
            );
            let result = result_json.expect("complete action should include summary result");
            assert_eq!(
                result.get("summary").and_then(Value::as_str),
                Some("관찰=6, 후보=0, 오늘 추천=0")
            );
            assert!(
                result
                    .get("outcome_summary")
                    .and_then(Value::as_str)
                    .is_some_and(|summary| summary.starts_with("성공 요약:"))
            );
            assert!(
                result
                    .get("suppression_summary")
                    .and_then(Value::as_str)
                    .is_some_and(|summary| summary.contains("자동화 인벤토리 상태=implemented"))
            );
            assert_eq!(
                result.get("scoring_summary").and_then(Value::as_str),
                Some(
                    "scored=0, deduped=0, suppressed=6, ema_scored=0.000, saturation_ticks=1, fast_fail_ticks=0, reopt_count=0"
                )
            );
            let checkpoint = checkpoint.unwrap();
            assert_eq!(
                checkpoint
                    .get("candidates")
                    .and_then(Value::as_object)
                    .unwrap()
                    .len(),
                0
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn automation_recommender_requires_durable_ref_before_accepted_inventory_suppresses() {
    let loader = automation_recommender_loader();
    let now = chrono::DateTime::parse_from_rfc3339("2026-04-30T07:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let observations = routine_observations("ops/retry.js:complete", 2, 5);
    let inventory = vec![serde_json::json!({
        "pattern_id": "ops/retry.js:complete",
        "status": "accepted",
        "reason": "proposal accepted but not implemented",
        "updated_at": "2026-04-30T06:00:00Z"
    })];

    let action = loader
        .execute_tick(
            "monitoring/automation-candidate-recommender.js",
            automation_recommender_context(None, observations, inventory, now),
        )
        .unwrap();

    match action {
        crate::services::routines::RoutineAction::Agent {
            prompt, checkpoint, ..
        } => {
            assert!(prompt.contains("지속 증거가 없는 accepted"));
            let checkpoint = checkpoint.unwrap();
            assert!(
                checkpoint
                    .pointer("/candidates/ops~1retry.js:complete")
                    .is_some()
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn automation_recommender_inventory_wildcard_drops_matching_checkpoint_candidates() {
    let loader = automation_recommender_loader();
    let now = chrono::DateTime::parse_from_rfc3339("2026-04-30T07:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let checkpoint = serde_json::json!({
        "version": 1,
        "cursors": {},
        "candidates": {
            "monitoring/working-watchdog.js:complete": {
                "category": "routine-candidate",
                "state": "recommended",
                "score": 100,
                "evidence_count": 89,
                "cooldown_until": null
            }
        },
        "suppressions": {},
        "recommendations": [{
            "pattern_id": "monitoring/working-watchdog.js:complete",
            "recommended_at": "2026-04-30T06:59:00Z",
            "hash": "existing",
            "score": 100,
            "evidence_count": 89
        }],
        "last_tick_at": "2026-04-30T06:59:00Z",
        "stats": {
            "ticks": 7,
            "observations_seen": 100,
            "agent_escalations": 1,
            "recommendations_today": 1,
            "recommendation_day": "2026-04-30"
        }
    });
    let inventory = vec![serde_json::json!({
        "pattern_id": "monitoring/working-watchdog.js:*",
        "status": "implemented",
        "reason": "registered routine",
        "source_ref": "routine:monitoring-working-watchdog",
        "updated_at": "2026-04-30T06:00:00Z"
    })];

    let action = loader
        .execute_tick(
            "monitoring/automation-candidate-recommender.js",
            automation_recommender_context(Some(checkpoint), vec![], inventory, now),
        )
        .unwrap();

    match action {
        crate::services::routines::RoutineAction::Complete { checkpoint, .. } => {
            let checkpoint = checkpoint.unwrap();
            assert_eq!(
                checkpoint
                    .get("candidates")
                    .and_then(Value::as_object)
                    .unwrap()
                    .len(),
                0
            );
            assert_eq!(
                checkpoint
                    .get("recommendations")
                    .and_then(Value::as_array)
                    .unwrap()
                    .len(),
                0
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn automation_recommender_truncates_prompt_by_utf8_bytes_without_node_buffer() {
    let loader = automation_recommender_loader();
    let now = chrono::DateTime::parse_from_rfc3339("2026-04-30T07:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let long_summary = "가나다라마바사아자차카타파하".repeat(320);
    let observations = (0..5)
        .map(|idx| {
            serde_json::json!({
                "timestamp": "2026-04-30T06:59:00Z",
                "source": "routine_result",
                "category": "routine-candidate",
                "signature": "ops/long.js:complete",
                "summary": format!("{idx}: {long_summary}"),
                "occurrences": 1,
                "evidence_ref": format!("long:{idx}"),
            })
        })
        .collect::<Vec<_>>();

    let action = loader
        .execute_tick(
            "monitoring/automation-candidate-recommender.js",
            automation_recommender_context(None, observations, vec![], now),
        )
        .unwrap();

    match action {
        crate::services::routines::RoutineAction::Agent { prompt, .. } => {
            assert!(prompt.len() <= 12_288);
            assert!(prompt.contains("## 이전 작업/체크포인트 수렴 대응"));
            assert!(prompt.contains("## 이미 자동화됨 판단 기준"));
            assert!(prompt.contains("## 자료 범위 및 검색 정책"));
            assert!(prompt.contains("## 지시사항"));
            assert!(!prompt.contains('\u{FFFD}'));
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn automation_recommender_expires_stale_candidates_before_escalation() {
    let loader = automation_recommender_loader();
    let now = chrono::DateTime::parse_from_rfc3339("2026-04-30T07:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let checkpoint = serde_json::json!({
        "version": 1,
        "cursors": {},
        "candidates": {
            "stale.js:complete": {
                "category": "routine-candidate",
                "state": "observing",
                "score": 100,
                "evidence_count": 20,
                "first_seen_at": "2026-03-01T00:00:00Z",
                "last_seen_at": "2026-03-01T00:00:00Z",
                "examples": [],
                "last_recommended_at": null,
                "last_recommendation_hash": null,
                "cooldown_until": null,
                "automation_ref": null
            }
        },
        "suppressions": {},
        "recommendations": [],
        "last_tick_at": null,
        "stats": {
            "ticks": 0,
            "observations_seen": 0,
            "agent_escalations": 0,
            "recommendations_today": 0,
            "recommendation_day": null
        }
    });

    let action = loader
        .execute_tick(
            "monitoring/automation-candidate-recommender.js",
            automation_recommender_context(Some(checkpoint), vec![], vec![], now),
        )
        .unwrap();

    match action {
        crate::services::routines::RoutineAction::Complete { checkpoint, .. } => {
            assert_eq!(
                checkpoint
                    .unwrap()
                    .pointer("/candidates/stale.js:complete/state")
                    .and_then(Value::as_str),
                Some("expired")
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }
}

#[test]
fn loader_recovers_after_lock_poisoning() {
    let loader = Arc::new(RoutineScriptLoader::new().unwrap());

    let loader_clone = Arc::clone(&loader);
    let handle = thread::spawn(move || {
        std::panic::catch_unwind(|| {
            let _lock = loader_clone.state.scripts.lock().unwrap();
            panic!("intentional panic to poison the lock");
        })
    });
    let result = join_within(handle, WAIT_CAP);
    assert!(result.is_err(), "thread should have panicked");

    let refs = loader.script_refs();
    assert!(refs.is_ok(), "should recover from poison and not panic");
}
