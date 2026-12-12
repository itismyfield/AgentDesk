use sqlx::{PgPool, Row};

use super::card_rollback::perform_card_rollback_on_pg;
use super::slots::{
    SlotCleanupResult, clear_sessions_for_dispatches_pg, clear_slot_threads_for_runs_pg,
    slot_taken_by_foreign_run_pg,
};
use super::store::{
    RunCleanupTask, claim_run_cleanup_task_batch_pg, claim_run_cleanup_task_pg,
    dead_letter_task_pg, record_task_failure_pg, release_and_persist_slots_for_task_pg,
    run_cleanup_task_exists_pg, task_from_row,
};
use crate::domain::auto_queue_log::AutoQueueLogContext;
use crate::services::discord::health::health_port::{SlotRowGuard, SlotRuntimeHealth};

#[derive(Debug, Default)]
pub struct RunCleanupDrainOutcome {
    pub slot_cleanup: SlotCleanupResult,
    pub completed: bool,
    pub dead_lettered: bool,
    pub attempt_unrecorded: bool,
}

#[cfg(any(test, feature = "test-support"))]
pub use crate::dispatch::emit_probe;

pub(crate) async fn drain_run_cleanup_task_pg(
    row_guard: SlotRowGuard,
    health_registry: Option<SlotRuntimeHealth>,
    pool: &PgPool,
    task: RunCleanupTask,
) -> RunCleanupDrainOutcome {
    let mut warnings = Vec::new();

    if !task.emitted && !task.pending_emits.is_empty() {
        if let Err(error) = sqlx::query(
            "UPDATE auto_queue_run_cleanup_tasks
             SET emitted = TRUE,
                 updated_at = NOW()
             WHERE id = $1",
        )
        .bind(task.id)
        .execute(pool)
        .await
        {
            let error = format!(
                "failed to mark auto-queue cleanup emits for task {}: {error}",
                task.id
            );
            let record = record_task_failure_pg(pool, task.id, &error).await;
            warnings.push(error);
            return RunCleanupDrainOutcome {
                slot_cleanup: SlotCleanupResult {
                    released_slots: 0,
                    cleared_slot_sessions: 0,
                    warnings,
                },
                completed: false,
                dead_lettered: record.dead_lettered(),
                attempt_unrecorded: record.unrecorded(),
            };
        }
        for meta in &task.pending_emits {
            meta.emit();
        }
    }
    for meta in &task.pending_emits {
        crate::services::dispatches::wait_queue::spawn_cached_constraint_release_wake(
            pool.clone(),
            "constraint_release",
            meta.dispatch_id.clone(),
            "cancel_dispatch",
        );
    }

    let cleared_dispatch_sessions = match clear_sessions_for_dispatches_pg(pool, &task.dispatch_ids)
        .await
    {
        Ok(cleared) => cleared,
        Err(error) => {
            crate::auto_queue_log!(
                warn,
                "run_cleanup_dispatch_session_clear_pg_failed",
                task.run_ids
                    .first()
                    .map(|run_id| AutoQueueLogContext::new().run(run_id))
                    .unwrap_or_default(),
                "[auto-queue] failed to clear postgres sessions for cleanup task {} dispatches {:?}: {}",
                task.id,
                task.dispatch_ids,
                error
            );
            let record = record_task_failure_pg(pool, task.id, &error).await;
            warnings.push(format!(
                "failed to clear postgres sessions for run cleanup dispatches {:?}: {}",
                task.dispatch_ids, error
            ));
            return RunCleanupDrainOutcome {
                slot_cleanup: SlotCleanupResult {
                    released_slots: 0,
                    cleared_slot_sessions: 0,
                    warnings,
                },
                completed: false,
                dead_lettered: record.dead_lettered(),
                attempt_unrecorded: record.unrecorded(),
            };
        }
    };

    let (released_slots, newly_released) =
        match release_and_persist_slots_for_task_pg(pool, &task).await {
            Ok(value) => value,
            Err(error) => {
                let record = record_task_failure_pg(pool, task.id, &error).await;
                warnings.push(error);
                return RunCleanupDrainOutcome {
                    slot_cleanup: SlotCleanupResult {
                        released_slots: 0,
                        cleared_slot_sessions: cleared_dispatch_sessions,
                        warnings,
                    },
                    completed: false,
                    dead_lettered: record.dead_lettered(),
                    attempt_unrecorded: record.unrecorded(),
                };
            }
        };

    let mut all_cards_handled = true;
    if !task.card_rollback_tasks.is_empty() {
        let source = task.card_rollback_source.as_deref().unwrap_or("auto_queue");
        for (card_id, expected_dispatch_id) in &task.card_rollback_tasks {
            if expected_dispatch_id.is_none() {
                let reason = format!(
                    "skipped forbidden NULL dispatch_id generation in card rollback outbox: card_id={card_id}"
                );
                crate::auto_queue_log!(
                    warn,
                    "card_rollback_null_generation_outbox_invariant_violation",
                    AutoQueueLogContext::new().card(card_id),
                    "[auto-queue] skipping corrupted postgres card rollback during cleanup task {}: {}",
                    task.id,
                    reason
                );
                warnings.push(reason);
                continue;
            }
            match perform_card_rollback_on_pg(
                pool,
                card_id,
                expected_dispatch_id.as_deref(),
                source,
            )
            .await
            {
                Ok(_) => {}
                Err(error) => {
                    all_cards_handled = false;
                    crate::auto_queue_log!(
                        warn,
                        "card_rollback_pg_failed",
                        AutoQueueLogContext::new().card(card_id),
                        "[auto-queue] failed to roll back postgres card {card_id} during run cleanup: {error}"
                    );
                    warnings.push(format!("failed to roll back card {card_id}: {error}"));
                }
            }
        }
    }

    let mut cleared_slot_sessions = cleared_dispatch_sessions;
    let mut all_slots_handled = true;
    for slot in &released_slots {
        match slot_taken_by_foreign_run_pg(pool, &task.run_ids, slot).await {
            Ok(true) => {
                tracing::warn!(
                    agent_id = %slot.agent_id,
                    slot_index = slot.slot_index,
                    task_id = task.id,
                    "[auto-queue] skipping slot thread clear: slot already reassigned to another run"
                );
                continue;
            }
            Ok(false) => {}
            Err(error) => {
                all_slots_handled = false;
                warnings.push(error);
                continue;
            }
        }
        match clear_slot_threads_for_runs_pg(
            row_guard,
            health_registry.clone(),
            pool,
            &slot.agent_id,
            slot.slot_index,
            &task.run_ids,
        )
        .await
        {
            Ok(cleared) => cleared_slot_sessions += cleared,
            Err(error) => {
                all_slots_handled = false;
                crate::auto_queue_log!(
                    warn,
                    "clear_slot_threads_pg_failed",
                    AutoQueueLogContext::new().agent(&slot.agent_id),
                    "[auto-queue] failed to clear postgres slot thread sessions for {}:{}: {}",
                    slot.agent_id,
                    slot.slot_index,
                    error
                );
                warnings.push(format!(
                    "failed to clear slot thread sessions for {}:{}: {}",
                    slot.agent_id, slot.slot_index, error
                ));
            }
        }
    }

    let slot_cleanup = SlotCleanupResult {
        released_slots: newly_released,
        cleared_slot_sessions,
        warnings,
    };
    if !all_slots_handled || !all_cards_handled {
        let summary = slot_cleanup.warnings.join("; ");
        let record = record_task_failure_pg(pool, task.id, &summary).await;
        return RunCleanupDrainOutcome {
            slot_cleanup,
            completed: false,
            dead_lettered: record.dead_lettered(),
            attempt_unrecorded: record.unrecorded(),
        };
    }

    if let Err(error) = sqlx::query("DELETE FROM auto_queue_run_cleanup_tasks WHERE id = $1")
        .bind(task.id)
        .execute(pool)
        .await
    {
        tracing::warn!(
            task_id = task.id,
            error = %error,
            "[auto-queue] cleanup task finished but could not be deleted; a replay will repeat it"
        );
        let error = format!(
            "delete finished auto-queue cleanup task {}: {error}",
            task.id
        );
        let record = record_task_failure_pg(pool, task.id, &error).await;
        return RunCleanupDrainOutcome {
            slot_cleanup,
            completed: false,
            dead_lettered: record.dead_lettered(),
            attempt_unrecorded: record.unrecorded(),
        };
    }

    RunCleanupDrainOutcome {
        slot_cleanup,
        completed: true,
        dead_lettered: false,
        attempt_unrecorded: false,
    }
}

pub async fn drain_run_cleanup_task_by_id_pg(
    row_guard: SlotRowGuard,
    health_registry: Option<SlotRuntimeHealth>,
    pool: &PgPool,
    task_id: i64,
) -> RunCleanupDrainOutcome {
    match claim_run_cleanup_task_pg(pool, task_id).await {
        Ok(Some(task)) => drain_run_cleanup_task_pg(row_guard, health_registry, pool, task).await,
        Ok(None) => match run_cleanup_task_exists_pg(pool, task_id).await {
            Ok(false) => RunCleanupDrainOutcome {
                slot_cleanup: SlotCleanupResult::default(),
                completed: true,
                dead_lettered: false,
                attempt_unrecorded: false,
            },
            Ok(true) => RunCleanupDrainOutcome {
                slot_cleanup: SlotCleanupResult {
                    released_slots: 0,
                    cleared_slot_sessions: 0,
                    warnings: vec![format!(
                        "auto-queue cleanup task {task_id} is claimed elsewhere, backing off, or dead-lettered"
                    )],
                },
                completed: false,
                dead_lettered: false,
                attempt_unrecorded: false,
            },
            Err(error) => RunCleanupDrainOutcome {
                slot_cleanup: SlotCleanupResult {
                    released_slots: 0,
                    cleared_slot_sessions: 0,
                    warnings: vec![error],
                },
                completed: false,
                dead_lettered: false,
                attempt_unrecorded: false,
            },
        },
        Err(error) => RunCleanupDrainOutcome {
            slot_cleanup: SlotCleanupResult {
                released_slots: 0,
                cleared_slot_sessions: 0,
                warnings: vec![error],
            },
            completed: false,
            dead_lettered: false,
            attempt_unrecorded: false,
        },
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RunCleanupReplayStats {
    pub drained: usize,
    pub completed: usize,
    pub dead_lettered: usize,
    pub unrecorded_failures: usize,
}

impl RunCleanupReplayStats {
    pub fn touched(&self) -> bool {
        self.drained > 0 || self.dead_lettered > 0 || self.unrecorded_failures > 0
    }
}

pub async fn replay_pending_run_cleanup_tasks_pg(
    row_guard: SlotRowGuard,
    health_registry: Option<SlotRuntimeHealth>,
    pool: &PgPool,
) -> Result<RunCleanupReplayStats, String> {
    let rows = claim_run_cleanup_task_batch_pg(pool).await?;

    let mut stats = RunCleanupReplayStats::default();
    for row in &rows {
        let task = match task_from_row(row) {
            Ok(task) => task,
            Err(error) => {
                let id: Option<i64> = row.try_get("id").ok();
                tracing::warn!(
                    task_id = ?id,
                    error = %error,
                    "[auto-queue] dead-lettering undecodable run cleanup task"
                );
                let Some(id) = id else {
                    stats.unrecorded_failures += 1;
                    continue;
                };
                if dead_letter_task_pg(pool, id, &error).await {
                    stats.dead_lettered += 1;
                } else {
                    if record_task_failure_pg(pool, id, &error)
                        .await
                        .dead_lettered()
                    {
                        stats.dead_lettered += 1;
                    } else {
                        stats.unrecorded_failures += 1;
                    }
                }
                continue;
            }
        };
        stats.drained += 1;
        let outcome =
            drain_run_cleanup_task_pg(row_guard, health_registry.clone(), pool, task).await;
        if outcome.completed {
            stats.completed += 1;
        }
        if outcome.dead_lettered {
            stats.dead_lettered += 1;
        }
        if outcome.attempt_unrecorded {
            stats.unrecorded_failures += 1;
        }
    }
    Ok(stats)
}
