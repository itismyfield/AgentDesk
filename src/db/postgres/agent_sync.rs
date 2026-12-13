use std::collections::BTreeSet;

use sqlx::{Acquire, PgConnection, PgPool, Postgres, Row, Transaction};

use crate::config::{AgentChannel, AgentDef};
use crate::domain::provider::ProviderKind;

/// Syncs the `agents` table to config in one transaction, so a failed boot leaves no partial sync.
pub async fn sync_agents_from_config_pg(
    pool: &PgPool,
    agents: &[AgentDef],
) -> Result<usize, String> {
    let config_ids: BTreeSet<&str> = agents.iter().map(|agent| agent.id.as_str()).collect();
    let mut tx = pool
        .begin()
        .await
        .map_err(|error| format!("begin agent sync: {error}"))?;

    for agent in agents {
        upsert_agent_from_config_pg(&mut tx, agent).await?;
    }

    let existing_rows = sqlx::query("SELECT id FROM agents")
        .fetch_all(&mut *tx)
        .await
        .map_err(|error| format!("list postgres agents: {error}"))?;

    for row in existing_rows {
        let db_id: String = row
            .try_get("id")
            .map_err(|error| format!("read postgres agent id: {error}"))?;
        if !config_ids.contains(db_id.as_str()) {
            retire_agent_pg(&mut tx, &db_id).await?;
        }
    }

    tx.commit()
        .await
        .map_err(|error| format!("commit agent sync: {error}"))?;
    Ok(agents.len())
}

/// Deletes an agent removed from config; one still referenced by a row that can't drop
/// it (an agent-kind scheduled message) is kept, and boot continues.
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
        "UPDATE pipeline_stages SET agent_override_id = NULL WHERE agent_override_id = $1",
        "UPDATE kanban_cards SET assigned_agent_id = NULL WHERE assigned_agent_id = $1",
        "UPDATE kanban_cards SET owner_agent_id = NULL WHERE owner_agent_id = $1",
        "UPDATE kanban_cards SET requester_agent_id = NULL WHERE requester_agent_id = $1",
        "UPDATE sessions SET agent_id = NULL WHERE agent_id = $1",
        "UPDATE scheduled_messages SET agent_id = NULL \
         WHERE agent_id = $1 AND delivery_kind <> 'agent'",
        "DELETE FROM agents WHERE id = $1",
    ] {
        sqlx::query(sql).bind(agent_id).execute(&mut *conn).await?;
    }
    Ok(())
}

async fn upsert_agent_from_config_pg(
    conn: &mut PgConnection,
    agent: &AgentDef,
) -> Result<(), String> {
    let discord_channel_cc = agent.channels.get("claude").and_then(AgentChannel::target);
    let discord_channel_cdx = agent.channels.get("codex").and_then(AgentChannel::target);
    let provider_primary = match ProviderKind::from_str(&agent.provider) {
        Some(ProviderKind::Claude) | Some(ProviderKind::Codex) | None => None,
        Some(_) => agent
            .channels
            .get(&agent.provider)
            .and_then(AgentChannel::target),
    };
    let discord_channel_id = provider_primary.or_else(|| discord_channel_cc.clone());
    let discord_channel_alt = discord_channel_cdx.clone();
    // Every supported provider's channel target, so a routine can run on a non-primary provider.
    let provider_channels: serde_json::Map<String, serde_json::Value> = agent
        .channels
        .iter()
        .filter_map(|(key, channel)| {
            let provider = ProviderKind::from_str(key).filter(ProviderKind::is_supported)?;
            Some((provider.as_str().to_string(), channel.target()?.into()))
        })
        .collect();

    let preferred_intake_node_labels = agent
        .preferred_intake_node_labels
        .as_ref()
        .map(|labels| serde_json::json!(labels));

    sqlx::query(
        "INSERT INTO agents (
            id, name, name_ko, provider, avatar_emoji,
            discord_channel_id, discord_channel_alt, discord_channel_cc, discord_channel_cdx,
            preferred_intake_node_labels, provider_channels
         )
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, COALESCE($10, '[]'::JSONB), $11)
         ON CONFLICT (id) DO UPDATE
         SET name = EXCLUDED.name,
             name_ko = EXCLUDED.name_ko,
             provider = EXCLUDED.provider,
             avatar_emoji = EXCLUDED.avatar_emoji,
             discord_channel_id = EXCLUDED.discord_channel_id,
             discord_channel_alt = EXCLUDED.discord_channel_alt,
             discord_channel_cc = EXCLUDED.discord_channel_cc,
             discord_channel_cdx = EXCLUDED.discord_channel_cdx,
             provider_channels = EXCLUDED.provider_channels,
             preferred_intake_node_labels =
                 COALESCE($10, agents.preferred_intake_node_labels)",
    )
    .bind(&agent.id)
    .bind(&agent.name)
    .bind(&agent.name_ko)
    .bind(&agent.provider)
    .bind(&agent.avatar_emoji)
    .bind(discord_channel_id)
    .bind(discord_channel_alt)
    .bind(discord_channel_cc)
    .bind(discord_channel_cdx)
    .bind(preferred_intake_node_labels)
    .bind(serde_json::Value::Object(provider_channels))
    .execute(conn)
    .await
    .map_err(|error| format!("upsert postgres agent {}: {error}", agent.id))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::sync_agents_from_config_pg;
    use crate::db::postgres::{
        close_test_pool, connect_test_pool_and_migrate_config,
        tests::{TestDatabase, postgres_test_config},
    };

    #[tokio::test]
    async fn sync_agents_ignores_retired_department() {
        let mut config: crate::config::Config = serde_yaml::from_str(
            "
            server: {}
            agents:
              - {id: existing, name: Updated, department: legacy, avatar_emoji: star}
              - {id: new, name: New, department: legacy, avatar_emoji: moon}
            ",
        )
        .unwrap();
        assert_eq!(config.agents[0].department.as_deref(), Some("legacy"));

        let db = TestDatabase::create().await;
        config.database = postgres_test_config(&db).database;
        let label = "db::postgres department sync test pool";
        let pool = connect_test_pool_and_migrate_config(&config, label)
            .await
            .unwrap()
            .expect("postgres pool");
        sqlx::query(
            "INSERT INTO agents (id, name, department) VALUES ('existing', 'Old', 'stored')",
        )
        .execute(&pool)
        .await
        .unwrap();

        sync_agents_from_config_pg(&pool, &config.agents)
            .await
            .unwrap();
        let rows: Vec<(String, Option<String>, String)> =
            sqlx::query_as("SELECT name, department, avatar_emoji FROM agents ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        close_test_pool(pool, label).await.unwrap();
        db.drop().await;
        assert_eq!(
            rows,
            [
                ("Updated".into(), Some("stored".into()), "star".into()),
                ("New".into(), None, "moon".into()),
            ]
        );
    }
}
