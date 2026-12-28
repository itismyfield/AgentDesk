use crate::domain::ids::ChannelId;
use poise::serenity_prelude as discord;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use super::runtime;
use crate::db::decisions::{discussion, requests::RequestRow};
use crate::domain::provider::ProviderKind;
use crate::services::discord::Error;
use crate::services::routines::discord_port::{RoutineInputClaim, RoutineTurnStartRequest};

pub(crate) const HEADER: &str = "x-agentdesk-decision-owner";

pub(crate) fn well_formed(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(crate) fn hash(presented: &str) -> Option<String> {
    well_formed(presented).then(|| hex::encode(Sha256::digest(presented.as_bytes())))
}

pub(super) struct Route {
    pub parent: ChannelId,
    pub provider: ProviderKind,
    channel: Option<ChannelId>,
}

pub(super) async fn route(pool: &PgPool, request: &RequestRow) -> Result<Route, Error> {
    let caller = discussion::requester(pool, request.request_id).await?;
    if let Some((parent, provider)) = runtime::registered(pool, request).await? {
        let channel = caller.channel.and_then(|id| id.parse().ok());
        return Ok(Route {
            parent,
            provider,
            channel,
        });
    }
    let config = crate::config::snapshot().ok_or("decision configuration unavailable")?;
    let agent = if let Some(id) = caller.project {
        let project = crate::db::projects::find(&mut *pool.acquire().await?, &id).await?;
        crate::services::project_engine::decision::asker(&config, &project).to_owned()
    } else {
        let mut agents = config.workspaces.values().map(|w| &w.decision_agent);
        let first = agents.next().ok_or("decision agent unavailable")?;
        if agents.any(|other| other != first) {
            return Err("ambiguous decision agent".into());
        }
        first.clone()
    };
    let (provider, channel) =
        crate::services::project_engine::agent::parent_of(pool, &agent, None).await?;
    let provider =
        ProviderKind::from_str(&provider).ok_or("decision agent provider unavailable")?;
    Ok(Route {
        parent: ChannelId::new(channel),
        provider,
        channel: None,
    })
}

impl Route {
    pub async fn notice(
        &self,
        pool: &PgPool,
        http: &std::sync::Arc<discord::Http>,
        bot: &str,
        guild: u64,
        id: uuid::Uuid,
        body: &str,
    ) -> Result<Option<RoutineTurnStartRequest>, Error> {
        use crate::domain::channel::ChannelKind;
        use crate::services::discord::agentdesk_config::thread_inheritance_enabled;
        use crate::services::discord::session_runtime::timed_channel_read;
        use crate::services::session_host::surface_policy::VerifiedSurface;
        use crate::services::tui_o::cutover::writer_policy_channel;
        use adk_discord::services::discord::id_bridge::channel_info;

        let parent = self.parent.get();
        let read = |id| timed_channel_read(http, id, "decision_target");
        let discord::Channel::Guild(info) = read(self.parent).await? else {
            return Err("decision parent unavailable".into());
        };
        let info = channel_info(&info);
        if info.id.get() != parent
            || info.kind != ChannelKind::Other
            || info.guild_id != guild
            || info.closed
            || info.private
            || writer_policy_channel(parent) != parent
        {
            return Err("decision parent changed".into());
        }
        let Some(channel) = self.channel.map(|c| c.get()) else {
            return Ok(None);
        };
        let provider = self.provider.as_str();
        let Some(session) = discussion::live_session(pool, id, channel, provider, bot).await?
        else {
            return Ok(None);
        };
        if channel != parent {
            if !thread_inheritance_enabled(self.parent, Some(&info.name)) {
                return Ok(None);
            }
            let current = match read(ChannelId::new(channel)).await {
                Ok(discord::Channel::Guild(thread)) => thread,
                Err(discord::Error::Http(error))
                    if error.status_code() == Some(discord::StatusCode::NOT_FOUND) =>
                {
                    return Ok(None);
                }
                Err(error) => return Err(error.into()),
                _ => return Err("decision thread unavailable".into()),
            };
            let thread = channel_info(&current);
            let policy = writer_policy_channel(channel);
            if thread.id.get() != channel
                || thread.guild_id != guild
                || VerifiedSurface::checked_parent(&thread) != Some(parent)
                || (policy != channel && policy != parent)
            {
                return Err("decision thread changed".into());
            }
            let meta = current
                .thread_metadata
                .ok_or("decision thread metadata missing")?;
            if thread.private || meta.locked {
                return Ok(None);
            }
            if meta.archived
                && !crate::services::discord::health::routine_delivery::thread_target(
                    http.clone(),
                    false,
                )
                .reopen_thread(channel)
                .await?
            {
                return Ok(None);
            }
        }
        let (db, kind, bot) = (pool.clone(), provider.to_owned(), bot.to_owned());
        let admission = RoutineInputClaim::new(move || {
            let (db, kind, bot) = (db.clone(), kind.clone(), bot.clone());
            Box::pin(async move {
                Ok(crate::db::global_stop::current(&db).await?.is_none()
                    && discussion::live_session(&db, id, channel, &kind, &bot).await?
                        == Some(session))
            })
        });
        Ok(Some(RoutineTurnStartRequest {
            admission,
            interrupt_policy: Some(crate::domain::agent_handoff::InterruptPolicy::NextTurn),
            provider: provider.to_owned(),
            parent_channel_id: parent,
            channel_id: channel,
            prompt: format!(
                "{body} 처리 내용을 확인한 뒤 agentdesk decision result {id} \"처리 결과\"로 기록해 주세요."
            ),
            origin_id: format!("{}{id}", discussion::RESULT_ORIGIN),
        }))
    }
}
