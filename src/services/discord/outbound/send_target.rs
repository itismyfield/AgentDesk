use poise::serenity_prelude::ChannelId;
use sqlx::PgPool;

pub const SEND_TARGET_CONTRACT: &str = "Target must be channel:<id>, channel:<name>, or agent:<roleId>; bare channel IDs/names are accepted for compatibility.";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SendTargetResolutionError {
    BadRequest(&'static str),
    NotFound(String),
    Internal(String),
}

fn parse_channel_target_value(target: &str) -> Option<u64> {
    let trimmed = target.trim();
    trimmed
        .parse::<u64>()
        .ok()
        .or_else(|| crate::config::resolve_channel_alias(trimmed))
}

fn parse_agent_target(target: &str) -> Result<Option<&str>, SendTargetResolutionError> {
    let Some(agent_id_raw) = target.strip_prefix("agent:") else {
        return Ok(None);
    };
    let agent_id = agent_id_raw.trim();
    if agent_id.is_empty() {
        return Err(SendTargetResolutionError::BadRequest(SEND_TARGET_CONTRACT));
    }
    Ok(Some(agent_id))
}

async fn resolve_agent_target_channel_id_pg(
    pg_pool: &PgPool,
    agent_id: &str,
) -> Result<u64, SendTargetResolutionError> {
    let bindings = crate::db::agents::load_agent_channel_bindings_pg(pg_pool, agent_id)
        .await
        .map_err(|e| {
            SendTargetResolutionError::Internal(format!("agent lookup failed for {agent_id}: {e}"))
        })?
        .ok_or_else(|| {
            SendTargetResolutionError::NotFound(format!("unknown agent target: {agent_id}"))
        })?;
    let channel_target = bindings.primary_channel().ok_or_else(|| {
        SendTargetResolutionError::NotFound(format!(
            "agent target has no primary channel: {agent_id}"
        ))
    })?;

    parse_channel_target_value(&channel_target).ok_or_else(|| {
        SendTargetResolutionError::Internal(format!(
            "agent target resolved to invalid channel: {channel_target}"
        ))
    })
}

pub(super) async fn routine_thread_parent_hint(
    pg_pool: Option<&PgPool>,
    thread_channel_id: ChannelId,
) -> Option<ChannelId> {
    let Some(pg_pool) = pg_pool else {
        return None;
    };

    let (agent_id, provider, model) =
        match sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
            r#"
        SELECT agent_id, provider, model
          FROM routines
         WHERE discord_thread_id = $1
           AND agent_id IS NOT NULL
           AND status <> 'detached'
         ORDER BY updated_at DESC
         LIMIT 1
        "#,
        )
        .bind(thread_channel_id.get().to_string())
        .fetch_optional(pg_pool)
        .await
        {
            Ok(Some(row)) => row,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!(
                    "routine thread auth lookup failed for {}: {}",
                    thread_channel_id.get(),
                    error
                );
                return None;
            }
        };

    use adk_engine::services::routines::provider_choice::{AgentProviderChannels, ProviderChoice};
    let channel = match AgentProviderChannels::load(pg_pool, &agent_id)
        .await
        .and_then(|channels| channels.route(&agent_id, &ProviderChoice { provider, model }))
    {
        Ok(route) => route.channel,
        Err(error) => {
            tracing::warn!("routine thread auth found no parent route for {agent_id}: {error}");
            return None;
        }
    };
    let Some(parent_channel_id) = parse_channel_target_value(&channel) else {
        tracing::warn!(
            "routine thread auth found invalid parent channel for {agent_id}: {channel}"
        );
        return None;
    };
    Some(ChannelId::new(parent_channel_id))
}

fn resolve_channel_target(target: &str) -> Result<u64, SendTargetResolutionError> {
    let channel_target = match target.strip_prefix("channel:") {
        Some(channel_target) => channel_target,
        None if target.contains(':') => {
            return Err(SendTargetResolutionError::BadRequest(SEND_TARGET_CONTRACT));
        }
        None => target,
    };
    parse_channel_target_value(channel_target)
        .ok_or(SendTargetResolutionError::BadRequest(SEND_TARGET_CONTRACT))
}

pub(super) async fn resolve_send_target_channel_id_with_backends(
    pg_pool: Option<&PgPool>,
    target: &str,
) -> Result<u64, SendTargetResolutionError> {
    match parse_agent_target(target)? {
        Some(agent_id) => {
            if let Some(pg_pool) = pg_pool {
                return resolve_agent_target_channel_id_pg(pg_pool, agent_id).await;
            }

            Err(SendTargetResolutionError::Internal(
                "postgres pool unavailable during agent lookup".to_string(),
            ))
        }
        None => resolve_channel_target(target),
    }
}

#[cfg(test)]
mod send_target_parse_tests {
    #[tokio::test(flavor = "current_thread")]
    async fn routine_thread_hint_follows_the_routine_provider_channel_pg() {
        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        sqlx::raw_sql(
            "INSERT INTO agents (id, name, provider, discord_channel_cc, discord_channel_cdx)
                 VALUES ('split-agent', 'split agent', 'claude', '6551001', '6551002');
             INSERT INTO routines (id, script_ref, name, agent_id, provider, discord_thread_id, status)
                 VALUES ('codex-routine', 'r.js', 'codex routine', 'split-agent', 'codex', '6551009', 'enabled'),
                        ('gone-routine', 'r.js', 'gone routine', 'split-agent', 'codex', '6551010', 'detached');",
        )
        .execute(&pool)
        .await
        .unwrap();
        let hint =
            |thread| super::routine_thread_parent_hint(Some(&pool), super::ChannelId::new(thread));

        assert_eq!(hint(6551009).await, Some(super::ChannelId::new(6551002)));
        assert_eq!(hint(6551010).await, None);
        assert_eq!(hint(6551011).await, None);

        pool.close().await;
        db.drop().await;
    }
}
