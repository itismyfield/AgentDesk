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

/// Outcome of draining one task.
#[derive(Debug, Default)]
pub struct RunCleanupDrainOutcome {
    pub slot_cleanup: SlotCleanupResult,
    /// `false` when the row was deliberately left behind for a later retry.
    pub completed: bool,
    /// `true` when *this* drain burned the row's last attempt and parked it for
    /// good. Propagated so the attempt-cap dead-letter reaches a counter instead
    /// of just vanishing from the drain query (#5142 r3).
    pub dead_lettered: bool,
    /// `true` when the drain failed *and* could not durably record that failure,
    /// i.e. `record_task_failure_pg`'s own UPDATE failed. The row keeps its old
    /// `attempts`, so it is neither closer to the cap nor backing off; the next
    /// drainer picks it straight back up once the claim lease expires. Reported
    /// rather than folded into "just another failed attempt", because those two
    /// have opposite convergence properties.
    pub attempt_unrecorded: bool,
}

/// Test-only footprint of the observability emit, re-exported from the emit
/// itself.
///
/// The recorder lives on `CancelTransitionMeta::emit` — the real boundary — and
/// not on a wrapper in this module. Round 4 recorded inside a
/// `fire_pending_emit` helper instead, which made the probe narrower than the
/// name it backed: a bare `meta.emit()` written in front of the `emitted = TRUE`
/// mark reintroduced the exact double-emit defect the ordering exists to
/// prevent, emitted the real events, and was invisible to
/// `a_failed_emit_mark_fires_no_emit_and_releases_no_slot_pg` because it never
/// went through the wrapper. Every route to an emit is now counted, so the test
/// name is true of the code rather than of one call site.
#[cfg(any(test, feature = "test-support"))]
pub use crate::dispatch::emit_probe;

/// Run every owed post-commit step for one task and delete the row when they all
/// succeed. A step that fails leaves the row in place, which is what keeps a
/// failed `clear_sessions_for_dispatches_pg` retry-eligible instead of reducing
/// it to a warning string.
///
/// The caller must already hold the row's claim.
pub(crate) async fn drain_run_cleanup_task_pg(
    row_guard: SlotRowGuard,
    health_registry: Option<SlotRuntimeHealth>,
    pool: &PgPool,
    task: RunCleanupTask,
) -> RunCleanupDrainOutcome {
    let mut warnings = Vec::new();

    // Step 1 — observability emit + wait-queue wake.
    //
    // Retry safety: `emit()` appends observability rows and has no dedup key, so
    // it is NOT idempotent; the durable `emitted` flag is the idempotency key
    // that stops a replay from repeating it. See the module header for why that
    // makes the emit at-most-once rather than lossless.
    //
    // `spawn_cached_constraint_release_wake` ignores the dispatch id except for
    // logging (`wait_queue.rs:69`) and re-evaluates every waiting
    // `dispatch_outbox` row, so it is a reconciliation sweep: running it twice
    // re-reads rows the first sweep already cleared and needs no dedup key.
    if !task.emitted && !task.pending_emits.is_empty() {
        // The mark is committed BEFORE `emit()` fires, and a failed mark returns
        // immediately. The other order — emit, then mark — is what made the
        // module header's "never double-counting" broader than the code: a mark
        // that failed while the events were already out left the row at
        // `emitted = FALSE`, so the next replay sent the same events a second
        // time. In this order a failed mark means nothing was emitted yet, so
        // abandoning the attempt here costs nothing and the retry emits exactly
        // once. The residuals are cases 3 and 4 in the header (mark commits and
        // the events are lost anyway, or the mark commits ambiguously and is
        // never re-attempted) — both losses, never repeats.
        //
        // Nothing in the emit path is observable at runtime, so this ordering is
        // pinned by the `#[cfg(test)]` probe on `CancelTransitionMeta::emit`
        // itself rather than by inference; any emit reaching this row before the
        // mark commits — through this loop or written directly — is counted. See
        // `a_failed_emit_mark_fires_no_emit_and_releases_no_slot_pg`.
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

    // Step 2 — provider session clear.
    //
    // Retry safety: the UPDATE is scoped to `active_dispatch_id = $2` and to
    // non-terminal statuses, so a second run matches nothing and changes
    // nothing.
    //
    // #5142 D-3 — this step is a structural no-op on both production paths, and
    // that is deliberate rather than accidental. The transaction that cancels the
    // dispatch already runs `UPDATE sessions SET active_dispatch_id = NULL WHERE
    // active_dispatch_id = $2` (`dispatch_cancel.rs`), so by the time this
    // post-commit call runs, its `WHERE active_dispatch_id = ANY(..)` predicate
    // can never match. It is kept as the retry gate for the case where that
    // in-transaction clear is ever narrowed, and because a failure here (PG
    // unreachable) must still stop the drain before it releases slot tokens.
    // `session_clear_is_a_structural_no_op_after_the_cancel_commit_pg` pins the
    // zero-row fact so nobody mistakes it for the step that clears
    // `claude_session_id` — that is step 4, via the slot's threads.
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

    // Step 3 — slot release, committed together with the durable record of which
    // slots were released so a crash between the two is impossible.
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

    // Step 3.5 — card rollback.
    //
    // Retry safety: every enrolled generation is Some and self-invalidating: a
    // successful rollback clears `latest_dispatch_id` to NULL, so a replay sees
    // Some != NULL and skips. NULL is forbidden at enrollment because it cannot
    // distinguish the cancelled lifecycle from a later manual NULL lifecycle.
    // Seeing one here means manual corruption/tampering; skip only that card so
    // a valid Some sibling in the same row is not lost with it.
    // The active-dispatch guard is a quiet permanent skip: it returns Ok, so the
    // outbox row can complete and be deleted, and that rollback is not retried.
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

    // Step 4 — slot-thread clear, guarded against the A-B-A hazard above.
    //
    // Retry safety: resets are repeatable while the slot is released or still
    // belongs to this task's runs; the UPDATE checks that ownership.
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
        // #5142 r3 P3-3: every other failure path records an attempt; this one
        // used to skip it, which made an undeletable row a task that neither
        // converged nor ever dead-lettered — it just re-ran the whole drain at
        // lease-expiry rate (`CLAIM_LEASE_SECONDS`) forever, contradicting "no
        // row occupies the queue indefinitely". The repeated steps are all
        // idempotent, so putting it on the same backoff and the same terminal cap
        // as everything else costs nothing but a parked row, and the parked row
        // is now counted and reported.
        //
        // r3 called this "the single shape" with that property. That was a guess
        // dressed as an enumeration, and it was wrong: the same shape also lived
        // in `record_task_failure_pg` (a failed attempt UPDATE returned a bare
        // `false`, so `attempts` never rose and the cap was never reached) and in
        // `dead_letter_task_pg` (a failed park UPDATE was swallowed by a
        // `tracing::warn!`, so a poison row was re-claimed forever). The true
        // enumeration is the three bookkeeping writes listed in the module
        // header, and all three are now handled the same way.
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

/// Claim and drain the task identified by `task_id`.
///
/// `completed` is reported honestly: `true` only when this call finished every
/// step, or when the row is already gone (another drainer finished it). A row
/// that exists but could not be claimed — someone else owns it, it is backing
/// off, or it is dead-lettered — is reported as *not* completed.
pub async fn drain_run_cleanup_task_by_id_pg(
    row_guard: SlotRowGuard,
    health_registry: Option<SlotRuntimeHealth>,
    pool: &PgPool,
    task_id: i64,
) -> RunCleanupDrainOutcome {
    match claim_run_cleanup_task_pg(pool, task_id).await {
        Ok(Some(task)) => drain_run_cleanup_task_pg(row_guard, health_registry, pool, task).await,
        Ok(None) => match run_cleanup_task_exists_pg(pool, task_id).await {
            // Row gone: a concurrent drain already carried it to completion.
            Ok(false) => RunCleanupDrainOutcome {
                slot_cleanup: SlotCleanupResult::default(),
                completed: true,
                dead_lettered: false,
                attempt_unrecorded: false,
            },
            // Row present but unclaimable: still owed, just not by us.
            //
            // `dead_lettered` stays false here even though one of the three
            // reasons is "already dead-lettered": this field counts the
            // *transition*, and the transition was counted by whichever drain
            // performed it. The standing backlog is the health gauge's job
            // (`dead_lettered_run_cleanup_task_count_pg`), not this counter's.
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
    /// Rows this sweep parked and removed from the drain order for good — the
    /// undecodable payloads (poison) and rows that burned through
    /// `MAX_CLEANUP_ATTEMPTS`. Counted
    /// rather than silently skipped because a
    /// dead-letter is the one outcome the retry loop can never repair on its
    /// own, so it has to reach a human; the standing backlog is on `/api/health`
    /// and `/api/health/detail` under `auto_queue_cleanup.dead_lettered`.
    ///
    /// Only counted when the parking UPDATE actually landed. It used to be
    /// incremented for every undecodable row, including rows whose `id` could not
    /// be read (so nothing was addressed at all) and rows whose dead-letter
    /// UPDATE failed — i.e. it reported a transition that had not happened.
    pub dead_lettered: usize,
    /// Outcomes this sweep decided on but could not durably write: a dead-letter
    /// UPDATE that failed, a failed attempt whose bookkeeping UPDATE failed, or a
    /// row whose `id` could not be decoded so nothing could be addressed at all.
    ///
    /// These rows are not lost — they stay claimable and the next sweep
    /// re-derives the same decision — but nothing this sweep decided reached
    /// disk, so it is counted here instead of being reported as if it had landed.
    pub unrecorded_failures: usize,
}

impl RunCleanupReplayStats {
    pub fn touched(&self) -> bool {
        self.drained > 0 || self.dead_lettered > 0 || self.unrecorded_failures > 0
    }
}

/// Resume every cleanup task a previous process left behind.
///
/// This is the replay entry point: a restarted process reads
/// `auto_queue_run_cleanup_tasks` and continues from whichever step still owes
/// work, because each step re-derives its own remaining work from the durable
/// row rather than from anything the dead process held in memory.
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
                    // Without an id nothing can be addressed: the row cannot be
                    // parked, cannot be given an attempt, and will be re-claimed
                    // on the next sweep. Counting it as `dead_lettered` (which is
                    // what this used to do) reports a transition that did not
                    // happen.
                    stats.unrecorded_failures += 1;
                    continue;
                };
                if dead_letter_task_pg(pool, id, &error).await {
                    stats.dead_lettered += 1;
                } else {
                    // The park did not land. Fall back to the ordinary attempt
                    // bookkeeping so the row at least backs off and still reaches
                    // the terminal cap, instead of being re-decoded forever at
                    // lease-expiry rate. If that fallback happens to be the
                    // attempt that crosses the cap, the row really is parked and
                    // the transition is counted as one; otherwise the sweep's
                    // decision left no trace and is counted as unrecorded.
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
            // The attempt-cap dead-letter. It used to be counted nowhere: the row
            // just stopped matching the drain predicate and the sweep reported it
            // as one more incomplete drain.
            stats.dead_lettered += 1;
        }
        if outcome.attempt_unrecorded {
            stats.unrecorded_failures += 1;
        }
    }
    Ok(stats)
}
