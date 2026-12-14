use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Postgres, QueryBuilder};

pub const ENTITY: &str = "task_dispatch";
pub const ACTION: &str = "capability_route_selected";
pub const ACTOR: &str = "system:dispatch-routing-v1";

#[derive(Debug, Clone, Serialize)]
pub struct RoutingDecisionTrace {
    pub policy_name: &'static str,
    pub hit_policy: &'static str,
    pub matched_rule_ids: [&'static str; 3],
    pub inputs: RouteEvidence,
}

#[derive(Debug, Clone, Serialize)]
pub struct RouteEvidence {
    pub eligible_candidates: usize,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RouteAuditDetail {
    agent_id: Option<String>,
    eligible_candidates: usize,
}

pub(crate) struct CommittedRoute {
    pub dispatch_id: String,
    pub agent_id: Option<String>,
    pub eligible_candidates: usize,
}

pub(crate) async fn append_committed_routes(
    pool: &PgPool,
    routes: Vec<CommittedRoute>,
) -> Result<(), sqlx::Error> {
    if routes.is_empty() {
        return Ok(());
    }
    let mut query = QueryBuilder::<Postgres>::new(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail) ",
    );
    query.push_values(routes, |mut row, route| {
        row.push_bind(ENTITY)
            .push_bind(route.dispatch_id)
            .push_bind(ACTION)
            .push_bind(ACTOR)
            .push_bind(sqlx::types::Json(RouteAuditDetail {
                agent_id: route.agent_id,
                eligible_candidates: route.eligible_candidates,
            }));
    });
    query.build().execute(pool).await?;
    Ok(())
}

pub fn trace_from_detail(detail: Value) -> Option<RoutingDecisionTrace> {
    let detail: RouteAuditDetail = serde_json::from_value(detail).ok()?;
    (detail.eligible_candidates > 0).then_some(RoutingDecisionTrace {
        policy_name: "capability_routing",
        hit_policy: "first_eligible",
        matched_rule_ids: [
            "eligible_candidate",
            "preferred_eligible_candidate",
            "semaphore_acquire_passed",
        ],
        inputs: RouteEvidence {
            eligible_candidates: detail.eligible_candidates,
        },
    })
}
