use std::collections::BTreeMap;

use sqlx::{Acquire, PgConnection, PgPool, Postgres, Row, Transaction};

pub use crate::db::agents::upsert_agent_from_config_pg;
use crate::db::agents::{self, AgentDefinition};

pub async fn sync_agents_from_config_pg(
    pool: &PgPool,
    agents: &[AgentDefinition<'_>],
) -> Result<usize, String> {
    let configured: BTreeMap<_, _> = agents
        .iter()
        .map(|a| (a.id, a.channel.as_deref()))
        .collect();
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin agent sync: {error}"))?;

    use crate::domain::provider::ProviderKind;
    let existing_rows =
        sqlx::query("SELECT id, provider, discord_channel_id FROM agents FOR UPDATE")
            .fetch_all(&mut *tx)
            .await
            .map_err(|error| format!("list postgres agents: {error}"))?;
    let mut previous = BTreeMap::new();
    let mut displaced = Vec::new();
    for row in existing_rows {
        let id: String = row
            .try_get("id")
            .map_err(|error| format!("read postgres agent id: {error}"))?;
        let binding = agents::AgentChannelBindings::from_row(&row).map_err(|e| e.to_string())?;
        if let Some(old) = binding.bound_channel()
            && configured.get(id.as_str()).copied().flatten() != Some(old)
        {
            displaced.push(id.clone());
        }
        previous.insert(id, binding);
    }
    #[cfg(unix)]
    if let Some(instance) = crate::config::test_instance::current()?
        && instance.move_return
        && let [destination, source] = instance.channels.as_slice()
        && configured.get("claude").copied().flatten() == Some(destination.as_str())
        && previous.get("claude").and_then(|b| b.bound_channel()) == Some(source.as_str())
    {
        let result = sqlx::query(
            "INSERT INTO public.kv_meta (setting_name, scope_key, value)
             SELECT 'i12551_handover', b.keep_id || ':' || b.id,
                    jsonb_build_object('moved_at', statement_timestamp(), 'sources', jsonb_agg(DISTINCT btrim(v)))::text
             FROM (SELECT id, discord_channel_id, $1::text AS keep_id,
                          NULL::text AS discord_channel_alt, NULL::text AS discord_channel_cc,
                          NULL::text AS discord_channel_cdx, NULL::jsonb AS provider_channels
                   FROM agents WHERE id = 'claude' AND current_database()::text = $2) b
             CROSS JOIN LATERAL (
                 VALUES (b.discord_channel_id), (b.discord_channel_alt), (b.discord_channel_cc), (b.discord_channel_cdx)
                 UNION ALL SELECT value FROM jsonb_each_text(b.provider_channels)
             ) AS bindings(v)
             WHERE btrim(v) <> b.keep_id AND btrim(v) ~ '^[1-9][0-9]*$'
             GROUP BY b.id, b.keep_id",
        )
        .bind(destination.as_str())
        .bind(format!("adktest_{}", instance.instance_id.replace('-', "")))
        .execute(&mut *tx)
        .await
        .map_err(|e| format!("prepare test move: {e}"))?;
        if result.rows_affected() != 1 {
            return Err("missing test move source".into());
        }
    }
    if !displaced.is_empty() {
        sqlx::query("UPDATE agents SET discord_channel_id = NULL WHERE id = ANY($1)")
            .bind(&displaced)
            .execute(&mut *tx)
            .await
            .map_err(|error| format!("release old agent channels: {error}"))?;
    }
    for agent in agents {
        if let Some(binding) = previous.get(agent.id)
            && let Some(channel) = binding
                .bound_channel()
                .filter(|c| Some(*c) == agent.channel.as_deref())
            && let Ok(id) = channel.parse::<u64>()
            && let Some(old) = binding.provider.as_deref().and_then(ProviderKind::from_str)
            && let Some(target) = ProviderKind::from_str(agent.provider)
            && old != target
        {
            agents::change_channel_default(&mut tx, id, old, target)
                .await
                .map_err(|e| e.to_string())?;
        }
        upsert_agent_from_config_pg(&mut tx, agent, agents::DefinitionWrite::Refresh).await?;
    }

    for db_id in previous.into_keys() {
        if !configured.contains_key(db_id.as_str()) {
            retire_agent_pg(&mut tx, &db_id).await?;
        }
    }

    tx.commit()
        .await
        .map_err(|error| format!("commit agent sync: {error}"))?;
    Ok(agents.len())
}

async fn retire_agent_pg(tx: &mut Transaction<'_, Postgres>, agent_id: &str) -> Result<(), String> {
    let db = |what: &'static str| move |error: sqlx::Error| format!("{what} {agent_id}: {error}");
    let mut savepoint = (&mut *tx)
        .begin()
        .await
        .map_err(db("agent retire savepoint"))?;
    match delete_agent_row_pg(&mut savepoint, agent_id).await {
        Ok(()) => savepoint
            .commit()
            .await
            .map_err(db("agent retire savepoint")),
        Err(error)
            if error
                .as_database_error()
                .is_some_and(|e| e.is_foreign_key_violation()) =>
        {
            savepoint
                .rollback()
                .await
                .map_err(db("agent retire savepoint"))?;
            tracing::warn!(
                "[agent-sync] Keeping agent '{agent_id}' removed from config: still referenced ({error})"
            );
            Ok(())
        }
        Err(error) => Err(db("delete postgres agent")(error)),
    }
}

async fn delete_agent_row_pg(conn: &mut PgConnection, agent_id: &str) -> Result<(), sqlx::Error> {
    for sql in [
        "UPDATE github_repos SET default_agent_id = NULL WHERE default_agent_id = $1",
        "UPDATE kanban_cards SET assigned_agent_id = NULL WHERE assigned_agent_id = $1",
        "UPDATE kanban_cards SET owner_agent_id = NULL WHERE owner_agent_id = $1",
        "UPDATE kanban_cards SET requester_agent_id = NULL WHERE requester_agent_id = $1",
    ] {
        sqlx::query(sql).bind(agent_id).execute(&mut *conn).await?;
    }
    crate::db::dispatched_sessions::termination::forget_agent_pg(conn, agent_id).await?;
    agents::delete_agent_row_pg(conn, agent_id).await.map(drop)
}
