use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::{
    ClaudeSlashPassthrough, CompactAdapter, ProviderKind, SharedData, herdr_settings,
    passthrough_block,
};
use crate::services::claude_tui::input::compact::{Outcome, Target};
use crate::services::session_host::host_decision::HostDecision;

#[derive(PartialEq, Eq)]
pub(super) struct Approved {
    provider: ProviderKind,
    logical: String,
    native: Option<String>,
    target: Target,
}

pub(super) async fn prepare(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    logical: &str,
) -> Result<Approved, String> {
    let host = super::super::super::admin_host_guard::host_decision_of;
    match host(shared, provider, channel.get()).await {
        HostDecision::Herdr {
            endpoint_key,
            execution_node,
        } => {
            let (pane, owned_logical, native) = herdr_settings::target_at(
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
                native: Some(native),
                target: Target::Herdr(pane),
            })
        }
        HostDecision::Tmux => {
            if CompactAdapter::for_provider(provider) != Some(CompactAdapter::Claude) {
                return Err(super::unsupported_notice(
                    provider,
                    ClaudeSlashPassthrough::Compact,
                ));
            }
            if let Some(reason) = passthrough_block(
                shared,
                provider,
                channel.get(),
                logical,
                ClaudeSlashPassthrough::Compact,
            )
            .await
            {
                return Err(reason);
            }
            let core = shared.core.lock().await;
            let session = core.sessions.get(&channel);
            if session
                .and_then(|s| s.channel_name.as_deref())
                .is_some_and(|name| provider.build_tmux_session_name(name) != logical)
            {
                return Err("채널의 현재 세션이 바뀌었습니다".into());
            }
            let native = session.and_then(|s| s.session_id.clone());
            drop(core);
            let target = Target::tmux(logical).ok_or("현재 tmux pane 미확인")?;
            Ok(Approved {
                provider: provider.clone(),
                logical: logical.into(),
                native,
                target,
            })
        }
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
            match (CompactAdapter::for_provider(&self.provider), &self.target) {
                (Some(CompactAdapter::Claude), target) => target.send(&self.logical, &current),
                (Some(CompactAdapter::Codex), Target::Herdr(pane)) => {
                    crate::services::codex_tui::input::compact::send(pane, &self.logical, &current)
                }
                _ => Outcome::Refused(super::unsupported_notice(
                    &self.provider,
                    ClaudeSlashPassthrough::Compact,
                )),
            }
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
    command: ClaudeSlashPassthrough,
) -> String {
    let name = command.slash_name();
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
        Outcome::TimedOut => super::prompt_ready_timeout_notice(provider, command),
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
