use crate::db::session_transcripts::{at_clear_request, clear_request_floor};
use crate::services::chat::shared_state::TurnIo;
use std::sync::Arc;

use crate::domain::provider::ProviderKind;
use crate::services::session_host::surface_policy::uses_relay;

use super::super::shared_state::catch_up_retry::scan::clear_channel_discarding_catch_up_backlog;
#[path = "../../discord/commands/control/cancel_queued.rs"]
pub(super) mod cancel_queued;
use super::super::{SharedData, saturating_decrement_global_active};
use clear_teardown::stop_released_turn;
pub mod clear_audit;
pub mod clear_report;
pub mod clear_teardown;
pub(in crate::services::chat) use clear_teardown::execution_cleanup;
#[cfg(unix)]
mod retired_clear;
pub(in crate::services::chat) use clear_report::ClearReport;
#[cfg(all(test, unix))]
mod model_catalog_observation_tests;
pub mod native;

#[cfg(test)]
mod clear_wait_tests;
#[cfg(test)]
pub(in crate::services::chat) mod codex_clear_relaunch_tests;

#[allow(clippy::too_many_arguments)]
pub mod provider_reset;
#[cfg(unix)]
pub(super) use provider_reset::consume_reflected;
use provider_reset::{consume_saved_settings, resolve_session_key_for_clear};
pub use provider_reset::{reset_channel_provider_state, reset_provider_session_if_pending};

pub(in crate::services::chat) enum InputReadiness {
    Ready,
    Switching,
    Unavailable,
}

impl SharedData {
    pub(in crate::services::chat) async fn reset_pending(
        &self,
        channel: ChannelId,
    ) -> anyhow::Result<bool> {
        let Some(pool) = &self.pg_pool else {
            return Ok(false);
        };
        let state = crate::db::agents::channel_snapshot(pool, channel.get()).await?;
        Ok(state["reset"][self.provider.as_str()] == true)
    }

    pub async fn ready_for_input(self: &Arc<Self>, channel: ChannelId, starting: bool) -> bool {
        matches!(
            self.input_readiness(channel, starting).await,
            InputReadiness::Ready
        )
    }

    pub(in crate::services::chat) async fn input_readiness(
        self: &Arc<Self>,
        channel: ChannelId,
        starting: bool,
    ) -> InputReadiness {
        use InputReadiness::*;
        let Some(pool) = &self.pg_pool else {
            return Ready;
        };
        let Ok(state) = crate::db::agents::channel_snapshot(pool, channel.get()).await else {
            return Unavailable;
        };
        let p = self.provider.as_str();
        if !crate::db::agents::allows_channel_input(&state, p) {
            return if state["previous"].is_null() {
                Unavailable
            } else {
                Switching
            };
        }
        if !starting || state["reset"][p] != true {
            return Ready;
        }
        if let Some(io) = self.turn_io(channel)
            && self.finish_pending_clear(&io, channel).await
        {
            Ready
        } else {
            Unavailable
        }
    }

    pub(in crate::services::chat) async fn finish_pending_clear(
        self: &Arc<Self>,
        io: &TurnIo,
        channel: ChannelId,
    ) -> bool {
        let clear = clear_with_audit(io, self, &self.provider, channel, None, None);
        Box::pin(clear).await.is_ok_and(|r| r.selector_cleared())
    }
}

pub async fn clear_channel_session_state(
    io: TurnIo,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    clear_source: &str,
) -> anyhow::Result<ClearReport> {
    let clear = clear_with_audit(&io, shared, provider, channel_id, Some(clear_source), None);
    at_clear_request(clear_request_floor(), clear).await
}

async fn clear_with_audit(
    io: &TurnIo,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    clear_source: Option<&str>,
    mut audit: Option<&mut clear_audit::ClearAudit<'_>>,
) -> anyhow::Result<ClearReport> {
    #[cfg(unix)]
    let _order = {
        use super::super::queue::input_owner::restart_gate::held;
        let changing = || held(shared, channel_id).is_some_and(|(_, mode)| mode);
        anyhow::ensure!(!changing(), clear_audit::SwitchInProgress);
        let order = crate::services::session_host::thread_host::order(channel_id.get()).await;
        anyhow::ensure!(!changing(), clear_audit::SwitchInProgress);
        order
    };
    #[cfg(unix)]
    if let Some(refusal) =
        super::super::external_sessions::external_refusal(shared, channel_id).await
    {
        anyhow::bail!(refusal);
    }
    let pending = clear_source.is_none();
    let id = channel_id.get();
    let p = provider.as_str();
    let mut report = ClearReport {
        channel_id: id,
        ..Default::default()
    };
    if matches!(clear_source, Some("/clear" | "!clear")) && audit.is_some() {
        super::super::queue::input_owner::ingress::adopt_command(shared, channel_id)
            .await
            .map_err(anyhow::Error::msg)?;
    }
    let pool = shared
        .pg_pool
        .as_ref()
        .filter(|pool| !pool.is_closed() || audit.is_some() || pending);
    use crate::db::agents::{channel_owners_on, channel_switchable};
    let checked = channel_switchable(&[], None) != Some(false) && {
        let snapshot = shared
            .observed_mailbox(channel_id)
            .await
            .map_err(|_| anyhow::anyhow!("작업 상태를 확인할 수 없습니다."))?;
        let background = snapshot
            .as_ref()
            .is_some_and(|s| s.cancel_token.is_some() && s.active_turn_kind.is_background())
            || super::super::agy_delivery::autonomous::holds_background(id, p);
        let idle = snapshot
            .as_ref()
            .is_none_or(|s| s.cancel_token.is_none() && s.active_user_message_id.is_none());
        let mut lookup = std::pin::pin!(async {
            if let Some(pool) = pool {
                let parent =
                    crate::services::channel_roles::config_projection::known_thread_parent(
                        channel_id,
                    )
                    .unwrap_or(id);
                if channel_switchable(&channel_owners_on(pool, parent).await?, None) == Some(false)
                {
                    return Ok(false);
                }
            }
            let background = background
                || match pool.filter(|_| uses_relay(provider, id)) {
                    Some(pool) => {
                        let key =
                            resolve_session_key_for_clear(io, shared, channel_id, provider).await;
                        clear_teardown::recorded_background(pool, key.as_deref()).await?
                    }
                    None => false,
                };
            #[cfg(unix)]
            let background = if !background
                && *provider == ProviderKind::Claude
                && let Some(pool) = pool
                && !uses_relay(provider, id)
            {
                use crate::services::chat::finish::active_supply::canonical_host;
                let host = canonical_host(shared, pool, channel_id).await;
                native::settlement::pending_child(host, channel_id, idle).await?
            } else {
                background
            };
            Ok::<_, anyhow::Error>(
                background
                    || match pool {
                        Some(pool) => crate::db::agents::background(pool, id, p).await?,
                        None => false,
                    },
            )
        });
        #[cfg(unix)]
        let result = if idle && !background && !pending && audit.is_some() {
            match tokio::time::timeout(super::session_owner::CLEAR_SESSIONS_READ_LIMIT, &mut lookup)
                .await
            {
                Ok(done) => done,
                Err(_) => {
                    retired_clear::discard_waiting(shared, provider, channel_id, &mut report).await;
                    lookup.await
                }
            }
        } else {
            lookup.await
        };
        #[cfg(not(unix))]
        let result = lookup.await;
        result?
    };
    if checked {
        anyhow::ensure!(!pending, "작업 종료 대기 중");
        let pool = pool.ok_or_else(|| anyhow::anyhow!("작업 종료 대기 중"))?;
        let capture = super::super::previous_provider_session::for_channel(
            shared,
            provider,
            channel_id,
            Default::default(),
        );
        let previous = Box::pin(capture).await.unwrap_or_else(|error| {
            report.note_previous_session_error(&error);
            None
        });
        crate::db::session_transcripts::defer_channel_clear(pool, id, p, previous).await?;
        let mut core = shared.core.lock().await;
        let session = core.session_entry(channel_id);
        session.clear_provider_session();
        session.history.clear();
        session.cleared = true;
        report.discarded.get_or_insert_default();
        report.conversation_reset = true;
        return Ok(report);
    }
    let first_pause = crate::services::tui_o::cutover::pause_codex_first(id);
    #[cfg(unix)]
    use native::settlement::route_clear;
    #[cfg(unix)]
    if !pending
        && let Some(result) = Box::pin(route_clear(
            shared,
            provider,
            channel_id,
            false,
            audit.as_deref_mut(),
        ))
        .await
    {
        match result {
            Ok(progress) => {
                let mut native = ClearReport::from_native(&progress);
                native.channel_id = id;
                native.retried.extend(report.retried);
                native.failed.extend(report.failed);
                if let (Some(ids), Some(waiting)) = (&mut native.discarded, report.discarded) {
                    ids.extend(waiting);
                }
                report = native;
            }
            Err(detail) => {
                report.native_completion = Some(false);
                report.fail("native_clear", &detail);
            }
        }
        return clear_teardown::finish(shared, provider, channel_id, report).await;
    }
    let _completion = super::super::input::SessionTransitionCompletion::new(shared, channel_id);
    let clear_epoch =
        crate::services::hosted_launch::clear_epoch::begin_clear(p, &shared.token_hash, id);
    let relayed = uses_relay(provider, channel_id.get());
    if relayed && !pending {
        let deadline =
            tokio::time::Instant::now() + adk_runtime::services::discord_http::REQUEST_LIMIT;
        let settle =
            clear_teardown::settle_relay_before_clear(shared, provider, channel_id, deadline);
        let settled = tokio::time::timeout_at(deadline, settle).await;
        if !matches!(settled, Ok(Ok(()))) {
            report.fail("agy_delivery_clear", &format!("{settled:?}"));
            return Ok(report);
        }
    }
    let transition = shared.session_transition_locks.lock(channel_id);
    let wait = super::super::session_transition::SESSION_TRANSITION_LOCK_WAIT_TIMEOUT;
    let deadline = tokio::time::Instant::now() + wait;
    let mut transition_guard = tokio::time::timeout_at(deadline, transition.lock_owned())
        .await
        .ok();
    if transition_guard.is_none() {
        tracing::warn!(
            channel_id = channel_id.get(),
            "clear proceeds past a held session transition"
        );
        report.transition_busy = true;
    }
    let tmux_name = {
        let data = shared.core.lock().await;
        data.sessions
            .get(&channel_id)
            .and_then(|s| s.channel_name.as_ref())
            .map(|ch_name| provider.build_tmux_session_name(ch_name))
    };
    #[cfg(unix)]
    if !pending
        && !clear_epoch.overlapped_startup()
        && Box::pin(retired_clear::clear(
            shared,
            provider,
            channel_id,
            &mut transition_guard,
            &mut report,
            audit.as_deref_mut(),
        ))
        .await
    {
        return clear_teardown::finish(shared, provider, channel_id, report).await;
    }
    if let Some(audit) = audit.as_deref_mut() {
        audit.checkpoint(None).await;
    }
    let removed = if pending {
        anyhow::ensure!(
            transition_guard.is_some()
                && matches!(shared.mailbox(channel_id).cancel_token().await, Ok(None)),
            "작업 종료 대기 중"
        );
        report.discarded = Some(Default::default());
        None
    } else {
        let cleared = clear_channel_discarding_catch_up_backlog(shared, provider, channel_id).await;
        if cleared.removed_token.is_some() {
            saturating_decrement_global_active(shared);
        }
        report.absorb(&cleared);
        cleared.removed_token
    };
    #[cfg(unix)]
    clear_teardown::resume_fence::set_channel(io, shared, provider, channel_id, &mut report).await;
    let session_key = resolve_session_key_for_clear(io, shared, channel_id, provider).await;
    if !pending {
        let previous = super::super::previous_provider_session::for_channel(
            shared,
            provider,
            channel_id,
            super::super::previous_provider_session::Selection {
                key: session_key.as_deref(),
                logical: tmux_name.as_deref(),
                ..Default::default()
            },
        )
        .await;
        clear_teardown::write_boundary(shared, channel_id, previous, &mut report).await;
    }
    if let Err(error) = native::clear_session_memory(shared, channel_id).await {
        report.fail("terminal_move", &error);
    }
    let captured_turn = removed.is_some();
    let stopped = stop_released_turn(provider, removed, clear_source.unwrap_or("/clear")).await;
    report.stop_unconfirmed = !stopped;

    if let (Some(audit), Some(session_key)) = (audit.as_deref_mut(), session_key.as_deref()) {
        audit.record_session_key(session_key).await;
    }

    Box::pin(clear_teardown::end_session(
        shared,
        provider,
        channel_id,
        (session_key.as_deref(), relayed),
        transition_guard.take(),
        (&clear_epoch, captured_turn && stopped),
        &mut report,
    ))
    .await;

    if relayed && report.confirmed() && report.conversation_reset {
        shared.turn_view_reconciler.clear_busy_injected(
            shared.clone(),
            channel_id,
            Some(('➕', false, "native_clear_cancelled")),
        );
    }
    drop(first_pause);
    clear_teardown::finish(shared, provider, channel_id, report).await
}

#[cfg(test)]
mod soft_clear_notify_tests {
    use super::cancel_queued::parse_queued_message_id;
    use crate::domain::ids::MessageId;

    #[test]
    fn queued_cancel_parser_accepts_exact_nonzero_ids_only() {
        assert_eq!(parse_queued_message_id(" 42 "), Some(MessageId::new(42)));
        assert_eq!(parse_queued_message_id("0"), None);
        assert_eq!(parse_queued_message_id("stale"), None);
    }
}

#[cfg(test)]
mod clear_end_tests;
#[cfg(test)]
mod clear_entry_tests;
#[cfg(test)]
mod clear_persist_failure_tests;
#[cfg(all(test, unix))]
mod relaunch_tests;

#[cfg(unix)]
impl clear_audit::ClearAudit<'_> {
    async fn checkpoint_target(&mut self, target: Option<(i64, Option<&str>)>) {
        match target {
            Some((row, locator)) => self.checkpoint_hosted(row, locator).await,
            None => self.checkpoint(None).await,
        }
    }
}

use crate::services::turn_orchestrator::native_settlement::{
    IdleBlock, IdleFailure, IdleOutcome, IdleResult,
};

use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::domain::ids::ChannelId;
use crate::services::chat::session_idle_cleanup::{self as idle, MovePhase};
use clear_audit::ClearAudit;

fn keep_busy_thread(channels: &[u64], id: u64, reason: &'static str) -> Result<(), IdleFailure> {
    if channels.first() == Some(&id) {
        return Err(blocked(id, reason));
    }
    Ok(())
}

fn blocked(channel: u64, reason: &'static str) -> IdleFailure {
    refused(channel, reason, false)
}

fn refused(channel: u64, reason: &'static str, partial: bool) -> IdleFailure {
    IdleFailure::Blocked(IdleBlock {
        partial,
        ..IdleBlock::new(channel, reason)
    })
}

async fn finish_idle(
    id: u64,
    audit: ClearAudit<'_>,
    report: anyhow::Result<ClearReport>,
) -> Result<(), IdleFailure> {
    let report = report.map_err(|_| refused(id, "clear_failed", true))?;
    audit.finish(&report).await;
    let why = report.failed.first().copied().unwrap_or("clear_failed");
    (report.confirmed() && report.conversation_reset)
        .then_some(())
        .ok_or_else(|| refused(id, why, true))
}

#[cfg(unix)]
pub(super) async fn clear_idle(
    IdleClear(_, shared): IdleClear<'_>,
    channels: &[u64],
    actor: &str,
    routed: impl Fn(u64) -> bool,
) -> IdleResult {
    use crate::services::hosted_launch::runtime_marker::{Release, release};
    use crate::services::session_host::thread_host::{Mode, switching_to};
    use native::settlement::{prepare, settle};
    let floor = clear_request_floor();
    let pool = shared.pg_pool.as_ref().ok_or(false)?;
    let native = shared.restart.native_channel_owners.get();
    let owners = native.filter(|o| o.clear_ready).ok_or(false)?;
    let provider = &shared.provider;
    crate::services::agy_acp::dialect::Dialect::named(provider.as_str()).ok_or(false)?;
    let mut family = std::collections::BTreeMap::new();
    for &id in channels {
        let owner = owners.channel(id).await.map_err(|_| blocked(id, "owner"))?;
        family.insert(id, owner);
    }
    let mut held = std::collections::BTreeMap::new();
    for (&id, owner) in &family {
        let channel = ChannelId::new(id);
        let order = crate::services::session_host::thread_host::order(id).await;
        if super::super::queue::input_owner::restart_gate::held(shared, channel).is_some() {
            return Err(blocked(id, "transition"));
        }
        let lock = owner.clear_driver.try_lock();
        let driver = lock.map_err(|_| blocked(id, "clear_driver"))?;
        let ready = prepare(shared, channel, owner, false, true);
        match Box::pin(ready).await {
            Ok(ready) => {
                held.insert(id, (order, driver, ready));
            }
            Err(e) if matches!(e.0, "host busy" | "active attempt") => {
                keep_busy_thread(channels, id, e.0)?
            }
            Err(e) => return Err(blocked(id, e.0)),
        }
    }
    for (&id, (_, _, ready)) in &held {
        if uses_relay(provider, id) && !idle::agy_delivery_idle(shared, id.into(), true) {
            return Err(blocked(id, "custody"));
        }
        let mailbox = shared.mailbox(ChannelId::new(id));
        check_idle(&mailbox, ready.fence.as_deref(), routed(id))
            .await
            .map_err(|item| blocked(id, item))?;
    }
    let mut ended = Vec::new();
    for &id in channels {
        let channel = ChannelId::new(id);
        let mut partial = !ended.is_empty();
        let Some((_order, _driver, ready)) = held.remove(&id) else {
            ended.push(IdleOutcome::Stayed { stayed: id });
            continue;
        };
        let mut audit = ClearAudit::new(pool, channel, actor, "/node");
        if let Some(host) = ready.fence.as_ref().and_then(|f| f.host.as_ref())
            && host.execution.is_recorded()
            && host.execution.state == HostedState::Bound
        {
            idle::move_relay(&host.execution, false, MovePhase::Release)
                .await
                .map_err(|why| refused(id, why, partial || why == "retiring"))?;
            partial = true;
        }
        let clear = settle(ready, Some(&mut audit));
        let progress = at_clear_request(floor, clear)
            .await
            .map_err(|error| refused(id, error.0, partial))?;
        let mut report = ClearReport::from_native(&progress);
        report.channel_id = id;
        let done = clear_teardown::finish(shared, &shared.provider, channel, report);
        finish_idle(id, audit, done.await).await?;
        if crate::services::session_host::terminal_choice::switch_mode(id).is_some() {
            let settle_move = crate::services::chat::runtime_store::channel_prefs::settle_move;
            let arrived = switching_to(id, Mode::Stream).map(|host| host.as_str());
            settle_move(pool, id, arrived).await.map_err(|error| {
                tracing::warn!(id, error, "idle mode settlement failed");
                true
            })?;
        }
        let host = crate::services::chat::native_owners::ended_host(&progress).map_err(|_| true)?;
        if let Some(host) = &host {
            release(&host.execution, Release::Detaching)
                .await
                .map_err(|_| true)?;
        }
        ended.push(IdleOutcome::Cleared(host.map(Box::new)));
    }
    Ok(ended)
}

#[cfg(windows)]
pub(super) async fn clear_idle(
    IdleClear(_, shared): IdleClear<'_>,
    channels: &[u64],
    actor: &str,
    _: impl Fn(u64) -> bool,
) -> IdleResult {
    WINDOWS_RELAY.get().ok_or(false)?;
    clear_idle_direct(shared, channels, actor).await
}

#[cfg(any(windows, test, feature = "test-support"))]
pub async fn clear_idle_direct(
    shared: &Arc<SharedData>,
    channels: &[u64],
    actor: &str,
) -> IdleResult {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedLookup, HostedRecord, retire_pg,
    };
    use crate::db::dispatched_sessions::rotation_selector::{
        SelectorClear, capture_selector_pg, clear_absent_selector_pg, clear_selector_pg,
    };
    use crate::services::chat::previous_provider_session::canonical_lookup;
    use crate::services::turn_orchestrator::native_settlement::ClearHostTarget;
    use crate::services::{agy_acp::dialect::Dialect, hosted_launch, session_host::registry};
    let floor = clear_request_floor();
    let pool = shared.pg_pool.as_ref().ok_or(false)?;
    let provider = shared.provider.as_str();
    let hash = &shared.token_hash;
    let node = crate::config::session_hosts::local_node().ok_or(false)?;
    let root = crate::config::runtime_root().ok_or(false)?;
    Dialect::named(provider).ok_or(false)?;
    let mut ordered = channels.to_vec();
    ordered.sort_unstable();
    let mut held = std::collections::HashMap::new();
    for id in ordered {
        let channel = ChannelId::new(id);
        let epoch = hosted_launch::clear_epoch::begin_clear(provider, hash, id);
        let lock = shared
            .session_transition_locks
            .lock(channel)
            .try_lock_owned();
        let transition = lock.map_err(|_| blocked(id, "transition"))?;
        if epoch.overlapped_startup()
            || !idle::agy_delivery_idle(shared, channel, true)
            || shared.has_active_recorded_mailbox(id).await.unwrap_or(true)
        {
            return Err(blocked(id, "delivery"));
        }
        let row = match canonical_lookup(pool, hash, &shared.provider, channel).await {
            HostedLookup::Missing => None,
            HostedLookup::Found(row) => Some(row),
            _ => return Err(blocked(id, "host_lookup")),
        };
        let mut setup = None;
        if let Some(row) = &row {
            if row.session_key().is_none() || !matches!(row.turn_nonce(pool).await, Ok(None)) {
                return Err(blocked(id, "turn"));
            }
            match &row.record {
                HostedRecord::Legacy => {}
                HostedRecord::Known(record)
                    if record.direct
                        && record.is_recorded()
                        && record.owner.owner_node == node
                        && record.owner.discord_token_hash == *hash
                        && record.owner.channel_id == id.to_string()
                        && record.owner.provider == provider
                        && std::path::Path::new(&record.owner.runtime_root) == root =>
                {
                    match record.state {
                        HostedState::Bound if record.expected.is_some() => {
                            let Ok(Some(ids)) = row.provider_session_ids(pool).await else {
                                return Err(blocked(id, "provider_session"));
                            };
                            let setup_only = ids.raw_provider_session_id.is_none();
                            match idle::move_relay(record, setup_only, MovePhase::Check).await {
                                Ok(()) => setup = Some(setup_only),
                                Err(why @ "host busy") => {
                                    keep_busy_thread(channels, id, why)?;
                                    continue;
                                }
                                Err(why) => return Err(blocked(id, why)),
                            }
                        }
                        HostedState::Retired if registry::agy_process_ended(record) => {}
                        _ => return Err(blocked(id, "host_state")),
                    }
                }
                _ => return Err(blocked(id, "host_owner")),
            }
        }
        held.insert(id, (epoch, transition, row, setup));
    }
    let mut results = Vec::new();
    for &id in channels {
        let partial = !results.is_empty();
        let channel = ChannelId::new(id);
        let Some((_, _, row, setup)) = held.get(&id) else {
            results.push(IdleOutcome::Stayed { stayed: id });
            continue;
        };
        let mut audit = ClearAudit::new(pool, channel, actor, "/node");
        let key = row.as_ref().and_then(|row| row.session_key());
        audit.checkpoint(key).await;
        let proof = if let Some(row) = row
            && let HostedRecord::Known(record) = &row.record
        {
            if let Some(setup_only) = setup {
                idle::move_relay(record, *setup_only, MovePhase::Release)
                    .await
                    .map_err(|why| refused(id, why, partial || why == "retiring"))?;
                let retire = retire_pg(pool, row, &record.owner, &record.execution_nonce);
                if !idle::agy_delivery_idle(shared, channel, true)
                    || !matches!(retire.await, Ok(HostedCasOutcome::Written))
                {
                    return Err(refused(id, "retire_changed", true));
                }
                hosted_launch::note_ended(&record.owner);
            }
            let mut execution = (**record).clone();
            execution.state = HostedState::Retired;
            Some(ClearHostTarget {
                locator: key.ok_or(partial)?.into(),
                row: row.session_id(),
                execution,
            })
        } else {
            None
        };
        let nonce = proof
            .as_ref()
            .map(|target| target.execution.execution_nonce.as_str());

        let request = uuid::Uuid::new_v4();
        if let Some(row) = row {
            let expected = nonce.map(|n| (n, None));
            let channel_id = id.to_string();
            let session = row.session_id();
            let capture = capture_selector_pg(pool, session, provider, hash, &channel_id, expected);
            let Some(snapshot) = capture.await.ok().flatten() else {
                return Err(refused(id, "selector_capture", true));
            };
            let cleared =
                at_clear_request(floor, clear_selector_pg(pool, &snapshot, request)).await;
            if !matches!(cleared, Ok(SelectorClear::Cleared)) {
                return Err(refused(id, "selector", true));
            }
        } else {
            let clear = clear_absent_selector_pg(pool, provider, hash, id, request);
            if !matches!(at_clear_request(floor, clear).await, Ok(true)) {
                return Err(refused(id, "absent_selector", partial));
            }
        }
        native::clear_session_memory(shared, channel)
            .await
            .map_err(|_| refused(id, "memory", true))?;
        let report = ClearReport {
            channel_id: id,
            conversation_reset: true,
            discarded: Some(Default::default()),
            ..Default::default()
        };
        let done = clear_teardown::finish(shared, &shared.provider, channel, report);
        finish_idle(id, audit, done.await).await?;
        results.push(IdleOutcome::Cleared(proof.map(Box::new)));
    }
    Ok(results)
}

#[derive(Clone, Copy)]
pub struct IdleClear<'a>(
    pub &'a crate::services::chat::shared_state::TurnIo,
    pub &'a Arc<SharedData>,
);

pub async fn check_idle(
    mailbox: &crate::services::turn_orchestrator::ChannelMailboxHandle,
    fence: Option<&crate::services::turn_orchestrator::native_settlement::ClearFence>,
    routed: bool,
) -> Result<(), &'static str> {
    let current = mailbox.try_snapshot().await.map_err(|_| "mailbox")?;
    Err(match fence {
        _ if current.cancel_token.is_some() => "cancel_token",
        _ if !routed && current.v2_queue != Some((0, false)) => "v2_queue",
        Some(f) if f.episode.is_some() => "episode",
        Some(f) if !f.targets.markers.is_empty() => "markers",
        Some(f) if !f.targets.reservations.is_empty() => "reservations",
        _ => return Ok(()),
    })
}

#[cfg(windows)]
pub struct WindowsRelay {
    pub ready: for<'a> fn(&'a str) -> crate::services::chat::shared_state::PortFuture<'a, bool>,
}

#[cfg(windows)]
pub static WINDOWS_RELAY: std::sync::OnceLock<WindowsRelay> = std::sync::OnceLock::new();
