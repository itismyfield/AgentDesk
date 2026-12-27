use crate::services::discord::text_reply;
use poise::serenity_prelude as serenity;
use serenity::MessageId;
use std::sync::Arc;

use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::session_host::surface_policy::uses_relay;

use super::super::admin_host_guard::{ManagedReset, host_decision_of};
use super::super::catch_up::retry_state::clear_channel_discarding_catch_up_backlog;
use super::super::queue_io::{mailbox_cancel_all_waiting, mailbox_cancel_queued_primary_message};
use super::super::session_transition::SessionTransitionLease;
use super::config::provider_settings::feature_settings_parent;
use cancel_queued::autocomplete_cancel_queued;
mod cancel_queued;
use super::super::settings::save_bot_settings;
use super::super::{Context, Error, SharedData, check_auth, saturating_decrement_global_active};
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

const SETTINGS_CHANGE: &str = "세션 설정 변경";

async fn resolve_session_key_for_clear(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    if let Some(key) =
        super::super::adk_session::build_adk_session_key(shared, channel_id, provider, None).await
    {
        return Some(key);
    }

    for attempt in 0..2 {
        if let Some(channel_name) =
            super::super::session_runtime::fallback_channel_name(http, channel_id).await
        {
            return Some(build_fallback_session_key_for_clear(
                &shared.token_hash,
                provider,
                &channel_name,
            ));
        }
        if attempt == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
    None
}

fn build_fallback_session_key_for_clear(
    token_hash: &str,
    provider: &ProviderKind,
    channel_name: &str,
) -> String {
    let tmux_name = provider.build_tmux_session_name(channel_name);
    super::super::adk_session::build_namespaced_session_key(token_hash, provider, &tmux_name)
}

#[cfg(test)]
mod clear_wait_tests;
#[cfg(test)]
pub(in crate::services::discord) mod codex_clear_relaunch_tests;

#[allow(clippy::too_many_arguments)]
mod provider_reset;
pub(in crate::services::discord) use provider_reset::reset_channel_provider_state;

pub(in crate::services::discord) type ResetStart<'a> = (
    &'a tokio::sync::OwnedMutexGuard<()>,
    Option<&'a Arc<CancelToken>>,
);

fn provider_reset_transition<'a>(
    shared: &'a SharedData,
    channel: serenity::ChannelId,
    start: Option<ResetStart<'a>>,
) -> Option<SessionTransitionLease<'a, SharedData>> {
    match start {
        Some((guard, _)) => SessionTransitionLease::borrow(shared, channel, guard).ok(),
        None => SessionTransitionLease::try_acquire(shared, channel).ok(),
    }
}

pub(in crate::services::discord) async fn reset_provider_session_if_pending(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    fast_mode_channel_id: serenity::ChannelId,
    start: Option<ResetStart<'_>>,
) -> Option<ManagedReset> {
    let (fast, relaunch) = {
        let settings = shared.settings.read().await;
        (
            settings.fast_reset_pending(fast_mode_channel_id, Some(provider)),
            *provider == ProviderKind::Claude
                && settings
                    .channel_relaunch_pending
                    .contains(&channel_id.to_string()),
        )
    };
    let model = shared
        .overrides
        .model_session_reset_pending
        .contains(&channel_id);
    if !fast && !model && !relaunch {
        return None;
    }
    if host_decision_of(shared, provider, channel_id.get())
        .await
        .endpoint()
        .is_some()
    {
        let applied_now =
            *provider != ProviderKind::Antigravity && uses_relay(provider, channel_id.get());
        if defer_session_settings(shared, provider, channel_id, fast_mode_channel_id).await
            && !applied_now
            && let Err(error) = crate::services::discord::http::send_channel_message(
                http,
                channel_id,
                "현재 대화는 유지됩니다. 저장한 설정은 다음 세션을 시작할 때 적용됩니다.",
            )
            .await
        {
            tracing::warn!(channel_id = channel_id.get(), %error, "settings notice failed");
        }
        return None;
    }
    let reset = reset_channel_provider_state(http, shared, provider, channel_id, true, start).await;
    if reset.report(http, channel_id, SETTINGS_CHANGE).await {
        return Some(reset);
    }
    if model {
        shared
            .overrides
            .model_session_reset_pending
            .remove(&channel_id);
    }
    if fast || relaunch {
        let mut settings = shared.settings.write().await;
        consume_saved_settings(
            shared,
            &mut settings,
            fast.then_some(fast_mode_channel_id),
            Some(provider),
            relaunch.then_some(channel_id),
        );
    }
    Some(reset)
}

async fn defer_session_settings(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    feature_channel_id: serenity::ChannelId,
) -> bool {
    let mut settings = shared.settings.write().await;
    let model = shared
        .overrides
        .model_session_reset_pending
        .remove(&channel_id)
        .is_some();
    let relaunch = (*provider == ProviderKind::Claude).then_some(channel_id);
    consume_saved_settings(
        shared,
        &mut settings,
        Some(feature_channel_id),
        Some(provider),
        relaunch,
    ) || model
}

fn consume_saved_settings(
    shared: &SharedData,
    settings: &mut super::super::DiscordBotSettings,
    fast_channel: Option<serenity::ChannelId>,
    provider: Option<&ProviderKind>,
    relaunch_channel: Option<serenity::ChannelId>,
) -> bool {
    let fast = fast_channel.is_some_and(|id| settings.clear_fast_reset(id, provider));
    let relaunch = relaunch_channel
        .is_some_and(|id| settings.channel_relaunch_pending.remove(&id.to_string()));
    if let Some(token) = shared
        .http
        .cached_bot_token
        .get()
        .filter(|_| fast || relaunch)
    {
        save_bot_settings(token, settings);
    }
    fast || relaunch
}

#[cfg(unix)]
pub(super) async fn consume_reflected(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) {
    let mut settings = shared.settings.write().await;
    let own = settings
        .channel_fast_modes
        .contains_key(&channel_id.to_string());
    let fast_channel = feature_settings_parent(channel_id)
        .filter(|_| !own)
        .unwrap_or(channel_id);
    shared
        .overrides
        .model_session_reset_pending
        .remove(&channel_id);
    consume_saved_settings(
        shared,
        &mut settings,
        Some(fast_channel),
        Some(provider),
        Some(channel_id),
    );
}

pub(in crate::services::discord) async fn clear_channel_session_state(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    clear_source: &str,
) -> anyhow::Result<ClearReport> {
    clear_channel_session_state_with_audit(http, shared, provider, channel_id, clear_source, None)
        .await
}

async fn clear_channel_session_state_with_audit(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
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
        return clear_teardown::finish(http, shared, provider, channel_id, report).await;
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
        return clear_teardown::finish(http, shared, provider, channel_id, report).await;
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
    clear_teardown::finish(http, shared, provider, channel_id, report).await
}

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
            text_reply::say(ctx, super::NO_ACTIVE_TURN_RESPONSE).await?;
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

pub(super) fn parse_queued_message_id(raw: &str) -> Option<MessageId> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .map(MessageId::new)
}

/// /cancel-queued [message_id] — Pick one waiting input, or omit the ID to clear waiting inputs.
///
/// Running turns and inputs already being delivered continue normally.
#[poise::command(slash_command, rename = "cancel-queued")]
pub(in crate::services::discord) async fn cmd_cancel_queued(
    ctx: Context<'_>,
    #[description = "Waiting input ID; omit to clear all waiting inputs"]
    #[autocomplete = "autocomplete_cancel_queued"]
    message_id: Option<String>,
) -> Result<(), Error> {
    if !check_auth(
        ctx.author().id,
        &ctx.author().name,
        &ctx.data().shared,
        &ctx.data().token,
    )
    .await
    {
        return Ok(());
    }
    ctx.defer().await?;
    let Some(raw) = message_id else {
        let report =
            mailbox_cancel_all_waiting(&ctx.data().shared, &ctx.data().provider, ctx.channel_id())
                .await;
        return super::super::formatting::send_long_message_ctx(
            ctx,
            &cancel_queued::clear_reply(&report),
        )
        .await;
    };
    let Some(message_id) = parse_queued_message_id(&raw) else {
        text_reply::say(ctx, "유효한 큐 메시지 ID를 입력해 주세요.").await?;
        return Ok(());
    };
    let result = mailbox_cancel_queued_primary_message(
        &ctx.data().shared,
        &ctx.data().provider,
        ctx.channel_id(),
        message_id,
    )
    .await;
    if let Some(error) = result.persistence_error {
        text_reply::say(
            ctx,
            format!(
                "큐 메시지 `{}`의 취소 저장 완료를 확인하지 못했어요. {}",
                message_id.get(),
                error
            ),
        )
        .await?;
    } else if result.removed.is_some() {
        text_reply::say(
            ctx,
            format!("큐 메시지 `{}`를 취소했어요.", message_id.get()),
        )
        .await?;
    } else {
        text_reply::say(
            ctx,
            format!(
                "큐 메시지 `{}`는 이미 처리됐거나 현재 채널의 대기열에 없어요.",
                message_id.get()
            ),
        )
        .await?;
    }
    Ok(())
}

/// /clear — Clear AI conversation history
#[poise::command(slash_command, rename = "clear")]
pub(in crate::services::discord) async fn cmd_clear(ctx: Context<'_>) -> Result<(), Error> {
    ctx.defer().await?;
    let user_id = ctx.author().id;
    let user_name = &ctx.author().name;
    if !check_auth(user_id, user_name, &ctx.data().shared, &ctx.data().token).await {
        text_reply::say(ctx, "권한이 없어 세션을 초기화하지 않았어요.").await?;
        return Ok(());
    }

    {
        log_command_received!(ctx.channel_id().get(), user_name, "/clear");

        let http = ctx.data().shared.provider_http(ctx.serenity_context());
        let report = match clear_audit::ClearCommand::Slash
            .run(
                &http,
                &ctx.data().shared,
                &ctx.data().provider,
                ctx.channel_id(),
                user_id,
            )
            .await
        {
            Ok(report) => report,
            Err(error) => {
                tracing::error!(channel_id = ctx.channel_id().get(), %error, "clear failed");
                text_reply::say(ctx, clear_audit::failure_reply(&error)).await?;
                return Ok(());
            }
        };

        text_reply::say(ctx, report.reply()).await?;
        log_info_event!(
            "discord_session_cleared",
            channel_id = ctx.channel_id().get(),
            provider = ctx.data().provider.as_str(),
            user_name = %user_name,
            status = if report.confirmed() { "cleared" } else { "partial" },
        );
        Ok(())
    }
}

#[cfg(test)]
mod soft_clear_notify_tests {
    use poise::serenity_prelude::MessageId;

    use super::parse_queued_message_id;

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
    channel: serenity::ChannelId,
    discarded: std::collections::BTreeSet<u64>,
) {
    super::super::catch_up::retry_state::discard_cleared_backlog(
        shared,
        &ProviderKind::Claude,
        channel,
        discarded.into_iter(),
    );
}

use crate::services::turn_orchestrator::native_settlement::ClearHostTarget;
use adk_discord::services::discord::shared_state::IdleClear;
#[cfg(unix)]
async fn clear_idle(
    IdleClear(http, shared): IdleClear<'_>,
    channels: &[u64],
    actor: &str,
) -> Result<Vec<Option<ClearHostTarget>>, bool> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedRecord, HostedState,
    };
    use crate::services::hosted_launch::runtime_marker::{Release, release};
    use adk_discord::services::discord::turn_finalizer::active_supply::canonical_host;
    use clear_audit::ClearAudit;
    use serenity::ChannelId;
    let pool = shared.pg_pool.as_ref().ok_or(false)?;
    let owners = shared.restart.native_channel_owners.get().ok_or(false)?;
    let provider = &shared.provider;
    if crate::services::agy_acp::dialect::Dialect::named(provider.as_str()).is_none() {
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
        let report = clear_teardown::finish(http, shared, provider, channel, report)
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

#[cfg(windows)]
pub(crate) use clear_idle_direct as clear_idle;

#[cfg(any(windows, test))]
pub(crate) async fn clear_idle_direct(
    IdleClear(http, shared): IdleClear<'_>,
    channels: &[u64],
    actor: &str,
) -> Result<Vec<Option<ClearHostTarget>>, bool> {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedLookup, HostedRecord, HostedState, retire_pg,
    };
    use crate::db::dispatched_sessions::rotation_selector::{
        SelectorClear, capture_selector_pg, clear_absent_selector_pg, clear_selector_pg,
    };
    use crate::services::discord::previous_provider_session::canonical_lookup;
    use crate::services::discord::session_idle_cleanup as idle;
    use crate::services::{
        agy_acp::{IdleRelay, dialect::Dialect},
        hosted_launch,
        session_host::registry,
    };
    use clear_audit::ClearAudit;
    use serenity::ChannelId;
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
        let transition = shared
            .session_transition_locks
            .lock(channel)
            .try_lock_owned()
            .map_err(|_| false)?;
        if epoch.overlapped_startup()
            || !idle::agy_delivery_idle(shared, channel)
            || shared.has_active_recorded_mailbox(id).await.unwrap_or(true)
        {
            return Err(false);
        }
        let row = match canonical_lookup(pool, hash, &shared.provider, channel).await {
            HostedLookup::Missing => None,
            HostedLookup::Found(row) => Some(row),
            HostedLookup::Unknown(_) | HostedLookup::Conflict(_) => return Err(false),
        };
        let mut setup = None;
        if let Some(row) = &row {
            if row.session_key().is_none() || !matches!(row.turn_nonce(pool).await, Ok(None)) {
                return Err(false);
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
                    match (record.state, record.expected.is_some()) {
                        (HostedState::Bound, true) => {
                            let Ok(Some(ids)) = row.provider_session_ids(pool).await else {
                                return Err(false);
                            };
                            let setup_only = ids.raw_provider_session_id.is_none();
                            if !idle::agy_custody_settled(record, setup_only).await {
                                return Err(false);
                            }
                            setup = Some(setup_only);
                        }
                        (HostedState::Retired, false)
                            if matches!(hosted_launch::relay_inactive(record), Ok(true)) => {}
                        (HostedState::Retired, true) if registry::agy_process_ended(record) => {}
                        _ => return Err(false),
                    }
                }
                _ => return Err(false),
            }
        }
        held.insert(id, (epoch, transition, row, setup));
    }
    let mut results = Vec::new();
    for &id in channels {
        let partial = !results.is_empty();
        let channel = ChannelId::new(id);
        let (_, _, row, setup) = &held[&id];
        let mut audit = ClearAudit::new(pool, channel, actor, "/node");
        let key = row.as_ref().and_then(|row| row.session_key());
        audit.checkpoint(key).await;
        let proof = if let Some(row) = row
            && let HostedRecord::Known(record) = &row.record
        {
            if let Some(setup_only) = setup {
                match idle::end_agy_relay(record, *setup_only).await {
                    Ok(IdleRelay::Pending) | Err(_) => return Err(partial),
                    Ok(IdleRelay::Retiring) => return Err(true),
                    Ok(IdleRelay::Sealed) => {}
                }
                if !idle::agy_delivery_idle(shared, channel)
                    || !matches!(
                        retire_pg(pool, row, &record.owner, &record.execution_nonce).await,
                        Ok(HostedCasOutcome::Written)
                    )
                {
                    return Err(true);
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
        clear_teardown::close_agy_journal(shared, &shared.provider, id, nonce)
            .await
            .map_err(|_| partial || row.is_some())?;
        let request = uuid::Uuid::new_v4();
        if let Some(row) = row {
            let expected = nonce.map(|n| (n, None));
            let channel_id = id.to_string();
            let session = row.session_id();
            let capture = capture_selector_pg(pool, session, provider, hash, &channel_id, expected);
            let snapshot = capture.await.map_err(|_| true)?.ok_or(true)?;
            let cleared = clear_selector_pg(pool, &snapshot, request).await;
            if !matches!(cleared, Ok(SelectorClear::Cleared)) {
                return Err(true);
            }
        } else if !matches!(
            clear_absent_selector_pg(pool, provider, hash, id, request).await,
            Ok(true)
        ) {
            return Err(partial);
        }
        native::clear_session_memory(shared, channel)
            .await
            .map_err(|_| true)?;
        let report = ClearReport {
            channel_id: id,
            conversation_reset: true,
            discarded: Some(Default::default()),
            ..Default::default()
        };
        let report = clear_teardown::finish(http, shared, &shared.provider, channel, report)
            .await
            .map_err(|_| true)?;
        audit.finish(&report).await;
        if !report.confirmed() {
            return Err(true);
        }
        results.push(proof);
    }
    Ok(results)
}
