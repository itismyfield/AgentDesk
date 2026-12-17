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
    pub(crate) async fn invalidate_selector(
        &self,
        row: &crate::db::dispatched_sessions::SelectorClear,
    ) -> Result<(), String> {
        let provider = ProviderKind::from_str(&row.provider).ok_or("unknown selector provider")?;
        let id = row
            .channel
            .as_deref()
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|id| *id != 0)
            .ok_or("invalid selector channel")?;
        let channel = ChannelId::new(id);
        let shared =
            super::runtime_resolve::resolve_direct_channel_shared(self, channel, &provider).await?;
        if row
            .token
            .as_ref()
            .is_some_and(|token| !token.is_empty() && token != &shared.token_hash)
        {
            return Err("selector belongs to another runtime".into());
        }
        let mut core = shared.core.lock().await;
        let mut session = core.sessions.get_mut(&channel);
        let current = session
            .as_ref()
            .and_then(|session| session.session_id.as_ref());
        if current.is_some() && current != row.shared.as_ref() && current != row.raw.as_ref() {
            return Ok(());
        }
        if provider == ProviderKind::Antigravity {
            crate::services::agy_acp::invalidate_selector(id, row.raw.clone(), current.is_some())
                .await?;
        }
        if let Some(session) = session.take() {
            session.clear_provider_session();
            session.cleared = true;
        }
        Ok(())
    }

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
