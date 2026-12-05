use super::{PolicyTickHookExecution, PolicyTickHookOutcome};
use crate::engine::PolicyEngine;
use sqlx::PgPool;
use std::time::Instant;

pub(super) async fn observe_outer_drain(
    engine: &PolicyEngine,
    hook: &str,
    tier: &str,
    outcome: PolicyTickHookOutcome,
    drain: impl FnOnce(&PolicyEngine) + Send + 'static,
) {
    let engine_label = engine.actor_label();
    let hook_wait_outcome = outcome.status();
    tracing::debug!(
        name: "policy_tick_drain_started",
        engine_label,
        hook,
        tier,
        hook_wait_outcome,
        "[policy-tick] side-effect drain started"
    );
    let start = Instant::now();
    let engine = engine.clone();
    if let Err(error) = tokio::task::spawn_blocking(move || drain(&engine)).await {
        tracing::warn!(
            engine_label,
            hook,
            tier,
            %error,
            "[policy-tick] side-effect drain task failed"
        );
        return;
    }
    let drain_elapsed_ms = start.elapsed().as_millis() as u64;
    tracing::debug!(
        name: "policy_tick_drain_finished",
        engine_label,
        hook,
        tier,
        hook_wait_outcome,
        drain_elapsed_ms,
        "[policy-tick] side-effect drain finished"
    );
}

#[derive(Default)]
pub(super) struct TickLogging {
    slow: [bool; 4],
}

impl TickLogging {
    pub(super) fn record(&mut self, label: &str, execution: &PolicyTickHookExecution) {
        match execution.outcome {
            PolicyTickHookOutcome::Ok => {
                let (tier, threshold) = match label {
                    "30s" => (0, 1000),
                    "1min" => (1, 2500),
                    // Preserve the threshold for tiers without a measured duration baseline.
                    "5min" => (2, 500),
                    _ => (3, 500),
                };
                let slow = execution.elapsed.as_millis() > threshold;
                let was_slow = std::mem::replace(&mut self.slow[tier], slow);
                if slow && !was_slow {
                    tracing::warn!(
                        "[policy-tick] {} took {}ms",
                        label,
                        execution.elapsed.as_millis()
                    );
                } else {
                    tracing::debug!(
                        "[policy-tick] {} took {}ms",
                        label,
                        execution.elapsed.as_millis()
                    );
                }
            }
            PolicyTickHookOutcome::Error | PolicyTickHookOutcome::JoinError => {
                tracing::warn!(
                    "[policy-tick] {} hook {}: {}",
                    label,
                    execution.outcome.status(),
                    execution.error.as_deref().unwrap_or("unknown error")
                );
            }
            PolicyTickHookOutcome::Timeout => {
                tracing::warn!(
                    "[policy-tick] {} hook timed out after {}ms",
                    label,
                    execution.elapsed.as_millis()
                );
            }
            PolicyTickHookOutcome::SkippedInFlight => {}
        }
    }
}

pub(super) async fn record_tick_hook_execution_pg(
    pg_pool: &PgPool,
    tick_logging: &mut TickLogging,
    label: &str,
    execution: &PolicyTickHookExecution,
) {
    let now_ms = chrono::Utc::now().timestamp_millis().to_string();
    let key_ms = ["last_tick_", label, "_ms"].concat();
    let key_status = ["last_tick_", label, "_status"].concat();
    let key_duration = ["last_tick_", label, "_duration_ms"].concat();
    let key_skip_ms = ["last_tick_", label, "_skip_ms"].concat();
    let status = execution.outcome.status();

    tick_logging.record(label, execution);

    let upsert_sql = "INSERT INTO kv_meta (key, value)
                      VALUES ($1, $2)
                      ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value";
    let skipped_inflight = execution.outcome == PolicyTickHookOutcome::SkippedInFlight;

    sqlx::query(upsert_sql)
        .bind(&key_status)
        .bind(status)
        .execute(pg_pool)
        .await
        .ok();
    sqlx::query(upsert_sql)
        .bind(&key_skip_ms)
        .bind(&now_ms)
        .execute(pg_pool)
        .await
        .ok();
    sqlx::query(upsert_sql)
        .bind("last_tick_skip_ms")
        .bind(&now_ms)
        .execute(pg_pool)
        .await
        .ok();
    sqlx::query(upsert_sql)
        .bind("last_tick_status")
        .bind(status)
        .execute(pg_pool)
        .await
        .ok();

    if !skipped_inflight {
        let elapsed_ms = execution.elapsed.as_millis().to_string();
        sqlx::query(upsert_sql)
            .bind(&key_ms)
            .bind(&now_ms)
            .execute(pg_pool)
            .await
            .ok();
        sqlx::query(upsert_sql)
            .bind(&key_duration)
            .bind(&elapsed_ms)
            .execute(pg_pool)
            .await
            .ok();
        sqlx::query(upsert_sql)
            .bind("last_tick_ms")
            .bind(&now_ms)
            .execute(pg_pool)
            .await
            .ok();
        sqlx::query(upsert_sql)
            .bind("last_tick_duration_ms")
            .bind(&elapsed_ms)
            .execute(pg_pool)
            .await
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::{PolicyTickHookExecution, PolicyTickHookOutcome, record_tick_hook_execution_pg};
    use crate::server::fire_tick_hook_by_name_with_pg;
    use crate::test_support::wait::{WAIT_CAP, await_within};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tracing::field::{Field, Visit};
    use tracing::{Level, Subscriber, instrument::WithSubscriber};
    use tracing_subscriber::{Layer, layer::SubscriberExt};

    #[derive(Clone, Default)]
    struct Levels(Arc<Mutex<Vec<Level>>>);

    impl<S: Subscriber> Layer<S> for Levels {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if event.metadata().target().starts_with("agentdesk::server") {
                self.0.lock().unwrap().push(*event.metadata().level());
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn policy_tick_runtime_advances_while_outer_drain_waits() {
        let policy_dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.policies.dir = policy_dir.path().to_owned();
        config.policies.hot_reload = false;
        let engine = crate::engine::PolicyEngine::new_without_pg_for_tests(&config).unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let drain = super::observe_outer_drain(
            &engine,
            "OnTick30s",
            "30s",
            PolicyTickHookOutcome::Ok,
            move |engine| {
                started_tx.send(()).unwrap();
                crate::test_support::wait::recv_within(&release_rx, WAIT_CAP);
                crate::kanban::drain_hook_side_effects_with_backends(engine);
            },
        );
        tokio::pin!(drain);
        let next_tick = async {
            started_rx.await.unwrap();
            let mut interval = tokio::time::interval(Duration::from_millis(1));
            interval.tick().await;
            interval.tick().await;
        };
        tokio::select! {
            biased;
            () = &mut drain => panic!("drain completed before the next tick"),
            () = await_within(next_tick, WAIT_CAP) => {}
        }
        release_tx.send(()).unwrap();
        await_within(drain, WAIT_CAP).await;
    }

    #[tokio::test]
    async fn policy_tick_observes_outer_drain_start_and_finish() {
        #[derive(Debug)]
        struct DrainEvent {
            name: &'static str,
            level: Level,
            labels: BTreeMap<&'static str, String>,
            elapsed_ms: Option<u64>,
        }

        impl Visit for DrainEvent {
            fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}

            fn record_str(&mut self, field: &Field, value: &str) {
                self.labels.insert(field.name(), value.to_owned());
            }

            fn record_u64(&mut self, field: &Field, value: u64) {
                if field.name() == "drain_elapsed_ms" {
                    self.elapsed_ms = Some(value);
                }
            }
        }

        #[derive(Clone, Default)]
        struct DrainEvents(Arc<Mutex<Vec<DrainEvent>>>);

        impl<S: Subscriber> Layer<S> for DrainEvents {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                let metadata = event.metadata();
                let name = metadata.name();
                if matches!(
                    name,
                    "policy_tick_drain_started" | "policy_tick_drain_finished"
                ) {
                    let mut drain = DrainEvent {
                        name,
                        level: *metadata.level(),
                        labels: BTreeMap::new(),
                        elapsed_ms: None,
                    };
                    event.record(&mut drain);
                    self.0.lock().unwrap().push(drain);
                }
            }
        }

        let policy_dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.policies.dir = policy_dir.path().to_owned();
        config.policies.hot_reload = false;
        let engine = crate::engine::PolicyEngine::new_without_pg_for_tests(&config).unwrap();
        let events = DrainEvents::default();
        crate::logging::test_capture::pin_callsite_interest();
        let mut tick_logging = super::TickLogging::default();
        await_within(
            fire_tick_hook_by_name_with_pg(&engine, None, &mut tick_logging, "OnTick30s", "30s")
                .with_subscriber(tracing_subscriber::registry().with(events.clone())),
            WAIT_CAP,
        )
        .await;

        let events = events.0.lock().unwrap();
        let [started, finished] = events.as_slice() else {
            panic!("expected two drain events, observed {events:?}");
        };
        assert_eq!(started.name, "policy_tick_drain_started");
        assert_eq!(finished.name, "policy_tick_drain_finished");
        for event in [started, finished] {
            assert_eq!(event.level, Level::DEBUG);
            for (key, value) in [
                ("engine_label", engine.actor_label()),
                ("hook", "OnTick30s"),
                ("tier", "30s"),
                ("hook_wait_outcome", "ok"),
            ] {
                assert_eq!(
                    event.labels.get(key).map(String::as_str),
                    Some(value),
                    "{key}"
                );
            }
        }
        assert!(finished.elapsed_ms.is_some());
    }

    #[tokio::test]
    async fn failures_stay_warn_and_do_not_count_as_timing_recovery() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")
            .unwrap();
        pool.close().await;
        let levels = Levels::default();
        crate::logging::test_capture::pin_callsite_interest();
        let mut tick_logging = super::TickLogging::default();
        async {
            for (outcome, elapsed) in [
                (PolicyTickHookOutcome::Ok, 1001),
                (PolicyTickHookOutcome::SkippedInFlight, 0),
                (PolicyTickHookOutcome::Ok, 1002),
                (PolicyTickHookOutcome::Error, 1),
                (PolicyTickHookOutcome::JoinError, 1),
                (PolicyTickHookOutcome::Timeout, 5000),
                (PolicyTickHookOutcome::Ok, 1003),
                (PolicyTickHookOutcome::Ok, 1000),
                (PolicyTickHookOutcome::Ok, 1001),
            ] {
                record_tick_hook_execution_pg(
                    &pool,
                    &mut tick_logging,
                    "30s",
                    &PolicyTickHookExecution {
                        outcome,
                        elapsed: Duration::from_millis(elapsed),
                        error: Some("failed".into()),
                    },
                )
                .await;
            }
        }
        .with_subscriber(tracing_subscriber::registry().with(levels.clone()))
        .await;
        assert_eq!(
            *levels.0.lock().unwrap(),
            [
                Level::WARN,
                Level::DEBUG,
                Level::WARN,
                Level::WARN,
                Level::WARN,
                Level::DEBUG,
                Level::DEBUG,
                Level::WARN
            ]
        );
    }

    #[tokio::test]
    async fn successful_tick_logs_are_tiered_and_warn_only_on_slow_transitions() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://unused@127.0.0.1:1/unused")
            .unwrap();
        pool.close().await;
        let levels = Levels::default();
        crate::logging::test_capture::pin_callsite_interest();
        let mut tick_logging = super::TickLogging::default();
        async {
            for offset in [0, 1, 2, 0, 1] {
                for (label, threshold) in [
                    ("30s", 1000),
                    ("1min", 2500),
                    ("5min", 500),
                    ("legacy", 500),
                ] {
                    let elapsed = threshold + offset;
                    record_tick_hook_execution_pg(
                        &pool,
                        &mut tick_logging,
                        label,
                        &PolicyTickHookExecution {
                            outcome: PolicyTickHookOutcome::Ok,
                            elapsed: Duration::from_millis(elapsed),
                            error: None,
                        },
                    )
                    .await;
                }
            }
        }
        .with_subscriber(tracing_subscriber::registry().with(levels.clone()))
        .await;
        assert_eq!(
            *levels.0.lock().unwrap(),
            [
                Level::DEBUG,
                Level::WARN,
                Level::DEBUG,
                Level::DEBUG,
                Level::WARN
            ]
            .into_iter()
            .flat_map(|level| [level; 4])
            .collect::<Vec<_>>()
        );
    }
}
