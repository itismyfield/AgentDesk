use poise::serenity_prelude::ChannelId;

use super::SharedData;
use crate::domain::provider::ProviderKind;

pub(crate) use super::host_defer_gate::host_decision_of;
use crate::services::session_host::host_decision::HostDecision;

pub(super) async fn diagnostic_pane(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    tmux_name: Option<&str>,
    include_cwd: bool,
) -> (&'static str, Option<String>) {
    use super::host_key_derivation::derive_hosted_lookup;
    use crate::db::dispatched_sessions::hosted_execution::{HostedLookup, HostedRecord};
    use crate::services::session_host::{model::HostPresence, registry};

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
    let Some(execution) = registry::execution_host(&record) else {
        return ("unsupported-host", None);
    };
    tokio::task::spawn_blocking(move || match execution.presence() {
        Some(HostPresence::Present) => {
            let cwd = include_cwd
                .then(|| execution.working_dir())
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

#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub(crate) enum ManagedReset {
    Applied(Option<String>),
    Refused(String),
}

impl ManagedReset {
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
        if let Err(error) =
            crate::services::discord::http::send_channel_message(http, channel_id, &notice).await
        {
            tracing::warn!(channel_id = channel_id.get(), %error, "refusal notice failed");
        }
        true
    }
}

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

pub(super) async fn managed_reset_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reset_provider_state: bool,
    recreate_session: bool,
    explicit_session_key: Option<&str>,
) -> Option<String> {
    #[cfg(unix)]
    if (reset_provider_state || recreate_session)
        && let Some(refusal) = super::external_adopt::external_refusal(shared, channel_id).await
    {
        return Some(refusal.to_owned());
    }
    if recreate_session || explicit_session_key.is_some() {
        return Some("no reset operation for a named session is authorized".into());
    }
    if !reset_provider_state {
        return None;
    }
    match host_decision_of(shared, provider, channel_id.get()).await {
        HostDecision::Unconfigured => {}
        HostDecision::Hosted { endpoint_key, .. } => {
            return Some(format!(
                "실행 중인 세션은 등록된 호스트에서만 초기화할 수 있어요({endpoint_key})"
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

#[cfg(all(test, unix))]
#[path = "admin_host_guard_tests.rs"]
pub(crate) mod tests;
