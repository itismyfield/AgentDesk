use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::{COMPACT, CompactAdapter, ProviderKind, SharedData, herdr_settings};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::services::claude_tui::composer_lock::with_composer_mutation_lock;
use crate::services::claude_tui::input::compact::{self, Outcome};
use crate::services::claude_tui::readiness::control_ready;
use crate::services::session_host::host_decision::HostDecision;
use crate::services::session_host::{
    HostKey, HostMutation, herdr_endpoints, registry::CoreExecution,
};

#[derive(PartialEq, Eq)]
pub(super) struct Approved {
    provider: ProviderKind,
    logical: String,
    native: String,
    record: HostedExecution,
}

pub(super) async fn prepare(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
) -> Result<Approved, String> {
    let host = super::super::super::admin_host_guard::host_decision_of;
    match host(shared, provider, channel.get()).await {
        HostDecision::Hosted {
            endpoint_key,
            execution_node,
        } => {
            let (record, owned_logical, native) = herdr_settings::target_at(
                shared,
                provider,
                channel,
                Some((&endpoint_key, &execution_node)),
            )
            .await?;
            if owned_logical != logical {
                return Err("채널의 현재 세션이 바뀌었습니다".into());
            }
            Ok(Approved {
                provider: provider.clone(),
                logical: owned_logical,
                native,
                record,
            })
        }
        HostDecision::Unconfigured => Err(super::live_session_required_notice(provider)),
        HostDecision::Hold(reason) => Err(reason.to_string()),
    }
}

impl Approved {
    pub(super) async fn send(self, shared: &Arc<SharedData>, channel: ChannelId) -> Outcome {
        let shared = Arc::clone(shared);
        tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Handle::current();
            let current = || {
                runtime
                    .block_on(prepare(&shared, &self.provider, channel, &self.logical))
                    .is_ok_and(|target| target == self)
            };
            let Some(adapter) = CompactAdapter::for_provider(&self.provider) else {
                return Outcome::Refused(super::unsupported_notice(&self.provider));
            };
            if let Some(core) = CoreExecution::of(&self.record) {
                let claude = adapter == CompactAdapter::Claude;
                let nonce = self.record.execution_nonce.as_str();
                let observe = || core.host().observe_status(core.session());
                let ready = || !claude || control_ready(&self.logical, Some(nonce));
                let send = |command: &str| {
                    with_composer_mutation_lock(&self.logical, || {
                        let aside = match claude {
                            true => core.press(&[HostKey::CtrlS])?,
                            false => HostMutation::Confirmed,
                        };
                        match aside {
                            HostMutation::Confirmed => Ok(core.submit(command)?.mutation),
                            kept => Ok(kept),
                        }
                    })
                };
                return compact::submit(observe, ready, send, &current);
            }
            let Some(pane) = herdr_endpoints().target(&self.record) else {
                return Outcome::Refused("pane endpoint 미확인".into());
            };
            let send = match adapter {
                CompactAdapter::Claude => compact::send,
                CompactAdapter::Codex => crate::services::codex_tui::input::compact::send,
            };
            send(&pane, &self.logical, &current)
        })
        .await
        .unwrap_or_else(|error| Outcome::Indeterminate(error.to_string()))
    }
}

pub(super) async fn notice(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
) -> String {
    let name = COMPACT;
    let approved = match prepare(shared, provider, channel, logical).await {
        Ok(approved) => approved,
        Err(reason) => return format!("{name}를 전달하지 않았어요. {reason}"),
    };
    let logical = approved.logical.clone();
    match approved.send(shared, channel).await {
        Outcome::Sent => format!(
            "{name}를 live {0} session `{logical}`에 전달했습니다. {0} 응답은 채널에 이어서 올라옵니다.",
            provider.display_name()
        ),
        Outcome::TimedOut => super::prompt_ready_timeout_notice(provider),
        Outcome::Cancelled => {
            format!("{name} 전달이 취소됐습니다. 다른 stop/restart/reset이 먼저 들어온 상태입니다.")
        }
        Outcome::Refused(reason) => format!("{name}를 전달하지 않았어요. {reason}"),
        Outcome::Indeterminate(reason) => {
            tracing::warn!(channel_id = channel.get(), %logical, provider = provider.as_str(), %reason, "compact result unknown");
            format!("{name} 전달 결과를 확인하지 못했습니다. 자동 재전송 없이 종료했습니다.")
        }
    }
}
