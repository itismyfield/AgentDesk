use poise::serenity_prelude as serenity;
use std::sync::Arc;

use crate::services::provider::ProviderKind;
use crate::services::session_host::surface_policy::uses_relay;

#[cfg(all(test, unix))]
use super::super::admin_host_guard::ManagedReset;
use super::super::catch_up::scan_progress::clear_channel_discarding_catch_up_backlog;
pub(super) mod cancel_queued;
use super::super::{Context, Error, SharedData, check_auth, saturating_decrement_global_active};
use crate::services::discord::text_reply;
use clear_teardown::stop_released_turn;
pub(super) mod clear_audit;
mod clear_report;
mod clear_teardown;
pub(in crate::services::discord) use clear_teardown::execution_cleanup;
#[cfg(unix)]
mod retired_clear;
pub(in crate::services::discord) use clear_report::ClearReport;
#[cfg(all(test, unix))]
mod model_catalog_observation_tests;
pub(crate) mod native;

#[cfg(test)]
mod clear_wait_tests;
#[cfg(test)]
pub(in crate::services::discord) mod codex_clear_relaunch_tests;

#[allow(clippy::too_many_arguments)]
mod provider_reset;
#[cfg(all(test, unix))]
use provider_reset::build_fallback_session_key_for_clear;
#[cfg(unix)]
pub(super) use provider_reset::consume_reflected;
use provider_reset::{consume_saved_settings, resolve_session_key_for_clear};
pub(in crate::services::discord) use provider_reset::{
    reset_channel_provider_state, reset_provider_session_if_pending,
};

/// /stop — Cancel in-progress AI request
///
/// Interrupts the current turn while preserving its session. Native TUI turns
/// remain observed until termination before mailbox cancellation is published.
#[poise::command(slash_command, rename = "stop")]
pub(in crate::services::discord) async fn cmd_stop(ctx: Context<'_>) -> Result<(), Error> {
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        return Ok(());
    }

    run_authorized_stop(ctx).await
}

pub(super) async fn run_authorized_stop(ctx: Context<'_>) -> Result<(), Error> {
    use super::stop;
    use crate::services::session_forwarding::{
        ForwardCallerContext, revalidate_local_cancel_owner,
    };

    ctx.defer().await?;
    let channel_id = ctx.channel_id();
    log_command_received!(channel_id.get(), &ctx.author().name, "/stop");

    let (shared, provider) = (&ctx.data().shared, &ctx.data().provider);
    let forward = ForwardCallerContext::from_live_globals(shared.pg_pool.clone());
    match stop::forward_cancel(&forward, channel_id).await {
        Ok(Some(answer)) => {
            text_reply::say(ctx, answer).await?;
            log_info_event!(
                "discord_cancel_acknowledged",
                channel_id = channel_id.get(),
                provider = provider.as_str(),
                status = "acknowledged",
            );
            return Ok(());
        }
        Ok(None) => {}
        Err((axum::http::StatusCode::NOT_FOUND, _)) => {
            text_reply::say(ctx, stop::NO_ACTIVE_TURN_RESPONSE).await?;
            return Ok(());
        }
        Err((_, error)) => {
            tracing::error!(channel_id = channel_id.get(), error = %error, "/stop remote cancel failed closed");
            text_reply::say(ctx, stop::FORWARD_FAILED).await?;
            return Ok(());
        }
    }

    if let Err(error) = revalidate_local_cancel_owner(&forward, &channel_id.to_string(), None).await
    {
        tracing::error!(channel_id = channel_id.get(), error = %error, "/stop owner moved before local mutation");
        text_reply::say(
            ctx,
            "중지 요청 중 owner가 변경됐어요. 잠시 후 다시 시도해 주세요.",
        )
        .await?;
        return Ok(());
    }

    let reply = stop::run_slash_stop(shared, provider, channel_id).await;
    let notice = text_reply::say(ctx, reply.text()).await;
    reply.finish(shared, provider, channel_id).await;
    notice.map_err(Into::into)
}

pub(in crate::services::discord) async fn clear_channel_session_state(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: crate::domain::ids::ChannelId,
    clear_source: &str,
) -> anyhow::Result<ClearReport> {
    clear_channel_session_state_with_audit(http, shared, provider, channel_id, clear_source, None)
        .await
}

async fn clear_channel_session_state_with_audit(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: crate::domain::ids::ChannelId,
    clear_source: &str,
    mut audit: Option<&mut clear_audit::ClearAudit<'_>>,
) -> anyhow::Result<ClearReport> {
    #[cfg(unix)]
    let _order = {
        use super::super::queue_io::input_owner::restart_gate::held;
        let changing = || held(shared, channel_id).is_some_and(|(_, mode)| mode);
        let refusal = "전환 중이에요. 전환이 끝난 뒤 다시 시도해 주세요.";
        anyhow::ensure!(!changing(), refusal);
        let order = crate::services::session_host::thread_host::order(channel_id.get()).await;
        anyhow::ensure!(!changing(), refusal);
        order
    };
    #[cfg(unix)]
    if let Some(refusal) = super::super::external_adopt::external_refusal(shared, channel_id).await
    {
        anyhow::bail!(refusal);
    }
    let first_pause = crate::services::tui_o::cutover::pause_codex_first(channel_id.get());
    #[cfg(unix)]
    if let Some(result) = native::settlement::route_clear(
        shared,
        provider,
        channel_id,
        false,
        audit
            .as_deref_mut()
            .map(|audit| audit as &mut dyn native::settlement::Checkpoint),
        native::APPLY,
    )
    .await
    {
        let report = match result {
            Ok(progress) => ClearReport {
                channel_id: channel_id.get(),
                ..ClearReport::from_native(&progress)
            },
            Err(detail) => {
                let mut report = ClearReport {
                    channel_id: channel_id.get(),
                    ..ClearReport::default()
                };
                report.native_completion = Some(false);
                report.fail("native_clear", &detail);
                report
            }
        };
        return clear_teardown::finish(shared, provider, channel_id, report).await;
    }
    let mut report = ClearReport {
        channel_id: channel_id.get(),
        ..ClearReport::default()
    };
    let _completion = super::super::router::SessionTransitionCompletion::new(shared, channel_id);
    let clear_epoch = crate::services::hosted_launch::clear_epoch::begin_clear(
        provider.as_str(),
        &shared.token_hash,
        channel_id.get(),
    );
    let relayed = uses_relay(provider, channel_id.get());
    #[cfg(unix)]
    if relayed {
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
    if !clear_epoch.overlapped_startup()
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
    let cleared = clear_channel_discarding_catch_up_backlog(shared, provider, channel_id).await;
    if cleared.removed_token.is_some() {
        saturating_decrement_global_active(shared);
    }
    report.absorb(&cleared);
    #[cfg(unix)]
    clear_teardown::resume_fence::set_channel(http, shared, provider, channel_id, &mut report)
        .await;
    let session_key = resolve_session_key_for_clear(http, shared, channel_id, provider).await;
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
    if let Err(error) = native::clear_session_memory(shared, channel_id).await {
        report.fail("terminal_move", &error);
    }
    let captured_turn = cleared.removed_token.is_some();
    let stopped = stop_released_turn(provider, cleared.removed_token, clear_source).await;
    report.stop_unconfirmed = !stopped;

    if let (Some(audit), Some(session_key)) = (audit.as_deref_mut(), session_key.as_deref()) {
        audit.record_session_key(session_key).await;
    }
    let session = (tmux_name.as_deref(), session_key.as_deref());
    let transition = transition_guard.take();
    Box::pin(clear_teardown::end_session(
        shared,
        provider,
        channel_id,
        session,
        transition,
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
impl native::settlement::Checkpoint for clear_audit::ClearAudit<'_> {
    fn checkpoint<'a>(
        &'a mut self,
        target: Option<(i64, Option<&'a str>)>,
    ) -> adk_discord::services::discord::shared_state::PortFuture<'a, ()> {
        Box::pin(async move {
            match target {
                Some((row, locator)) => self.checkpoint_hosted(row, locator).await,
                None => self.checkpoint(None).await,
            }
        })
    }
}

#[cfg(unix)]
fn discard_native_cleared(
    shared: &SharedData,
    channel: crate::domain::ids::ChannelId,
    discarded: std::collections::BTreeSet<u64>,
) {
    super::super::catch_up::scan_progress::discard_cleared_backlog(
        shared,
        &ProviderKind::Claude,
        channel,
        discarded.into_iter(),
    );
}

#[cfg(unix)]
use crate::services::turn_orchestrator::native_settlement::ClearHostTarget;
#[cfg(unix)]
use adk_discord::services::discord::shared_state::IdleClear;
#[cfg(unix)]
async fn clear_idle(
    IdleClear(_, shared): IdleClear<'_>,
    channels: &[u64],
    actor: &str,
) -> Result<Vec<Option<ClearHostTarget>>, bool> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState,
    };
    use crate::domain::ids::ChannelId;
    use crate::services::hosted_launch::runtime_marker::{Release, release};
    use adk_discord::services::discord::turn_finalizer::active_supply::canonical_host;
    use clear_audit::ClearAudit;
    let pool = shared.pg_pool.as_ref().ok_or(false)?;
    let owners = shared.restart.native_channel_owners.get().ok_or(false)?;
    let provider = &shared.provider;
    if !matches!(provider, ProviderKind::Claude | ProviderKind::Codex) {
        return Err(false);
    }
    let mut family = Vec::new();
    for &id in channels {
        let channel = ChannelId::new(id);
        let owner = owners.channel(id).await.map_err(|_| false)?;
        let state = owner.try_lock().map_err(|_| false)?;
        if state
            .settlement()
            .clear_fence()
            .is_some_and(|c| !c.confirmed())
            || state
                .settlement()
                .attempts()
                .any(|(_, a)| a.phase.awaits_native_clear() && a.attribution.is_some())
        {
            return Err(false);
        }
        drop(state);
        match canonical_host(shared, pool, channel).await {
            HostedLookup::Missing => {}
            HostedLookup::Found(row) => match &row.record {
                HostedRecord::Legacy => {}
                HostedRecord::Known(host)
                    if host.state == HostedState::Retired
                        || host.state == HostedState::Bound
                            && crate::services::session_host::hosted_run::of(host)
                                .is_some_and(|run| run.rests()) => {}
                _ => return Err(false),
            },
            _ => return Err(false),
        }
        family.push((channel, owner));
    }
    let mut ended = Vec::new();
    for (channel, owner) in family {
        let partial = !ended.is_empty();
        let _order = crate::services::session_host::thread_host::order(channel.get()).await;
        let _driver = owner.clear_driver.try_lock().map_err(|_| partial)?;
        let mut audit = ClearAudit::new(pool, channel, actor, "/node");
        let progress = Box::pin(native::settlement::settle(
            shared,
            channel,
            &owner,
            false,
            Some(&mut audit),
            native::APPLY,
            true,
        ))
        .await
        .map_err(|error| {
            tracing::warn!(%error, "idle clear failed");
            partial
        })?;
        let report = ClearReport {
            channel_id: channel.get(),
            ..ClearReport::from_native(&progress)
        };
        let report = clear_teardown::finish(shared, provider, channel, report)
            .await
            .map_err(|_| true)?;
        audit.finish(&report).await;
        if !report.confirmed() || !report.conversation_reset {
            return Err(true);
        }
        let host = adk_discord::services::discord::native_owners::ended_host(&progress)
            .map_err(|_| true)?;
        if let Some(host) = &host {
            release(&host.execution, Release::Detaching)
                .await
                .map_err(|_| true)?;
        }
        ended.push(host);
    }
    Ok(ended)
}
