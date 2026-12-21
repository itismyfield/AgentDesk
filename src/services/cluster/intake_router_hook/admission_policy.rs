//! One fresh row supplies both policies; ambiguous bindings keep their legacy lookup behavior.
use super::{ExecutionRequirements, IntakeBlockedReason, IntakeRoutingMode};
use serde_json::Value;
use sqlx::PgPool;

pub(super) type AgentLabels = (String, String, Vec<String>);

type AdmissionPolicyRow = (Option<String>, Value, Option<String>, String, Value);

pub(super) struct AdmissionPolicy {
    pub(super) agent: Option<Option<AgentLabels>>,
    pub(super) agent_id: Option<String>,
    pub(super) requirements: ExecutionRequirements,
    pub(super) agent_default: Option<String>,
}

pub(super) async fn for_intake(
    pool: &PgPool,
    channel: &str,
    mode: IntakeRoutingMode,
) -> Result<AdmissionPolicy, IntakeBlockedReason> {
    let rows: Result<Vec<AdmissionPolicyRow>, _> = sqlx::query_as(
        "SELECT id, execution_requirements, default_execution_node_id, provider,preferred_intake_node_labels FROM agents
         WHERE discord_channel_id=$1 OR discord_channel_alt=$1
            OR discord_channel_cc=$1 OR discord_channel_cdx=$1 LIMIT 2",
    )
    .bind(channel)
    .fetch_all(pool)
    .await;
    let snapshot = match rows {
        Ok(mut rows) if rows.len() <= 1 => Some(rows.pop().unwrap_or((
            None,
            serde_json::json!({}),
            None,
            String::new(),
            Value::Null,
        ))),
        // A combined query must not change legacy LIMIT 1 selection or error precedence.
        Err(error) if crate::db::retryable_pg_read(&error) => {
            return Err(IntakeBlockedReason::postgres(
                "execution policy lookup failed",
                error,
            ));
        }
        _ => None,
    };
    let dependency = |detail| IntakeBlockedReason::RoutingDependencyFailed { detail };
    let policy_error = |error| dependency(format!("execution policy lookup failed: {error}"));
    let agent = snapshot.as_ref().map(|(id, _, _, provider, labels)| {
        id.as_ref().map(|id| {
            (
                id.clone(),
                provider.clone(),
                labels
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
            )
        })
    });
    let (agent_id, requirements, default_snapshot) = match snapshot {
        Some((agent_id, raw, node, _, _)) => (
            agent_id,
            ExecutionRequirements::parse(raw).map_err(policy_error)?,
            Some(node),
        ),
        None => (
            None,
            super::super::execution_requirements::for_channel(pool, channel)
                .await
                .map_err(policy_error)?,
            None,
        ),
    };
    if !requirements.is_empty() && mode != IntakeRoutingMode::Enforce {
        return Err(dependency(
            "hard execution requirements require enforce routing".into(),
        ));
    }
    let agent_default = match default_snapshot {
        Some(node) => node,
        None => super::super::agent_execution_node::for_channel(pool, channel)
            .await
            .map_err(|error| dependency(format!("agent execution node lookup failed: {error}")))?,
    };
    if agent_default.is_some() && mode != IntakeRoutingMode::Enforce {
        return Err(dependency(
            "agent default execution node requires enforce routing".into(),
        ));
    }
    Ok(AdmissionPolicy {
        agent,
        agent_id,
        requirements,
        agent_default,
    })
}
