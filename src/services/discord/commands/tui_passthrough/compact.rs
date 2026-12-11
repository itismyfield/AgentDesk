use std::sync::Arc;

use poise::serenity_prelude::ChannelId;

use super::{ClaudeSlashPassthrough, ProviderKind, SharedData, herdr_settings, passthrough_block};
use crate::services::claude_tui::input::compact::{Outcome, Target};
use crate::services::session_host::host_decision::HostDecision;

#[derive(PartialEq, Eq)]
pub(super) struct Approved {
    logical: String,
    native: Option<String>,
    target: Target,
}

pub(super) async fn prepare(
    shared: &SharedData,
    channel: ChannelId,
    logical: &str,
) -> Result<Approved, String> {
    let provider = ProviderKind::Claude;
    let host = super::super::super::admin_host_guard::host_decision_of;
    match host(shared, &provider, channel.get()).await {
        HostDecision::Herdr {
            endpoint_key,
            execution_node,
        } => {
            let (pane, logical, native) =
                herdr_settings::target_at(shared, channel, Some((&endpoint_key, &execution_node)))
                    .await?;
            Ok(Approved {
                logical,
                native: Some(native),
                target: Target::Herdr(pane),
            })
        }
        HostDecision::Tmux => {
            if let Some(reason) = passthrough_block(
                shared,
                &provider,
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
                return Err("채널의 현재 Claude 세션이 바뀌었습니다".into());
            }
            let native = session.and_then(|s| s.session_id.clone());
            drop(core);
            let target = Target::tmux(logical).ok_or("현재 Claude tmux pane 미확인")?;
            Ok(Approved {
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
                    .block_on(prepare(&shared, channel, &self.logical))
                    .is_ok_and(|target| target == self)
            };
            self.target.send(&self.logical, &current)
        })
        .await
        .unwrap_or_else(|error| Outcome::Indeterminate(error.to_string()))
    }
}

pub(super) async fn notice(
    shared: &Arc<SharedData>,
    channel: ChannelId,
    logical: &str,
    command: ClaudeSlashPassthrough,
) -> String {
    let name = command.slash_name();
    let approved = match prepare(shared, channel, logical).await {
        Ok(approved) => approved,
        Err(reason) => return format!("{name}를 전달하지 않았어요. {reason}"),
    };
    let logical = approved.logical.clone();
    match approved.send(shared, channel).await {
        Outcome::Sent => format!(
            "{name}를 live Claude session `{logical}`에 전달했습니다. Claude 응답은 채널에 이어서 올라옵니다."
        ),
        Outcome::TimedOut => super::prompt_ready_timeout_notice(command),
        Outcome::Cancelled => {
            format!("{name} 전달이 취소됐습니다. 다른 stop/restart/reset이 먼저 들어온 상태입니다.")
        }
        Outcome::Refused(reason) => format!("{name}를 전달하지 않았어요. {reason}"),
        Outcome::Indeterminate(reason) => {
            tracing::warn!(channel_id = channel.get(), %logical, %reason, "Claude compact result unknown");
            format!("{name} 전달 결과를 확인하지 못했습니다. 자동 재전송 없이 종료했습니다.")
        }
    }
}
