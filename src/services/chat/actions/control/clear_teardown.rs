pub mod execution_cleanup;

use std::sync::Arc;

use tokio::sync::OwnedMutexGuard;

use super::super::super::SharedData;
use super::ClearReport;
use crate::db::session_transcripts::{
    PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    record_recent_context_boundary,
};
use crate::domain::provider::ProviderKind;
use crate::services::provider::CancelToken;

#[cfg(unix)]
pub mod clear_end_record;
#[cfg(unix)]
pub(super) use clear_end_record::record_hosted_clear;
#[cfg(all(test, unix))]
mod clear_end_record_tests;
#[cfg(unix)]
pub mod resume_fence;

pub(super) async fn finish(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    mut report: ClearReport,
) -> anyhow::Result<ClearReport> {
    #[cfg(unix)]
    let undone = report.native_completion.is_some() || report.execution.is_some();
    #[cfg(unix)]
    if provider
        .descriptor()
        .is_ok_and(|entry| entry.archives_replaced_session_threads)
        && (report.conversation_reset
            || !(undone || report.end_unconfirmed || report.selector_only))
    {
        (shared.messenger(channel).archive_threads)(&shared.http, channel);
    }
    if report.confirmed() {
        let readiness = crate::services::tui_o::writer::host::process_readiness();
        let wait = super::super::super::session_transition::SESSION_TRANSITION_LOCK_WAIT_TIMEOUT;
        match tokio::time::timeout(wait, readiness.clear_blocked(channel.get())).await {
            Ok(Ok(())) => {
                if let Some(retire) = (shared.messenger(channel).safety_reset)(channel.get()) {
                    retire.await;
                }
            }
            Ok(Err(error)) => report.fail("blocked_writer", &error),
            Err(_) => report.fail("blocked_writer", "writer readiness timed out"),
        }
    }
    if report.selector_cleared()
        && let Some(pool) = &shared.pg_pool
        && crate::db::agents::channel_snapshot(pool, channel.get()).await?["reset"]
            [provider.as_str()]
            == true
    {
        crate::db::agents::update_channel(pool, channel.get(), |s| {
            s["reset"][provider.as_str()] = false.into()
        })
        .await?;
    }
    if !report.confirmed() {
        if let Some(mailbox) = shared.mailbox_peek(channel) {
            report.turn_continues = matches!(mailbox.cancel_token().await, Ok(Some(_)));
        }
        tracing::warn!(%channel, failed = ?report.failed, reason = %report.reply(), "unconfirmed clear");
    }
    Ok(report)
}

pub(super) async fn write_boundary(
    shared: &SharedData,
    channel_id: crate::domain::ids::ChannelId,
    previous: Result<Option<PreviousProviderSession>, String>,
    report: &mut ClearReport,
) {
    let Some(pool) = shared.pg_pool.as_ref() else {
        report.fail("pg_boundary", "postgres pool unavailable");
        return;
    };
    let previous_session = previous.unwrap_or_else(|error| {
        report.note_previous_session_error(&error);
        None
    });
    let context = RecentContextBoundary {
        kind: RecentContextBoundaryKind::Cleared,
        previous_session,
    };
    let channel_key = channel_id.get().to_string();
    let write = || record_recent_context_boundary(Some(pool), &channel_key, &context);
    report.attempt("pg_boundary", write).await;
}

pub(super) async fn end_session(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: crate::domain::ids::ChannelId,
    (session_key, relayed): (Option<&str>, bool),
    mut transition: Option<OwnedMutexGuard<()>>,
    (clear_epoch, stopped_turn): (
        &crate::services::hosted_launch::clear_epoch::ClearGuard,
        bool,
    ),
    report: &mut ClearReport,
) {
    use crate::services::chat::admin_host_guard::host_decision_of;
    use crate::services::session_host::host_decision::HostDecision;
    use crate::services::session_host::thread_host::{RecordedSeat, hosted_parent, recorded_seat};
    use crate::services::turn_host::ExecutionMode;
    let channel = channel_id.get();
    let decision = host_decision_of(shared, provider, channel).await;
    let configured = decision != HostDecision::Unconfigured;
    let endpoint = decision.endpoint();
    let direct = !configured
        && relayed
        && matches!(
            recorded_seat(channel, channel, provider.as_str()),
            Some(RecordedSeat::Direct)
        );
    if configured || direct {
        if endpoint.is_none() && matches!(hosted_parent(channel, provider.as_str()), Ok(Some(_))) {
            report.end_unconfirmed = true;
            return;
        }
        drop(transition.take());
        clear_epoch.wait_idle().await;
        match end_hosted(
            shared,
            provider,
            (channel, session_key),
            &mut transition,
            report,
            None,
        )
        .await
        {
            HostedEnd::NoExecution if endpoint.is_some() || direct => {}
            HostedEnd::NoExecution => {
                report.end_unconfirmed = true;
                return;
            }
            HostedEnd::Ended | HostedEnd::Unconfirmed => return,
        }
    }
    let row_end_confirmed = direct
        || endpoint.is_some()
        || ExecutionMode::for_channel(provider, channel) == ExecutionMode::NonTerminal;
    report.selector_only = !row_end_confirmed;
    if let Some(key) = session_key {
        let close_row =
            stopped_turn && row_end_confirmed && transition.is_some() && endpoint.is_none();
        let finish = super::super::super::adk_session::finish_provider_reset;
        report
            .attempt("session_selector", || async {
                finish(shared.pg_pool.as_ref(), shared.api_port, key, close_row)
                    .await
                    .map(drop)
                    .map_err(anyhow::Error::msg)
            })
            .await;
    } else {
        report.fail(
            "session_selector",
            "no session key resolved for the channel",
        );
    }
}

#[cfg(unix)]
fn record_hosted_end(
    channel: u64,
    record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
) -> Result<(), String> {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::codex_tui::execution_end::hosted as codex_end;

    if record.is_recorded() {
        return Ok(());
    }
    record_hosted_clear(channel, record);
    if record.state == HostedState::Retired {
        codex_end::clear_retired(channel, record)
    } else {
        codex_end::record_clear(channel, record)
    }
}

pub(super) async fn settle_relay_before_clear(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: crate::domain::ids::ChannelId,
    deadline: tokio::time::Instant,
) -> Result<(), String> {
    use crate::services::chat::agy_delivery::wait_for_channel_writers;
    use crate::services::chat::stop::ChannelStop;
    if let Ok(Some(stop)) = ChannelStop::judge(shared, provider, channel, None).await
        && !stop.refused()
        && !stop.token().is_completion_cleanup()
    {
        stop.cancel_user(crate::services::provider::CLEAR_STOP)
            .await;
    }
    let root = crate::config::runtime_root().ok_or("agy clear runtime unavailable")?;
    wait_for_channel_writers(root, provider.as_str(), channel.get(), deadline)
        .await
        .map_err(|error| format!("{error:?}"))
}

pub(super) async fn close_agy_journal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    execution: Option<&str>,
) -> Result<(), String> {
    use crate::services::agy_acp::dialect::Dialect;
    use crate::services::{chat::agy_delivery, tui_o::cutover};
    if Dialect::named(provider.as_str()).is_none() {
        return Ok(());
    }
    let root = crate::config::runtime_root().ok_or("agy clear runtime unavailable")?;
    if !agy_delivery::has_clear_work(&root, channel, provider.as_str())
        .map_err(|error| format!("{error:?}"))?
    {
        return Ok(());
    }
    let (gate, epoch) = cutover::with_boot_channels(|boot| {
        let gate = cutover::intake_route::relay_gate(boot?, provider.as_str(), channel)?;
        let epoch = gate.current().epoch()?;
        Some((gate, epoch))
    })
    .ok_or("agy clear authority unavailable")?;
    let scope = agy_delivery::boot_recovery::RecoveryScope {
        root: &root,
        pool: shared
            .pg_pool
            .as_ref()
            .ok_or("agy clear database unavailable")?,
        provider,
        token_hash: &shared.token_hash,
    };
    let observe = |channel| shared.has_active_recorded_mailbox(channel);
    let nonce = execution
        .map(uuid::Uuid::parse_str)
        .transpose()
        .map_err(|error| error.to_string())?;
    if let Some(nonce) = nonce {
        agy_delivery::close_for_clear(&root, &gate, epoch, channel, nonce)
            .await
            .map_err(|error| format!("{error:?}"))?;
    } else {
        agy_delivery::boot_recovery::close_orphaned(
            &scope,
            (&gate, epoch),
            channel,
            true,
            &observe,
        )
        .await?;
    }
    agy_delivery::boot_recovery::reconcile_cleared(&scope, (&gate, epoch), channel, nonce, &observe)
        .await
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HostedEnd {
    Ended,
    NoExecution,
    Unconfirmed,
}

pub(super) async fn recorded_background(
    pool: &sqlx::PgPool,
    key: Option<&str>,
) -> anyhow::Result<bool> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, load_hosted_execution_pg,
    };
    let Some(key) = key else {
        return Ok(false);
    };
    match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
        HostedLookup::Found(row) => match &row.record {
            HostedRecord::Known(record) if record.is_recorded() => {
                Ok(crate::services::agy_acp::holds_background(record).await?)
            }
            _ => Ok(false),
        },
        _ => Ok(false),
    }
}

pub(super) async fn end_hosted(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    (channel, session_key): (u64, Option<&str>),
    transition: &mut Option<OwnedMutexGuard<()>>,
    report: &mut ClearReport,
    expected_child: Option<&crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
) -> HostedEnd {
    #[cfg(unix)]
    use super::super::super::session_termination::{
        OperatorTerminate, TerminationResult, retired_recovery, terminate_explicit_session,
    };
    use crate::db::dispatched_sessions::hosted_execution::http_force;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
    };
    let (Some(pool), Some(key)) = (shared.pg_pool.as_ref(), session_key) else {
        tracing::warn!("hosted clear has no pool or session key to end its execution with");
        report.end_unconfirmed = true;
        return HostedEnd::Unconfirmed;
    };
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy_for};
    let unconfirmed = |report: &mut ClearReport| {
        report.end_unconfirmed = true;
        HostedEnd::Unconfirmed
    };
    if transition.is_none() {
        let locks = &shared.session_transition_locks;
        let channel = crate::domain::ids::ChannelId::new(channel);
        let Ok(guard) = locks.acquire(channel).await else {
            return unconfirmed(report);
        };
        *transition = Some(guard);
    }
    let parent = match parent_policy_for(channel, provider.as_str()) {
        PolicyHost::Hosted { via_parent, .. } => via_parent,
        PolicyHost::Unknown(_) => return unconfirmed(report),
        PolicyHost::Unconfigured => None,
    };
    if expected_child.is_some() && parent.is_none() {
        return unconfirmed(report);
    }
    let orphan = async |report: &mut ClearReport, ended| {
        if let Err(error) = close_agy_journal(shared, provider, channel, None).await {
            report.fail("agy_delivery_clear", &error);
            return unconfirmed(report);
        }
        ended
    };
    let row = match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
        HostedLookup::Found(row) if expected_child.is_none_or(|expected| *expected == row) => row,
        HostedLookup::Missing if expected_child.is_none() => {
            return orphan(report, HostedEnd::NoExecution).await;
        }
        _ => return unconfirmed(report),
    };
    let session_id = row.session_id();
    let record = match &row.record {
        HostedRecord::Known(record)
            if record.owner.channel_id == channel.to_string()
                && record.owner.provider == provider.as_str()
                && record.owner.discord_token_hash == shared.token_hash =>
        {
            record
        }
        HostedRecord::Legacy if parent.is_none() => {
            return orphan(report, HostedEnd::NoExecution).await;
        }
        HostedRecord::Legacy if expected_child.is_none() => {
            use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
            use crate::db::dispatched_sessions::clear_session_id_by_key_pg;
            let Ok((tx, Some(prior))) = clear_session_id_by_key_pg(pool, key, false).await else {
                tracing::warn!(channel, "cannot clear legacy thread selector");
                return unconfirmed(report);
            };
            if prior.cleared_id != session_id
                || prior.identity_kind.as_deref()
                    != Some(SessionIdentityKind::DiscordChannel.as_str())
                || prior.provider != provider.as_str()
                || prior.channel.as_deref() != Some(channel.to_string().as_str())
                || prior.token.as_deref() != Some(shared.token_hash.as_str())
            {
                tracing::warn!(channel, "legacy thread selector owner mismatch");
                return unconfirmed(report);
            }
            if tx.commit().await.is_err() {
                return unconfirmed(report);
            }
            return orphan(report, HostedEnd::Ended).await;
        }
        _ => return unconfirmed(report),
    };
    if parent.is_none() && (record.direct || record.state == HostedState::Retired) {
        use crate::services::chat::agy_delivery;
        use crate::services::hosted_launch::retire::Scope;
        use crate::services::turn_host::expected_owner;
        if record.direct
            && expected_owner(provider, channel, Some(key)).as_ref() != Some(&record.owner)
        {
            return unconfirmed(report);
        }
        if record.state != HostedState::Retired {
            agy_delivery::autonomous::stop_for(channel, provider.as_str()).await;
            if let Err(error) =
                agy_delivery::retire_recorded(pool, &row, record, Scope::Ended).await
            {
                report.fail("agy_relay_end", &error);
                return unconfirmed(report);
            }
        }
        #[cfg(unix)]
        if let Err(reason) = record_hosted_end(channel, record) {
            report.fail("codex_retirement_capture", &reason);
        }
        if let Err(error) =
            close_agy_journal(shared, provider, channel, Some(&record.execution_nonce)).await
        {
            report.fail("agy_delivery_clear", &error);
            return unconfirmed(report);
        }
        let cleared = if record.state == HostedState::Retired {
            http_force::clear_retired_selector_pg(pool, &row).await
        } else {
            http_force::clear_after_retirement_pg(pool, session_id, record).await
        };
        note_retired_selector(cleared, report);
        report.execution = Some(super::clear_report::ExecutionCleanup::Retired);
        return HostedEnd::Ended;
    }
    #[cfg(not(unix))]
    return unconfirmed(report);
    #[cfg(unix)]
    {
        if parent.is_some()
            && let Err(reason) =
                retired_recovery::check_child_clear(&shared.token_hash, pool, &row).await
        {
            tracing::warn!(session_key = key, %reason, "child end unconfirmed");
            return unconfirmed(report);
        }
        let execution_nonce = record.execution_nonce.clone();
        let child = parent.map(|_| (key.to_owned(), record.clone()));
        let (answer, forgotten) = tokio::sync::oneshot::channel();
        let selector_pool = pool.clone();
        let clear_shared = shared.clone();
        let clear_provider = provider.clone();
        let request = OperatorTerminate {
            session_key: key.to_owned(),
            execution_nonce,
        }
        .after_retire(move |exclusion| async move {
            if let Some(record) = exclusion.execution() {
                if let Some((key, mut expected)) = child {
                    if *record != *expected {
                        return TerminationResult::Refused("child execution changed".into());
                    }
                    expected.state = HostedState::Retired;
                    let reread = load_hosted_execution_pg(&selector_pool, HostedLookupKey::SessionKey(&key)).await;
                    if !matches!(reread, HostedLookup::Found(row)
                        if row.session_id() == session_id && row.record == HostedRecord::Known(expected)) {
                        return TerminationResult::Refused("retired child execution changed".into());
                    }
                }
                let channel = exclusion.channel().get();
                let end = record_hosted_end(channel, record);
                let delivery = close_agy_journal(&clear_shared, &clear_provider, channel, Some(&record.execution_nonce)).await;
                let cleared = http_force::clear_after_retirement_pg(&selector_pool, session_id, record).await;
                let _ = answer.send((cleared, end, delivery));
            }
            drop(exclusion);
            TerminationResult::Retired
        })
        .for_clear();
        drop(transition.take());
        let result = terminate_explicit_session(request, shared.clone(), pool).await;
        let mut settled = false;
        if let Ok((cleared, end, delivery)) = forgotten.await {
            settled = note_retired_selector(cleared, report) && end.is_ok() && delivery.is_ok();
            if let Err(error) = delivery {
                report.fail("agy_delivery_clear", &error);
            }
            if let Err(reason) = end {
                report.fail("codex_retirement_capture", &reason);
            }
        }
        if parent.is_some() && (!settled || result != TerminationResult::Retired) {
            return unconfirmed(report);
        }
        if result == TerminationResult::Retired {
            report.execution = Some(super::clear_report::ExecutionCleanup::Retired);
        } else {
            let (outcome, detail) = result.outcome();
            tracing::warn!(session_key = key, outcome, %detail, "hosted clear could not end its execution");
            report.end_unconfirmed = true;
        }
        HostedEnd::Ended
    }
}

pub(super) fn note_retired_selector(
    cleared: Result<bool, String>,
    report: &mut ClearReport,
) -> bool {
    match cleared {
        Ok(true) => {
            report.conversation_reset = true;
            return true;
        }
        Ok(false) => report.fail("session_selector", "retired execution row moved on"),
        Err(error) => report.fail("session_selector", &error),
    }
    false
}

pub(super) async fn stop_released_turn(
    provider: &ProviderKind,
    token: Option<Arc<CancelToken>>,
    clear_source: &str,
) -> bool {
    use super::super::super::stop::{stop_active_turn_on, stop_host::StopTarget};
    let Some(token) = token else {
        return true;
    };
    let target = StopTarget::for_token(&token);
    #[cfg(unix)]
    let hosted = {
        use super::super::super::stop::{hosted_marked, stop_host::StopRefusal};
        matches!(&target, StopTarget::Refused { name, refusal: StopRefusal::Marker }
            if hosted_marked(name))
    };
    #[cfg(not(unix))]
    let hosted = false;
    let policy = crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession;
    let stop = stop_active_turn_on(&target, provider, &token, policy, clear_source).await;
    hosted || stop.may_clear_inflight()
}
