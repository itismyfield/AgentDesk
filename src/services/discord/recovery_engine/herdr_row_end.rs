//! A prior process's path-less Herdr row ends once its provider is seen idle or its execution gone,
//! and a live turn's once its execution is gone. Every unclear read leaves the row as it was, and
//! says which gate left it.

use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::sync::LazyLock;
use std::sync::atomic::Ordering;
use std::time::Duration;

use adk_failure_policy::{Failure, RetryBudget, resolve};

use chrono::{DateTime, Utc};

use super::herdr_before_start_restart::herdr_turn_held;
use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::db::dispatched_sessions::hosted_execution::{
    self as hosted, HostedExecution, HostedLookup, HostedLookupKey, HostedObservation,
    HostedRecord, HostedState,
};
use crate::domain::lifecycle::InflightRestartMode;
use crate::services::agent_protocol::NativeTerminalKind;
use crate::services::claude::herdr_turn::{HoldRelease, Terminal, TurnOutput, release_hold};
use crate::services::claude_tui::host_input::{HostCapture, HostInputOutcome, InputTarget};
use crate::services::claude_tui::source_verify::{
    Observation, PinJudgment, judge_pin, observe_open_transcript,
};
use crate::services::discord::herdr_terminate::{ExecutionEnd, execution_end, retire_confirmed};
use crate::services::provider::session_probe::SessionLiveness;
use crate::services::session_host::{
    HerdrPaneView, HerdrTarget, PaneProvider, PaneReading, herdr_endpoints,
};
use crate::services::tui_prompt_dedupe::binding_events::{
    BindingTarget, SourceId, binding_events_since,
};
use outcome::{Outcome, Settle};

fn runtime_root() -> Result<std::path::PathBuf, &'static str> {
    crate::config::runtime_root().ok_or("runtime_root_unavailable")
}

/// Boot restore keeps a held turn, and a row this leaf ends later, off the wrapper path.
pub(super) fn held_at_restore(
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
) -> bool {
    if herdr_turn_held(provider, state) {
        return true;
    }
    let current = super::runtime_store::process_generation();
    let restarted = target(provider, state, current);
    if restarted {
        tracing::info!(
            channel_id = state.channel_id,
            "recovery left a restarted Herdr row to its end pass"
        );
    }
    restarted
}

/// A prior process's Herdr row with no path, kind, receipt, planned hand-off or other owner.
fn target(provider: &ProviderKind, state: &inflight::InflightTurnState, current: u64) -> bool {
    hosted_provider(provider)
        && state.channel_id != 0
        && !inflight::row_is_current_generation(state, current)
        && state
            .turn_nonce
            .as_deref()
            .is_some_and(|nonce| !nonce.is_empty())
        && state.tui_terminal_kind.is_none()
        && state.herdr_before_start_stop.is_none()
        && state.output_path.as_deref().is_none_or(str::is_empty)
        && state.restart_mode != Some(InflightRestartMode::HotSwapHandoff)
        && !state.rebind_origin
        && !state.replay_rerun_blocked()
        && !state.runtime_kind_unknown_on_disk
        && !(state.runtime_kind.is_none() && state.version > inflight::inflight_state_version())
        && recovery_tmux_session_name(provider, state)
            .is_some_and(|name| super::turn_stop::herdr_marked(&name))
        && !inflight::before_start_receipt_present(provider, state.channel_id)
}

/// Claude, and Codex while its Herdr switch is on.
fn hosted_provider(provider: &ProviderKind) -> bool {
    match provider {
        ProviderKind::Claude => true,
        ProviderKind::Codex => crate::services::turn_host::herdr_turn_switched_on_for(provider),
        _ => false,
    }
}

/// Channels whose row an end task is reading now, with the phase it is in.
static ENDING: LazyLock<std::sync::Mutex<HashMap<(String, u64), diagnostics::Phase>>> =
    LazyLock::new(Default::default);

struct Ending((String, u64));

impl Ending {
    /// Claims the channel for one end task; `None` while another task reads it.
    fn claim(provider: &ProviderKind, channel: u64) -> Option<Self> {
        let key = (provider.as_str().to_owned(), channel);
        let mut ending = ENDING.lock().unwrap_or_else(|e| e.into_inner());
        if ending.contains_key(&key) {
            return None;
        }
        ending.insert(key.clone(), diagnostics::Phase::start());
        Some(Self(key))
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        ENDING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// Starts one end task per target row no task is reading; the pass itself never waits on one.
pub async fn row_end_pass(shared: &Arc<SharedData>, provider: &ProviderKind) {
    if !shared.restart.reconcile_done.load(Ordering::Acquire) {
        return;
    }
    let current = shared.restart.current_generation;
    for row in inflight::load_inflight_states(provider) {
        let live = live::live_target(provider, &row, current).is_some();
        if !(live || target(provider, &row, current)) {
            continue;
        }
        let Some(ending) = Ending::claim(provider, row.channel_id) else {
            if !live {
                diagnostics::ending_busy(provider, &row);
            }
            continue;
        };
        let (shared, provider) = (shared.clone(), provider.clone());
        super::task_supervisor::spawn_observed("herdr_row_end", async move {
            let _ending = ending;
            #[cfg(any(test, feature = "test-support"))]
            let channel = row.channel_id;
            match live {
                true => _ = live::end_live(&shared, &provider, row).await,
                false => end_row(&shared, &provider, row).await,
            }
            #[cfg(any(test, feature = "test-support"))]
            {
                drop(_ending);
                row_end_hook_tests::pass_finished(channel).await;
            }
        });
    }
}

/// Who asks for an end: a queued input, which may start the channel's server, or a sweep that
/// only reads the row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowEndAsk {
    Input,
    Sweep,
}

/// Asks for the channel's end task at once, as a hold on its queue found the row: the task waits
/// for the asker's transition to drop, then reads the row as a pass would. An input's task first
/// waits for the channel's server, before the transition lock.
pub fn request_row_end(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    ask: RowEndAsk,
) {
    let current = shared.restart.current_generation;
    let picked = inflight::legacy_channel_state(provider, channel.get());
    let Some(picked) = picked.filter(|row| target(provider, row, current)) else {
        return;
    };
    let Some(ending) = Ending::claim(provider, channel.get()) else {
        return;
    };
    let (shared, provider) = (shared.clone(), provider.clone());
    super::task_supervisor::spawn_observed("herdr_row_end_request", async move {
        let _ending = ending;
        if ask == RowEndAsk::Input {
            super::herdr_server_replaced::ensure_server(&shared, channel.get()).await;
        }
        if let Some(transition) =
            row_end_transition(&shared, &provider, channel, Duration::from_secs(15)).await
        {
            end_locked(&shared, &provider, picked, transition).await;
        }
    });
}

async fn row_end_transition(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    cap: Duration,
) -> Option<tokio::sync::OwnedMutexGuard<()>> {
    let transition = shared.session_transition_locks.lock(channel).lock_owned();
    match tokio::time::timeout(cap, transition).await {
        Ok(guard) => Some(guard),
        Err(_) => {
            resolve(
                Failure::Transient(RetryBudget::Time { elapsed: cap, cap }),
                |alarm| {
                    tracing::warn!(
                        provider = provider.as_str(),
                        channel_id = channel.get(),
                        ?alarm,
                        "Herdr row end transition wait exhausted; retaining custody"
                    )
                },
            );
            None
        }
    }
}

/// Why an end left the row this time, as its diagnostics name the gate.
type Held = &'static str;

/// What the end found: I's idle provider or E's ended execution, and the input's own turn.
struct Seen {
    idle: bool,
    outcome: Outcome,
    nonce: String,
    logical: String,
    /// The live execution an E retires.
    retire: Option<(HostedObservation, HostedExecution)>,
}

async fn end_row(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    picked: inflight::InflightTurnState,
) {
    let channel = ChannelId::new(picked.channel_id);
    // A held transition is another owner's turn change; the next pass reads the row again.
    match shared
        .session_transition_locks
        .lock(channel)
        .try_lock_owned()
    {
        Ok(transition) => end_locked(shared, provider, picked, transition).await,
        Err(_) => diagnostics::held(provider, &picked, "transition_busy"),
    }
}

async fn end_locked(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    picked: inflight::InflightTurnState,
    transition: tokio::sync::OwnedMutexGuard<()>,
) {
    if let Err(reason) = settle_row(shared, provider, &picked, transition).await
        && (reason != "composer_busy" || *provider != ProviderKind::Codex)
    {
        diagnostics::held(provider, &picked, reason);
    }
}

async fn settle_row(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    picked: &inflight::InflightTurnState,
    transition: tokio::sync::OwnedMutexGuard<()>,
) -> Result<(), Held> {
    let channel = ChannelId::new(picked.channel_id);
    let current = shared.restart.current_generation;
    let row = match inflight::legacy_channel_state_result(provider, channel.get()) {
        Ok(Some(row)) => row,
        Ok(None) => return Err("row_missing"),
        Err(_) => return Err("row_read_error"),
    };
    if row.turn_nonce != picked.turn_nonce || row.save_generation != picked.save_generation {
        return Err("fresh_mismatch");
    }
    if !target(provider, &row, current) {
        return Err("cleanup_owner_changed");
    }
    // A prior process's turn has no actor here; one present now is another turn's.
    actor_absent(shared, provider, channel, &row).await?;
    let pool = shared.pg_pool.as_ref().ok_or("pool_unavailable")?;
    diagnostics::phase(provider, channel.get(), "observe");
    let seen = observe(pool, &shared.token_hash, provider, &row).await?;
    let o_owned = o_owns_output(&row).ok_or("o_owner_unreadable")?;
    let settle = outcome::settle(provider, &row, &seen.outcome, seen.idle, o_owned);
    // A restart-cut O turn hands its notice to the writer durably and then ends as a silent one.
    if let Settle::Restart(intent) = &settle {
        diagnostics::phase(provider, channel.get(), "restart_notice");
        let root = runtime_root()?;
        if let Err(error) = crate::services::tui_o::store::restart_notice::record(&root, intent) {
            tracing::warn!(channel_id = row.channel_id, %error, "restart notice not recorded");
            return Err("restart_notice_unrecorded");
        }
    }
    let silent = matches!(settle, Settle::Silent | Settle::Restart(_));
    let http = if silent {
        None
    } else {
        let http = shared
            .serenity_http_or_token_fallback()
            .ok_or("http_unavailable")?;
        // Routing gates every write, as it gates boot restore's notice.
        diagnostics::phase(provider, channel.get(), "routing");
        if !routed(&http, shared, provider, channel, &row).await {
            return Err("routed_false");
        }
        Some(http)
    };
    diagnostics::phase(provider, channel.get(), "commit");
    commit(pool, &seen).await?;
    if !seen.idle {
        seal_ended_native(shared, provider, channel, &seen.logical, &seen.nonce).await;
    }
    let mut cleanup_card = silent;
    if let Some(http) = http {
        diagnostics::phase(provider, channel.get(), "notice");
        let outcome = notice(&http, shared, provider, &row, settle).await;
        cleanup_card = outcome == RecoveryRelayOutcome::NoticeOnly;
        if !outcome.delivered() && !cleanup_card {
            kept(&row, "notice not delivered");
            return Err("notice_not_delivered");
        }
    }
    let report = (shared.runtime_ports.load_restart_report)(provider, &row).report;
    #[cfg(any(test, feature = "test-support"))]
    row_end_hook_tests::hook("before_clear").await;
    if o_owned {
        super::super::outbound::completed_turn_ledger::o_pending::capture(provider, &row).await;
    }
    diagnostics::phase(provider, channel.get(), "clear");
    let (snapshot, owner) = (row.clone(), provider.clone());
    let clear = move || snapshot.clear_restarted_pathless_row(&owner, current, silent);
    let cleared = tokio::task::spawn_blocking(clear).await;
    if !matches!(cleared, Ok(inflight::GuardedClearOutcome::Cleared)) {
        kept(&row, "the fresh row is not this turn");
        return Err("clear_rejected");
    }
    (shared.runtime_ports.clear_loaded_restart_report)(report.as_ref());
    diagnostics::settled(provider, &row);
    drop(transition);
    let notice = super::super::queue_io::input_owner::closed::closed;
    notice(shared, provider, channel, "herdr_row_end");
    if cleanup_card {
        placeholder::spawn_cleanup(shared, provider, &row);
    }
    Ok(())
}

fn kept(row: &inflight::InflightTurnState, why: &str) {
    tracing::warn!(
        channel_id = row.channel_id,
        why,
        "herdr row end kept the row"
    );
}

/// Whether O owns the row channel's output, for the kind the row recorded; `None` when unread.
fn o_owns_output(row: &inflight::InflightTurnState) -> Option<bool> {
    let peek = crate::services::tui_o::cutover::peek_o_owns_tui_output_for_channel;
    peek(row.channel_id, row.runtime_kind).ok()
}

/// The recovery notice, or the neutral one through transport alone: on the turn's own card, else as
/// a new message once that card is gone.
async fn notice(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    settle: Settle,
) -> RecoveryRelayOutcome {
    let text = match settle {
        Settle::Notice(text) => {
            if text.is_empty() {
                return RecoveryRelayOutcome::NoticeOnly;
            }
            return relay_recovery_body_notice(http, shared, provider, row, &text).await;
        }
        Settle::Neutral(text) => text,
        Settle::Silent | Settle::Restart(_) => return RecoveryRelayOutcome::Delivered,
    };
    relay_neutral_notice(http, shared, row, &text).await
}

pub(super) async fn relay_neutral_notice(
    http: &serenity::Http,
    shared: &SharedData,
    row: &inflight::InflightTurnState,
    text: &str,
) -> RecoveryRelayOutcome {
    use crate::services::discord::outbound::confirmation::send_terminal_notice_http_once;

    let Some(channel) = inflight::opt_channel_id(row.channel_id) else {
        return RecoveryRelayOutcome::TransientFailure;
    };
    let failed = || {
        recovery_paths::shared::escalate_transient_relay_outcome_with_probe(
            RecoveryRelayOutcome::TransientFailure,
            || recovery_paths::restart::probe_channel_liveness(http, channel),
        )
    };
    if let Some(card) = inflight::opt_message_id(row.current_msg_id) {
        footer_view_reconciler::note_footer_suppressed_for_message_takeover(channel, card);
        rate_limit_wait(shared, channel).await;
        match http::edit_channel_message(http, channel, card, text).await {
            Ok(_) => return RecoveryRelayOutcome::Delivered,
            Err(error) if http::is_unknown_message(&error) => {}
            Err(_) => return failed().await,
        }
    }
    let Some(intent) = row
        .provider_kind()
        .and_then(|provider| outcome::restart_intent(&provider, row))
    else {
        return RecoveryRelayOutcome::NoticeOnly;
    };
    match restart_notice::reserve(intent).await {
        Ok(true) => {}
        Ok(false) => return RecoveryRelayOutcome::NoticeOnly,
        Err(()) => return RecoveryRelayOutcome::TransientFailure,
    }
    match send_terminal_notice_http_once(http, shared, channel, text).await {
        Ok(_) => RecoveryRelayOutcome::Delivered,
        Err(_) => failed().await,
    }
}

/// Neither the channel's mailbox holds a turn nor a live Herdr turn holds this row's nonce.
async fn actor_absent(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    row: &inflight::InflightTurnState,
) -> Result<(), Held> {
    if let Some(mailbox) = shared.mailbox_peek(channel)
        && !matches!(mailbox.cancel_token().await, Ok(None))
    {
        return Err("actor_mailbox");
    }
    let nonce = row.turn_nonce.as_deref().unwrap_or_default();
    let logical = recovery_tmux_session_name(provider, row).ok_or("actor_unresolved")?;
    let indexed = crate::services::provider::cancel_token_claude_interrupt::herdr_turn_indexed;
    match indexed(&logical, nonce) {
        true => Err("actor_herdr_index"),
        false => Ok(()),
    }
}

/// Boot restore's routing check, on the same inputs.
async fn routed(
    http: &Arc<serenity::Http>,
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    row: &inflight::InflightTurnState,
) -> bool {
    let tmux = recovery_tmux_session_name(provider, row);
    let name = row.channel_name.clone().or_else(|| {
        let (_, channel) =
            crate::services::provider::parse_provider_and_channel_from_tmux_name(tmux.as_deref()?)?;
        Some(channel)
    });
    let (allowed, provider_name) = match super::resolve_thread_parent(http, channel).await {
        Some((parent, parent_name)) => (parent, parent_name.or(name.clone())),
        None => (channel, name.clone()),
    };
    let is_dm = matches!(
        channel.to_channel(http).await,
        Ok(serenity::model::channel::Channel::Private(_))
    );
    let settings = shared.settings.read().await;
    validate_bot_channel_routing_with_provider_channel(
        &settings,
        provider,
        allowed,
        name.as_deref(),
        provider_name.as_deref(),
        is_dm,
    )
    .is_ok()
}

/// E first, then I, from reads alone; after E the input's turn is read from its source without the
/// composer.
async fn observe(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
) -> Result<Seen, Held> {
    let (observation, record) = hosted_record(pool, token_hash, provider, row).await?;
    let nonce = record.execution_nonce.clone();
    let logical = record.owner.logical_key.clone();
    let retire = match record.state {
        HostedState::Retired => None,
        _ => {
            let target = herdr_endpoints()
                .target(&record)
                .ok_or("endpoint_unavailable")?;
            match execution_end(target.clone(), record.clone()).await {
                ExecutionEnd::ProviderAlive => {
                    return Err("provider_alive_after_pane_exit");
                }
                ExecutionEnd::Ended => Some((observation, record)),
                ExecutionEnd::Unconfirmed => {
                    let outcome = idle(provider, row, &record, target, &nonce).await?;
                    return Ok(Seen {
                        idle: true,
                        outcome,
                        nonce,
                        logical,
                        retire: None,
                    });
                }
            }
        }
    };
    let source = logged_source(row.channel_id, &logical, &nonce).ok();
    let source = source.filter(|logged| same_session(row, &logged.source));
    let (kind, submitted) = (provider.clone(), submitted_at(row));
    let read = move || ended_read(&kind, source.as_ref(), submitted);
    let outcome = tokio::task::spawn_blocking(read)
        .await
        .unwrap_or(Outcome::Unknown);
    Ok(Seen {
        idle: false,
        outcome,
        nonce,
        logical,
        retire,
    })
}

/// I on the execution `record` pins.
async fn idle(
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    record: &HostedExecution,
    target: HerdrTarget,
    nonce: &str,
) -> Result<Outcome, Held> {
    let view = herdr_endpoints()
        .view(record)
        .ok_or("endpoint_unavailable")?;
    let source = logged_source(row.channel_id, &record.owner.logical_key, nonce)?.source;
    if !same_session(row, &source) {
        return Err("session_mismatch");
    }
    let expected = record.expected.clone().ok_or("execution_unpinned")?;
    let (kind, submitted) = (provider.clone(), submitted_at(row));
    let row = row.clone();
    let read = move || idle_read(&kind, &row, &view, &target, &expected, &source, submitted);
    tokio::task::spawn_blocking(read)
        .await
        .map_err(|_| "source_unreadable")?
}

fn same_session(row: &inflight::InflightTurnState, source: &SourceId) -> bool {
    (row.session_id.as_deref()).is_none_or(|id| id == source.session_id)
}

fn submitted_at(row: &inflight::InflightTurnState) -> Option<chrono::DateTime<chrono::Utc>> {
    inflight::parse_started_at_unix(&row.started_at)
        .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
}

/// After E: the input's turn as the logged source shows it; only a Claude transcript with the
/// input's time can name it.
fn ended_read(
    provider: &ProviderKind,
    logged: Option<&LoggedSource>,
    submitted: Option<chrono::DateTime<chrono::Utc>>,
) -> Outcome {
    use crate::services::claude::herdr_turn::ended_turn_read;
    let read = || {
        let (logged, submitted) = (logged?, submitted?);
        if *provider != ProviderKind::Claude {
            return None;
        }
        let source = &logged.source;
        let mut file = std::fs::File::open(&source.path).ok()?;
        let meta = file.metadata().ok()?;
        if (meta.dev(), meta.ino()) != (source.dev, source.ino) {
            let opened = observe_open_transcript(&file);
            let judgment = judge_pin(
                Some(source),
                Some(logged.committed_at),
                &source.session_id,
                &source.path,
                Observation::Opened(opened.as_ref()),
            );
            if !matches!(judgment, PinJudgment::Verified(_)) {
                return None;
            }
        }
        Some(
            ended_turn_read(&mut file, submitted, meta.len())
                .ok()?
                .into(),
        )
    };
    read().unwrap_or(Outcome::Unknown)
}

/// Retires an E's execution by CAS, then releases the execution's input hold.
async fn commit(pool: &sqlx::PgPool, seen: &Seen) -> Result<(), Held> {
    if let Some((observation, record)) = &seen.retire {
        #[cfg(any(test, feature = "test-support"))]
        row_end_hook_tests::hook("before_retire").await;
        let retired = retire_confirmed(pool, observation, record).await;
        retired.map_err(|_| "retire_cas_failed")?;
    }
    match release_hold(&seen.nonce) {
        HoldRelease::Released => Ok(()),
        HoldRelease::NotDurable(_) => Err("hold_not_durable"),
        HoldRelease::Kept(_) => Err("hold_kept"),
    }
}

async fn seal_ended_native(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
    nonce: &str,
) {
    if *provider == ProviderKind::Claude
        && let Some(owners) = shared.restart.native_channel_owners.get()
        && let Err(error) = owners.seal_execution(channel.get(), logical, nonce).await
    {
        tracing::warn!(channel_id = channel.get(), %error, "native source closure remains unconfirmed");
    }
}

/// The channel's hosted record, pinned to the row's logical session and recorded execution.
async fn hosted_record(
    pool: &sqlx::PgPool,
    token_hash: &str,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
) -> Result<(HostedObservation, HostedExecution), Held> {
    let channel = row.channel_id.to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: token_hash,
        channel_id: &channel,
    };
    let key = HostedLookupKey::Canonical {
        provider: provider.as_str(),
        identity,
    };
    let HostedLookup::Found(found) = hosted::load_hosted_execution_pg(pool, key).await else {
        return Err("hosted_unavailable");
    };
    let HostedRecord::Known(record) = found.record.clone() else {
        return Err("hosted_unavailable");
    };
    let pinned = recovery_tmux_session_name(provider, row).as_deref()
        == Some(record.owner.logical_key.as_str())
        && (row.hosted_execution_nonce.as_ref())
            .is_none_or(|nonce| *nonce == record.execution_nonce)
        && row
            .hosted_record_id
            .is_none_or(|id| id == found.session_id());
    pinned
        .then_some((found, record))
        .ok_or("execution_unpinned")
}

struct LoggedSource {
    source: SourceId,
    committed_at: DateTime<Utc>,
}

/// The pane's latest logged source and the time the same execution committed its binding.
fn logged_source(channel: u64, logical: &str, nonce: &str) -> Result<LoggedSource, Held> {
    let events = binding_events_since(channel, 0).map_err(|_| "source_unreadable")?;
    let last = events
        .into_iter()
        .filter(|event| event.tmux_session == logical)
        .filter(|event| !matches!(event.new, BindingTarget::Rejected { .. }))
        .last()
        .ok_or("source_none")?;
    if last.execution_nonce.as_deref() != Some(nonce) {
        return Err("source_nonce_mismatch");
    }
    match last.new {
        BindingTarget::Source(source) | BindingTarget::Resolved { source, .. } => {
            Ok(LoggedSource {
                source,
                committed_at: last.committed_at,
            })
        }
        _ => Err("source_pending"),
    }
}

/// I on one execution read before and after: its own provider runs, the composer is ready with no
/// draft or modal, and the source's last turn closed; then the input's own turn as it reads.
fn idle_read(
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    view: &HerdrPaneView,
    target: &HerdrTarget,
    expected: &hosted::ExpectedExecution,
    source: &SourceId,
    submitted: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Outcome, Held> {
    let before = view.read_execution();
    let PaneReading::Present {
        root,
        provider: PaneProvider::Execution(running),
    } = &before
    else {
        return Err("exec_changed");
    };
    if *root != expected.root || *running != expected.provider_process {
        return Err("exec_changed");
    }
    if *provider == ProviderKind::Codex {
        return codex_idle_read(row, view, target, source, &before);
    }
    if *provider != ProviderKind::Claude {
        return Err("composer_unreadable");
    }
    let input = InputTarget::Herdr(target.clone());
    let capture = HostCapture::Complete(target.capture(-80).ok_or("composer_unreadable")?);
    let classify = crate::services::claude_tui::host_input::classify;
    match classify(&input, SessionLiveness::Alive, &capture) {
        HostInputOutcome::ReadySameExecution => {}
        HostInputOutcome::Busy => return Err("composer_busy"),
        HostInputOutcome::PersistentDraft => return Err("composer_draft"),
        _ => return Err("composer_unreadable"),
    }
    let mut file = std::fs::File::open(&source.path).map_err(|_| "source_unreadable")?;
    let meta = file.metadata().map_err(|_| "source_unreadable")?;
    if (meta.dev(), meta.ino()) != (source.dev, source.ino) {
        return Err("file_identity");
    }
    let read = crate::services::claude::herdr_turn::closed_turn_read;
    let outcome = read(&mut file, submitted, meta.len())
        .ok_or("transcript_open")?
        .map_or(Outcome::Unknown, Outcome::from);
    match view.read_execution() == before {
        true => Ok(outcome),
        false => Err("exec_changed"),
    }
}

fn codex_idle_read(
    row: &inflight::InflightTurnState,
    view: &HerdrPaneView,
    target: &HerdrTarget,
    source: &SourceId,
    before: &PaneReading,
) -> Result<Outcome, Held> {
    use crate::services::codex_tui::input::{self as codex, ComposerContent};

    let screen = target.capture_ansi(-80).ok_or("composer_unreadable")?;
    let content = codex::active_composer_content_in_pane(&screen);
    if content == ComposerContent::Draft {
        return Err("composer_draft");
    }
    if content == ComposerContent::Unread {
        let evidence = codex::boxed_composer_evidence(&screen);
        if !evidence.empty_ready {
            diagnostics::codex_composer_busy(
                row,
                if evidence.boxed {
                    "boxed"
                } else {
                    "unrecognized"
                },
                evidence.active,
                evidence.modal,
                evidence.draft,
                || {
                    let rollout = codex_idle_rollout(source);
                    let same_execution = &view.read_execution() == before;
                    (same_execution, rollout.err().unwrap_or("closed_stable"))
                },
            );
            return Err("composer_busy");
        }
    }
    let rollout = codex_idle_rollout(source);
    if &view.read_execution() != before {
        return Err("exec_changed");
    }
    rollout?;
    Ok(Outcome::Unknown)
}

fn codex_idle_rollout(source: &SourceId) -> Result<(), Held> {
    let mut file = std::fs::File::open(&source.path).map_err(|_| "source_unreadable")?;
    let meta = file.metadata().map_err(|_| "source_unreadable")?;
    if (meta.dev(), meta.ino()) != (source.dev, source.ino) {
        return Err("file_identity");
    }
    let closed = codex_last_turn_closed(&mut file, meta.len()).ok_or("source_unreadable")?;
    let fresh = std::fs::metadata(&source.path).map_err(|_| "source_unreadable")?;
    if (fresh.dev(), fresh.ino()) != (source.dev, source.ino) {
        return Err("file_identity");
    }
    if !closed
        || (fresh.len(), fresh.mtime(), fresh.mtime_nsec())
            != (meta.len(), meta.mtime(), meta.mtime_nsec())
    {
        return Err("transcript_open");
    }
    Ok(())
}

/// A completed turn's reply: its explicit result, else its streamed text composed as the live bridge
/// composes it, with one paragraph break at each tool use.
fn turn_body(turn: Option<Terminal>) -> Option<String> {
    use crate::services::discord::semantic_boundaries::{
        semantic_chunk_separator_needed, text_ends_inside_open_code_fence,
    };
    let turn = turn.filter(|turn| turn.kind == NativeTerminalKind::Completed)?;
    if !turn.result.trim().is_empty() {
        return Some(turn.result);
    }
    let mut body = String::new();
    for part in turn.output.iter() {
        match part {
            TurnOutput::Tool if !body.is_empty() => {
                body.truncate(body.trim_end().len());
                body.push_str("\n\n");
            }
            TurnOutput::Tool => {}
            TurnOutput::Text(text)
                if body.ends_with("\n\n") && !text_ends_inside_open_code_fence(&body) =>
            {
                body.push_str(text.trim_start_matches('\n'));
            }
            TurnOutput::Text(text) => {
                if semantic_chunk_separator_needed(&body, text) {
                    body.push_str("\n\n");
                }
                body.push_str(text);
            }
        }
    }
    (!body.trim().is_empty()).then_some(body)
}

/// The rollout's latest started turn has its own completion or abort and no input after it; a torn
/// tail is a record still being written.
fn codex_last_turn_closed(file: &mut std::fs::File, len: u64) -> Option<bool> {
    use crate::services::agent_protocol::{codex_payload_turn_id, same_codex_turn};
    let mut bytes = Vec::new();
    file.take(len).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != len {
        return Some(false);
    }
    let tail = bytes
        .rsplit(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    if !tail.trim_ascii().is_empty() {
        return Some(false);
    }
    let (mut started, mut closed) = (None::<String>, false);
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.trim_ascii().is_empty() {
            continue;
        }
        let json: serde_json::Value = serde_json::from_slice(line).ok()?;
        if json["type"] != "event_msg" {
            continue;
        }
        let turn = codex_payload_turn_id(&json["payload"]).map(str::to_owned);
        match json["payload"]["type"].as_str() {
            Some("task_started") => (started, closed) = (turn, false),
            Some("task_complete" | "turn_aborted") => {
                if same_codex_turn(started.as_deref(), turn.as_deref()) {
                    (started, closed) = (None, true);
                }
            }
            Some("user_message") => closed = false,
            _ => {}
        }
    }
    Some(closed)
}

#[path = "herdr_row_end/diagnostics.rs"]
pub(in crate::services::discord) mod diagnostics;
#[path = "herdr_row_end_live.rs"]
mod live;
#[path = "herdr_row_end/outcome.rs"]
mod outcome;
#[path = "herdr_row_end/owner.rs"]
pub mod owner;
#[path = "herdr_row_end/placeholder.rs"]
mod placeholder;

#[cfg(test)]
#[path = "herdr_row_end_tests.rs"]
pub(in crate::services::discord) mod tests;

#[cfg(any(test, feature = "test-support"))]
#[path = "herdr_row_end_hook_test_support.rs"]
pub mod row_end_hook_tests;
