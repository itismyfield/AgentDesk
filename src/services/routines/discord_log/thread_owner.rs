use super::super::provider_choice::{ProviderChoice, ProviderRoute, channel_snowflake};
use super::*;

impl RoutineDiscordLogger {
    pub(super) async fn routine_thread_route(
        &self,
        routine_id: &str,
        agent_id: &str,
    ) -> Result<(ProviderChoice, ProviderRoute)> {
        let (provider, model): (Option<String>, Option<String>) =
            sqlx::query_as("SELECT provider, model FROM routines WHERE id = $1")
                .bind(routine_id)
                .fetch_optional(&*self.pool)
                .await
                .map_err(|error| anyhow!("load routine {routine_id} provider choice: {error}"))?
                .unwrap_or_default();
        let choice = ProviderChoice { provider, model };
        let channels = AgentProviderChannels::load(&self.pool, agent_id).await?;
        let mut route = channels.route(agent_id, &choice)?;
        if let Some((owner, _)) = channel_snowflake(&route.channel)
            .and_then(|parent| channels.registered_parent(parent, Some(&route.provider)))
        {
            route.provider = owner;
        }
        Ok((choice, route))
    }

    pub(super) async fn routine_thread_bot(
        &self,
        routine_id: &str,
        agent_id: &str,
    ) -> Result<String, String> {
        let (_, route) = self
            .routine_thread_route(routine_id, agent_id)
            .await
            .map_err(|error| error.to_string())?;
        let candidates = routine_log_bot_candidates(Some(route.provider.as_str()), Some(agent_id));
        resolve_available_log_bot(self.bot_http.as_deref(), &candidates).await
    }
}
