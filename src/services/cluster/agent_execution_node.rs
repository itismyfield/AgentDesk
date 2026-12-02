//! Agent defaults select a node only after existing session ownership is resolved.
use sqlx::PgPool;

pub use crate::domain::cluster_policy::AgentExecutionNode;

pub async fn get(pool: &PgPool, agent: &str) -> Result<Option<AgentExecutionNode>, sqlx::Error> {
    let node: Option<Option<String>> =
        sqlx::query_scalar("SELECT default_execution_node_id FROM agents WHERE id=$1")
            .bind(agent)
            .fetch_optional(pool)
            .await?;
    Ok(node.map(|default_node_id| AgentExecutionNode { default_node_id }))
}

pub async fn node_registered(pool: &PgPool, node: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM worker_nodes WHERE instance_id=$1)")
        .bind(node)
        .fetch_one(pool)
        .await
}

pub async fn set(
    pool: &PgPool,
    agent: &str,
    policy: &AgentExecutionNode,
) -> Result<bool, sqlx::Error> {
    Ok(
        sqlx::query("UPDATE agents SET default_execution_node_id=$2, updated_at=NOW() WHERE id=$1")
            .bind(agent)
            .bind(&policy.default_node_id)
            .execute(pool)
            .await?
            .rows_affected()
            > 0,
    )
}

pub async fn for_channel(pool: &PgPool, channel: &str) -> Result<Option<String>, sqlx::Error> {
    let value: Option<Option<String>> = sqlx::query_scalar(
        "SELECT default_execution_node_id FROM agents WHERE discord_channel_id=$1
         OR discord_channel_alt=$1 OR discord_channel_cc=$1 OR discord_channel_cdx=$1 LIMIT 1",
    )
    .bind(channel)
    .fetch_optional(pool)
    .await?;
    Ok(value.flatten())
}

pub async fn channel_is_bound(pool: &PgPool, channel: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agents WHERE discord_channel_id=$1
         OR discord_channel_alt=$1 OR discord_channel_cc=$1 OR discord_channel_cdx=$1)",
    )
    .bind(channel)
    .fetch_one(pool)
    .await
}

pub async fn has_channel_policy(pool: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM agents WHERE default_execution_node_id IS NOT NULL
         OR execution_requirements <> '{}'::jsonb OR preferred_intake_node_labels <> '[]'::jsonb)",
    )
    .fetch_one(pool)
    .await
}
