use crate::domain::ids::ChannelId;

use super::SharedData;
use crate::domain::provider::ProviderKind;

pub use super::host_defer_gate::host_decision_of;
use crate::services::session_host::host_decision::HostDecision;

pub async fn diagnostic_pane(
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

pub async fn managed_reset_refusal(
    shared: &SharedData,
    provider: &ProviderKind,
    channel_id: ChannelId,
    reset_provider_state: bool,
    recreate_session: bool,
    explicit_session_key: Option<&str>,
) -> Option<String> {
    #[cfg(unix)]
    if (reset_provider_state || recreate_session)
        && let Some(refusal) = super::external_sessions::external_refusal(shared, channel_id).await
    {
        return Some(refusal.to_owned());
    }
    if recreate_session || explicit_session_key.is_some() {
        return Some("이름이 지정된 세션은 초기화할 수 없어요.".into());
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
                "{} 초기화하지 않았어요. {reason}",
                super::actions::channel_settings::notices::NO_HOST
            ));
        }
    }
    if super::host_defer_gate::nameless_channel_deferred(shared, provider, channel_id.get()).await {
        return Some("채널의 현재 실행을 확인하지 못했어요.".into());
    }
    None
}

#[cfg(all(any(test, feature = "test-support"), unix))]
#[path = "admin_guard/fixture"]
pub mod fixture {
    use crate::domain::ids::ChannelId;
    use crate::services::session_host::{HostKind, registry::session_core_rig_tests::FakeCore};
    pub struct LiveCore(FakeCore);

    impl LiveCore {
        pub fn untouched(&self) -> bool {
            let world = self.0.world();
            let session = &world.sessions[0];
            session.live && session.typed.is_empty() && session.keys.is_empty()
        }
    }

    pub async fn live_core(pool: &sqlx::PgPool, channel: ChannelId) -> LiveCore {
        use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
        let core = FakeCore::start(HostKind::HerdrCore);
        let owner = test_support::owner(&channel.to_string());
        let mut run = test_support::record(&owner, "n1", HostedState::Bound);
        drop(core.take_over(&mut run, &[]));
        sqlx::query(
            "UPDATE sessions SET hosted_execution = hosted_execution || $2
         WHERE channel_id = $1 AND hosted_execution ->> 'location' IS NOT NULL",
        )
        .bind(channel.to_string())
        .bind(serde_json::json!({"location": run.location, "expected": run.expected}))
        .execute(pool)
        .await
        .unwrap();
        LiveCore(core)
    }
}
#[cfg(all(test, unix))]
#[path = "admin_guard/tests"]
pub(crate) mod tests {
    pub(crate) use super::fixture::live_core;
    pub(crate) use crate::services::chat::test_fixtures::recorder::Recorder;
    pub(crate) fn api_child(test: &str) -> bool {
        crate::services::chat::test_fixtures::recorder::api_child(test, env!("CARGO_CRATE_NAME"))
    }
}
