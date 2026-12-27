use super::{ExecutionRequirements, IntakeBlockedReason, IntakeRoutingMode};
use serde_json::Value;
use sqlx::PgPool;

pub(super) type AgentLabels = (String, String, Vec<String>);

type AdmissionPolicyRow = (Option<String>, Value, Option<String>, String, Value);

#[derive(Default)]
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
    let dependency = |detail| IntakeBlockedReason::RoutingDependencyFailed { detail };
    let policy_error = |error| dependency(format!("execution policy lookup failed: {error}"));
    let mut policy = AdmissionPolicy::default();
    match rows {
        Ok(mut rows) if rows.len() <= 1 => {
            let Some((id, raw, node, provider, labels)) = rows.pop() else {
                policy.agent = Some(None);
                return Ok(policy);
            };
            policy.requirements = ExecutionRequirements::parse(raw).map_err(policy_error)?;
            policy.agent_default = node;
            policy.agent_id = id.clone();
            policy.agent = Some(id.map(|id| {
                let labels = labels
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str);
                (id, provider, labels.map(str::to_owned).collect())
            }));
        }
        Err(error) if crate::db::retryable_pg_read(&error) => {
            return Err(IntakeBlockedReason::postgres(
                "execution policy lookup failed",
                error,
            ));
        }
        _ => {
            policy.requirements = super::super::execution_requirements::for_channel(pool, channel)
                .await
                .map_err(policy_error)?;
        }
    }
    if !policy.requirements.is_empty() && mode != IntakeRoutingMode::Enforce {
        return Err(dependency(
            "hard execution requirements require enforce routing".into(),
        ));
    }
    if policy.agent.is_none() {
        policy.agent_default = super::super::agent_execution_node::for_channel(pool, channel)
            .await
            .map_err(|error| dependency(format!("agent execution node lookup failed: {error}")))?;
    }
    if policy.agent_default.is_some() && mode != IntakeRoutingMode::Enforce {
        return Err(dependency(
            "agent default execution node requires enforce routing".into(),
        ));
    }
    Ok(policy)
}
