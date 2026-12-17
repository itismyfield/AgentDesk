//! A held native boot restore is retried instead of dropping the Claude runtime, and a
//! SIGTERM during the gate stops it before any runtime starts.
use super::{NativeBoot, await_native_boot};
use crate::services::discord::SharedData;
use crate::services::discord::health::boot_hold;
use crate::services::provider::ProviderKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::watch;

const BUSY: &str = "native control history busy";
const TICK: Duration = Duration::from_millis(1);

/// A runtime whose process-wide shutdown barrier starts with `slots` slots.
fn barrier(slots: usize) -> Arc<SharedData> {
    crate::services::discord::make_shared_data_for_tests_with_barrier(
        None,
        Arc::new(AtomicUsize::new(slots)),
    )
}

fn remaining(shared: &SharedData) -> usize {
    shared.restart.shutdown_remaining.load(Ordering::Acquire)
}

fn stopped(shared: &SharedData) -> bool {
    shared.restart.shutting_down.load(Ordering::Acquire)
        && shared.restart.shutdown_counted.load(Ordering::Acquire)
}

fn claude_reasons() -> Vec<String> {
    boot_hold::health_reasons()
        .into_iter()
        .filter(|reason| reason.starts_with("provider:claude:"))
        .collect()
}

#[test]
fn shared_boot_hold_is_visible_and_released_across_threads() {
    use crate::test_support::wait::{WAIT_CAP, join_within};

    let shared = Arc::new(boot_hold::BootHolds::default());
    let writer = Arc::clone(&shared);
    let write = std::thread::spawn(move || writer.hold("claude", "native_boot_restore_held", BUSY));
    join_within(write, WAIT_CAP);
    assert!(boot_hold::health_reasons().is_empty());
    let read = std::thread::spawn(move || {
        assert_eq!(
            shared.health_reasons(),
            ["provider:claude:native_boot_restore_held:native_control_history_busy"]
        );
        shared.release("claude");
        assert!(shared.health_reasons().is_empty());
    });
    join_within(read, WAIT_CAP);
}

/// Fails `busy` times with the observed restore error, then succeeds.
async fn run_busy_then_ready(
    busy: usize,
    shared: &Arc<SharedData>,
    sigterm: watch::Receiver<bool>,
) -> (bool, Vec<Vec<String>>) {
    let mut calls = 0;
    let mut seen = Vec::new();
    let ready = await_native_boot(&ProviderKind::Claude, shared, sigterm, TICK, || {
        calls += 1;
        seen.push(claude_reasons());
        let outcome = if calls <= busy {
            NativeBoot::RestoreHeld(BUSY.into())
        } else {
            NativeBoot::Ready
        };
        async move { outcome }
    })
    .await;
    (ready, seen)
}

#[tokio::test]
async fn held_restore_is_retried_until_ready_and_health_shows_the_wait() {
    let claude = barrier(3);
    let (_latch, sigterm) = watch::channel(false);
    let (ready, seen) = run_busy_then_ready(3, &claude, sigterm).await;
    assert!(ready, "a history-busy restore must not end the runtime");
    assert!(
        seen.iter().any(|reasons| reasons.iter().any(|reason| {
            reason == "provider:claude:native_boot_restore_held:native_control_history_busy"
        })),
        "health names the held runtime and its cause while it waits"
    );
    assert!(claude_reasons().is_empty(), "ready clears the hold");
    assert_eq!(remaining(&claude), 3);
}

#[tokio::test]
async fn refused_preparation_stops_is_visible_and_gives_up_its_slot() {
    let claude = barrier(3);
    let (_mark, sigterm) = watch::channel(false);
    let mut refusal = Some(NativeBoot::Refused("reaper preparation incomplete".into()));
    let ready = await_native_boot(&ProviderKind::Claude, &claude, sigterm, TICK, || {
        let outcome = refusal.take().unwrap_or(NativeBoot::Ready);
        async move { outcome }
    })
    .await;
    assert!(!ready);
    assert_eq!(
        claude_reasons(),
        vec!["provider:claude:native_boot_refused:reaper_preparation_incomplete".to_string()]
    );
    let registry = crate::services::discord::health::HealthRegistry::new();
    let health = crate::services::discord::health::build_health_snapshot(&registry).await;
    let json = serde_json::to_value(health).unwrap();
    assert!(
        json["degraded_reasons"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(
                "provider:claude:native_boot_refused:reaper_preparation_incomplete"
            )),
        "{json}"
    );
    // Like a failed lease, the refused runtime leaves run_bot and its slot with it.
    assert!(claude.restart.shutdown_counted.load(Ordering::Acquire));
    assert!(!claude.restart.shutting_down.load(Ordering::Acquire));
    assert_eq!(remaining(&claude), 2);
    boot_hold::release("claude");
}

#[tokio::test(start_paused = true)]
async fn persistent_restore_hold_exhausts_budget_and_releases_only_its_boot_slot() {
    let claude = barrier(3);
    let (latch, sigterm) = watch::channel(false);
    let log = tempfile::NamedTempFile::new().unwrap();
    crate::logging::test_capture::pin_callsite_interest();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .without_time()
        .with_ansi(false)
        .with_writer(log.reopen().unwrap())
        .finish();
    let capture = tracing::subscriber::set_default(subscriber);
    let began = tokio::time::Instant::now();
    let ready = await_native_boot(
        &ProviderKind::Claude,
        &claude,
        sigterm,
        Duration::from_secs(5),
        || async { NativeBoot::RestoreHeld(BUSY.into()) },
    )
    .await;
    drop(latch);
    assert!(!ready);
    assert_eq!(began.elapsed(), Duration::from_secs(300));
    assert_eq!(remaining(&claude), 2);
    assert!(!claude.restart.shutting_down.load(Ordering::Acquire));
    assert_eq!(
        claude_reasons(),
        ["provider:claude:native_boot_restore_capped:native_control_history_busy"]
    );
    boot_hold::release("claude");
    drop(capture);
    let evidence = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(evidence.matches("RetryCapReached").count(), 1, "{evidence}");
}

/// The retry sleep is an hour: only the signal can end it.
#[tokio::test]
async fn sigterm_during_the_retry_wait_stops_and_gives_up_the_slot_once() {
    let claude = barrier(3);
    let (latch, sigterm) = watch::channel(false);
    let mut latch = Some(latch);
    let gate = await_native_boot(
        &ProviderKind::Claude,
        &claude,
        sigterm.clone(),
        Duration::from_secs(3600),
        || {
            if let Some(latch) = latch.take() {
                tokio::spawn(async move {
                    latch.send_replace(true);
                    std::future::pending::<()>().await
                });
            }
            async { NativeBoot::RestoreHeld(BUSY.into()) }
        },
    );
    let ready = tokio::time::timeout(Duration::from_secs(5), gate)
        .await
        .expect("SIGTERM ends the retry wait");
    assert!(!ready);
    assert!(stopped(&claude));
    assert!(claude.restart.restart_pending.load(Ordering::Acquire));
    assert_eq!(remaining(&claude), 2);
    // A second stop path for the same runtime finds the slot already given up.
    let (ready, _) = run_busy_then_ready(0, &claude, sigterm).await;
    assert!(!ready, "a ready attempt after the request starts nothing");
    assert_eq!(remaining(&claude), 2, "decremented once");
    boot_hold::release("claude");
}

#[tokio::test]
async fn a_ready_attempt_after_sigterm_starts_nothing() {
    let claude = barrier(3);
    let (latch, sigterm) = watch::channel(false);
    let ready = await_native_boot(&ProviderKind::Claude, &claude, sigterm, TICK, || {
        latch.send_replace(true);
        async { NativeBoot::Ready }
    })
    .await;
    assert!(!ready, "the request arrived while restore ran");
    assert!(stopped(&claude));
    assert_eq!(remaining(&claude), 2);
}

const CHILD_DIR: &str = "ADK_TEST_NATIVE_BOOT_SIGTERM_DIR";
const TESTS: &str = "services::discord::runtime_bootstrap::queued_recovery::native_input::tests::";

fn configure_preferred_node(root: &std::path::Path) -> (Vec<Box<dyn std::any::Any>>, String) {
    let mut guards: Vec<Box<dyn std::any::Any>> = Vec::new();
    guards.push(Box::new(crate::config_live_reload::test_live_guard(
        crate::config::test_env_lock::acquire_shared_test_env_lock(),
    )));
    for (key, path) in [
        ("AGENTDESK_ROOT_DIR", root.to_path_buf()),
        ("AGENTDESK_CONFIG", root.join("config.yaml")),
    ] {
        guards.push(Box::new(
            crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(key, &path),
        ));
    }
    let mut config = crate::config::Config::default();
    config.data.dir = root.join("data");
    config.cluster.enabled = true;
    let instance =
        crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    config.cluster.instance_id = Some(instance.clone());
    config.cluster.gateway_preferred_instance_id = Some(instance.clone());
    crate::config_live_reload::install(config);
    (guards, instance)
}

async fn register_preferred_node(pool: &sqlx::PgPool, instance: &str) {
    sqlx::query("INSERT INTO worker_nodes(instance_id,status,last_heartbeat_at,updated_at) VALUES ($1,'online',NOW(),NOW())")
        .bind(instance)
        .execute(pool)
        .await
        .unwrap();
}

/// Preferred-poll waits for as long as the competing connection keeps its lease.
async fn preferred_fixture(
    root: &std::path::Path,
) -> (
    Vec<Box<dyn std::any::Any>>,
    crate::db::test_postgres_db::TestPostgresDb,
    sqlx::PgPool,
    String,
    crate::db::postgres::AdvisoryLockLease,
) {
    let (guards, instance) = configure_preferred_node(root);
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    register_preferred_node(&pool, &instance).await;
    // The non-preferred node holds the lease, as on 11-23.
    let held = crate::services::discord::runtime_bootstrap::gateway_lease::try_acquire_discord_gateway_lease(
        &pool,
        TOKEN,
        &ProviderKind::Claude,
    )
    .await
    .unwrap()
    .unwrap();
    (guards, fixture, pool, instance, held)
}

const TOKEN: &str = "discord_7465737467617465";

#[derive(Clone, Copy, PartialEq)]
enum Child {
    /// Codex serves with its real SIGTERM handler; Claude is held in its gate.
    Pair,
    /// As `Pair`, but Codex already gave up its slot, so Claude holds the last one.
    PairClaudeLast,
    /// Claude alone, held in its gate.
    AloneWait,
    /// Claude alone, ready, then out of run_bot through the failed-lease slot release.
    AloneLeaseFailed,
    /// Claude alone, ready, then in preferred-poll behind a held lease.
    AlonePreferred,
}

/// Child process body; it prints its markers and ends only by exit or by signal.
fn sigterm_child(dir: std::path::PathBuf, mode: Child) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async move {
        let pair = matches!(mode, Child::Pair | Child::PairClaudeLast);
        let slots = Arc::new(AtomicUsize::new(if mode == Child::Pair { 2 } else { 1 }));
        let mut preferred = None;
        if mode == Child::AlonePreferred {
            preferred = Some(preferred_fixture(&dir).await);
        }
        let pool = preferred.as_ref().map(|(_, _, pool, _, _)| pool.clone());
        let claude =
            crate::services::discord::make_shared_data_for_tests_with_barrier(pool, slots.clone());
        let _handler = pair.then(|| {
            let codex =
                crate::services::discord::make_shared_data_for_tests_with_barrier(None, slots.clone());
            if mode == Child::PairClaudeLast {
                codex.restart.shutdown_counted.store(true, Ordering::SeqCst);
            }
            super::super::super::shutdown::run_bot_spawn_sigterm_handler(&codex, ProviderKind::Codex)
        });
        let ready = if matches!(mode, Child::AloneLeaseFailed | Child::AlonePreferred) {
            // The production gate over an empty runtime root: nothing to restore, so Ready.
            let ready = super::prepare_native_boot(&claude, &ProviderKind::Claude).await;
            println!("GATE ready={ready}");
            ready
        } else {
            let release = dir.join("release");
            let mut announced = false;
            await_native_boot(
                &ProviderKind::Claude,
                &claude,
                super::super::super::boot_sigterm::watch(),
                Duration::from_millis(20),
                || {
                    let held = !release.exists();
                    if held && !announced {
                        announced = true;
                        println!("HELD");
                    }
                    async move {
                        if held {
                            NativeBoot::RestoreHeld(BUSY.into())
                        } else {
                            NativeBoot::Ready
                        }
                    }
                },
            )
            .await
        };
        match mode {
            Child::AloneLeaseFailed => {
                super::super::super::gateway_lease::GatewayLeaseOutcome::Failed
                    .release_boot_slot(&claude);
                println!("LEASE_FAILED remaining={}", slots.load(Ordering::SeqCst));
            }
            Child::AlonePreferred => {
                println!("PREFERRED_WAIT");
                let mut breaker = super::super::super::gateway_handback_breaker::GatewayHandbackBreaker::with_sources(
                    "claude", TOKEN, None, || 0, Default::default,
                );
                let pool = claude.pg_pool.clone().unwrap();
                let _ = super::super::super::gateway_lease::acquire_as_preferred_gateway(
                    &pool,
                    TOKEN,
                    &ProviderKind::Claude,
                    &claude,
                    &mut breaker,
                )
                .await;
                println!("RUNTIME_START");
            }
            _ if ready => println!("RUNTIME_START"),
            _ => {}
        }
        // Only an exit(0) or the signal's default action ends this process.
        std::future::pending::<()>().await
    });
}

/// Runs `test` as the child, waits for `marker`, then sends one real SIGTERM.
fn run_sigterm_child(test: &str, marker: &str) -> (Option<std::process::ExitStatus>, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    run_sigterm_child_in(test, marker, dir.path())
}

fn run_sigterm_child_in(
    test: &str,
    marker: &str,
    dir: &std::path::Path,
) -> (Option<std::process::ExitStatus>, Vec<String>) {
    use std::io::BufRead;
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .env(CHILD_DIR, dir)
        .env("AGENTDESK_ROOT_DIR", dir.join("root"))
        .args([
            &format!("{TESTS}{test}"),
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let (lines, received) = std::sync::mpsc::channel();
    let stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            let _ = lines.send(line);
        }
    });
    let mut seen: Vec<String> = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    while !seen.iter().any(|line| line.contains(marker)) {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match received.recv_timeout(left) {
            Ok(line) => seen.push(line),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("child never reached {marker}: {seen:?}");
            }
        }
    }
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    std::fs::write(dir.join("release"), "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        if let Ok(line) = received.recv_timeout(Duration::from_millis(100)) {
            seen.push(line);
        }
    };
    crate::test_support::wait::join_within(reader, crate::test_support::wait::WAIT_CAP);
    seen.extend(received.try_iter());
    (status, seen)
}

/// The child started nothing after SIGTERM and ended: by exit(0) or, with `default`, also by
/// the signal's default action.
fn assert_ended(test: &str, marker: &str, default: bool) -> Vec<String> {
    use std::os::unix::process::ExitStatusExt;
    let (status, seen) = run_sigterm_child(test, marker);
    assert!(
        !seen.iter().any(|line| line.contains("RUNTIME_START")),
        "Claude started after SIGTERM: {seen:?}"
    );
    let status = status.unwrap_or_else(|| panic!("SIGTERM did not end the process: {seen:?}"));
    let by_default = default && status.signal() == Some(libc::SIGTERM);
    assert!(
        status.code() == Some(0) || by_default,
        "{status:?} {seen:?}"
    );
    seen
}

fn child_mode() -> Option<std::path::PathBuf> {
    std::env::var(CHILD_DIR).ok().map(Into::into)
}

#[tokio::test]
async fn real_sigterm_ends_process_after_lease_failure_in_either_release_order() {
    use super::super::super::gateway_lease::GatewayLeaseOutcome;
    use super::super::super::shutdown::run_bot_spawn_sigterm_handler;
    use crate::test_support::wait::{WAIT_CAP, await_within};

    const TEST: &str = "real_sigterm_ends_process_after_lease_failure_in_either_release_order";
    if let Some(dir) = child_mode() {
        let claude = barrier(2);
        let codex = crate::services::discord::make_shared_data_for_tests_with_barrier(
            None,
            claude.restart.shutdown_remaining.clone(),
        );
        let handler = run_bot_spawn_sigterm_handler(&codex, ProviderKind::Codex);
        if dir.join("peer-first").exists() {
            println!("PEER_ARMED");
            await_within(handler, WAIT_CAP).await.unwrap();
            assert_eq!(remaining(&claude), 1);
            println!("PEER_RELEASED");
            GatewayLeaseOutcome::Failed.release_boot_slot(&claude);
            std::future::pending::<()>().await;
        } else {
            GatewayLeaseOutcome::Failed.release_boot_slot(&claude);
            assert_eq!(remaining(&claude), 1);
            println!("CLAUDE_RELEASED");
            await_within(handler, WAIT_CAP).await.unwrap();
            panic!("peer handler returned without exiting");
        }
        return;
    }

    for (peer_first, ready, first_release) in [
        (true, "PEER_ARMED", "PEER_RELEASED"),
        (false, "CLAUDE_RELEASED", "CLAUDE_RELEASED"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        if peer_first {
            std::fs::write(dir.path().join("peer-first"), "").unwrap();
        }
        let (status, seen) = run_sigterm_child_in(TEST, ready, dir.path());
        assert!(
            seen.iter().any(|line| line.contains(first_release)),
            "{seen:?}"
        );
        let status = status.unwrap_or_else(|| panic!("SIGTERM timed out: {seen:?}"));
        assert_eq!(status.code(), Some(0), "{status:?} {seen:?}");
    }
}

/// (나) Codex already serves: Claude in its retry wait starts nothing, both slots go, exit 0.
#[test]
fn real_sigterm_while_restore_is_held_stops_claude_and_ends_the_barrier() {
    if let Some(dir) = child_mode() {
        return sigterm_child(dir, Child::Pair);
    }
    assert_ended(
        "real_sigterm_while_restore_is_held_stops_claude_and_ends_the_barrier",
        "HELD",
        false,
    );
}

/// (나) Claude holds the last slot, so its gate ends the process itself.
#[test]
fn real_sigterm_with_claude_holding_the_last_slot_exits() {
    if let Some(dir) = child_mode() {
        return sigterm_child(dir, Child::PairClaudeLast);
    }
    assert_ended(
        "real_sigterm_with_claude_holding_the_last_slot_exits",
        "HELD",
        false,
    );
}

/// (가) A lone Claude registers no SIGTERM handler before its own, so the default action ends it.
#[test]
fn real_sigterm_in_the_retry_wait_of_a_lone_claude_ends_the_process() {
    if let Some(dir) = child_mode() {
        return sigterm_child(dir, Child::AloneWait);
    }
    assert_ended(
        "real_sigterm_in_the_retry_wait_of_a_lone_claude_ends_the_process",
        "HELD",
        true,
    );
}

/// (가) After the failed-lease return the slot is gone once, and SIGTERM still ends the process.
#[test]
fn real_sigterm_after_a_lone_claude_lease_failure_ends_the_process() {
    if let Some(dir) = child_mode() {
        return sigterm_child(dir, Child::AloneLeaseFailed);
    }
    let seen = assert_ended(
        "real_sigterm_after_a_lone_claude_lease_failure_ends_the_process",
        "LEASE_FAILED",
        true,
    );
    assert!(
        seen.iter()
            .any(|line| line.contains("LEASE_FAILED remaining=0")),
        "{seen:?}"
    );
    assert!(
        seen.iter().any(|line| line.contains("GATE ready=true")),
        "{seen:?}"
    );
}

/// (가) A lone Claude in preferred-poll behind a held lease ends on SIGTERM.
#[test]
fn real_sigterm_in_preferred_wait_of_a_lone_claude_ends_the_process_pg() {
    if let Some(dir) = child_mode() {
        return sigterm_child(dir, Child::AlonePreferred);
    }
    let seen = assert_ended(
        "real_sigterm_in_preferred_wait_of_a_lone_claude_ends_the_process_pg",
        "PREFERRED_WAIT",
        true,
    );
    assert!(
        seen.iter().any(|line| line.contains("GATE ready=true")),
        "{seen:?}"
    );
}

#[tokio::test]
async fn real_sigterm_stops_preferred_wait_while_peer_holds_gateway_lease_pg() {
    use super::super::super::gateway_lease::discord_gateway_lock_id;
    use crate::db::postgres::AdvisoryLockLease;

    if let Some(dir) = child_mode() {
        preferred_wait_sigterm_child(&dir).await;
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let key = discord_gateway_lock_id(TOKEN);
    let held = AdvisoryLockLease::try_acquire(&pool, key, "remote gateway holder")
        .await
        .unwrap()
        .unwrap();
    std::fs::write(
        dir.path().join("test-database"),
        pool.connect_options().get_database().unwrap(),
    )
    .unwrap();
    let (status, seen) = run_sigterm_child_in(
        "real_sigterm_stops_preferred_wait_while_peer_holds_gateway_lease_pg",
        "PREFERRED_LEASE_HELD",
        dir.path(),
    );
    let still_held = AdvisoryLockLease::try_acquire(&pool, key, "verify remote holder")
        .await
        .unwrap()
        .is_none();
    held.unlock().await.unwrap();
    pool.close().await;
    fixture.drop().await;
    let status =
        status.unwrap_or_else(|| panic!("SIGTERM did not end the child within 30s: {seen:?}"));
    assert_eq!(status.code(), Some(0), "{status:?} {seen:?}");
    assert!(seen.iter().any(|line| line == "CLAUDE_STOPPED"), "{seen:?}");
    assert!(still_held, "the holder kept its lease across SIGTERM");
}

async fn preferred_wait_sigterm_child(dir: &std::path::Path) {
    use super::super::super::shutdown::run_bot_spawn_sigterm_handler;
    use super::super::super::{gateway_handback_breaker::GatewayHandbackBreaker, gateway_lease};
    use crate::services::cluster::intake_worker_capabilities::{
        capabilities_with_runtime_state, node_awaits_gateway,
    };
    use crate::services::cluster::readiness::ScopedExecutionProbe;
    use crate::services::discord::shared_state::gateway_lease_diagnostics::LeaseResult;
    use crate::test_support::wait::{WAIT_CAP, await_within, poll_within};

    let (_guards, instance) = configure_preferred_node(dir);
    let _readiness = ScopedExecutionProbe::install(&[("claude", true)]);
    let database = std::fs::read_to_string(dir.join("test-database")).unwrap();
    let base = crate::db::postgres::postgres_test_database_url_base().unwrap();
    let pool = crate::db::postgres::connect_test_pool_with_max_connections(
        &format!("{base}/{database}"),
        "preferred SIGTERM child",
        4,
    )
    .await
    .unwrap();
    register_preferred_node(&pool, &instance).await;
    // Keep one more slot until the test has observed Claude's cleanup. Its late
    // handler can finish the barrier using the same SIGTERM mark.
    let slots = Arc::new(AtomicUsize::new(3));
    let make_shared = |pool| {
        crate::services::discord::make_shared_data_for_tests_with_barrier(pool, slots.clone())
    };
    let claude = make_shared(Some(pool));
    let codex = make_shared(None);
    let handler = run_bot_spawn_sigterm_handler(&codex, ProviderKind::Codex);
    let claude_waiter_advertised = || {
        let capabilities = capabilities_with_runtime_state(&serde_json::Value::Null);
        node_awaits_gateway(
            &serde_json::json!({ "capabilities": capabilities }),
            "claude",
        )
    };
    let announce_held = async {
        poll_within(
            async || {
                let lease = claude.restart.gateway_lease_diagnostics.projection();
                if lease.last_result == Some(LeaseResult::Held) && claude_waiter_advertised() {
                    Ok(())
                } else {
                    Err("Claude has not advertised a waiter behind the holder".into())
                }
            },
            WAIT_CAP,
            "preferred lease wait",
        )
        .await
        .unwrap();
        println!("PREFERRED_LEASE_HELD");
    };
    let reconcile_remaining = Arc::new(AtomicUsize::new(0));
    let doctor_started = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let registry = Arc::new(crate::services::discord::health::HealthRegistry::new());
    let mut breaker =
        GatewayHandbackBreaker::with_sources("claude", TOKEN, None, || 0, Default::default);
    let (outcome, ()) = tokio::join!(
        gateway_lease::run_bot_acquire_gateway_lease(
            &claude,
            TOKEN,
            &ProviderKind::Claude,
            &reconcile_remaining,
            &doctor_started,
            &registry,
            0,
            &mut breaker,
        ),
        announce_held,
    );
    assert!(!outcome.starts_provider_runtime());
    assert!(!claude_waiter_advertised());
    await_within(handler, WAIT_CAP).await.unwrap();
    assert_eq!(remaining(&claude), 2);
    outcome.release_boot_slot(&claude);
    assert!(stopped(&claude));
    assert_eq!(remaining(&claude), 1);
    println!("CLAUDE_STOPPED");
    let late = make_shared(None);
    let handler = run_bot_spawn_sigterm_handler(&late, ProviderKind::Antigravity);
    await_within(handler, WAIT_CAP).await.unwrap();
    panic!("the final provider returned without exiting the process");
}

/// The production path after a ready gate: the preferred node reaches preferred-poll
/// and advertises its Claude gateway waiter, which is what makes a holder yield.
#[tokio::test]
async fn held_restore_then_ready_reaches_preferred_waiter_pg() {
    use crate::services::discord::runtime_bootstrap::gateway_handback_breaker::GatewayHandbackBreaker;
    use crate::services::discord::runtime_bootstrap::gateway_lease::acquire_as_preferred_gateway;
    let root = tempfile::tempdir().unwrap();
    let (_guards, fixture, pool, instance, held) = preferred_fixture(root.path()).await;
    let token = TOKEN;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));

    let claude = barrier(3);
    let (_latch, sigterm) = tokio::sync::watch::channel(false);
    let (ready, _) = run_busy_then_ready(2, &claude, sigterm).await;
    let waiting = if ready {
        let mut breaker =
            GatewayHandbackBreaker::with_sources("claude", token, None, || 0, Default::default);
        let polled = tokio::time::timeout(
            Duration::from_secs(1),
            acquire_as_preferred_gateway(
                &pool,
                token,
                &ProviderKind::Claude,
                &shared,
                &mut breaker,
            ),
        )
        .await;
        assert!(
            polled.is_err(),
            "the held lease keeps preferred-poll waiting"
        );
        let capabilities: serde_json::Value =
            sqlx::query_scalar("SELECT capabilities FROM worker_nodes WHERE instance_id=$1")
                .bind(&instance)
                .fetch_one(&pool)
                .await
                .unwrap();
        crate::services::cluster::node_registry::node_awaits_gateway(
            &serde_json::json!({ "capabilities": capabilities }),
            "claude",
        )
    } else {
        false
    };
    held.unlock().await.unwrap();
    pool.close().await;
    fixture.drop().await;
    assert!(
        ready && waiting,
        "after two history-busy restores the preferred node must advertise its Claude waiter"
    );
}

#[test]
fn candidate_boot_keeps_custody_without_accepting_unconfirmed_activation() {
    use super::settlement_boot;
    use crate::services::tui_o::writer::host::WriterStopped;
    use crate::services::turn_orchestrator::native_settlement::{
        AttemptId, AttemptPhase, Attribution, Budget, ChannelStore, Command, Control,
        EffectCapture, EffectEvent, EffectReason, EffectStep, Frame, FrameHash, SettlementEvent,
        StoreError, Ticket,
        boot::{BootActivation as Activation, BootChannel as Channel, BootStamp, inspect_channel},
    };

    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path();
    std::fs::create_dir(runtime.join("runtime")).unwrap();
    let root = crate::services::dcserver_singleton::acquire_for_tests(runtime).unwrap();
    let namespace = "claude/boot-test";
    let channel = 71;
    let other = 72;
    let attempt = AttemptId {
        namespace: namespace.into(),
        key: "protected-input".into(),
    };
    let attribution: crate::services::turn_orchestrator::native_settlement::Attribution =
        serde_json::from_value(serde_json::json!({
        "key": {
            "identity": {"primary": 123, "queued_generation": 7, "sources": [
                {"message_id": 123, "queued_generation": 7}
            ]},
            "attempt": {
                "nonce": "protected-input",
                "provider": "claude",
                "target": {"host": "herdr", "owner": "pane", "root": "/fixture", "execution_nonce": "execution"},
                "source": {"kind": "pre_source"}
            }
        },
        "owning_episode": {"user_message_id": 123, "turn_nonce": "turn", "generation": 9}
    })).unwrap();
    let stopped = |channel| WriterStopped {
        channel,
        generation: 42,
    };
    let inspect = |channel, activation, closed| {
        settlement_boot::inspect(
            (&root, runtime),
            (namespace, channel),
            (&stopped(channel), 42),
            closed,
            activation,
        )
    };
    assert!(matches!(
        inspect(channel, Activation::NotCommitted, true),
        Ok(Channel::ImportPending)
    ));
    let persist = |channel, budget, attribution: &Attribution| {
        let mut store = ChannelStore::open(&root, runtime, namespace, channel, budget).unwrap();
        assert!(matches!(
            inspect(channel, Activation::NotCommitted, true),
            Err(StoreError::PredecessorLive)
        ));
        let epoch = store.settlement().epoch();
        let revision = store
            .apply(
                epoch,
                SettlementEvent::Plan {
                    attempt: attempt.clone(),
                    ticket: Ticket {
                        input: 123,
                        generation: 7,
                    },
                    frame: Frame {
                        hash: FrameHash::Sha256([9; 32]),
                        offset: 0,
                    },
                    attribution: Some(Box::new(attribution.clone())),
                },
            )
            .unwrap();
        assert_eq!(store.wait_commit().unwrap(), revision);
        let revision = store
            .apply(
                epoch,
                SettlementEvent::Attempt {
                    attempt: attempt.clone(),
                    command: Command::MarkKeyed,
                },
            )
            .unwrap();
        assert_eq!(store.wait_commit().unwrap(), revision);
        store
    };
    let store = persist(channel, Budget::default(), &attribution);
    let revision = store.settlement().revision();
    drop(store);
    drop(persist(other, Budget::default(), &attribution));
    let path = runtime.join("runtime/native-settlement/claude~boot-test/71.json");
    let bytes = std::fs::read(&path).unwrap();
    let Channel::Prepared(prepared) = inspect(channel, Activation::NotCommitted, true).unwrap()
    else {
        panic!("durable reporting must not be mistaken for activation");
    };
    assert!(matches!(
        inspect(channel, Activation::Committed(prepared.stamp()), false),
        Ok(Channel::ImportBlocked)
    ));
    assert!(matches!(
        inspect(channel, Activation::Unconfirmed, true),
        Ok(Channel::ImportBlocked)
    ));
    let activated: BootStamp =
        serde_json::from_slice(&serde_json::to_vec(prepared.stamp()).unwrap()).unwrap();
    assert!(matches!(
        inspect(other, Activation::Committed(&activated), true),
        Ok(Channel::ImportBlocked)
    ));
    let Channel::Recover(boot) = inspect(channel, Activation::Committed(&activated), true).unwrap()
    else {
        panic!("the exact committed activation must recover only its stored authority");
    };
    assert_eq!(boot.state().revision(), revision);
    assert!(boot.exact_host_owner("claude", "boot-test", "71", runtime));
    assert!(!boot.exact_host_owner("claude", "boot-test", "72", runtime));
    assert!(boot.exact_host_target(&attempt, "herdr", "pane", "/fixture"));
    assert!(!boot.exact_host_target(&attempt, "herdr", "pane", "/other"));
    let stored = boot.state().attempt(&attempt).unwrap();
    assert_eq!(stored.ticket.input, 123);
    let episode = stored
        .attribution
        .as_ref()
        .unwrap()
        .owning_episode
        .as_ref()
        .unwrap();
    assert!(boot.exact_execution(&attempt, episode, "execution"));
    assert!(!boot.exact_execution(&attempt, episode, "later-execution"));
    assert!(matches!(
        stored.phase,
        AttemptPhase::Keyed { source: None, .. }
    ));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    std::fs::write(&path, b"{}").unwrap();
    assert!(matches!(
        inspect(channel, Activation::Committed(prepared.stamp()), true),
        Err(StoreError::Corrupt(_))
    ));
    assert!(matches!(
        inspect(other, Activation::NotCommitted, true),
        Ok(Channel::Prepared(_))
    ));
    let mut old_writer =
        ChannelStore::open(&root, runtime, namespace, other, Budget::default()).unwrap();
    let epoch = old_writer.settlement().epoch();
    let bare = old_writer
        .apply(
            epoch,
            SettlementEvent::Attempt {
                attempt: attempt.clone(),
                command: Command::CommitControl(Control::Cancelled { row: None }),
            },
        )
        .unwrap();
    assert_eq!(old_writer.wait_commit().unwrap(), bare);
    drop(old_writer);
    assert!(matches!(
        inspect(other, Activation::NotCommitted, true),
        Ok(Channel::ImportBlocked)
    ));

    let mut observe = attribution;
    observe.owning_episode = None;
    let budget = Budget {
        debt_bytes: 2048,
        candidate_bytes: 16 << 10,
        ..Budget::default()
    };
    for (channel, captured) in [(73, true), (74, false)] {
        let mut store = persist(channel, budget, &observe);
        let command = Command::CommitControl(Control::Cancelled { row: None });
        let event = if captured {
            SettlementEvent::Effect(EffectEvent::Outcome {
                attempt: attempt.clone(),
                command,
                capture: Box::new(EffectCapture {
                    row: None,
                    proof: Some(serde_json::json!("x".repeat(budget.debt_bytes + 1))),
                    origins: vec![],
                    confirmed_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
                    reason: EffectReason::Outcome,
                }),
            })
        } else {
            SettlementEvent::Attempt {
                attempt: attempt.clone(),
                command,
            }
        };
        let revision = store.apply(store.settlement().epoch(), event).unwrap();
        assert_eq!(store.wait_commit().unwrap(), revision);
        drop(store);

        let inspected = inspect_channel(
            &root,
            runtime,
            namespace,
            channel,
            budget,
            Activation::NotCommitted,
        );
        if captured {
            let path = runtime.join(format!(
                "runtime/native-settlement/claude~boot-test/{channel}.json"
            ));
            let bytes = std::fs::read(path).unwrap();
            assert!((budget.debt_bytes + 1..=budget.candidate_bytes).contains(&bytes.len()));
            let snapshot: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert!(snapshot["state"].get("migration_drain").is_none());
            let Channel::Prepared(boot) = inspected.unwrap() else {
                panic!("a committed obligation within the candidate limit is recoverable");
            };
            let (id, debt) = boot.state().pending_effects().next().unwrap();
            assert_eq!(id, &attempt);
            assert_eq!(debt.next(), Some(EffectStep::ObserveAck));
            assert_eq!(Some(boot.state().revision()), revision);
        } else {
            assert!(matches!(inspected, Ok(Channel::ImportBlocked)));
        }
    }
}

#[tokio::test]
async fn b2_activated_clear_and_observe_debt_resume_through_b1_boot_pg() {
    use crate::services::turn_orchestrator::{
        native_settlement::{
            AttemptId, Attribution, Budget, ChannelStore, ClearEvent, ClearFence, ClearTargets,
            Command, Control, EffectCapture, EffectReason, Frame, FrameHash, SelectorExpectation,
            SettlementEvent, StoreError, Ticket, boot::RevertRecovery,
        },
        pending_queue_persistence::pending_queue_file_path,
    };
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use poise::serenity_prelude::ChannelId;
    use serde_json::{Value, json};

    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    std::fs::create_dir(base.join("runtime")).unwrap();
    let runtime = crate::services::dcserver_singleton::acquire_for_tests(&base).unwrap();
    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let _env = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock(
        "AGENTDESK_ROOT_DIR",
        &base,
    );
    let fixture = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = fixture.connect_and_migrate().await;
    let shared = || {
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        assert!(shared.restart.replay_restart.set(runtime.clone()).is_ok());
        shared
            .restart
            .reconcile_done
            .store(false, std::sync::atomic::Ordering::Release);
        shared
    };
    let first = shared();
    let token = &first.token_hash;
    let scope = format!("claude/{token}");
    let channel = ChannelId::new(271);
    let file_dir = base
        .join("runtime/native-settlement")
        .join(format!("claude~{token}"));
    let snapshot = file_dir.join("271.json");
    let queue = pending_queue_file_path(&ProviderKind::Claude, token, channel).unwrap();

    let identity = |input| {
        json!({
            "primary": input, "queued_generation": 7,
            "sources": [{"message_id": input, "queued_generation": 7}]
        })
    };
    let key = |input, nonce| {
        json!({
            "identity": identity(input),
            "attempt": {
                "nonce": nonce, "provider": "claude",
                "source": {
                    "kind": "pre_source", "expected_session_id": null,
                    "expected_transcript": null, "binding_watermark": null
                },
                "target": {"host": "herdr", "owner": "pane", "root": "/fixture", "execution_nonce": "execution"}
            }
        })
    };
    let observed = key(123, "observed-input");
    let reserved = key(124, "reserved-input");
    let interrupted = key(126, "interrupted-input");
    let observed_id = AttemptId {
        namespace: scope.clone(),
        key: "observed-input".into(),
    };
    let reserved_id = AttemptId {
        namespace: scope.clone(),
        key: "reserved-input".into(),
    };
    let interrupted_id = AttemptId {
        namespace: scope.clone(),
        key: "interrupted-input".into(),
    };
    let mut store = ChannelStore::open(&runtime, &base, &scope, 271, Budget::default()).unwrap();
    let read_state = || {
        let bytes = std::fs::read_to_string(&snapshot).unwrap();
        bytes
            .split_once(",\"state\":")
            .unwrap()
            .1
            .strip_suffix('}')
            .unwrap()
            .to_owned()
    };
    let stamp_state = read_state();
    let epoch = store.settlement().epoch();
    for (id, input, key) in [
        (&observed_id, 123, observed.clone()),
        (&reserved_id, 124, reserved.clone()),
        (&interrupted_id, 126, interrupted.clone()),
    ] {
        let mut attribution = json!({"key": key, "owning_episode": null});
        if id == &interrupted_id {
            attribution["live"] = json!({
                "ticket": {"key": key, "channel_id": 271, "source": null, "owning_episode": null},
                "exact_frame_hash": "a".repeat(64), "frame_class_hash": "b".repeat(64),
                "receipts": [], "queue_refusal": "Interrupted", "planned_epoch": epoch
            });
        }
        let attribution: Attribution = serde_json::from_value(attribution).unwrap();
        let revision = store
            .apply(
                epoch,
                SettlementEvent::Plan {
                    attempt: id.clone(),
                    ticket: Ticket {
                        input,
                        generation: 7,
                    },
                    frame: Frame {
                        hash: FrameHash::Sha256([9; 32]),
                        offset: 0,
                    },
                    attribution: Some(Box::new(attribution)),
                },
            )
            .unwrap();
        assert_eq!(store.wait_commit().unwrap(), revision);
    }
    for (attempt, command) in [
        (observed_id.clone(), Command::MarkKeyed),
        (interrupted_id, Command::MarkAbandoned),
    ] {
        let revision = store
            .apply(epoch, SettlementEvent::Attempt { attempt, command })
            .unwrap();
        assert_eq!(store.wait_commit().unwrap(), revision);
    }
    store
        .publish_effect(
            observed_id,
            Command::CommitControl(Control::Cancelled { row: None }),
            EffectCapture {
                row: None,
                proof: None,
                origins: vec![],
                confirmed_at: chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
                reason: EffectReason::Outcome,
            },
        )
        .await
        .unwrap();
    let request = uuid::Uuid::from_u128(99);
    let revision = store.settlement().revision();
    store
        .commit_clear(ClearEvent::Fence(Box::new(ClearFence {
            request,
            epoch,
            revision,
            episode: None,
            targets: ClearTargets {
                originals: [124].into_iter().collect(),
                reservations: [reserved_id].into_iter().collect(),
                markers: Default::default(),
            },
            selector: SelectorExpectation::VerifiedAbsent,
            queue: None,
            host: None,
        })))
        .await
        .unwrap();
    drop(store);

    let ident = r#"{"primary":124,"queued_generation":7,"sources":[{"message_id":124,"queued_generation":7}]}"#;
    let captured = format!(
        r#"{{"identity":{ident},"attempt":{{"nonce":"reserved-input","provider":"claude","target":{{"host":"herdr","owner":"pane","root":"/fixture","execution_nonce":"execution"}},"source":{{"kind":"pre_source","expected_session_id":null,"expected_transcript":null,"binding_watermark":null}}}}}}"#
    );
    let a = read_state();
    assert!(a.contains(r#""selector":"VerifiedAbsent"}"#));
    assert!(a.contains(r#""removed":null,"selector":null,"host":null"#));
    let b2_state = a
        .replacen(
            r#""selector":"VerifiedAbsent"}"#,
            &format!(r#""selector":"VerifiedAbsent","queue":{{"originals":[{ident}],"reservation":{captured},"retained":[],"marker":null}}}}"#),
            1,
        )
        .replacen(
            r#""removed":null,"selector":null,"host":null"#,
            r#""removed":null,"selector":null,"host":null,"effects_finished":false"#,
            1,
        );
    let lineage = uuid::Uuid::from_u128(23);
    let digest = |state: &str| {
        blake3::hash(format!(r#"["{lineage}",{state}]"#).as_bytes())
            .to_hex()
            .to_string()
    };
    let marker = |payload: Value| {
        let payload = payload.to_string();
        let checksum = blake3::hash(payload.as_bytes()).to_hex().to_string();
        serde_json::to_string(&(payload, checksum)).unwrap()
    };
    std::fs::write(
        file_dir.join("activation"),
        marker(json!({"namespace": scope, "lineage": lineage})),
    )
    .unwrap();
    std::fs::write(
        file_dir.join("271.active"),
        marker(json!({
            "namespace": scope, "channel": 271, "epoch": epoch, "revision": 0,
            "digest": digest(&stamp_state)
        })),
    )
    .unwrap();
    let valid = format!(
        r#"{{"format":4,"namespace":"{scope}","channel":271,"epoch":{epoch},"digest":"{}","lineage":"{lineage}","state":{b2_state}}}"#,
        digest(&b2_state),
    );
    std::fs::create_dir_all(queue.parent().unwrap()).unwrap();
    let pending = |input, text| {
        json!({
            "author_id": 7, "message_id": input, "queued_generation": 7, "text": text, "channel_id": 271
        })
    };
    let item = pending(124, "clear just this original");
    let prior_queue = json!({
        "version": 2, "namespace": scope,
        "items": [item, pending(125, "keep the later original"), pending(126, "unissued original")],
        "head_injection": {
            "identity": reserved["identity"], "original": item, "phase": "reserved",
            "attempt": reserved["attempt"]
        },
        "retained_inputs": [],
        "terminal_identities": [{
            "identity": observed["identity"], "settled_at_ms": 8000, "native_attempt": "observed-input"
        }]
    }).to_string();
    std::fs::write(&queue, &prior_queue).unwrap();

    let invalid = valid.replace("observed-input", "different-input");
    std::fs::write(&snapshot, &invalid).unwrap();
    assert!(matches!(
        RevertRecovery::discover(Some(&runtime), &base, &scope),
        Err(StoreError::Corrupt(_))
    ));
    assert_eq!(std::fs::read_to_string(&queue).unwrap(), prior_queue);
    assert_eq!(std::fs::read_to_string(&snapshot).unwrap(), invalid);
    std::fs::write(&snapshot, &valid).unwrap();
    let unstamped = format!(
        r#"{{"format":4,"namespace":"{scope}","channel":272,"epoch":{epoch},"digest":"{}","lineage":"{lineage}","state":{stamp_state}}}"#,
        digest(&stamp_state),
    );
    let unstamped_file = file_dir.join("272.json");
    std::fs::write(&unstamped_file, &unstamped).unwrap();
    let found = RevertRecovery::discover(Some(&runtime), &base, &scope).unwrap();
    assert_eq!(found.pending().collect::<Vec<_>>(), [271]);
    let mut legacy: crate::domain::human_input::native_source::Ticket = serde_json::from_value(
        json!({"channel_id": 271, "key": observed, "source": null, "owning_episode": null}),
    )
    .unwrap();
    assert!(found.covers_legacy_ticket(&scope, &legacy));
    assert!(!found.covers_legacy_ticket("claude/other-token", &legacy));
    drop(found);
    assert_eq!(std::fs::read_to_string(&snapshot).unwrap(), valid);

    assert!(
        await_within(
            super::prepare_native_boot(&first, &ProviderKind::Claude),
            WAIT_CAP
        )
        .await
    );
    let after = std::fs::read_to_string(&snapshot).unwrap();
    let queue_after = std::fs::read_to_string(&queue).unwrap();
    let settled: Value = serde_json::from_str(&after).unwrap();
    assert_eq!(settled["lineage"], json!(lineage));
    assert!(settled["state"].get("effects").is_none());
    assert_eq!(
        settled["state"]["clear"]["removed"]["originals"],
        json!([124])
    );
    assert_eq!(settled["state"]["clear"]["host"], json!("VerifiedAbsent"));
    let attempts = settled["state"]["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0][0]["key"], "interrupted-input");
    assert!(attempts[0][1]["phase"].get("Abandoned").is_some());
    assert!(
        attempts[0][1]["attribution"]["live"]
            .get("queue_refusal")
            .is_none()
    );
    assert!(attempts[1][1]["phase"].get("Retired").is_some());
    assert!(attempts[2][1]["phase"].get("Abandoned").is_some());
    let retained: Value = serde_json::from_str(&queue_after).unwrap();
    assert_eq!(retained["items"].as_array().unwrap().len(), 2);
    assert_eq!(retained["items"][0]["message_id"], 125);
    assert_eq!(retained["items"][1]["message_id"], 126);
    assert!(retained["head_injection"].is_null());
    assert_eq!(retained["terminal_identities"].as_array().unwrap().len(), 1);
    assert_eq!(
        retained["terminal_identities"][0]["identity"],
        identity(123)
    );
    assert!(
        retained["terminal_identities"][0]
            .get("native_attempt")
            .is_none()
    );

    drop(first);
    let restarted = shared();
    assert!(
        await_within(
            super::prepare_native_boot(&restarted, &ProviderKind::Claude),
            WAIT_CAP
        )
        .await
    );
    assert_eq!(std::fs::read_to_string(&snapshot).unwrap(), after);
    assert_eq!(std::fs::read_to_string(&queue).unwrap(), queue_after);
    let done = RevertRecovery::discover(Some(&runtime), &base, &scope).unwrap();
    assert_eq!(done.pending().count(), 0);
    assert!(done.covers_legacy_ticket(&scope, &legacy));
    legacy.key["attempt"]["nonce"] = json!("successor-input");
    assert!(!done.covers_legacy_ticket(&scope, &legacy));
    assert_eq!(std::fs::read_to_string(&unstamped_file).unwrap(), unstamped);
    assert!(!file_dir.join("272.active").exists());
    drop(restarted);
    pool.close().await;
    fixture.drop().await;
}
