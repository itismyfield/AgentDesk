use super::runtime_resolve::resolve_direct_channel_runtime;
use super::{ChannelId, HealthRegistry, ProviderKind};
use crate::services::discord::commands::ClearCommand;

#[derive(Debug, serde::Serialize)]
pub(crate) struct ChannelClearOutcome {
    pub(crate) cleared: bool,
    pub(crate) refused: bool,
    pub(crate) turn_stopped: bool,
    pub(crate) discarded_count: Option<usize>,
    pub(crate) reason: Option<String>,
    pub(crate) provider: String,
    pub(crate) notice: String,
    pub(crate) notice_message_id: Option<String>,
}

pub(crate) enum ChannelClearError {
    ProviderUnknown,
    Runtime(String),
}

impl HealthRegistry {
    pub(crate) async fn clear_channel(
        &self,
        channel_id: ChannelId,
        provider: Option<&str>,
        actor: &str,
        reason: String,
    ) -> Result<ChannelClearOutcome, ChannelClearError> {
        let provider = match provider {
            Some(name) => ProviderKind::from_str(name),
            None => crate::services::discord::settings::resolve_role_binding(channel_id, None)
                .and_then(|binding| binding.provider),
        }
        .ok_or(ChannelClearError::ProviderUnknown)?;
        let (http, shared) = resolve_direct_channel_runtime(self, channel_id, &provider)
            .await
            .map_err(ChannelClearError::Runtime)?;
        let result = ClearCommand::Http { reason }
            .run(&http, &shared, &provider, channel_id, actor)
            .await;
        let (cleared, refused, turn_stopped, discarded_count, notice, reason) = match result {
            Ok(report) => {
                let cleared = report.confirmed();
                let reason = report
                    .warning()
                    .or_else(|| (!cleared).then(|| report.reply()));
                let (stopped, count) = (report.stopped_turn(), report.discarded_count());
                (cleared, false, stopped, count, report.reply(), reason)
            }
            Err(error) => {
                let error = error.to_string();
                (false, true, false, None, error.clone(), Some(error))
            }
        };
        let posted = channel_id.say(&http, &notice).await;
        if let Err(error) = &posted {
            tracing::warn!(channel_id = channel_id.get(), %error, "clear notice not posted");
        }
        Ok(ChannelClearOutcome {
            cleared,
            refused,
            turn_stopped,
            discarded_count,
            reason,
            provider: provider.as_str().to_string(),
            notice,
            notice_message_id: posted.ok().map(|message| message.id.get().to_string()),
        })
    }
}
