use poise::serenity_prelude as serenity;
use serenity::MessageId;
use std::sync::Arc;

use crate::services::provider::{CancelToken, ProviderKind};

use super::super::admin_host_guard::{ManagedReset, host_decision_of};
use super::super::catch_up::retry_state::clear_channel_discarding_catch_up_backlog;
use super::super::queue_io::{mailbox_cancel_all_waiting, mailbox_cancel_queued_primary_message};
use super::super::session_transition::SessionTransitionLease;
use super::config::claude_local_tui_relaunch_applies as relaunch_applies;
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
mod herdr_recovery;
pub(in crate::services::discord) use clear_report::ClearReport;
mod managed_reset;
#[cfg(all(test, unix))]
use managed_reset::VERIFIED_CODEX_RESET_REFUSAL;
pub(in crate::services::discord) use managed_reset::reset_managed_process_session;
pub(in crate::services::discord) use managed_reset::{
    verified_codex_reset_refusal, verified_codex_reset_refusal_for_target,
};
pub(crate) mod native;
mod relaunch;
mod relaunch_confirm;
#[cfg(all(test, unix))]
mod relaunch_tests;

use super::config::{
    clear_codex_goals_reset_pending_for_channel, clear_fast_mode_reset_pending_for_provider,
    fast_mode_reset_entry_matches_provider, fast_mode_reset_pending_for_provider,
    fast_mode_reset_pending_key, sync_session_reset_pending,
};

const SETTINGS_CHANGE: &str = "세션 설정 변경";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PendingSessionResetPlan {
    reset_source: &'static str,
    recreate_tmux: bool,
    action: PendingAction,
}

/// How a pending launch-setting change reaches the channel's provider.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingAction {
    /// End the provider session; the next launch starts a new one.
    Reset,
    /// Restart the live Claude TUI on its own session; the next launch resumes it.
    Relaunch,
    /// No process runs, so the next launch already takes the setting.
    ConsumeOnly,
}

fn pending_session_reset_plan(
    provider: &ProviderKind,
    fast_mode_reset_pending: bool,
    codex_goals_reset_pending: bool,
    model_reset_pending: bool,
    relaunch_pending: bool,
    claude_tui_pane: Option<relaunch::PaneState>,
) -> Option<PendingSessionResetPlan> {
    use relaunch::PaneState;
    // A reset another pending flag asks for covers a relaunch as well.
    let reset_asked = codex_goals_reset_pending || model_reset_pending;
    let action = match claude_tui_pane.filter(|_| !reset_asked) {
        Some(PaneState::ClaudeTuiLive) => PendingAction::Relaunch,
        Some(PaneState::None) => PendingAction::ConsumeOnly,
        Some(PaneState::Unknown) => return None,
        Some(PaneState::OtherLive) | None => PendingAction::Reset,
    };
    if fast_mode_reset_pending {
        return Some(PendingSessionResetPlan {
            reset_source: match action {
                PendingAction::Relaunch => "fast mode relaunch",
                _ => "fast mode reset pending",
            },
            recreate_tmux: matches!(provider, ProviderKind::Claude | ProviderKind::Codex),
            action,
        });
    }
    if codex_goals_reset_pending {
        return Some(PendingSessionResetPlan {
            reset_source: "codex goals reset pending",
            recreate_tmux: matches!(provider, ProviderKind::Codex),
            action: PendingAction::Reset,
        });
    }
    if model_reset_pending || relaunch_pending {
        return Some(PendingSessionResetPlan {
            reset_source: match action {
                PendingAction::Relaunch => "model relaunch",
                _ => "model session reset pending",
            },
            recreate_tmux: false,
            action: if model_reset_pending {
                PendingAction::Reset
            } else {
                action
            },
        });
    }
    None
}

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

    // Retry once across transient Discord lookup failures so selector cleanup still lands.
    for attempt in 0..2 {
        let live_channel_name =
            channel_id
                .to_channel(http)
                .await
                .ok()
                .and_then(|channel| match channel {
                    serenity::Channel::Guild(guild_channel) => Some(guild_channel.name),
                    _ => None,
                });
        let thread_parent = super::super::resolve_thread_parent(http, channel_id).await;
        if let Some(channel_name) =
            fallback_channel_name_for_clear(live_channel_name.as_deref(), thread_parent, channel_id)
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

fn fallback_channel_name_for_clear(
    live_channel_name: Option<&str>,
    thread_parent: Option<(serenity::ChannelId, Option<String>)>,
    channel_id: serenity::ChannelId,
) -> Option<String> {
    if let Some((parent_id, parent_name)) = thread_parent {
        let parent_name = parent_name.unwrap_or_else(|| parent_id.get().to_string());
        return Some(super::super::synthetic_thread_channel_name(
            &parent_name,
            channel_id,
        ));
    }

    live_channel_name.map(ToOwned::to_owned)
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
#[cfg(test)]
mod codex_clear_retirement_tests;
#[cfg(test)]
#[cfg(unix)]
mod codex_verified_clear_tests;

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

/// Apply pending launch settings, or defer them to a new session when the channel uses Herdr.
/// A reset refused for an unconfirmed host keeps its flags for a later turn.
pub(in crate::services::discord) async fn reset_provider_session_if_pending(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    fast_mode_channel_id: serenity::ChannelId,
    start: Option<ResetStart<'_>>,
) -> Option<ManagedReset> {
    let fast_mode_reset_pending =
        fast_mode_reset_pending_for_provider(shared, fast_mode_channel_id, provider);
    let codex_goals_reset_pending = matches!(provider, ProviderKind::Codex)
        && shared
            .overrides
            .codex_goals_session_reset_pending
            .contains(&fast_mode_channel_id);
    let model_reset_pending = shared
        .overrides
        .model_session_reset_pending
        .contains(&channel_id);
    let relaunch_pending =
        matches!(provider, ProviderKind::Claude) && relaunch_pending_for(shared, channel_id).await;
    let pending = fast_mode_reset_pending
        || codex_goals_reset_pending
        || model_reset_pending
        || relaunch_pending;
    let (applies, herdr) =
        super::config::pending_relaunch(shared, provider, channel_id, pending).await;
    if herdr {
        if defer_herdr_settings(shared, provider, channel_id, fast_mode_channel_id).await {
            relaunch::say(http, channel_id, relaunch::HERDR_NOTICE.to_string()).await;
        }
        return None;
    }

    // Only a change on a local Claude TUI is applied by restarting the process in place.
    let claude_tui_pane = if (fast_mode_reset_pending || relaunch_pending) && applies {
        Some(relaunch::pane_state(shared, provider, channel_id).await)
    } else {
        None
    };
    let Some(plan) = pending_session_reset_plan(
        provider,
        fast_mode_reset_pending,
        codex_goals_reset_pending,
        model_reset_pending,
        relaunch_pending,
        claude_tui_pane,
    ) else {
        sync_session_reset_pending(shared, channel_id);
        if fast_mode_channel_id != channel_id {
            sync_session_reset_pending(shared, fast_mode_channel_id);
        }
        return relaunch_on_fast_drift(http, shared, provider, channel_id, fast_mode_channel_id)
            .await;
    };
    let mut fallback = false;
    match plan.action {
        PendingAction::Reset => {}
        PendingAction::ConsumeOnly => {
            relaunch::forget_attempts(channel_id);
            release_relaunched(shared, provider, channel_id, fast_mode_channel_id).await;
            return None;
        }
        PendingAction::Relaunch => {
            let fast = super::config::channel_fast_mode_setting(shared, fast_mode_channel_id).await;
            let (model, effort) = if relaunch_pending {
                let (model, effort) =
                    super::channel_model_and_effort(shared, provider, channel_id).await;
                (Some(model), effort)
            } else {
                (None, None)
            };
            let requested = relaunch::Requested {
                feature: fast_mode_channel_id,
                fast,
                model,
                effort,
            };
            let source = plan.reset_source;
            let outcome =
                relaunch::run(http, shared, provider, channel_id, source, requested).await;
            match outcome {
                relaunch::Outcome::Applied(name) => {
                    release_relaunched(shared, provider, channel_id, fast_mode_channel_id).await;
                    return Some(ManagedReset::Applied(Some(name)));
                }
                relaunch::Outcome::Kept => return None,
                relaunch::Outcome::Undetermined => {
                    tracing::info!(
                        channel_id = channel_id.get(),
                        "relaunch waits: launch account unconfirmed"
                    );
                    return None;
                }
                relaunch::Outcome::Released => {
                    release_relaunched(shared, provider, channel_id, fast_mode_channel_id).await;
                    return None;
                }
                relaunch::Outcome::Refused(reason) => {
                    let reset = ManagedReset::Refused(reason);
                    reset.report(http, channel_id, SETTINGS_CHANGE).await;
                    return Some(reset);
                }
                relaunch::Outcome::Fallback => fallback = true,
            }
        }
    }
    let reset_source = match (fallback, fast_mode_reset_pending) {
        (true, true) => "fast mode reset pending",
        (true, false) => "model session reset pending",
        (false, _) => plan.reset_source,
    };
    let reset = reset_channel_provider_state(
        http,
        shared,
        provider,
        channel_id,
        reset_source,
        true,
        false,
        plan.recreate_tmux,
        start,
    )
    .await;
    // A refused reset keeps its pending flags; the channel is told why it did not apply.
    if reset.report(http, channel_id, SETTINGS_CHANGE).await {
        return Some(reset);
    }
    // A relaunch was promised to keep the context; a reset in its place says it did not.
    let promised = claude_tui_pane == Some(relaunch::PaneState::OtherLive) || relaunch_pending;
    let context_lost = if fallback {
        Some(relaunch::FALLBACK_NOTICE)
    } else if promised {
        Some(relaunch::OTHER_LIVE_NOTICE)
    } else {
        None
    };
    if let Some(notice) = context_lost {
        relaunch::say(http, channel_id, notice.to_string()).await;
    }

    if fast_mode_reset_pending {
        clear_fast_mode_reset_pending_for_provider(shared, fast_mode_channel_id, provider);
        persist_fast_mode_reset_marker(shared, fast_mode_channel_id, provider, false).await;
    }
    if codex_goals_reset_pending {
        clear_codex_goals_reset_pending_for_channel(shared, fast_mode_channel_id);
        persist_codex_goals_reset_marker(shared, fast_mode_channel_id, false).await;
    }
    if model_reset_pending {
        shared
            .overrides
            .model_session_reset_pending
            .remove(&channel_id);
    }
    if relaunch_pending {
        release_relaunch_pending(shared, channel_id).await;
    }
    sync_session_reset_pending(shared, channel_id);
    if fast_mode_channel_id != channel_id {
        sync_session_reset_pending(shared, fast_mode_channel_id);
    }
    Some(reset)
}

/// Consume tmux reset markers together with their stored copies before posting the notice.
async fn defer_herdr_settings(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    feature_channel_id: serenity::ChannelId,
) -> bool {
    let mut settings = shared.settings.write().await;
    let channel_key = channel_id.to_string();
    let feature_key = feature_channel_id.to_string();
    let relaunch =
        *provider == ProviderKind::Claude && settings.channel_relaunch_pending.remove(&channel_key);
    let model = shared
        .overrides
        .model_session_reset_pending
        .remove(&channel_id)
        .is_some();
    let fast = fast_mode_reset_pending_for_provider(shared, feature_channel_id, provider);
    let is_fast_marker =
        |entry: &str| fast_mode_reset_entry_matches_provider(entry, feature_channel_id, provider);
    shared
        .overrides
        .fast_mode_session_reset_pending
        .retain(|entry| !is_fast_marker(entry));
    let stored_fast = settings.channel_fast_mode_reset_pending.len();
    settings
        .channel_fast_mode_reset_pending
        .retain(|entry| !is_fast_marker(entry));
    let stored_fast = stored_fast != settings.channel_fast_mode_reset_pending.len();
    let goals = *provider == ProviderKind::Codex
        && clear_codex_goals_reset_pending_for_channel(shared, feature_channel_id);
    let stored_goals = *provider == ProviderKind::Codex
        && settings
            .channel_codex_goals_reset_pending
            .remove(&feature_key);
    sync_session_reset_pending(shared, channel_id);
    if feature_channel_id != channel_id {
        sync_session_reset_pending(shared, feature_channel_id);
    }
    let stored = relaunch || stored_fast || stored_goals;
    if let Some(token) = shared.http.cached_bot_token.get().filter(|_| stored) {
        save_bot_settings(token, &settings);
    }
    stored || model || fast || goals
}

/// Restarts a live local Claude TUI launched with a fast setting other than the channel's, on its
/// own session, though another session sharing the setting consumed the pending change.
async fn relaunch_on_fast_drift(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    fast_mode_channel_id: serenity::ChannelId,
) -> Option<ManagedReset> {
    let host = host_decision_of(shared, provider, channel_id.get()).await;
    if !relaunch_applies(provider, channel_id, &host) {
        return None;
    }
    let desired = super::config::channel_fast_mode_setting(shared, fast_mode_channel_id).await;
    if !relaunch::fast_drifted(shared, provider, channel_id, desired).await
        || relaunch::pane_state(shared, provider, channel_id).await
            != relaunch::PaneState::ClaudeTuiLive
    {
        return None;
    }
    let requested = relaunch::Requested {
        feature: fast_mode_channel_id,
        fast: desired,
        model: None,
        effort: None,
    };
    match relaunch::run(
        http,
        shared,
        provider,
        channel_id,
        "fast mode relaunch",
        requested,
    )
    .await
    {
        relaunch::Outcome::Applied(name) => Some(ManagedReset::Applied(Some(name))),
        _ => None,
    }
}

/// Drops the fast and model changes a relaunch, or a launch still to come, now carries.
async fn release_relaunched(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    fast_mode_channel_id: serenity::ChannelId,
) {
    if fast_mode_reset_pending_for_provider(shared, fast_mode_channel_id, provider) {
        clear_fast_mode_reset_pending_for_provider(shared, fast_mode_channel_id, provider);
        persist_fast_mode_reset_marker(shared, fast_mode_channel_id, provider, false).await;
        sync_session_reset_pending(shared, channel_id);
        if fast_mode_channel_id != channel_id {
            sync_session_reset_pending(shared, fast_mode_channel_id);
        }
    }
    release_relaunch_pending(shared, channel_id).await;
}

async fn relaunch_pending_for(shared: &SharedData, channel_id: serenity::ChannelId) -> bool {
    let settings = shared.settings.read().await;
    settings
        .channel_relaunch_pending
        .contains(&channel_id.get().to_string())
}

/// Drops the pendings an ended TUI's next launch reflects: relaunch, fast reset of the settings it
/// reads and model reset, under one settings lock, so a save after this keeps its own pending.
#[cfg(unix)]
pub(super) async fn consume_reflected(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
) {
    let mut settings = shared.settings.write().await;
    let key = channel_id.get().to_string();
    let mut removed = settings.channel_relaunch_pending.remove(&key);
    // The launch reads fast mode from the channel's own setting, else from its thread parent's.
    let own = settings.channel_fast_modes.contains_key(&key)
        || settings.channel_codex_goals.contains_key(&key);
    let parent = feature_settings_parent(channel_id).filter(|_| !own);
    let fast_channel = parent.unwrap_or(channel_id);
    let fast = clear_fast_mode_reset_pending_for_provider(shared, fast_channel, provider);
    if fast {
        let marker = fast_mode_reset_pending_key(fast_channel, provider);
        removed |= settings.channel_fast_mode_reset_pending.remove(&marker);
        let legacy = fast_channel.get().to_string();
        removed |= settings.channel_fast_mode_reset_pending.remove(&legacy);
    }
    let model = shared
        .overrides
        .model_session_reset_pending
        .remove(&channel_id);
    // Codex goals are a launch option too: the ended TUI's next launch reads them as well.
    let goals = *provider == ProviderKind::Codex
        && clear_codex_goals_reset_pending_for_channel(shared, channel_id);
    removed |= goals && settings.channel_codex_goals_reset_pending.remove(&key);
    if fast || goals || model.is_some() || removed {
        sync_session_reset_pending(shared, channel_id);
        sync_session_reset_pending(shared, fast_channel);
    }
    if let Some(token) = shared.http.cached_bot_token.get().filter(|_| removed) {
        save_bot_settings(token, &settings);
    }
}

/// Drops the channel's pending relaunch, in memory and on disk.
pub(super) async fn release_relaunch_pending(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) {
    let mut settings = shared.settings.write().await;
    let removed = settings
        .channel_relaunch_pending
        .remove(&channel_id.get().to_string());
    if let Some(token) = shared.http.cached_bot_token.get().filter(|_| removed) {
        save_bot_settings(token, &settings);
    }
}

/// Lets a newly saved setting of `channel`, or of a channel sharing it, retry a relaunch whose
/// kills failed.
pub(in crate::services::discord) fn forget_relaunch_failures(channel: serenity::ChannelId) {
    relaunch::forget_failures(channel);
}

pub(in crate::services::discord) fn cancel_relaunch_confirmation(channel: serenity::ChannelId) {
    relaunch_confirm::abort(channel);
}

fn choose_clear_session_key(
    explicit_session_key: Option<&str>,
    resolved_session_key: Option<String>,
) -> Option<String> {
    explicit_session_key
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(ToOwned::to_owned)
        .or(resolved_session_key)
}

pub(in crate::services::discord) async fn clear_channel_session_state(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    clear_source: &str,
) -> anyhow::Result<ClearReport> {
    clear_channel_session_state_with_session_key(
        http,
        shared,
        provider,
        channel_id,
        clear_source,
        None,
    )
    .await
}

/// Discards the channel's queue, stops its turn, forgets its provider session and ends the
/// session's process; anything it could not confirm is one warning line, never a refusal.
pub(in crate::services::discord) async fn clear_channel_session_state_with_session_key(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    clear_source: &str,
    explicit_session_key: Option<&str>,
) -> anyhow::Result<ClearReport> {
    clear_channel_session_state_with_audit(
        http,
        shared,
        provider,
        channel_id,
        clear_source,
        (explicit_session_key, None, None),
    )
    .await
}

#[cfg(unix)]
fn native_clear_is_herdr(
    shared: &SharedData,
    channel: serenity::ChannelId,
) -> adk_discord::services::discord::shared_state::PortFuture<'_, bool> {
    Box::pin(async move {
        host_decision_of(shared, &ProviderKind::Claude, channel.get())
            .await
            .is_herdr()
    })
}

pub(in crate::services::discord) type ClearAuthority<'a> =
    Option<&'a (dyn Fn(ClearStage<'_>) -> bool + Sync)>;

#[derive(Clone, Copy)]
pub(in crate::services::discord) enum ClearStage<'a> {
    Check,
    Commit(&'a str),
}
pub(in crate::services::discord) const EXPIRED_CLEAR_CHOICE: &str =
    "이미 처리되었거나 만료된 선택지예요.";

fn check_clear_authority(
    authority: ClearAuthority<'_>,
    stage: ClearStage<'_>,
) -> Result<(), &'static str> {
    if authority.is_some_and(|current| !current(stage)) {
        return Err(EXPIRED_CLEAR_CHOICE);
    }
    Ok(())
}

async fn legacy_clear_target(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: serenity::ChannelId,
    explicit_key: Option<&str>,
) -> Option<String> {
    let memory = shared
        .core
        .lock()
        .await
        .sessions
        .get(&channel)?
        .session_id
        .clone()?;
    let pool = shared.pg_pool.as_ref()?;
    let resolved = resolve_session_key_for_clear(http, shared, channel, provider).await;
    let key = choose_clear_session_key(explicit_key, resolved)?;
    let stored = crate::db::dispatched_sessions::load_provider_session_ids_pg(
        pool,
        &key,
        Some(provider.as_str()),
    )
    .await
    .ok()??;
    if stored.claude_session_id.is_none() && stored.raw_provider_session_id.is_none() {
        return None;
    }
    Some(
        serde_json::json!([
            "legacy",
            stored.resolved_session_key,
            stored.claude_session_id,
            stored.raw_provider_session_id,
            memory
        ])
        .to_string(),
    )
}

type ClearContext<'a, 'b, 'c> = (
    Option<&'a str>,
    Option<&'b mut clear_audit::ClearAudit<'c>>,
    ClearAuthority<'a>,
);

async fn clear_channel_session_state_with_audit(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    clear_source: &str,
    (explicit_session_key, mut audit, authority): ClearContext<'_, '_, '_>,
) -> anyhow::Result<ClearReport> {
    check_clear_authority(authority, ClearStage::Check).map_err(anyhow::Error::msg)?;
    let _manual_completion;
    let _card_completion;
    let first_pause = crate::services::tui_o::cutover::pause_codex_first(channel_id.get());
    #[cfg(unix)]
    let mut clear_driver = None;
    #[cfg(unix)]
    if let Some(result) = native::settlement::route_clear(
        shared,
        provider,
        channel_id,
        false,
        (
            explicit_session_key,
            audit
                .as_deref_mut()
                .map(|audit| audit as &mut dyn native::settlement::Checkpoint),
            authority,
        ),
        &mut clear_driver,
        native::CLEAR_ACTIONS,
    )
    .await
    {
        let report = match result {
            Ok(progress) => ClearReport {
                channel_id: channel_id.get(),
                ..ClearReport::from_native(&progress)
            },
            Err(detail) if detail == EXPIRED_CLEAR_CHOICE => {
                return Err(anyhow::Error::msg(detail));
            }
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
        return clear_teardown::finish(http, shared, channel_id, report).await;
    }
    let mut report = ClearReport {
        channel_id: channel_id.get(),
        ..ClearReport::default()
    };
    // A pane effect holding the transition is waited out for the usual window, then overtaken.
    let completion = || super::super::router::SessionTransitionCompletion::new(shared, channel_id);
    _manual_completion = authority.is_none().then(completion);
    let begin_clear = || {
        crate::services::herdr_launch::clear_epoch::begin_clear(
            provider.as_str(),
            &shared.token_hash,
            channel_id.get(),
        )
    };
    let manual_epoch = authority.is_none().then(begin_clear);
    let transition = shared.session_transition_locks.lock(channel_id);
    let wait = super::super::session_transition::SESSION_TRANSITION_LOCK_WAIT_TIMEOUT;
    let mut transition_guard = tokio::time::timeout(wait, transition.lock_owned())
        .await
        .ok();
    check_clear_authority(authority, ClearStage::Check).map_err(anyhow::Error::msg)?;
    if authority.is_some() && transition_guard.is_none() {
        anyhow::bail!("safety refusal clear transition busy");
    }
    _card_completion = authority.is_some().then(completion);
    let clear_epoch = manual_epoch.unwrap_or_else(begin_clear);
    #[cfg(unix)]
    if authority.is_some() && clear_epoch.overlapped_startup() {
        anyhow::bail!("safety refusal clear overlaps an unconfirmed launch");
    }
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
        && Box::pin(herdr_recovery::clear(
            shared,
            provider,
            channel_id,
            &mut transition_guard,
            &mut report,
            audit.as_deref_mut(),
            authority,
        ))
        .await
    {
        return clear_teardown::finish(http, shared, channel_id, report).await;
    }
    if let Some(audit) = audit.as_deref_mut() {
        // Stage only in-memory target info before queue discard so a sessions lock cannot block clear.
        audit.checkpoint(explicit_session_key).await;
    }
    if authority.is_some() {
        let target = legacy_clear_target(http, shared, provider, channel_id, explicit_session_key)
            .await
            .ok_or_else(|| anyhow::Error::msg(EXPIRED_CLEAR_CHOICE))?;
        check_clear_authority(authority, ClearStage::Commit(&target))
            .map_err(anyhow::Error::msg)?;
    }
    // The clear commits here, in memory: no write below can restore what it discarded.
    let cleared = clear_channel_discarding_catch_up_backlog(shared, provider, channel_id).await;
    if cleared.removed_token.is_some() {
        saturating_decrement_global_active(shared);
    }
    report.absorb(&cleared);
    #[cfg(unix)]
    report
        .settle_consents(shared, provider, channel_id, &cleared)
        .await;
    #[cfg(unix)]
    clear_teardown::resume_fence::set_channel(
        http,
        shared,
        provider,
        channel_id,
        explicit_session_key,
        &mut report,
    )
    .await;
    let resolved_session_key =
        resolve_session_key_for_clear(http, shared, channel_id, provider).await;
    let session_key = choose_clear_session_key(explicit_session_key, resolved_session_key);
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
    native::clear_session_memory(shared, channel_id).await;
    native::clear_process_reset_pending(shared, channel_id).await;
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

    drop(first_pause);
    clear_teardown::finish(http, shared, channel_id, report).await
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
    // Mutating tier like /clear and /resume: any authorized user passes this gate.
    if !super::enforce_slash_command_policy(&ctx, "/stop").await? {
        return Ok(());
    }

    ctx.defer().await?;

    log_command_received!(ctx.channel_id().get(), user_name, "/stop");

    let channel_id = ctx.channel_id();
    let forward_context =
        crate::services::session_forwarding::ForwardCallerContext::from_live_globals(
            ctx.data().shared.pg_pool.clone(),
        );
    match crate::services::session_forwarding::forward_remote_cancel_if_needed(
        &forward_context,
        &axum::http::HeaderMap::new(),
        &channel_id.get().to_string(),
        false,
    )
    .await
    {
        Ok(Some(answer)) => {
            ctx.say(super::stop::remote_cancel_reply(&answer)).await?;
            log_info_event!(
                "discord_cancel_acknowledged",
                channel_id = channel_id.get(),
                provider = ctx.data().provider.as_str(),
                status = "acknowledged",
            );
            return Ok(());
        }
        Ok(None) => {}
        Err(error) if error.status() == axum::http::StatusCode::NOT_FOUND => {
            ctx.say(super::NO_ACTIVE_TURN_RESPONSE).await?;
            return Ok(());
        }
        Err(error) => {
            tracing::error!(channel_id = channel_id.get(), error = %error, "/stop remote cancel failed closed");
            ctx.say("중지 요청을 owner에 전달하지 못했어요. 잠시 후 다시 시도해 주세요.")
                .await?;
            return Ok(());
        }
    }

    if let Err(error) = crate::services::session_forwarding::revalidate_local_cancel_owner(
        &forward_context,
        &channel_id.get().to_string(),
        None,
    )
    .await
    {
        tracing::error!(channel_id = channel_id.get(), error = %error, "/stop owner moved before local mutation");
        ctx.say("중지 요청 중 owner가 변경됐어요. 잠시 후 다시 시도해 주세요.")
            .await?;
        return Ok(());
    }

    let (shared, provider) = (&ctx.data().shared, &ctx.data().provider);
    let reply = super::stop::run_slash_stop(shared, provider, channel_id).await;
    ctx.say(reply.text()).await?;
    reply.finish(shared, provider, channel_id).await;
    Ok(())
}

// Dispatch aliases through the real slash action so owner checks and replies stay shared.
pub(super) async fn run_stop(ctx: Context<'_>) -> Result<(), Error> {
    let poise::Context::Application(app) = ctx else {
        return Err("Stop aliases require a slash interaction.".into());
    };
    let action = cmd_stop()
        .slash_action
        .ok_or("Stop slash action is unavailable.")?;
    match action(app).await {
        Ok(()) => Ok(()),
        Err(poise::FrameworkError::Command { error, .. }) => Err(error),
        Err(_) => Err("Stop slash action could not be dispatched.".into()),
    }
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
    if !super::enforce_slash_command_policy(&ctx, "/cancel-queued").await? {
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
        ctx.say("유효한 큐 메시지 ID를 입력해 주세요.").await?;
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
        ctx.say(format!(
            "큐 메시지 `{}`의 취소 저장 완료를 확인하지 못했어요. {}",
            message_id.get(),
            error
        ))
        .await?;
    } else if result.removed.is_some() {
        ctx.say(format!("큐 메시지 `{}`를 취소했어요.", message_id.get()))
            .await?;
    } else {
        ctx.say(format!(
            "큐 메시지 `{}`는 이미 처리됐거나 현재 채널의 대기열에 없어요.",
            message_id.get()
        ))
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
        ctx.say("권한이 없어 세션을 초기화하지 않았어요.").await?;
        return Ok(());
    }
    // Mutating tier like /stop and /resume: any authorized user passes this gate.
    if !super::enforce_slash_command_policy(&ctx, "/clear").await? {
        return Ok(());
    }

    {
        log_command_received!(ctx.channel_id().get(), user_name, "/clear");

        let http = ctx.serenity_context().http.clone();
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
                ctx.say(clear_audit::SESSION_CLEAR_FAILED_RESPONSE).await?;
                return Ok(());
            }
        };

        ctx.say(report.reply()).await?;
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

    use super::{choose_clear_session_key, parse_queued_message_id};

    #[test]
    fn queued_cancel_parser_accepts_exact_nonzero_ids_only() {
        assert_eq!(parse_queued_message_id(" 42 "), Some(MessageId::new(42)));
        assert_eq!(parse_queued_message_id("0"), None);
        assert_eq!(parse_queued_message_id("stale"), None);
    }

    #[test]
    fn explicit_session_key_wins_over_recomputed_channel_key() {
        for (explicit, recomputed, expected, case) in [
            (
                "claude/token/host:AgentDesk-claude-old-channel",
                "claude/token/host:AgentDesk-claude-renamed-channel",
                "claude/token/host:AgentDesk-claude-old-channel",
                "channel name drift",
            ),
            (
                "  ",
                "claude/token/host:AgentDesk-claude-channel",
                "claude/token/host:AgentDesk-claude-channel",
                "blank explicit key",
            ),
        ] {
            assert_eq!(
                choose_clear_session_key(Some(explicit), Some(recomputed.to_string())).as_deref(),
                Some(expected),
                "{case}"
            );
        }
    }
}

#[cfg(test)]
mod clear_end_tests;
#[cfg(test)]
mod clear_entry_tests;
#[cfg(test)]
mod clear_persist_failure_tests;

async fn persist_fast_mode_reset_marker(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    pending: bool,
) {
    let Some(token) = shared.http.cached_bot_token.get() else {
        return;
    };

    let channel_key = channel_id.get().to_string();
    let provider_key = fast_mode_reset_pending_key(channel_id, provider);
    let mut settings = shared.settings.write().await;
    if pending {
        settings
            .channel_fast_mode_reset_pending
            .remove(&channel_key);
        settings
            .channel_fast_mode_reset_pending
            .insert(provider_key);
    } else {
        settings
            .channel_fast_mode_reset_pending
            .remove(&channel_key);
        settings
            .channel_fast_mode_reset_pending
            .remove(&provider_key);
    }
    save_bot_settings(token, &settings);
}

async fn persist_codex_goals_reset_marker(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    pending: bool,
) {
    let Some(token) = shared.http.cached_bot_token.get() else {
        return;
    };

    let channel_key = channel_id.get().to_string();
    let mut settings = shared.settings.write().await;
    if pending {
        settings
            .channel_codex_goals_reset_pending
            .insert(channel_key);
    } else {
        settings
            .channel_codex_goals_reset_pending
            .remove(&channel_key);
    }
    save_bot_settings(token, &settings);
}

async fn clear_all_fast_mode_reset_markers(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
) {
    let Some(token) = shared.http.cached_bot_token.get() else {
        return;
    };

    let channel_key = channel_id.get().to_string();
    let suffix = format!(":{channel_key}");
    let mut settings = shared.settings.write().await;
    settings
        .channel_fast_mode_reset_pending
        .retain(|entry| entry != &channel_key && !entry.ends_with(&suffix));
    save_bot_settings(token, &settings);
}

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
