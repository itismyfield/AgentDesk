use super::intake_turn::{IntakeExecution, IntakeRequest, TurnKind};
use crate::db::intake_outbox::{
    IntakeOutboxRow, claim_pending_for_worker, has_pending_worker_candidate, mark_accepted,
    mark_done, mark_failed_post_accept, mark_failed_pre_accept, mark_spawned,
    return_claimed_to_pending,
};
use crate::db::intake_outbox_dispatch_stamp::observe_status;
use crate::db::intake_outbox_status::IntakeOutboxStatus;
use crate::services::tui_o::cutover::intake_route;
use futures::{Stream, StreamExt as _};
use poise::serenity_prelude as serenity;
use serenity::{ChannelId, MessageId, UserId};
use sqlx::PgPool;
use std::sync::Arc;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tracing::Instrument as _;
mod consent_scope;
mod host;
mod o_input;
#[cfg(unix)]
pub use crate::intake_consent_authority::BeforeEffects;
pub use host::{
    ExecuteIntakeTurn, IntakeHost, IntakeTurnFuture, IntakeTurnPort, IntakeWorkerRuntime,
    ResolveRuntimeFuture, ShutdownProbe, WorkerTurn,
};
use o_input::execute_before_effects as execute_intake_turn_core;
use o_input::hold_off_o_gateway;
#[cfg(unix)]
pub use o_input::scope_key::WorkerScopeKey;

const EMPTY_QUEUE_FALLBACK: Duration = Duration::from_secs(15);

async fn classify_mark_done_miss(pool: &PgPool, row_id: i64, channel_id: &str, user_msg_id: &str) {
    match observe_status(pool, row_id).await {
        Ok(Some(IntakeOutboxStatus::Dispatched)) => {
            tracing::debug!(
                counter = "worker_stamp_handoff_observed",
                row_id,
                channel_id,
                user_msg_id,
                "[intake_worker] mark_done CAS observed dispatched bridge handoff"
            );
        }
        Ok(Some(IntakeOutboxStatus::Done)) => {
            tracing::info!(
                counter = "worker_mark_done_lost_to_settlement",
                row_id,
                channel_id,
                user_msg_id,
                "[intake_worker] mark_done CAS lost a normal settlement race"
            );
        }
        Ok(observed) => {
            tracing::warn!(
                counter = "worker_mark_done_divergence",
                row_id,
                channel_id,
                user_msg_id,
                observed_status = ?observed,
                "[intake_worker] mark_done CAS miss diverged from bridge handoff or settlement"
            );
        }
        Err(error) => {
            tracing::warn!(
                counter = "worker_mark_done_divergence",
                row_id,
                channel_id,
                user_msg_id,
                %error,
                "[intake_worker] mark_done CAS miss status read failed"
            );
        }
    }
}

pub struct IntakeWorkerLifecycle {
    admission_fenced: AtomicBool,
    active_ticks: std::sync::atomic::AtomicUsize,
    drained: tokio::sync::Notify,
}

impl Default for IntakeWorkerLifecycle {
    fn default() -> Self {
        Self {
            admission_fenced: AtomicBool::new(false),
            active_ticks: std::sync::atomic::AtomicUsize::new(0),
            drained: tokio::sync::Notify::new(),
        }
    }
}

impl IntakeWorkerLifecycle {
    #[cfg(any(test, feature = "test-support"))]
    pub fn try_begin_tick_for_test(&self) -> Option<impl Sized + '_> {
        self.try_begin_tick()
    }

    pub(crate) fn try_begin_tick(&self) -> Option<IntakeWorkerTickGuard<'_>> {
        if self.admission_fenced.load(Ordering::SeqCst) {
            return None;
        }
        self.finish_admission_after_open_check()
    }

    fn finish_admission_after_open_check(&self) -> Option<IntakeWorkerTickGuard<'_>> {
        self.hold_drain();
        if self.admission_fenced.load(Ordering::SeqCst) {
            self.release_drain();
            return None;
        }
        Some(IntakeWorkerTickGuard { lifecycle: self })
    }

    pub fn fence_admission(&self) {
        self.admission_fenced.store(true, Ordering::SeqCst);
    }

    pub fn unfence_admission(&self) {
        self.admission_fenced.store(false, Ordering::SeqCst);
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn admission_is_fenced_for_test(&self) -> bool {
        self.admission_is_fenced()
    }

    pub(crate) fn admission_is_fenced(&self) -> bool {
        self.admission_fenced.load(Ordering::SeqCst)
    }

    pub fn hold_drain(&self) {
        self.active_ticks.fetch_add(1, Ordering::SeqCst);
    }

    pub fn release_drain(&self) {
        if self.active_ticks.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.drained.notify_waiters();
        }
    }

    pub async fn wait_until_drained(&self) {
        loop {
            let notified = self.drained.notified();
            #[cfg(test)]
            drain_tests::between_waiter_steps();
            if self.active_ticks.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

pub(crate) struct IntakeWorkerTickGuard<'a> {
    lifecycle: &'a IntakeWorkerLifecycle,
}

impl Drop for IntakeWorkerTickGuard<'_> {
    fn drop(&mut self) {
        self.lifecycle.release_drain();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdmissionCheckpoint {
    BeforeClaim,
    AfterClaim,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AdmissionAction {
    Proceed,
    StopBeforeClaim,
    ReleaseClaim,
}

fn admission_action(
    cancelled: &(dyn Fn() -> bool + Sync),
    lifecycle: &IntakeWorkerLifecycle,
    checkpoint: AdmissionCheckpoint,
) -> AdmissionAction {
    if !cancelled() && !lifecycle.admission_is_fenced() {
        return AdmissionAction::Proceed;
    }
    match checkpoint {
        AdmissionCheckpoint::BeforeClaim => AdmissionAction::StopBeforeClaim,
        AdmissionCheckpoint::AfterClaim => AdmissionAction::ReleaseClaim,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct IntakeWorkerConfig {
    pub retry_interval: Duration,
    pub busy_poll_interval: Duration,
}

impl Default for IntakeWorkerConfig {
    fn default() -> Self {
        Self {
            retry_interval: Duration::from_secs(2),
            busy_poll_interval: Duration::from_millis(250),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickOutcome {
    QueueEmpty,
    Processed,
    LostClaimBeforeAccept,
    Cancelled,
    Held,
}

#[cfg(any(test, feature = "test-support"))]
pub async fn run_intake_worker_tick<S: IntakeHost>(
    pool: &PgPool,
    shared: &Arc<S>,
    target_instance_id: &str,
    provider: &str,
    claim_owner: &str,
    cancelled: &(dyn Fn() -> bool + Sync),
    port: IntakeTurnPort<S>,
) -> Result<TickOutcome, sqlx::Error> {
    worker_tick(
        pool,
        shared,
        target_instance_id,
        provider,
        claim_owner,
        cancelled,
        port,
    )
    .await
}

async fn worker_tick<S: IntakeHost, T: From<WorkerTurn>>(
    pool: &PgPool,
    shared: &Arc<S>,
    target_instance_id: &str,
    provider: &str,
    claim_owner: &str,
    cancelled: &(dyn Fn() -> bool + Sync),
    port: IntakeTurnPort<S, T>,
) -> Result<TickOutcome, sqlx::Error> {
    let Some(_active_tick) = shared.intake_lifecycle().try_begin_tick() else {
        return Ok(TickOutcome::Cancelled);
    };

    if admission_action(
        cancelled,
        shared.intake_lifecycle(),
        AdmissionCheckpoint::BeforeClaim,
    ) == AdmissionAction::StopBeforeClaim
    {
        return Ok(TickOutcome::Cancelled);
    }

    let mut held = intake_route::held_input_channels(provider)
        .await
        .map_err(sqlx::Error::Protocol)?;
    held.retain(|raw| {
        !raw.parse().ok().is_some_and(|channel| {
            intake_route::dormant_routed_child(provider, channel, target_instance_id)
        })
    });
    held.sort_unstable();
    held.dedup();
    let claim_started = std::time::Instant::now();
    let o_home_only = intake_route::worker_required(provider)
        && !super::intake_router_hook::effective_intake_routing_config()
            .worker_consumer_should_spawn();
    let claimed = claim_pending_for_worker(
        pool,
        target_instance_id,
        provider,
        claim_owner,
        &held,
        o_home_only,
    )
    .await?;
    if let Some(message) = claimed
        .as_ref()
        .and_then(|row| row.user_msg_id.parse().ok())
    {
        crate::logging::intake_stage::Span::since(message, "worker_claim", claim_started)
            .finish("claimed");
    }
    if super::readiness::record_poller_progress(provider)
        && let Err(error) =
            super::node_registry::refresh_worker_node_runtime_capabilities(pool, target_instance_id)
                .await
    {
        tracing::warn!("[intake_worker] first poll readiness publish failed: {error}");
    }
    let Some(row) = claimed else {
        return Ok(TickOutcome::QueueEmpty);
    };

    #[cfg(any(test, feature = "test-support"))]
    test_executor::checkpoint(test_executor::Checkpoint::AfterClaim).await;

    if admission_action(
        cancelled,
        shared.intake_lifecycle(),
        AdmissionCheckpoint::AfterClaim,
    ) == AdmissionAction::ReleaseClaim
    {
        release_cancelled_claim(pool, &row, claim_owner).await?;
        return Ok(TickOutcome::Cancelled);
    }

    let request = match intake_request_from_row(&row) {
        Ok(req) => req,
        Err(error) => {
            let msg = format!("payload conversion: {error}");
            tracing::warn!(
                row_id = row.id,
                channel_id = row.channel_id,
                user_msg_id = row.user_msg_id,
                "[intake_worker] pre-accept payload conversion failed: {msg}"
            );
            let _ = mark_failed_pre_accept(pool, row.id, claim_owner, &msg).await?;
            return Ok(TickOutcome::Processed);
        }
    };
    if hold_off_o_gateway(
        pool,
        &row,
        claim_owner,
        provider,
        request.channel_id,
        target_instance_id,
        "preaccept",
    )
    .await?
    {
        return Ok(TickOutcome::Held);
    }

    let runtime = match (port.resolve_runtime)(shared.as_ref(), request.channel_id).await {
        Ok(runtime) => runtime,
        Err(reason) => {
            mark_failed_pre_accept(
                pool,
                row.id,
                claim_owner,
                &format!("runtime ownership: {reason}"),
            )
            .await?;
            return Ok(TickOutcome::Processed);
        }
    };
    let Some(_owner_tick) = runtime.shared.intake_lifecycle().try_begin_tick() else {
        release_cancelled_claim(pool, &row, claim_owner).await?;
        return Ok(TickOutcome::Cancelled);
    };
    let owner_shutdown = runtime.shared.shutdown_probe();
    let owner_cancelled =
        || cancelled() || shared.intake_lifecycle().admission_is_fenced() || owner_shutdown();

    if let Err(reason) = super::execution_requirements::validate_worker(&row) {
        mark_failed_pre_accept(
            pool,
            row.id,
            claim_owner,
            &format!("execution requirements: {reason}"),
        )
        .await?;
        return Ok(TickOutcome::Processed);
    }

    let uploads = match super::attachment_transfer::worker_uploads(pool, &row).await {
        Ok(uploads) => uploads,
        Err(reason) => {
            mark_failed_pre_accept(pool, row.id, claim_owner, &format!("attachments: {reason}"))
                .await?;
            return Ok(TickOutcome::Processed);
        }
    };

    if admission_action(
        &owner_cancelled,
        runtime.shared.intake_lifecycle(),
        AdmissionCheckpoint::AfterClaim,
    ) == AdmissionAction::ReleaseClaim
    {
        release_cancelled_claim(pool, &row, claim_owner).await?;
        return Ok(TickOutcome::Cancelled);
    }

    if hold_off_o_gateway(
        pool,
        &row,
        claim_owner,
        provider,
        request.channel_id,
        target_instance_id,
        "final",
    )
    .await?
    {
        return Ok(TickOutcome::Held);
    }

    #[cfg(any(test, feature = "test-support"))]
    test_executor::checkpoint(test_executor::Checkpoint::PreAccept).await;

    let advanced = mark_accepted(pool, row.id, claim_owner).await?;
    if !advanced {
        if return_claimed_to_pending(pool, row.id, claim_owner).await? {
            tracing::warn!(
                row_id = row.id,
                channel_id = row.channel_id,
                "[intake_worker] authority refused the accept — returned to pending"
            );
            return Ok(TickOutcome::Held);
        }
        tracing::warn!(
            row_id = row.id,
            channel_id = row.channel_id,
            user_msg_id = row.user_msg_id,
            "[intake_worker] claim or authority refused accept — aborting before spawn"
        );
        return Ok(TickOutcome::LostClaimBeforeAccept);
    }

    let spawned_advanced = mark_spawned(pool, row.id, claim_owner).await?;
    if !spawned_advanced {
        tracing::warn!(
            row_id = row.id,
            "[intake_worker] claim or owner authority refused accepted → spawned — aborting"
        );
        return Ok(TickOutcome::Processed);
    }

    #[cfg(any(test, feature = "test-support"))]
    test_executor::checkpoint(test_executor::Checkpoint::Spawned).await;
    let result = execute_intake_turn_core(
        &row,
        port.execute,
        &runtime.http,
        &runtime.shared,
        &runtime.token,
        request,
        uploads,
    )
    .await;
    #[cfg(any(test, feature = "test-support"))]
    test_executor::checkpoint(test_executor::Checkpoint::FinalDb).await;
    let outcome = match result {
        Ok(IntakeExecution::Executed) => {
            let advanced = mark_done(pool, row.id, claim_owner).await?;
            if !advanced {
                classify_mark_done_miss(
                    pool,
                    row.id,
                    row.channel_id.as_str(),
                    row.user_msg_id.as_str(),
                )
                .await;
            }
            Ok(TickOutcome::Processed)
        }
        Ok(IntakeExecution::Deferred | IntakeExecution::ConsumedProtected) => {
            tracing::warn!(
                row_id = row.id,
                "worker delivery retains its original custody without execution settlement"
            );
            Ok(TickOutcome::Held)
        }
        Err(error) => {
            let msg = format!("turn execution: {error}");
            tracing::warn!(
                row_id = row.id,
                channel_id = row.channel_id,
                user_msg_id = row.user_msg_id,
                "[intake_worker] post-accept turn failed: {msg}"
            );
            let advanced = mark_failed_post_accept(pool, row.id, claim_owner, &msg).await?;
            if !advanced {
                tracing::warn!(
                    row_id = row.id,
                    channel_id = row.channel_id,
                    user_msg_id = row.user_msg_id,
                    "[intake_worker] mark_failed_post_accept = false (claim, state, or owner authority changed)"
                );
            }
            Ok(TickOutcome::Processed)
        }
    };
    #[cfg(any(test, feature = "test-support"))]
    test_executor::checkpoint(test_executor::Checkpoint::FinalDbDone).await;
    outcome
}

async fn release_cancelled_claim(
    pool: &PgPool,
    row: &IntakeOutboxRow,
    claim_owner: &str,
) -> Result<(), sqlx::Error> {
    let released = return_claimed_to_pending(pool, row.id, claim_owner).await?;
    if !released {
        tracing::warn!(
            row_id = row.id,
            channel_id = row.channel_id,
            user_msg_id = row.user_msg_id,
            "[intake_worker] restart fence could not release claim (ownership/state changed) — aborting before accept"
        );
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_intake_worker_loop<S: IntakeHost>(
    pool: PgPool,
    shared: Arc<S>,
    target_instance_id: String,
    provider: String,
    claim_owner: String,
    (config, wakeups): (IntakeWorkerConfig, impl Stream<Item = ()> + Send),
    port: IntakeTurnPort<S, WorkerTurn>,
) {
    let cancelled = shared.shutdown_probe();
    let wakeups = wakeups.fuse();
    tokio::pin!(wakeups);
    let mut wakeup = IntakeWakeups(wakeups);
    tracing::info!(
        target_instance_id,
        provider,
        claim_owner,
        fallback_ms = EMPTY_QUEUE_FALLBACK.as_millis() as u64,
        retry_ms = config.retry_interval.as_millis() as u64,
        busy_ms = config.busy_poll_interval.as_millis() as u64,
        "[intake_worker] poll loop started"
    );
    loop {
        if cancelled() {
            tracing::info!(target_instance_id, "[intake_worker] cancelled — exiting");
            return;
        }

        let tick = worker_tick(
            &pool,
            &shared,
            &target_instance_id,
            &provider,
            &claim_owner,
            &cancelled,
            port,
        )
        .instrument(crate::logging::pg_census::path("intake_worker"))
        .await;

        let (sleep_for, accept_wake) = match tick {
            Ok(TickOutcome::QueueEmpty) => {
                match has_pending_worker_candidate(&pool, &target_instance_id, &provider)
                    .instrument(crate::logging::pg_census::path("intake_worker"))
                    .await
                {
                    Ok(false) => (EMPTY_QUEUE_FALLBACK, true),
                    Ok(true) => (config.retry_interval, true),
                    Err(error) => {
                        tracing::warn!(%error, "[intake_worker] pending work probe failed");
                        (config.retry_interval, false)
                    }
                }
            }
            Ok(TickOutcome::Held) => (config.retry_interval, true),
            Ok(TickOutcome::Processed) | Ok(TickOutcome::LostClaimBeforeAccept) => {
                (config.busy_poll_interval, false)
            }
            Ok(TickOutcome::Cancelled) => {
                tracing::info!(target_instance_id, "[intake_worker] cancelled — exiting");
                return;
            }
            Err(error) => {
                tracing::warn!("[intake_worker] tick error (pool/sqlx): {error} — backing off");
                (config.retry_interval, false)
            }
        };

        if accept_wake {
            wait_for_intake_work(
                wakeup.changed(),
                &cancelled,
                config.busy_poll_interval,
                sleep_for,
            )
            .await;
        } else {
            wait_for_retry(&cancelled, config.busy_poll_interval, sleep_for).await;
        }
    }
}

struct IntakeWakeups<S>(S);

impl<S: Stream<Item = ()> + Unpin> IntakeWakeups<S> {
    async fn changed(&mut self) {
        if self.0.next().await.is_none() {
            std::future::pending::<()>().await;
        }
    }
}

async fn wait_for_intake_work(
    wakeup: impl std::future::Future<Output = ()>,
    cancelled: &(dyn Fn() -> bool + Sync),
    cancel_interval: Duration,
    sleep_for: Duration,
) {
    tokio::select! {
        () = wakeup => {},
        () = wait_for_retry(cancelled, cancel_interval, sleep_for) => {},
    }
}

async fn wait_for_retry(
    cancelled: &(dyn Fn() -> bool + Sync),
    cancel_interval: Duration,
    sleep_for: Duration,
) {
    const MIN_SLICE: Duration = Duration::from_millis(50);
    let slice = cancel_interval.max(MIN_SLICE).min(sleep_for);
    let deadline = tokio::time::Instant::now() + sleep_for;
    while !cancelled() {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return;
        }
        tokio::time::sleep_until((now + slice).min(deadline)).await;
    }
}

fn intake_request_from_row(row: &IntakeOutboxRow) -> Result<IntakeRequest, String> {
    let channel_id: u64 = row
        .channel_id
        .parse()
        .map_err(|e| format!("channel_id `{}` not a valid u64: {e}", row.channel_id))?;
    let user_msg_id: u64 = row
        .user_msg_id
        .parse()
        .map_err(|e| format!("user_msg_id `{}` not a valid u64: {e}", row.user_msg_id))?;
    let request_owner: u64 = row.request_owner_id.parse().map_err(|e| {
        format!(
            "request_owner_id `{}` not a valid u64: {e}",
            row.request_owner_id
        )
    })?;
    let turn_kind = parse_turn_kind(&row.turn_kind)?;
    let owner_name = row
        .request_owner_name
        .clone()
        .unwrap_or_else(|| row.request_owner_id.clone());

    Ok(IntakeRequest {
        intake_outbox_id: Some(row.id),
        channel_id: ChannelId::new(channel_id),
        user_msg_id: MessageId::new(user_msg_id),
        source_message_ids: row
            .replay_source_message_ids
            .iter()
            .flatten()
            .map(|id| id.parse::<std::num::NonZeroU64>().map(MessageId::from))
            .map(|id| id.map_err(|_| "invalid source message id"))
            .collect::<Result<_, _>>()?,
        request_owner: UserId::new(request_owner),
        request_owner_name: owner_name,
        user_text: row.user_text.clone(),
        reply_to_user_message: row.reply_to_user_message,
        defer_watcher_resume: row.defer_watcher_resume,
        wait_for_completion: row.wait_for_completion,
        merge_consecutive: row.merge_consecutive,
        reply_context: row.reply_context.clone(),
        has_reply_boundary: row.has_reply_boundary,
        dm_hint: row.dm_hint,
        turn_kind,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: row.preserve_on_cancel.unwrap_or(false),
    })
}

fn parse_turn_kind(raw: &str) -> Result<TurnKind, String> {
    match raw {
        "standard" | "foreground" => Ok(TurnKind::Foreground),
        "background_trigger" => Ok(TurnKind::BackgroundTrigger),
        other => Err(format!("unknown turn_kind value: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::intake_outbox_status::IntakeOutboxStatus;

    fn fake_row() -> IntakeOutboxRow {
        IntakeOutboxRow {
            execution_requirements: serde_json::json!({}),
            attachment_refs: serde_json::json!([]),
            id: 42,
            target_instance_id: "worker-1".to_string(),
            forwarded_by_instance_id: "leader-1".to_string(),
            provider: "claude".to_string(),
            required_labels: serde_json::json!(["unreal"]),
            channel_id: "1234567890".to_string(),
            user_msg_id: "9876543210".to_string(),
            replay_source_message_ids: None,
            request_owner_id: "555".to_string(),
            request_owner_name: Some("Tester".to_string()),
            user_text: "hello".to_string(),
            reply_context: None,
            has_reply_boundary: false,
            dm_hint: Some(false),
            turn_kind: "standard".to_string(),
            merge_consecutive: false,
            reply_to_user_message: false,
            defer_watcher_resume: false,
            wait_for_completion: false,
            preserve_on_cancel: None,
            agent_id: "agent-x".to_string(),
            status: IntakeOutboxStatus::Claimed,
            claim_owner: Some("worker-1.local".to_string()),
            attempt_no: 1,
            parent_outbox_id: None,
            retry_count: 0,
            routing_plan: None,
            owner_generation: None,
            owner_instance_id: None,
            admission_kind: "forwarded".to_string(),
        }
    }

    #[test]
    fn intake_request_from_row_restores_preservation_and_fails_safe_for_null() {
        for (stored, expected) in [(Some(true), true), (Some(false), false), (None, false)] {
            let mut row = fake_row();
            row.preserve_on_cancel = stored;
            let request = intake_request_from_row(&row).expect("convert preservation");
            assert_eq!(request.preserve_on_cancel, expected);
        }
    }

    #[test]
    fn restart_fence_rejects_all_future_tick_admissions_after_active_tick_drains() {
        let lifecycle = IntakeWorkerLifecycle::default();
        let active = lifecycle
            .try_begin_tick()
            .expect("tick admitted before restart fence");

        lifecycle.fence_admission();
        assert!(lifecycle.try_begin_tick().is_none());
        drop(active);
        assert!(
            lifecycle.try_begin_tick().is_none(),
            "drain must not reopen restart admission"
        );
    }

    #[test]
    fn marker_between_claim_and_accept_requires_release_without_spawn() {
        let cancelled = || false;
        let lifecycle = IntakeWorkerLifecycle::default();
        assert_eq!(
            admission_action(&cancelled, &lifecycle, AdmissionCheckpoint::BeforeClaim),
            AdmissionAction::Proceed
        );

        let mut accepted = false;
        let mut spawned = false;
        let mut returned_pending = false;
        lifecycle.fence_admission();
        match admission_action(&cancelled, &lifecycle, AdmissionCheckpoint::AfterClaim) {
            AdmissionAction::ReleaseClaim => returned_pending = true,
            AdmissionAction::Proceed => {
                accepted = true;
                spawned = true;
            }
            AdmissionAction::StopBeforeClaim => unreachable!("row is already claimed"),
        }

        assert!(returned_pending);
        assert!(!accepted, "a fenced claimed row must not be accepted");
        assert!(!spawned, "a fenced claimed row must not spawn");
    }

    #[test]
    fn live_probe_flip_after_claim_releases_before_accept() {
        let flag = AtomicBool::new(false);
        let cancelled = || flag.load(Ordering::Acquire);
        let lifecycle = IntakeWorkerLifecycle::default();

        assert_eq!(
            admission_action(&cancelled, &lifecycle, AdmissionCheckpoint::BeforeClaim),
            AdmissionAction::Proceed,
            "an open probe must let the tick reach the claim"
        );

        flag.store(true, Ordering::Release);

        assert_eq!(
            admission_action(&cancelled, &lifecycle, AdmissionCheckpoint::AfterClaim),
            AdmissionAction::ReleaseClaim,
            "the same closure must observe the post-claim flip and release the row"
        );
        assert_eq!(
            admission_action(&cancelled, &lifecycle, AdmissionCheckpoint::BeforeClaim),
            AdmissionAction::StopBeforeClaim,
            "a flipped probe must also stop the next tick before it claims"
        );
        assert!(
            !lifecycle.admission_is_fenced(),
            "the probe alone decides here — the lifecycle fence stays open"
        );
    }
}

#[cfg(test)]
#[path = "intake_worker/drain_tests.rs"]
mod drain_tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "intake_worker/test_executor.rs"]
pub mod test_executor;
