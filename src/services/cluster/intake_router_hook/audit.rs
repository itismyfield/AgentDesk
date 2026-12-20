use super::model::{IntakeRouterContext, IntakeRouterDecision, RanLocalReason, apply_observe_mode};
use crate::services::analytics::routing_audit::{self, Evidence};
use crate::services::cluster::intake_routing::PlacementEvidence;
use crate::services::cluster::intake_routing_config::IntakeRoutingMode;
use sqlx::PgPool;

pub(super) struct Selection {
    pub(super) agent_id: Option<String>,
    rule: Option<&'static str>,
    requirements_checked: bool,
    eligible_candidates: Option<usize>,
    preferred_labels: Vec<String>,
    pub(super) capacity_ranked: bool,
}

impl Selection {
    pub(super) fn fixed(
        agent_id: Option<&str>,
        rule: &'static str,
        requirements_checked: bool,
    ) -> Self {
        Self {
            agent_id: agent_id.map(str::to_owned),
            rule: Some(rule),
            requirements_checked,
            eligible_candidates: None,
            preferred_labels: vec![],
            capacity_ranked: false,
        }
    }

    pub(super) fn placement(
        agent_id: &str,
        selection: PlacementEvidence,
        preferred_labels: &[String],
        requirements_checked: bool,
        capacity_aware: bool,
    ) -> Self {
        Self {
            agent_id: Some(agent_id.to_owned()),
            rule: if selection.agent_default_matched {
                Some("agent_default_node")
            } else if selection.preferred_labels_matched {
                Some("preferred_label_match")
            } else {
                None
            },
            requirements_checked,
            eligible_candidates: Some(selection.eligible_candidates),
            preferred_labels: if selection.agent_default_matched {
                vec![]
            } else {
                preferred_labels.to_vec()
            },
            capacity_ranked: capacity_aware,
        }
    }

    pub(super) async fn local(
        self,
        pool: &PgPool,
        ctx: &IntakeRouterContext<'_>,
        reason: RanLocalReason,
    ) -> IntakeRouterDecision {
        self.record(
            pool,
            ctx,
            apply_observe_mode(ctx.mode, IntakeRouterDecision::RanLocal { reason }),
        )
        .await
    }

    pub(super) async fn record(
        self,
        pool: &PgPool,
        ctx: &IntakeRouterContext<'_>,
        decision: IntakeRouterDecision,
    ) -> IntakeRouterDecision {
        if ctx.mode != IntakeRoutingMode::Enforce {
            return decision;
        }

        let (entity_id, instance_id) = match &decision {
            IntakeRouterDecision::Forwarded {
                outbox_id,
                target_instance_id,
                ..
            } => (format!("intake:{outbox_id}"), target_instance_id.as_str()),
            IntakeRouterDecision::RanLocal {
                reason:
                    RanLocalReason::LiveSessionOwnerIsLocal
                    | RanLocalReason::NodeOverrideIsLeader
                    | RanLocalReason::AgentDefaultIsLeader
                    | RanLocalReason::LeaderIsOnlyEligible,
            } => (
                format!("intake:{}:{}", ctx.channel_id, ctx.user_msg_id),
                ctx.leader_instance_id,
            ),
            _ => return decision,
        };

        let mut rules: Vec<String> = self.rule.into_iter().map(str::to_owned).collect();
        if self.requirements_checked {
            rules.push("execution_requirements_satisfied".into());
        }
        if self.capacity_ranked {
            rules.push("capacity_ranked".into());
        }
        if !rules.is_empty() && !instance_id.trim().is_empty() {
            let evidence = Evidence {
                agent_id: self.agent_id.filter(|id| !id.is_empty()),
                target_instance_id: instance_id.to_owned(),
                matched_rule_ids: rules,
                eligible_candidates: self.eligible_candidates,
                preferred_labels: self.preferred_labels,
                requirements_checked: self.requirements_checked,
            };
            routing_audit::record_one(pool, &entity_id, evidence).await;
        }
        decision
    }
}
