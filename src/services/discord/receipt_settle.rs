//! Receipts of every owner that ends an execution and removes its row, committed before the row
//! goes; a row whose commit failed stays marked until boot or the next admission records it.

use std::time::Duration;

use chrono::{DateTime, Utc};
use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

use super::SharedData;
use super::inflight::{
    self, GuardedClearOutcome, GuardedSaveOutcome, InflightTurnIdentity, InflightTurnState,
    TerminalReceiptStamp,
};
use super::outbound::completed_turn_ledger;
use super::turn_finalizer::{FinalizeContext, TerminalEvent};
use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
use crate::services::provider::ProviderKind;
use crate::services::tui_input::input_key::is_discord_key;

#[cfg(test)]
#[path = "receipt_settle_tests.rs"]
mod tests;

const RECORD_RETRY_DELAYS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(250),
    Duration::from_secs(1),
];

/// Completed when the execution left an answer, empty otherwise.
pub(in crate::services::discord) fn body_outcome(body: &str) -> TerminalOutcome {
    if body.trim().is_empty() {
        TerminalOutcome::Empty
    } else {
        TerminalOutcome::Completed
    }
}

/// How a watcher-committed terminal ended.
pub(in crate::services::discord) fn watcher_outcome(
    stopped: bool,
    has_answer: bool,
) -> TerminalOutcome {
    match (stopped, has_answer) {
        (true, _) => TerminalOutcome::Cancelled,
        (false, true) => TerminalOutcome::Completed,
        (false, false) => TerminalOutcome::Empty,
    }
}

/// Commits the terminal of the managed execution `state` ran, retrying briefly. True once it is
/// durable or there is nothing to commit (no database, or a message-less execution).
pub async fn record(
    pool: Option<&PgPool>,
    state: &InflightTurnState,
    outcome: TerminalOutcome,
    confirmed_at: DateTime<Utc>,
) -> bool {
    commit_terminal(pool, state, outcome, confirmed_at)
        .await
        .unwrap_or(true)
}

/// None when there is nothing to commit, otherwise whether the receipt became durable.
async fn commit_terminal(
    pool: Option<&PgPool>,
    state: &InflightTurnState,
    outcome: TerminalOutcome,
    confirmed_at: DateTime<Utc>,
) -> Option<bool> {
    let (Some(pool), Some(provider)) = (pool, state.provider_kind()) else {
        return None;
    };
    if state.user_msg_id == 0 {
        return None;
    }
    let (turn_id, channel) = execution_key(state);
    let receipt = TurnReceipt {
        turn_id: &turn_id,
        channel_id: &channel,
        agent_id: None,
        provider: provider.as_str(),
        session_key: state.session_key.as_deref(),
        started_at: Some(state.started_at.as_str()),
        consumed_origin_ids: &receipt_origins(state, &provider, outcome),
        outcome,
        confirmed_at,
    };
    Some(commit(pool, &receipt).await)
}

#[cfg(unix)]
pub(in crate::services::discord) struct NativeReceiptCommitted {
    episode: inflight::InflightEpisodePin,
    execution_nonce: String,
    updated_at: String,
    save_generation: u64,
}

#[cfg(unix)]
impl NativeReceiptCommitted {
    fn exact(row: &InflightTurnState) -> Option<Self> {
        let execution_nonce = row
            .hosted_execution_nonce
            .as_ref()
            .filter(|nonce| !nonce.is_empty())?;
        Some(Self {
            episode: inflight::InflightEpisodePin::from_state(row),
            execution_nonce: execution_nonce.clone(),
            updated_at: row.updated_at.clone(),
            save_generation: row.save_generation,
        })
    }

    pub(in crate::services::discord) fn from_ack(
        claim: &crate::services::turn_orchestrator::native_settlement::EffectClaim,
        row: &InflightTurnState,
    ) -> Option<Self> {
        use crate::services::turn_orchestrator::native_settlement::EffectStep;
        if claim.step() != EffectStep::Projection
            || claim.capture().row.as_ref() != serde_json::to_value(row).ok().as_ref()
        {
            return None;
        }
        Self::exact(row)
    }

    pub(in crate::services::discord) fn matches(&self, row: &InflightTurnState) -> bool {
        self.episode.matches_state(row)
            && row.hosted_execution_nonce.as_deref() == Some(self.execution_nonce.as_str())
            && row.updated_at == self.updated_at
            && row.save_generation == self.save_generation
    }
}

#[cfg(unix)]
pub(in crate::services::discord) async fn commit_native_receipt(
    pool: &PgPool,
    row: &InflightTurnState,
    origins: &[String],
    confirmed_at: DateTime<Utc>,
    outcome: TerminalOutcome,
) -> Result<NativeReceiptCommitted, String> {
    let provider = row
        .provider_kind()
        .ok_or("unknown native receipt provider")?;
    let committed =
        NativeReceiptCommitted::exact(row).ok_or("native receipt has no execution nonce")?;
    if row.user_msg_id == 0
        || row.channel_id == 0
        || row.turn_nonce.as_deref().is_none_or(str::is_empty)
        || row
            .terminal_receipt
            .is_some_and(|stamp| stamp.outcome != outcome)
    {
        return Err("native receipt episode or outcome mismatch".into());
    }
    let (turn_id, channel) = execution_key(row);
    let receipt = TurnReceipt {
        turn_id: &turn_id,
        channel_id: &channel,
        agent_id: None,
        provider: provider.as_str(),
        session_key: row.session_key.as_deref(),
        started_at: Some(row.started_at.as_str()),
        consumed_origin_ids: origins,
        outcome,
        confirmed_at,
    };
    record_turn_receipt(pool, &receipt)
        .await
        .map_err(|error| error.to_string())?;
    Ok(committed)
}

fn execution_key(state: &InflightTurnState) -> (String, String) {
    let turn_id = crate::db::turns::discord_turn_id(state.channel_id, state.user_msg_id);
    let channel = state.logical_channel_id.unwrap_or(state.channel_id);
    (turn_id, channel.to_string())
}

/// Publish delivery proof from the local ledger. Merged inputs require the same episode.
/// An O restart marker can close an execution without delivering its answer.
pub(in crate::services::discord) fn receipt_origins(
    state: &InflightTurnState,
    provider: &ProviderKind,
    outcome: TerminalOutcome,
) -> Vec<String> {
    let mut origins = state.input_origin_ids.clone();
    if outcome != TerminalOutcome::Completed || !is_discord_key(state.user_msg_id) {
        return origins;
    }
    let Some(ledger) = completed_turn_ledger::read_ledger(provider, state.channel_id) else {
        return origins;
    };
    let mut entries = ledger
        .entries
        .iter()
        .filter(|entry| entry.user_msg_id == state.user_msg_id)
        .peekable();
    if entries.peek().is_none() {
        return origins;
    }
    let nonce = state
        .turn_nonce
        .as_deref()
        .filter(|nonce| !nonce.is_empty());
    let mut sources = Vec::new();
    if let Some(nonce) =
        nonce.filter(|&nonce| entries.any(|entry| entry.turn_nonce.as_deref() == Some(nonce)))
    {
        sources = ledger.absorbed_by_episode(state.user_msg_id, nonce);
        sources.extend(&state.source_message_ids);
        sources.sort_unstable();
        sources.dedup();
    }
    origins.extend(delivery_origins(
        state.channel_id,
        state.user_msg_id,
        &sources,
    ));
    origins
}

pub(in crate::services::discord) fn delivery_origins(
    channel_id: u64,
    primary: u64,
    sources: &[u64],
) -> impl Iterator<Item = String> {
    std::iter::once(primary)
        .chain(sources.iter().copied().filter(move |&id| id != primary))
        .filter(|&id| is_discord_key(id))
        .map(move |id| crate::db::turns::discord_delivery_origin(channel_id, id))
}

async fn commit(pool: &PgPool, receipt: &TurnReceipt<'_>) -> bool {
    let turn_id = receipt.turn_id;
    for delay in RECORD_RETRY_DELAYS {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        match record_turn_receipt(pool, receipt).await {
            Ok(()) => return true,
            Err(error) => tracing::warn!(%error, turn_id, "turn receipt not committed"),
        }
    }
    false
}

/// Hands the origins of the execution a same-id retry continues to its receipt row before the
/// dead attempt's row can go, so the retry's own terminal settles them.
pub async fn carry_retry_origins(pool: Option<&PgPool>, state: &InflightTurnState) {
    let (Some(pool), Some(provider)) = (pool, state.provider_kind()) else {
        return;
    };
    let (turn_id, channel) = execution_key(state);
    let receipt = TurnReceipt {
        turn_id: &turn_id,
        channel_id: &channel,
        agent_id: None,
        provider: provider.as_str(),
        session_key: state.session_key.as_deref(),
        started_at: Some(state.started_at.as_str()),
        consumed_origin_ids: &state.input_origin_ids,
        outcome: TerminalOutcome::Failed,
        confirmed_at: Utc::now(),
    };
    if let Err(error) = crate::db::turns::carry_turn_origins(pool, &receipt).await {
        tracing::warn!(%error, turn_id, "retry origins not carried; cleanup will fail them");
    }
}

/// Whether a same-id retry carries this execution's origins and so owns its terminal.
pub(in crate::services::discord) async fn retry_owns(
    pool: Option<&PgPool>,
    state: &InflightTurnState,
) -> bool {
    let Some(pool) = pool.filter(|_| !state.input_origin_ids.is_empty()) else {
        return false;
    };
    let (turn_id, _) = execution_key(state);
    crate::db::turns::turn_origins_carried(pool, &turn_id, &state.input_origin_ids)
        .await
        .unwrap_or(false)
}

/// A same-id retry that will never run fails the execution whose origins it carries.
pub(in crate::services::discord) async fn retry_refused(
    pool: Option<&PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    user_msg_id: u64,
) {
    let Some(pool) = pool else {
        return;
    };
    let turn_id = format!("discord:{channel_id}:{user_msg_id}");
    if !crate::db::turns::turn_origins_carried(pool, &turn_id, &[])
        .await
        .unwrap_or(false)
    {
        return;
    }
    let channel = channel_id.to_string();
    let receipt = TurnReceipt {
        turn_id: &turn_id,
        channel_id: &channel,
        agent_id: None,
        provider: provider.as_str(),
        session_key: None,
        started_at: None,
        consumed_origin_ids: &[],
        outcome: TerminalOutcome::Failed,
        confirmed_at: Utc::now(),
    };
    commit(pool, &receipt).await;
}

/// Records the terminal before the caller removes the row. False when the row must stay: the
/// commit failed and the row still owes a receipt, marked when the mark was written.
pub async fn record_or_stamp(
    pool: Option<&PgPool>,
    state: &InflightTurnState,
    outcome: TerminalOutcome,
) -> bool {
    settle_terminal(pool, state, outcome).await.is_some()
}

/// `record_or_stamp` that also tells whether the receipt is committed in PG: None keeps the row.
pub(in crate::services::discord) async fn settle_terminal(
    pool: Option<&PgPool>,
    state: &InflightTurnState,
    outcome: TerminalOutcome,
) -> Option<bool> {
    let stamp = state.terminal_receipt.unwrap_or(TerminalReceiptStamp {
        outcome,
        confirmed_at: Utc::now(),
    });
    match commit_terminal(pool, state, stamp.outcome, stamp.confirmed_at).await {
        Some(true) => Some(true),
        None => Some(false),
        Some(false) => (!keep_marked(state, stamp)).then_some(false),
    }
}

/// After a failed commit: marks the row so it stays until its receipt is recorded. True keeps
/// the row, even unmarked when the mark cannot be written.
pub(in crate::services::discord) fn keep_marked(
    state: &InflightTurnState,
    stamp: TerminalReceiptStamp,
) -> bool {
    if state.terminal_receipt.is_some() {
        return true;
    }
    let Some(provider) = state.provider_kind().filter(|_| {
        state.owes_origin_receipt()
            || (stamp.outcome == TerminalOutcome::Completed && is_discord_key(state.user_msg_id))
    }) else {
        tracing::warn!(
            channel_id = state.channel_id,
            user_msg_id = state.user_msg_id,
            "turn receipt lost; the row owes no origin or Discord completion"
        );
        return false;
    };
    let marked = inflight::stamp_terminal_receipt_if_matches_identity(
        &provider,
        state.channel_id,
        &InflightTurnIdentity::from_state(state),
        state.turn_nonce.as_deref(),
        stamp,
    );
    if marked != GuardedSaveOutcome::Saved {
        tracing::warn!(
            channel_id = state.channel_id,
            ?marked,
            "turn receipt mark not written"
        );
    }
    true
}

async fn native_held(shared: &SharedData, state: &InflightTurnState) -> bool {
    #[cfg(unix)]
    {
        super::turn_finalizer::native_prepare::holds_row(shared, state).await
    }
    #[cfg(not(unix))]
    {
        let _ = (shared, state);
        false
    }
}

/// Commits a marked receipt. Only a row outside native custody can be cleared here.
async fn settle_marked(shared: &SharedData, state: &InflightTurnState) -> bool {
    let (Some(stamp), Some(provider)) = (state.terminal_receipt, state.provider_kind()) else {
        return false;
    };
    if !record(
        shared.pg_pool.as_ref(),
        state,
        stamp.outcome,
        stamp.confirmed_at,
    )
    .await
        || native_held(shared, state).await
    {
        return false;
    }
    matches!(
        inflight::clear_inflight_state_for_captured_episode(
            &provider,
            state.channel_id,
            &InflightTurnIdentity::from_state(state),
            state.turn_nonce.as_deref(),
        ),
        GuardedClearOutcome::Cleared | GuardedClearOutcome::Missing
    )
}

/// The next admission on a channel held by a marked row records that row and frees the channel.
pub async fn settle_marked_row(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: u64,
) -> bool {
    match inflight::load_inflight_state_read_only(provider, channel_id) {
        Some(row) if row.terminal_receipt.is_some() => settle_marked(shared, &row).await,
        _ => false,
    }
}

/// The managed rows a boot restore was handed, to settle any it removes without an ending.
pub struct BootReceipts {
    watched: Vec<InflightTurnState>,
}

/// Boot settlement before any restore branch: committed scheduled deliveries, marked rows
/// (recorded and kept out of restore, which must not revive them) and already-delivered rows.
pub async fn settle_boot(
    shared: &SharedData,
    states: Vec<InflightTurnState>,
) -> (Vec<InflightTurnState>, BootReceipts) {
    let states = inflight::removal::boot_reaper::recorded_recovery::without_recorded(states);
    let pool = shared.pg_pool.as_ref();
    for state in states
        .iter()
        .filter(|state| state.terminal_delivery_completed())
    {
        // A watcher mirror on a native-held row is no outcome; its native completion settles it.
        if native_held(shared, state).await {
            continue;
        }
        super::scheduled_turn::settle_loaded(pool, std::slice::from_ref(state)).await;
    }
    let mut kept = Vec::with_capacity(states.len());
    let mut watched = Vec::new();
    for state in states {
        if state.terminal_receipt.is_some() {
            settle_marked(shared, &state).await;
            continue;
        }
        if state.terminal_delivery_completed() {
            let outcome = body_outcome(&state.full_response);
            record(pool, &state, outcome, Utc::now()).await;
        }
        // Ordinary restore can infer work from prompt text and clear its rows.
        if native_held(shared, &state).await {
            continue;
        }
        if state.user_msg_id != 0 && !state.agy_drain() {
            watched.push(state.clone());
        }
        kept.push(state);
    }
    (kept, BootReceipts { watched })
}

impl BootReceipts {
    /// After the restore: a handed row it removed while no row of the same execution remains
    /// ended without a recorded terminal, so it failed. An earlier receipt wins over this one.
    pub(in crate::services::discord) async fn settle_cleared(
        self,
        shared: &SharedData,
        provider: &ProviderKind,
    ) {
        for row in &self.watched {
            let running = inflight::load_inflight_state_read_only(provider, row.channel_id)
                .is_some_and(|current| current.user_msg_id == row.user_msg_id);
            if !running {
                record(
                    shared.pg_pool.as_ref(),
                    row,
                    TerminalOutcome::Failed,
                    Utc::now(),
                )
                .await;
            }
        }
    }
}

/// The terminal of a row a finalizer claim removes, decided by the finalize's own event.
#[derive(Clone, Copy)]
enum FinalizerOutcome {
    Body,
    Fixed(TerminalOutcome),
}

/// Whether a finalizer claim removes the row, and the terminal it commits first.
pub(in crate::services::discord) struct FinalizerClear {
    clear: bool,
    outcome: Option<FinalizerOutcome>,
}

impl FinalizerClear {
    pub(in crate::services::discord) fn new(event: &TerminalEvent, ctx: FinalizeContext) -> Self {
        let outcome = match event {
            TerminalEvent::Complete => FinalizerOutcome::Body,
            TerminalEvent::RelayMiss => FinalizerOutcome::Fixed(TerminalOutcome::Empty),
            // A backstop cancel settles a turn whose host was proven gone, not a user stop.
            TerminalEvent::Cancel if ctx.is_backstop_reconcile_path() => {
                FinalizerOutcome::Fixed(TerminalOutcome::Failed)
            }
            TerminalEvent::Cancel => FinalizerOutcome::Fixed(TerminalOutcome::Cancelled),
            TerminalEvent::GateTimeout { .. } | TerminalEvent::OperatorRelease(_) => {
                FinalizerOutcome::Fixed(TerminalOutcome::Failed)
            }
            // The terminated host, which the Herdr census keeps unnamed here, ends as a stop.
            #[cfg(unix)]
            other if other.is_mute_settlement() => {
                FinalizerOutcome::Fixed(TerminalOutcome::Cancelled)
            }
            #[cfg(unix)]
            _ => FinalizerOutcome::Fixed(TerminalOutcome::Failed),
        };
        Self {
            clear: ctx.clear_inflight,
            outcome: Some(outcome),
        }
    }

    /// Commits the terminal of the row this claim is about to remove; false keeps it marked.
    pub(in crate::services::discord) async fn record_before_clear(
        &self,
        shared: &SharedData,
        row: &InflightTurnState,
    ) -> bool {
        let outcome = match self.outcome {
            // A claim with no terminal of its own never removes a row still owed its receipt.
            None => return row.terminal_receipt.is_none(),
            Some(FinalizerOutcome::Body) => body_outcome(&row.full_response),
            Some(FinalizerOutcome::Fixed(outcome)) => outcome,
        };
        record_or_stamp(shared.pg_pool.as_ref(), row, outcome).await
    }
}

/// A finalizer claim's removal request: a plain flag, or one carrying the terminal to commit.
pub(in crate::services::discord) trait ClaimClear {
    fn split(self) -> (bool, FinalizerClear);
}

impl ClaimClear for bool {
    fn split(self) -> (bool, FinalizerClear) {
        (
            self,
            FinalizerClear {
                clear: self,
                outcome: None,
            },
        )
    }
}

impl ClaimClear for FinalizerClear {
    fn split(self) -> (bool, FinalizerClear) {
        (self.clear, self)
    }
}

/// A forced stop that removes the row cancelled the execution; that receipt commits first. A
/// `judged` token binds it to the row of the same episode nonce.
pub async fn stopped(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    policy: crate::domain::tmux_cleanup::TmuxCleanupPolicy,
    judged: Option<&crate::services::provider::CancelToken>,
) {
    if !policy.should_clear_inflight() {
        return;
    }
    let row = inflight::load_inflight_state_read_only(provider, channel_id.get())
        .filter(|row| judged.is_none_or(|token| row.turn_nonce.as_deref() == token.turn_nonce()));
    if let Some(row) = row {
        let outcome = TerminalOutcome::Cancelled;
        record(shared.pg_pool.as_ref(), &row, outcome, Utc::now()).await;
    }
}

/// A dead pane ends the pinned turn its row still names: cancelled when the death followed a
/// stop, else failed. `stopped` is the watcher's own death judgment, which consumed the stop.
pub(in crate::services::discord) async fn pane_dead(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_session_name: &str,
    pinned: Option<&InflightTurnIdentity>,
    stopped: Option<bool>,
) -> bool {
    let Some(row) = inflight::load_inflight_state_read_only(provider, channel_id.get()) else {
        return true;
    };
    let pinned_row = pinned.is_some_and(|identity| identity.matches_state(&row))
        && row.tmux_session_name.as_deref() == Some(tmux_session_name);
    // A planned restart or rebind keeps its row through the clear, so it ends nothing here.
    if !pinned_row || row.restart_mode.is_some() || row.rebind_origin {
        return true;
    }
    #[cfg(unix)]
    let stopped = stopped.unwrap_or_else(|| {
        let start = row.turn_start_offset.unwrap_or(0);
        super::tmux::recent_turn_stop_for_watcher_range(channel_id, tmux_session_name, start)
            .is_some()
    });
    // No tmux stop record exists off unix, so a death without the watcher's judgment failed.
    #[cfg(not(unix))]
    let stopped = stopped.unwrap_or(false);
    let outcome = if stopped {
        TerminalOutcome::Cancelled
    } else {
        TerminalOutcome::Failed
    };
    record_or_stamp(shared.pg_pool.as_ref(), &row, outcome).await
}

/// A refused bridge entry fails its execution only when the row is still solely this turn's; a
/// row another turn, a restart marker or a watcher holds is that owner's to settle.
pub(in crate::services::discord) async fn entry_aborted(
    shared: &SharedData,
    channel_id: ChannelId,
    turn_nonce: Option<&str>,
) {
    let Some(row) = inflight::load_inflight_state_read_only(&shared.provider, channel_id.get())
    else {
        return;
    };
    let own = turn_nonce.is_some_and(|nonce| !nonce.is_empty())
        && row.owned_by_turn_nonce(turn_nonce)
        && row.restart_mode.is_none()
        && !row.rebind_origin
        && inflight::StreamRelayAuthority::from_state(&row).bridge_owns_relay();
    if own {
        record_or_stamp(shared.pg_pool.as_ref(), &row, TerminalOutcome::Failed).await;
    }
}

/// Removed inputs' owed receipts settle in the queue layer that also settles a forced purge.
pub use crate::services::queue::settle_v2_drops;
