//! Host check for admin commands, HTTP routes and diagnostics that reach a session by its
//! tmux name: another or unknown host is reported as such, never probed or changed as tmux.

use poise::serenity_prelude::ChannelId;

use super::SharedData;
use crate::services::provider::ProviderKind;

pub(crate) use super::host_defer_gate::host_decision_of;
use crate::services::session_host::host_decision::HostDecision;

pub(super) async fn channel_refusal(
    _shared: &SharedData,
    _provider: &ProviderKind,
    _channel_id: u64,
    _session_name: &str,
) -> Option<String> {
    Some("this operation requires the channel's registered execution".into())
}

pub(super) async fn diagnostic_pane(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_name: Option<&str>,
    include_cwd: bool,
) -> (&'static str, Option<String>) {
    use super::host_key_derivation::derive_hosted_lookup;
    use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
    use crate::services::session_host::model::HostPresence;

    let Some(name) = tmux_name else {
        return ("unknown", None);
    };
    let Some(pool) = shared.pg_pool.as_ref() else {
        return ("unsupported-host", None);
    };
    let hashes = std::slice::from_ref(&shared.token_hash);
    let lookup = derive_hosted_lookup(pool, hashes, provider, channel_id.get(), name).await;
    let HostedLookup::Found(row) = lookup else {
        return ("unsupported-host", None);
    };
    let HostedRecord::Known(record) = row.record else {
        return ("unsupported-host", None);
    };
    let endpoints = crate::services::session_host::herdr_endpoints();
    tokio::task::spawn_blocking(move || match endpoints.execution_presence(&record) {
        Some(HostPresence::Present) => {
            let cwd = include_cwd
                .then(|| endpoints.working_dir(&record))
                .flatten()
                .and_then(|path| path.into_os_string().into_string().ok())
                .filter(|path| !path.trim().is_empty());
            ("alive", cwd)
        }
        Some(HostPresence::Missing) => ("missing", None),
        Some(HostPresence::ProbeFailed) => ("probe-failed", None),
        None => ("unsupported-host", None),
    })
    .await
    .unwrap_or(("probe-failed", None))
}

/// A managed reset's outcome; a refusal is never read as a channel with nothing to reset.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub(crate) enum ManagedReset {
    /// The reset ran; the channel's tmux name, when it has one.
    Applied(Option<String>),
    /// Nothing changed: the session's host is not a confirmed legacy tmux one.
    Refused(String),
}

impl ManagedReset {
    /// Tells the channel why `command` was not applied; `true` when it was refused.
    pub(crate) async fn report(
        &self,
        http: &poise::serenity_prelude::Http,
        channel_id: ChannelId,
        command: &str,
    ) -> bool {
        let Self::Refused(reason) = self else {
            return false;
        };
        let notice = format!("{command}을(를) 적용하지 않았어요: {reason}");
        if let Err(error) = channel_id.say(http, notice).await {
            tracing::warn!(channel_id = channel_id.get(), %error, "refusal notice failed");
        }
        true
    }
}

/// Puts back the input an intake took from `channel_id` when a refused reset stops it before
/// its turn: the uploads lead the channel's pending list again and its clear flag returns.
/// `false` when the channel has no session to take it back.
pub(crate) async fn return_intake_input(
    shared: &SharedData,
    channel_id: ChannelId,
    (uploads, was_cleared): (
        crate::services::cluster::attachment_transfer::uploads::PendingUploads,
        Option<bool>,
    ),
) -> bool {
    let mut data = shared.core.lock().await;
    let Some(session) = data.sessions.get_mut(&channel_id) else {
        let (channel_id, lost) = (channel_id.get(), uploads.len());
        tracing::warn!(
            channel_id,
            lost,
            "no session to return a refused intake's input to"
        );
        return false;
    };
    session.pending_uploads.splice(0..0, uploads);
    if let Some(cleared) = was_cleared {
        session.cleared = cleared;
    }
    true
}

/// Why a reset that kills or recreates the channel's managed session may not touch it. A
/// clear naming its target's own key is judged on that key before the channel's session.
pub(super) async fn managed_reset_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reset_provider_state: bool,
    recreate_session: bool,
    explicit_session_key: Option<&str>,
) -> Option<String> {
    if recreate_session || explicit_session_key.is_some() {
        return Some("no reset operation for a named session is authorized".into());
    }
    if !reset_provider_state {
        return None;
    }
    match host_decision_of(shared, provider, channel_id.get()).await {
        HostDecision::Unconfigured => {}
        HostDecision::Herdr { endpoint_key, .. } => {
            return Some(format!(
                "Herdr 실행은 등록된 호스트에서만 초기화할 수 있어요({endpoint_key})"
            ));
        }
        HostDecision::Hold(reason) => {
            return Some(format!(
                "실행 호스트를 확인하지 못해 초기화하지 않았어요({reason})"
            ));
        }
    }
    if super::host_defer_gate::nameless_channel_deferred(shared, provider, channel_id.get()).await {
        return Some("the channel's process state is unverified".into());
    }
    None
}

pub(super) async fn turn_release_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
) -> Option<String> {
    super::host_defer_gate::nameless_channel_deferred(shared, provider, channel_id.get())
        .await
        .then(|| "the channel's current execution is unverified".into())
}

#[cfg(all(test, unix))]
#[path = "admin_host_guard_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[cfg(unix)]
#[path = "admin_host_guard_verified_reset_tests.rs"]
pub(crate) mod verified_reset_tests;

#[cfg(all(test, unix))]
pub(crate) use tests::{
    before_verified_clear_recheck_for_tests, run_before_verified_clear_recheck_for_tests,
};
