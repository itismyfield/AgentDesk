use super::*;
use adk_test_support::test_support::wait::{WAIT_CAP, join_within};
use std::sync::Barrier;
use std::thread;

impl RoutineScriptLoader {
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

fn fixture_routines_root() -> PathBuf {
    std::path::Path::new(crate::runtime_layout::REPO_ROOT)
        .join("tests")
        .join("fixtures")
        .join("routines")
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
