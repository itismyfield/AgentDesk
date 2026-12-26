pub(in crate::services::discord) mod execution_cleanup;

use std::sync::Arc;

use poise::serenity_prelude as serenity;
use tokio::sync::OwnedMutexGuard;

use super::super::super::SharedData;
use super::ClearReport;
use crate::db::session_transcripts::{
    PreviousProviderSession, RecentContextBoundary, RecentContextBoundaryKind,
    record_recent_context_boundary,
};
use crate::services::provider::{CancelToken, ProviderKind};

#[cfg(unix)]
mod clear_end_record;
#[cfg(unix)]
pub(super) use clear_end_record::record_herdr_clear;
#[cfg(all(test, unix))]
mod clear_end_record_tests;
#[cfg(unix)]
pub(super) mod resume_fence;

pub(super) async fn finish(
    http: &Arc<serenity::Http>,
    shared: &SharedData,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    mut report: ClearReport,
) -> anyhow::Result<ClearReport> {
    #[cfg(not(unix))]
    let _ = (http, provider);
    #[cfg(unix)]
    let undone = report.native_completion.is_some() || report.execution.is_some();
    #[cfg(unix)]
    if *provider == ProviderKind::Claude
        && (report.conversation_reset || !(undone || report.end_unconfirmed))
    {
        super::super::super::thread_api::archive_threads(http.clone(), channel);
    }
    if report.confirmed() {
        let readiness = crate::services::tui_o::writer::host::process_readiness();
        let wait = super::super::super::session_transition::SESSION_TRANSITION_LOCK_WAIT_TIMEOUT;
        match tokio::time::timeout(wait, readiness.clear_blocked(channel.get())).await {
            Ok(Ok(())) => {
                if let Some(retire) =
                    crate::services::discord::safety_refusal_card::reset(channel.get(), None)
                {
                    retire.await;
                }
            }
            Ok(Err(error)) => report.fail("blocked_writer", &error),
            Err(_) => report.fail("blocked_writer", "writer readiness timed out"),
        }
    }
    if !report.confirmed()
        && let Some(mailbox) = shared.mailbox_peek(channel)
    {
        report.turn_continues = matches!(mailbox.cancel_token().await, Ok(Some(_)));
    }
    Ok(report)
}

pub(super) async fn write_boundary(
    shared: &SharedData,
    channel_id: serenity::ChannelId,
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
    channel_id: serenity::ChannelId,
    (_, session_key): (Option<&str>, Option<&str>),
    mut transition: Option<OwnedMutexGuard<()>>,
    (clear_epoch, stopped_turn): (
        &crate::services::herdr_launch::clear_epoch::ClearGuard,
        bool,
    ),
    report: &mut ClearReport,
) {
    let host = crate::services::discord::admin_host_guard::host_decision_of;
    let decision = host(shared, provider, channel_id.get()).await;
    #[cfg(unix)]
    let configured =
        decision != crate::services::session_host::host_decision::HostDecision::Unconfigured;
    let endpoint = decision.endpoint();
    #[cfg(unix)]
    if configured {
        use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
        if endpoint.is_none()
            && matches!(
                parent_policy(channel_id.get()),
                PolicyHost::Hosted {
                    via_parent: Some(_),
                    ..
                }
            )
        {
            report.end_unconfirmed = true;
            return;
        }
        drop(transition.take());
        clear_epoch.wait_idle().await;
        match end_herdr(
            shared,
            provider,
            (channel_id.get(), session_key),
            &mut transition,
            report,
            None,
        )
        .await
        {
            HerdrEnd::NoExecution if endpoint.is_some() => {}
            HerdrEnd::NoExecution => {
                report.end_unconfirmed = true;
                return;
            }
            HerdrEnd::Ended | HerdrEnd::Unconfirmed => return,
        }
    }
    #[cfg(not(unix))]
    let relay_vacant = *provider == ProviderKind::Antigravity && {
        drop(transition.take());
        clear_epoch.wait_idle().await;
        if end_relay(shared, provider, (channel_id.get(), session_key), report).await {
            return;
        }
        true
    };
    #[cfg(unix)]
    let relay_vacant = false;
    let row_end_confirmed = relay_vacant
        || endpoint.is_some()
        || crate::services::turn_host::ExecutionMode::for_channel(provider, channel_id.get())
            == crate::services::turn_host::ExecutionMode::NonTerminal;
    report.end_unconfirmed |= !row_end_confirmed;
    if let Some(key) = session_key {
        let close_row = stopped_turn
            && row_end_confirmed
            && transition.is_some()
            && endpoint.is_none()
            && !relay_vacant;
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
fn record_herdr_end(
    channel: u64,
    record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
) -> Result<(), String> {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    use crate::services::codex_tui::execution_end::herdr as codex_end;

    record_herdr_clear(channel, record);
    if record.state == HostedState::Retired {
        codex_end::clear_retired(channel, record)
    } else {
        codex_end::record_clear(channel, record)
    }
}

pub(super) async fn settle_agy_before_clear(
    shared: &Arc<SharedData>,
    channel: serenity::ChannelId,
    deadline: tokio::time::Instant,
) -> Result<(), String> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, load_channel_hosted_executions_pg as load,
    };
    use crate::services::discord::turn_stop::ChannelStop;
    use crate::services::tui_o::writer::agy_delivery::wait_for_execution;
    let provider = ProviderKind::Antigravity;
    let mut turn = None;
    if let Ok(Some(stop)) = ChannelStop::judge(shared, &provider, channel, None).await {
        let token = stop.token();
        turn = token.turn_nonce().and_then(|nonce| nonce.parse().ok());
        if !stop.refused() && !token.is_completion_cleanup() {
            stop.cancel_user().await;
        }
    }
    let (Some(root), Some(pool)) = (crate::config::runtime_root(), shared.pg_pool.as_ref()) else {
        return Err("agy clear storage unavailable".into());
    };
    let channel = channel.get();
    let rows = load(pool, provider.as_str(), &shared.token_hash, &[channel]).await;
    let execution = if let Some(HostedLookup::Found(row)) = rows.get(&channel)
        && let HostedRecord::Known(record) = &row.record
    {
        record.execution_nonce.parse().ok()
    } else {
        None
    };
    wait_for_execution(root, channel, (turn, execution), deadline)
        .await
        .map_err(|error| format!("{error:?}"))
}

pub(super) async fn close_agy_journal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: u64,
    execution: Option<&str>,
) -> Result<(), String> {
    use crate::services::tui_o::{ownership, writer::agy_delivery};
    if *provider != ProviderKind::Antigravity {
        return Ok(());
    }
    let root = crate::config::runtime_root().ok_or("agy clear runtime unavailable")?;
    if !agy_delivery::has_clear_work(&root, channel).map_err(|error| format!("{error:?}"))? {
        return Ok(());
    }
    let gate = ownership::gate(provider.as_str());
    let epoch = gate
        .current()
        .epoch()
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

#[cfg(windows)]
async fn end_relay(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    (channel, session_key): (u64, Option<&str>),
    report: &mut ClearReport,
) -> bool {
    use crate::db::dispatched_sessions::hosted_execution::{
        self as hosted, HostedCasOutcome, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
        http_force::clear_retired_selector_pg,
    };
    use crate::services::agy_acp::IdleRelay;
    let unconfirmed = |report: &mut ClearReport| {
        report.end_unconfirmed = true;
        true
    };
    let (Some(pool), Some(key)) = (shared.pg_pool.as_ref(), session_key) else {
        return unconfirmed(report);
    };
    let Ok(_transition) = shared
        .session_transition_locks
        .acquire(serenity::ChannelId::new(channel))
        .await
    else {
        return unconfirmed(report);
    };
    let row = match hosted::load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
        HostedLookup::Found(row) => Some(row),
        HostedLookup::Missing => None,
        _ => return unconfirmed(report),
    };
    let Some(row) = row.filter(|row| row.record != HostedRecord::Legacy) else {
        if let Err(error) = close_agy_journal(shared, provider, channel, None).await {
            report.fail("agy_delivery_clear", &error);
            return unconfirmed(report);
        }
        return false;
    };
    let HostedRecord::Known(record) = &row.record else {
        return unconfirmed(report);
    };
    if record.owner.channel_id != channel.to_string()
        || record.owner.provider != provider.as_str()
        || record.owner.discord_token_hash != shared.token_hash
        || record.location.is_some()
    {
        return unconfirmed(report);
    }
    match record.state {
        HostedState::Pending => return unconfirmed(report),
        HostedState::Retired => {}
        HostedState::Bound => {
            let ended = super::super::super::session_idle_cleanup::end_agy_relay(
                serenity::ChannelId::new(channel),
                record,
                (false, true),
            )
            .await;
            let retired = hosted::retire_pg(pool, &row, &record.owner, &record.execution_nonce);
            if !matches!(ended, Ok(IdleRelay::Sealed))
                || retired.await != Ok(HostedCasOutcome::Written)
            {
                return unconfirmed(report);
            }
            crate::services::tui_prompt_dedupe::withhold_herdr_execution(
                &record.owner.logical_key,
                Some(&record.execution_nonce),
            );
        }
    }
    if let Err(error) =
        close_agy_journal(shared, provider, channel, Some(&record.execution_nonce)).await
    {
        report.fail("agy_delivery_clear", &error);
    }
    let cleared = clear_retired_selector_pg(pool, row.session_id(), record).await;
    note_retired_selector(cleared, report);
    report.execution = Some(super::clear_report::ExecutionCleanup::Retired);
    true
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
pub(super) enum HerdrEnd {
    Ended,
    NoExecution,
    Unconfirmed,
}

#[cfg(unix)]
pub(super) async fn end_herdr(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    (channel, session_key): (u64, Option<&str>),
    transition: &mut Option<OwnedMutexGuard<()>>,
    report: &mut ClearReport,
    expected_child: Option<&crate::db::dispatched_sessions::hosted_execution::HostedObservation>,
) -> HerdrEnd {
    use super::super::super::herdr_terminate::{
        OperatorTerminate, TerminationResult, root_replaced, terminate_explicit_herdr,
    };
    use crate::db::dispatched_sessions::hosted_execution::http_force::clear_retired_selector_pg;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, HostedRecord, HostedState, load_hosted_execution_pg,
    };
    let (Some(pool), Some(key)) = (shared.pg_pool.as_ref(), session_key) else {
        tracing::warn!("herdr clear has no pool or session key to end its execution with");
        report.end_unconfirmed = true;
        return HerdrEnd::Unconfirmed;
    };
    use crate::services::session_host::thread_host::{PolicyHost, parent_policy};
    let unconfirmed = |report: &mut ClearReport| {
        report.end_unconfirmed = true;
        HerdrEnd::Unconfirmed
    };
    let transition = match transition.take() {
        Some(guard) => guard,
        None => {
            let Ok(guard) = shared
                .session_transition_locks
                .acquire(serenity::ChannelId::new(channel))
                .await
            else {
                return unconfirmed(report);
            };
            guard
        }
    };
    let parent = match parent_policy(channel) {
        PolicyHost::Hosted { via_parent, .. } => via_parent,
        PolicyHost::Unknown(_) => return unconfirmed(report),
        PolicyHost::Unconfigured => None,
    };
    if expected_child.is_some() && parent.is_none() {
        return unconfirmed(report);
    }
    let row = match load_hosted_execution_pg(pool, HostedLookupKey::SessionKey(key)).await {
        HostedLookup::Found(row) if expected_child.is_none_or(|expected| *expected == row) => row,
        HostedLookup::Missing if expected_child.is_none() => {
            if let Err(error) = close_agy_journal(shared, provider, channel, None).await {
                report.fail("agy_delivery_clear", &error);
                return unconfirmed(report);
            }
            return HerdrEnd::NoExecution;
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
            if let Err(error) = close_agy_journal(shared, provider, channel, None).await {
                report.fail("agy_delivery_clear", &error);
                return unconfirmed(report);
            }
            return HerdrEnd::NoExecution;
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
            if let Err(error) = close_agy_journal(shared, provider, channel, None).await {
                report.fail("agy_delivery_clear", &error);
                return unconfirmed(report);
            }
            return HerdrEnd::Ended;
        }
        _ => return unconfirmed(report),
    };
    if parent.is_some() {
        if let Err(reason) = root_replaced::check_child_clear(&shared.token_hash, pool, &row).await
        {
            tracing::warn!(session_key = key, %reason, "child end unconfirmed");
            return unconfirmed(report);
        }
    } else if record.state == HostedState::Retired {
        if let Err(reason) = record_herdr_end(channel, record) {
            report.fail("codex_retirement_capture", &reason);
        }
        if let Err(error) =
            close_agy_journal(shared, provider, channel, Some(&record.execution_nonce)).await
        {
            report.fail("agy_delivery_clear", &error);
        }
        let cleared = clear_retired_selector_pg(pool, session_id, record).await;
        note_retired_selector(cleared, report);
        report.execution = Some(super::clear_report::ExecutionCleanup::Retired);
        return HerdrEnd::Ended;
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
            let end = record_herdr_end(channel, record);
            let delivery = close_agy_journal(&clear_shared, &clear_provider, channel, Some(&record.execution_nonce)).await;
            let cleared = clear_retired_selector_pg(&selector_pool, session_id, record).await;
            let _ = answer.send((cleared, end, delivery));
        }
        drop(exclusion);
        TerminationResult::Retired
    })
    .for_clear();
    drop(transition);
    let result = terminate_explicit_herdr(request, shared.clone(), pool).await;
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
        tracing::warn!(session_key = key, outcome, %detail, "herdr clear could not end its execution");
        report.end_unconfirmed = true;
    }
    HerdrEnd::Ended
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
    use super::super::super::turn_stop::{stop_active_turn_on, stop_host::StopTarget};
    let Some(token) = token else {
        return true;
    };
    let target = StopTarget::for_token(provider, &token);
    #[cfg(unix)]
    let herdr = {
        use super::super::super::turn_stop::{herdr_marked, stop_host::StopRefusal};
        matches!(&target, StopTarget::Refused { name, refusal: StopRefusal::Marker }
            if herdr_marked(name))
    };
    #[cfg(not(unix))]
    let herdr = false;
    let policy = crate::domain::tmux_cleanup::TmuxCleanupPolicy::PreserveSession;
    let stop = stop_active_turn_on(&target, provider, &token, policy, clear_source).await;
    herdr || stop.may_clear_inflight()
}
