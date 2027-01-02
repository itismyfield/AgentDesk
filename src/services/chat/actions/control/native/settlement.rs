use crate::services::chat::actions::control::clear_teardown::clear_end_record::record_hosted_clear;
use crate::services::chat::host_defer_gate::host_decision_of;
use std::sync::Arc;

use crate::db::dispatched_sessions::hosted_execution::{
    HostedLookup,
    record::{HostedExecution, HostedRecord, HostedState},
};
use crate::db::dispatched_sessions::rotation_selector::capture_selector_pg;
use crate::domain::ids::ChannelId;
use crate::domain::provider::ProviderKind;
use crate::services::chat::{
    finish::{
        TurnKey,
        active_supply::{cancel_captured, canonical_host, recover_ended},
        cleanup::schedule_input_reaction,
        native_effects::NativeEffectPorts,
    },
    native_owners::ChannelOwner,
    previous_provider_session::for_hosted_execution,
    state::SharedData,
};
use crate::services::codex_tui::execution_end::hosted as codex_end;
use crate::services::session_host::{
    HostLiveness, hosted_run::HostedRun, registry::CoreExecution, surface_policy::uses_relay,
    thread_host,
};
use crate::services::turn_orchestrator::native_settlement::{
    AttemptPhase, Attribution, ChannelStore, ClearAck, ClearEpisode, ClearEvent, ClearFence,
    ClearHostResult, ClearHostTarget, ClearProgress, ClearTargets, Control, SelectorExpectation,
    SelectorResult,
};
use tracing::warn;

use super::super::clear_audit::ClearAudit;

impl crate::services::chat::native_owners::ChannelOwners {
    pub(in crate::services::chat) async fn confirm_ended_host(
        &self,
        shared: &Arc<SharedData>,
        channel: ChannelId,
        owner: &ChannelOwner,
        request: uuid::Uuid,
        host: ClearHostTarget,
    ) -> Result<(), String> {
        if !self.clear_ready {
            return Err("native clear port unavailable".into());
        }
        commit_verified_clear_host(
            shared,
            channel,
            owner,
            request,
            ClearHostResult::ExactEnd(Box::new(host)),
        )
        .await
    }
}

impl SharedData {
    pub async fn resume_clear(self: &Arc<Self>, channel: ChannelId) {
        if self
            .restart
            .native_channel_owners
            .get()
            .is_some_and(|owners| owners.clear_ready)
        {
            let _ = route_clear(self, &self.provider, channel, true, None).await;
        }
    }
}

pub(in super::super) async fn pending_child(
    lookup: HostedLookup,
    channel: ChannelId,
    idle: bool,
) -> anyhow::Result<bool> {
    let HostedLookup::Found(row) = lookup else {
        return Ok(false);
    };
    let HostedRecord::Known(host) = row.record else {
        return Ok(false);
    };
    if host.state != HostedState::Bound
        || host.is_recorded()
        || host.external().is_some()
        || host.owner.provider != "claude"
        || host.owner.channel_id != channel.get().to_string()
    {
        return Ok(false);
    }
    terminal_works(host, channel, idle).await
}

pub(in crate::services::chat) async fn terminal_works(
    host: Box<HostedExecution>,
    channel: ChannelId,
    idle: bool,
) -> anyhow::Result<bool> {
    Ok(tokio::task::spawn_blocking(move || {
        if crate::services::claude_tui::activity::pending_child(
            &host.owner.logical_key,
            channel.get(),
            &host.execution_nonce,
        ) {
            return Ok(true);
        }
        if idle && let Some(run) = CoreExecution::of(&host) {
            return run.has_command_session();
        }
        Ok(false)
    })
    .await??)
}

pub(in super::super) async fn route_clear(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    existing_only: bool,
    audit: Option<&mut ClearAudit<'_>>,
) -> Option<Result<ClearProgress, String>> {
    crate::services::agy_acp::dialect::Dialect::named(provider.as_str())?;
    let local = !existing_only && !uses_relay(provider, channel.get());
    let hosted = local
        && *provider == ProviderKind::Claude
        && crate::services::tui_o::writer::host::process_readiness().is_hosted(channel.get())
        && host_decision_of(shared, provider, channel.get())
            .await
            .endpoint()
            .is_some();
    let Some(owners) = shared.restart.native_channel_owners.get() else {
        return hosted.then(|| Err("native channel owner not active".into()));
    };
    let pending = if local && let Some(pool) = &shared.pg_pool {
        match canonical_host(shared, pool, channel).await {
            HostedLookup::Found(row) => match row.record {
                HostedRecord::Known(host) if pending_window(&host) => Some(host.execution_nonce),
                _ => None,
            },
            HostedLookup::Missing => None,
            _ => return Some(Err("native clear selector read unconfirmed".into())),
        }
    } else {
        None
    };
    let hosted = hosted || pending.is_some();
    let owner = match if hosted {
        owners.channel(channel.get()).await.map(Some)
    } else {
        owners.existing(channel.get()).await
    } {
        Ok(owner) => owner?,
        Err(detail) => return Some(Err(detail)),
    };
    let _driver = if existing_only {
        owner.clear_driver.try_lock().ok()?
    } else {
        owner.clear_driver.lock().await
    };
    let relevant = {
        let state = owner.lock().await;
        let settlement = state.settlement();
        settlement
            .clear_fence()
            .is_some_and(|clear| !clear.confirmed())
            || local
                && (hosted
                    || settlement.attempts().any(|(_, attempt)| {
                        attempt.attribution.is_some() && attempt.phase.awaits_native_clear()
                    }))
    };
    if !relevant {
        if existing_only {
            return None;
        }
        let mailbox = shared.mailbox(channel);
        let persistence = shared.queue_persistence_context(provider);
        let held = mailbox
            .v2_check_kept_file(&persistence, channel, |owner| {
                owner.recover()?;
                Ok(owner.has_native_held())
            })
            .await;
        match held {
            Ok(true) => {}
            Ok(false) => return None,
            Err(error) => return Some(Err(error)),
        }
    }
    if *provider != shared.provider {
        return Some(Err("native clear provider mismatch".into()));
    }
    let clear = async {
        let ready = prepare(shared, channel, &owner, existing_only, false).await?;
        if let Some(nonce) = pending {
            let prior = ready
                .state
                .settlement()
                .clear_fence()
                .map(ClearProgress::fence);
            let target = ready
                .fence
                .as_deref()
                .or(prior)
                .and_then(|f| f.host.as_ref());
            if target.is_none_or(|host| host.execution.execution_nonce != nonce) {
                return Err("pending execution changed before clear".into());
            }
        }
        settle(ready, audit).await
    };
    Some(Box::pin(clear).await.map_err(|failure| failure.1))
}

fn progress(store: &ChannelStore, request: uuid::Uuid) -> Result<&ClearProgress, &'static str> {
    store
        .settlement()
        .clear_fence()
        .filter(|clear| clear.fence().request == request)
        .ok_or("native clear fence changed")
}

async fn ack(store: &mut ChannelStore, ack: ClearAck) -> Result<(), String> {
    let permit = store
        .settlement()
        .clear_permit()
        .ok_or("native clear permit unavailable")?;
    store
        .commit_clear(ClearEvent::Ack(permit, ack))
        .await
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

async fn settle_episode(
    ports: NativeEffectPorts<'_>,
    owner: &ChannelOwner,
    fence: &ClearFence,
    retired: bool,
) -> Result<bool, String> {
    if let Some(episode) = &fence.episode {
        let pending = owner
            .lock()
            .await
            .settlement()
            .attempt(&episode.attempt)
            .is_some_and(|a| a.phase.unresolved());
        if pending && !retired && fence.cancel_after_host() {
            return Ok(true);
        }
        if pending {
            ports.settle_if_answered(owner, &episode.attempt).await;
            cancel_captured(owner, &episode.attempt).await?;
        }
        let mut state = owner.lock().await;
        progress(&state, fence.request)?;
        let cancelled = state
            .settlement()
            .attempt(&episode.attempt)
            .is_some_and(|a| matches!(a.phase.control(), Some(Control::Cancelled { .. })));
        if cancelled {
            ack(&mut state, ClearAck::Cancelled).await?;
        }
    }
    Ok(false)
}

fn targets_input(
    episode: Option<&ClearEpisode>,
    host: Option<&ClearHostTarget>,
    attr: &Attribution,
) -> bool {
    let target = &attr.key.attempt.target;
    episode.is_some_and(|ep| &ep.target == target)
        || host.is_some_and(|h| h.execution.holds_target(&serde_json::json!(target)))
}

pub async fn commit_verified_clear_host(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    owner: &ChannelOwner,
    request: uuid::Uuid,
    result: ClearHostResult,
) -> Result<(), String> {
    let (discarded, superseded, deferred, ended) = {
        let mut state = owner.lock().await;
        let clear = progress(&state, request)?;
        if clear.selector_result().is_none()
            || clear.host_result().is_some_and(|host| host != &result)
        {
            return Err("native clear selector or host changed".into());
        }
        if clear.memory_applied() {
            return Ok(());
        }
        let discarded = clear
            .discarded()
            .ok_or("native clear removal unconfirmed")?
            .clone();
        let superseded = clear.selector_result() == Some(SelectorResult::Superseded);
        let deferred = clear
            .fence()
            .cancel_after_host()
            .then(|| clear.fence().clone());
        let ended = if clear.host_result().is_none() {
            ack(&mut state, ClearAck::Host(result.clone())).await?;
            match result {
                ClearHostResult::ExactEnd(host) => Some(host.execution),
                _ => None,
            }
        } else {
            None
        };
        (discarded, superseded, deferred, ended)
    };
    if let Some(execution) = ended {
        record_hosted_clear(channel.get(), &execution);
        if let Err(error) = codex_end::record_clear(channel.get(), &execution) {
            warn!(channel_id = channel.get(), %error, "codex clear retirement evidence unavailable");
        }
    }
    if let Some(fence) = deferred {
        settle_episode(shared.native_effects(), owner, &fence, true).await?;
    }

    let state = owner.lock().await;
    let clear = progress(&state, request)?;
    let fence = clear.fence();
    let mut followers = Vec::new();
    let mut joined = Vec::new();
    for (id, attempt) in state.settlement().attempts() {
        let Some(attr) = attempt.attribution.as_ref() else {
            continue;
        };
        if superseded || !targets_input(fence.episode.as_ref(), fence.host.as_ref(), attr) {
            continue;
        }
        let cancel = matches!(
            attempt.phase,
            AttemptPhase::Keyed { .. } | AttemptPhase::Receipted { .. }
        );
        if attr.owning_episode.is_none() && (cancel || attempt.phase.outcome().is_some()) {
            followers.push((id.clone(), cancel));
        }
        if attempt.phase.unresolved() && attempt.phase.may_have_sent()
            || clear.cancelled() && fence.episode.as_ref().is_some_and(|ep| &ep.attempt == id)
        {
            joined.extend(attr.members().flat_map(|member| &member.sources));
        }
    }
    let primary = fence.episode.as_ref().map(|ep| ep.episode.user_message_id);
    let queued = fence.queue.iter().flat_map(|queue| queue.sources(true));
    let seen: std::collections::BTreeSet<_> = queued
        .chain(joined)
        .filter(|source| Some(source.message_id) != primary)
        .map(|source| (source.message_id, source.queued_generation))
        .collect();
    drop(state);
    for (id, cancel) in followers {
        if !shared
            .native_effects()
            .settle_clear_follower(owner, &id, cancel)
            .await?
        {
            return Err("native clear follower settlement pending".into());
        }
    }
    if !superseded {
        super::clear_session_memory(shared, channel).await?;
    }
    use crate::services::chat::shared_state::catch_up_retry::scan::discard_cleared_backlog;
    discard_cleared_backlog(shared, &shared.provider, channel, discarded.into_iter()).await;
    let mut state = owner.lock().await;
    progress(&state, request)?;
    ack(&mut state, ClearAck::MemoryApplied).await?;
    drop(state);
    for (message, generation) in seen {
        schedule_input_reaction(
            shared,
            TurnKey::new(channel, message, generation),
            "native_clear_cancelled",
        );
    }
    Ok(())
}

fn exact_audit_target(fence: &ClearFence) -> Result<Option<(i64, Option<&str>)>, &'static str> {
    let row = match &fence.selector {
        SelectorExpectation::Captured(value) => Some(
            value["session_row_id"]
                .as_i64()
                .filter(|row| *row > 0)
                .ok_or("native clear selector row unavailable")?,
        ),
        SelectorExpectation::VerifiedAbsent => None,
    };
    if fence
        .host
        .as_ref()
        .is_some_and(|host| Some(host.row) != row)
    {
        return Err("native clear target differs from the authorized session");
    }
    Ok(row.map(|row| (row, fence.host.as_ref().map(|host| host.locator.as_str()))))
}

pub(in super::super) struct ClearFailure(pub(in super::super) &'static str, String);

impl From<&'static str> for ClearFailure {
    fn from(item: &'static str) -> Self {
        Self(item, item.into())
    }
}

fn failure_at(item: &'static str) -> impl FnOnce(String) -> ClearFailure {
    move |error| {
        let item = match error.as_str() {
            "native clear cannot discard an unconfirmed retained input" => {
                "unconfirmed_retained_input"
            }
            "native clear held original is ambiguous" => "ambiguous_held_original",
            "native clear held attempt missing" => "held_attempt",
            "native clear queue unavailable" => "queue_unavailable",
            "mailbox unreachable" => "mailbox",
            "native clear reserved attempt unconfirmed" => "reservation",
            "native clear cannot capture a pending effort-restart original" => "effort_restart",
            _ if error.starts_with("unsupported dispatch marker ") => "dispatch_marker",
            _ => item,
        };
        ClearFailure(item, error)
    }
}

pub(in super::super) struct Prepared<'a> {
    shared: &'a Arc<SharedData>,
    channel: ChannelId,
    owner: &'a ChannelOwner,
    existing_only: bool,
    pool: &'a sqlx::PgPool,
    _boot: crate::services::hosted_launch::clear_epoch::ClearGuard,
    transition: tokio::sync::OwnedMutexGuard<()>,
    state: tokio::sync::MutexGuard<'a, ChannelStore>,
    pub(in super::super) fence: Option<Box<ClearFence>>,
}

fn pending_window(host: &HostedExecution) -> bool {
    host.state == HostedState::Pending && host.external().is_none() && !host.is_recorded()
}

async fn idle_host(host: &HostedExecution, channel: u64) -> Result<(), ClearFailure> {
    use crate::services::chat::session_idle_cleanup::{MovePhase, move_relay};
    if !resting_host(host, channel) {
        return Err("host busy".into());
    }
    if host.state == HostedState::Bound && host.is_recorded() {
        move_relay(host, false, MovePhase::Check).await?;
    }
    Ok(())
}

fn resting_host(host: &HostedExecution, channel: u64) -> bool {
    use crate::services::{
        claude::hosted_turn::not_held, hosted_launch::unplaced::launch_in_flight,
        tui_prompt_dedupe::binding_events::records_strict,
    };
    let live = crate::services::session_host::registry::recorded_liveness(host);
    if host.state == HostedState::Retired {
        return live == HostLiveness::DeadOrAbsent;
    }
    let mode = crate::services::session_host::terminal_choice::switch_mode(channel);
    if host.state == HostedState::Bound {
        return match live {
            HostLiveness::DeadOrAbsent => mode.is_some() || host.is_recorded(),
            HostLiveness::Live => {
                host.direct || CoreExecution::of(host).is_some_and(|run| HostedRun::rests(&run))
            }
            HostLiveness::ProbeError => false,
        };
    }
    let nonce = host.execution_nonce.as_str();
    if !pending_window(host) || launch_in_flight(nonce) || not_held(nonce).is_err() {
        return false;
    }
    match live {
        HostLiveness::DeadOrAbsent => {
            return mode.is_some() || thread_host::switching(channel).is_none();
        }
        HostLiveness::ProbeError => return false,
        HostLiveness::Live if thread_host::switching(channel).is_some() => return false,
        HostLiveness::Live => {}
    }
    let Ok(Ok(events)) = records_strict(channel) else {
        return false;
    };
    CoreExecution::of(host).is_some_and(|run| HostedRun::rests(&run))
        && events.iter().all(|event| {
            event.execution_nonce.as_deref() != Some(nonce)
                || host.owner.provider == ProviderKind::Claude.as_str()
                    && event.evidence.hook_event.as_deref() == Some("session_start")
        })
}

pub(in super::super) async fn prepare<'a>(
    shared: &'a Arc<SharedData>,
    channel: ChannelId,
    owner: &'a ChannelOwner,
    existing_only: bool,
    idle_only: bool,
) -> Result<Prepared<'a>, ClearFailure> {
    let provider = &shared.provider;
    let boot = crate::services::hosted_launch::clear_epoch::begin_clear(
        provider.as_str(),
        &shared.token_hash,
        channel.get(),
    );
    if boot.overlapped_startup() {
        if idle_only {
            return Err("transition".into());
        }
        let wait = crate::services::chat::session_transition::SESSION_TRANSITION_LOCK_WAIT_TIMEOUT;
        tokio::time::timeout(wait, boot.wait_idle())
            .await
            .map_err(|_| "native clear overlaps an unconfirmed launch")?;
    }
    let transition = shared
        .session_transition_locks
        .acquire(channel)
        .await
        .map_err(|_| "native clear transition busy")?;
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or("native clear PG unavailable")?;
    let mailbox = shared.mailbox(channel);
    let persistence = shared.queue_persistence_context(provider);
    mailbox
        .v2_ensure_channel(&persistence, channel)
        .await
        .map_err(failure_at("queue_load"))?;
    let mut state = if idle_only {
        owner.try_lock().map_err(|_| "owner busy")?
    } else {
        owner.lock().await
    };
    let settlement = state.settlement();
    let clear = settlement.clear_fence();
    if idle_only {
        if clear.is_some_and(|c| !c.confirmed()) {
            return Err("clear in progress".into());
        }
        if settlement
            .attempts()
            .any(|(_, a)| a.phase.awaits_native_clear() && a.attribution.is_some())
        {
            return Err("active attempt".into());
        }
    }
    let fence = if clear.is_none_or(|c| !existing_only && c.confirmed()) {
        let current = mailbox
            .try_snapshot()
            .await
            .map_err(|e| ClearFailure("mailbox", format!("{e:?}")))?;
        let lookup = canonical_host(shared, pool, channel).await;
        let selected = match &lookup {
            HostedLookup::Found(row) => match &row.record {
                HostedRecord::Known(host) => {
                    if idle_only {
                        idle_host(host, channel.get()).await?;
                    }
                    Some(host)
                }
                HostedRecord::Legacy => None,
                HostedRecord::Unknown(_) => return Err("native clear host unknown".into()),
            },
            HostedLookup::Missing => None,
            _ => return Err("native clear selector read unconfirmed".into()),
        };
        let candidates: Vec<_> = settlement
            .attempts()
            .filter_map(|(id, a)| {
                let attr = a.attribution.as_ref()?;
                let episode = attr.owning_episode.as_ref()?;
                let target = &attr.key.attempt.target;
                let active = current.active_user_message_id.map(|m| m.get())
                    == Some(episode.user_message_id)
                    && current.active_turn_nonce.as_deref() == Some(episode.turn_nonce.as_str());
                let selected = selected.is_some_and(|host| {
                    host.state != HostedState::Retired
                        && host.execution_nonce == target.execution_nonce
                });
                (a.phase.awaits_native_clear() && (active || selected)).then(|| ClearEpisode {
                    attempt: id.clone(),
                    episode: episode.clone(),
                    target: attr.key.attempt.target.clone(),
                })
            })
            .collect();
        let episode = match candidates.as_slice() {
            [] if current.cancel_token.is_none() => None,
            [only]
                if current.cancel_token.is_none()
                    || (current.active_user_message_id.map(|message| message.get())
                        == Some(only.episode.user_message_id)
                        && current.active_turn_nonce.as_deref()
                            == Some(only.episode.turn_nonce.as_str())) =>
            {
                Some(only.clone())
            }
            _ => return Err("native clear cannot prove the exact primary".into()),
        };
        let (selector, host) = match &lookup {
            HostedLookup::Missing if episode.is_none() => {
                (SelectorExpectation::VerifiedAbsent, None)
            }
            HostedLookup::Found(row) => {
                let record = selected;
                if episode.as_ref().is_some_and(|ep| {
                    record.is_none_or(|r| {
                        r.execution_nonce != ep.target.execution_nonce
                            || r.owner.logical_key != ep.target.owner
                    })
                }) {
                    return Err("native clear host changed".into());
                }
                let bound = episode
                    .as_ref()
                    .and_then(|ep| state.native_ticket(&ep.attempt))
                    .and_then(|ticket| ticket.source);
                let expected = record.map(|record| {
                    let source = bound.as_ref().filter(|source| {
                        source.target["execution_nonce"] == record.execution_nonce
                            && source.target["owner"] == record.owner.logical_key
                    });
                    (
                        record.execution_nonce.as_str(),
                        source.map(|s| s.session_id.as_str()),
                    )
                });
                let mut selector = capture_selector_pg(
                    pool,
                    row.session_id(),
                    provider.as_str(),
                    &shared.token_hash,
                    &channel.get().to_string(),
                    expected,
                )
                .await
                .map_err(failure_at("selector_read"))?
                .ok_or("native clear selector unconfirmed")?;
                let previous = match for_hosted_execution(pool, provider, channel, row).await {
                    Err(error) if record.is_some_and(|host| host.state == HostedState::Pending) => {
                        let HostedLookup::Found(bound) =
                            canonical_host(shared, pool, channel).await
                        else {
                            return Err(ClearFailure("previous_session", error));
                        };
                        if row.session_id() != bound.session_id()
                            || row.session_key() != bound.session_key()
                            || !matches!(&bound.record, HostedRecord::Known(current)
                                if record.is_some_and(|host| host.bound_as(current)))
                        {
                            return Err(ClearFailure("previous_session", error));
                        }
                        for_hosted_execution(pool, provider, channel, &bound).await
                    }
                    result => result,
                }
                .map_err(failure_at("previous_session"))?;
                selector.previous_transcript =
                    previous.and_then(|previous| Some((previous.session_id, previous.path?)));
                let host = match record {
                    Some(execution) => Some(ClearHostTarget {
                        locator: row
                            .session_key()
                            .ok_or("native clear host locator missing")?
                            .to_owned(),
                        row: row.session_id(),
                        execution: (**execution).clone(),
                    }),
                    None => None,
                };
                let selector = serde_json::to_value(selector)
                    .map_err(|e| ClearFailure("selector_encode", e.to_string()))?;
                (SelectorExpectation::Captured(selector), host)
            }
            _ => return Err("native clear selector read unconfirmed".into()),
        };
        if host
            .as_ref()
            .is_some_and(|target| target.execution.state != HostedState::Retired)
            && !crate::services::session_host::operation_policy::terminate_enabled()
        {
            return Err("native clear requires session termination permission".into());
        }
        drop(state);
        #[cfg(any(test, feature = "test-support"))]
        if let Ok(Some(receipt)) = super::AFTER_CLEAR_CAPTURE.try_with(std::cell::Cell::take) {
            receipt.await;
        }
        let protected = episode.as_ref().map(|ep| &ep.attempt);
        if recover_ended(shared, channel, owner, Some((&lookup, protected)), None)
            .await
            .map_err(failure_at("recovery"))?
            .is_none()
        {
            return Err("native clear recovery pending".into());
        }
        state = owner.lock().await;
        let (mut queue, settled) = {
            let live: Vec<_> = state
                .settlement()
                .attempts()
                .filter_map(|(_, a)| {
                    let attr = a.attribution.as_ref()?;
                    (a.phase.awaits_native_clear()
                        && targets_input(episode.as_ref(), host.as_ref(), attr))
                    .then(|| attr.original_group())
                })
                .collect();
            mailbox
                .v2_request(move |slot| {
                    slot.as_mut()
                        .ok_or("native clear queue unavailable")?
                        .capture_native_clear(&persistence, channel, |group| !live.contains(group))
                })
                .await
                .map_err(failure_at("queue_capture"))?
        };
        if idle_only {
            if !settled.is_empty() {
                return Err("v2_queue".into());
            }
            queue.preserve_waiting()?;
        }
        let reservations = state
            .settlement()
            .attempts()
            .filter_map(|(id, a)| {
                let exact = a
                    .attribution
                    .as_ref()
                    .is_some_and(|attr| Some(&attr.key) == queue.reservation());
                (exact
                    && matches!(
                        a.phase,
                        AttemptPhase::Planned { .. } | AttemptPhase::Bound { .. }
                    ))
                .then_some(id.clone())
            })
            .collect();
        let targets = ClearTargets {
            originals: queue.originals(),
            settled,
            reservations,
            markers: queue.markers(),
        };
        let fence = ClearFence {
            request: uuid::Uuid::new_v4(),
            epoch: state.settlement().epoch(),
            revision: state.settlement().revision(),
            episode,
            targets,
            selector,
            queue: Some(queue),
            host,
        };
        if boot.overlapped_startup()
            && !(fence.cancel_after_host() && current.cancel_token.is_some())
        {
            return Err("native clear overlaps an unconfirmed launch".into());
        }
        exact_audit_target(&fence)?;
        Some(Box::new(fence))
    } else {
        None
    };
    Ok(Prepared {
        shared,
        channel,
        owner,
        existing_only,
        pool,
        _boot: boot,
        transition,
        state,
        fence,
    })
}

pub(in super::super) async fn settle(
    prepared: Prepared<'_>,
    mut audit: Option<&mut ClearAudit<'_>>,
) -> Result<ClearProgress, ClearFailure> {
    let (shared, channel) = (prepared.shared, prepared.channel);
    let (owner, pool) = (prepared.owner, prepared.pool);
    let mut state = prepared.state;
    if let Some(fence) = prepared.fence {
        let target = exact_audit_target(&fence)?;
        if let Some(audit) = audit.take() {
            audit.checkpoint_target(target).await;
        }
        state
            .commit_clear(ClearEvent::Fence(fence))
            .await
            .map_err(|e| ClearFailure("fence_commit", format!("{e:?}")))?;
    } else if let Some(clear) = state.settlement().clear_fence().filter(|c| c.confirmed()) {
        return Ok(clear.clone());
    }
    let fence = state
        .settlement()
        .clear_fence()
        .ok_or("native clear fence unavailable")?
        .fence()
        .clone();
    let target = exact_audit_target(&fence)?;
    drop(state);
    if let Some(audit) = audit {
        audit.checkpoint_target(target).await;
    }
    let retired = fence
        .host
        .as_ref()
        .is_some_and(|host| host.execution.state == HostedState::Retired);
    let pending = settle_episode(shared.native_effects(), owner, &fence, retired)
        .await
        .map_err(failure_at("episode"))?;
    let effects_pending = !owner.lock().await.settlement().clear_removal_ready();
    let transition = if let Some(episode) = &fence.episode
        && effects_pending
    {
        drop(prepared.transition);
        shared
            .native_effects()
            .drive_execution(owner, &episode.attempt, retired)
            .await
            .map_err(failure_at("effects"))?;
        shared
            .session_transition_locks
            .acquire(channel)
            .await
            .map_err(|_| "native clear transition busy after effects")?
    } else {
        prepared.transition
    };
    let mut state = owner.lock().await;
    let current = progress(&state, fence.request)?;
    if current.confirmed() || !state.settlement().clear_removal_ready() {
        return Ok(current.clone());
    }
    if current.discarded().is_none() {
        let queue = fence
            .queue
            .clone()
            .ok_or("native clear exact queue proof missing")?;
        let mailbox = shared.mailbox(channel);
        let persistence = shared.queue_persistence_context(&shared.provider);
        let request = fence.request;
        let settled = fence.targets.settled.clone();
        mailbox
            .v2_request(move |slot| {
                slot.as_mut()
                    .ok_or("native clear queue unavailable")?
                    .remove_native_clear(&persistence, channel, request, &queue, &settled)
            })
            .await
            .map_err(failure_at("queue_remove"))?;
        ack(&mut state, ClearAck::Removed(fence.targets.clone()))
            .await
            .map_err(failure_at("queue_ack"))?;
    }
    if !acknowledge_native_selector(pool, &mut state, shared, channel.get())
        .await
        .map_err(failure_at("selector_clear"))?
    {
        return Err("native clear selector not confirmed".into());
    }
    let current = progress(&state, fence.request)?;
    let finished_host = match (current.host_result(), &fence.host) {
        (Some(result), _) => Some(result.clone()),
        (_, None) => Some(ClearHostResult::VerifiedAbsent),
        _ if current.selector_result() == Some(SelectorResult::Superseded) => {
            Some(ClearHostResult::Superseded)
        }
        (_, Some(host)) if retired => Some(ClearHostResult::ExactEnd(Box::new(host.clone()))),
        _ => None,
    };
    drop(state);
    if let Some(result) = finished_host {
        commit_verified_clear_host(shared, channel, owner, fence.request, result)
            .await
            .map_err(failure_at("host_commit"))?;
        drop(transition);
    } else if let Some(host) = fence.host {
        drop(transition);
        use crate::services::chat::session_termination::{
            OperatorTerminate, TerminationResult, terminate_explicit_session,
        };

        let request = OperatorTerminate {
            session_key: host.locator,
            execution_nonce: host.execution.execution_nonce,
        }
        .after_retire(|_| async { TerminationResult::Retired });
        let request = if prepared.existing_only && pending {
            request.confirm_clear()
        } else {
            request.for_clear()
        };
        match terminate_explicit_session(request, shared.clone(), pool).await {
            TerminationResult::Retired => {}
            result => return Err(ClearFailure("host_termination", result.outcome().1)),
        }
    }
    if let Some(episode) = &fence.episode {
        shared
            .native_effects()
            .drive_execution(owner, &episode.attempt, retired)
            .await
            .map_err(failure_at("effects"))?;
    }
    let state = owner.lock().await;
    Ok(progress(&state, fence.request)?.clone())
}

async fn acknowledge_native_selector(
    pool: &sqlx::PgPool,
    store: &mut ChannelStore,
    shared: &SharedData,
    channel: u64,
) -> Result<bool, String> {
    use crate::db::dispatched_sessions::rotation_selector::{
        SelectorClear, SelectorSnapshot, clear_absent_selector_pg, clear_selector_pg,
    };
    use crate::services::tui_o::writer::physical_end;
    let provider = shared.provider.as_str();
    let token_hash = &shared.token_hash;
    let state = store.settlement();
    let clear = state.clear_fence().ok_or("native clear fence missing")?;
    if clear.selector_result().is_some() {
        return Ok(true);
    }
    if !state.clear_removal_ready() || state.channel() != channel {
        return Ok(false);
    }
    let request = clear.fence().request;
    let status = match &clear.fence().selector {
        SelectorExpectation::VerifiedAbsent => {
            if !clear_absent_selector_pg(pool, provider, token_hash, channel, request).await? {
                return Ok(false);
            }
            SelectorResult::VerifiedAbsent
        }
        SelectorExpectation::Captured(value) => {
            let mut snapshot: SelectorSnapshot =
                serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
            if let Some(host) = &clear.fence().host
                && let Some(bound) = physical_end::bound(
                    &shared.provider,
                    channel,
                    &host.execution.owner.logical_key,
                )?
                && bound.nonce() == host.execution.execution_nonce
            {
                snapshot.bind(bound.session_id());
            }
            if !snapshot.matches_scope(provider, token_hash, channel) {
                return Ok(false);
            }
            match clear_selector_pg(pool, &snapshot, request).await? {
                SelectorClear::Cleared => SelectorResult::Reset,
                SelectorClear::Superseded => SelectorResult::Superseded,
                SelectorClear::Changed | SelectorClear::Unconfirmed => return Ok(false),
            }
        }
    };
    ack(store, ClearAck::Selector(status)).await?;
    Ok(true)
}

#[cfg(all(test, unix))]
mod tests;
