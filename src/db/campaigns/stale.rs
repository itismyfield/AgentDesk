use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::{Campaign, CampaignStatus, NodePhase, NodeStatus, NodeWait, WaitKind};

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StaleReason {
    WaitSatisfied,
    Overdue,
    BlockedWithoutWait,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct StaleNode {
    pub node_id: String,
    pub issue_url: Option<String>,
    pub status: NodeStatus,
    pub phase: Option<NodePhase>,
    pub due_at: Option<DateTime<Utc>>,
    pub wait: Option<NodeWait>,
    pub reasons: Vec<StaleReason>,
}

pub fn stale_nodes(campaign: &Campaign, now: DateTime<Utc>) -> Vec<StaleNode> {
    if campaign.status != CampaignStatus::Active {
        return Vec::new();
    }
    let statuses: HashMap<&str, NodeStatus> = campaign
        .nodes
        .iter()
        .map(|node| (node.input.id.as_str(), node.input.status))
        .collect();
    campaign
        .nodes
        .iter()
        .map(|node| &node.input)
        .filter(|node| !matches!(node.status, NodeStatus::Completed | NodeStatus::Skipped))
        .filter_map(|node| {
            let blocked = node.status == NodeStatus::Blocked;
            let reasons: Vec<StaleReason> = [
                (
                    blocked
                        && node
                            .wait
                            .as_ref()
                            .is_some_and(|wait| wait_satisfied(wait, &statuses, now)),
                    StaleReason::WaitSatisfied,
                ),
                (
                    node.due_at.is_some_and(|due| due < now),
                    StaleReason::Overdue,
                ),
                (
                    blocked && (node.wait.is_none() || node.due_at.is_none()),
                    StaleReason::BlockedWithoutWait,
                ),
            ]
            .into_iter()
            .filter_map(|(hit, reason)| hit.then_some(reason))
            .collect();
            (!reasons.is_empty()).then(|| StaleNode {
                node_id: node.id.clone(),
                issue_url: node.issue_url.clone(),
                status: node.status,
                phase: node.phase,
                due_at: node.due_at,
                wait: node.wait.clone(),
                reasons,
            })
        })
        .collect()
}

fn wait_satisfied(
    wait: &NodeWait,
    statuses: &HashMap<&str, NodeStatus>,
    now: DateTime<Utc>,
) -> bool {
    match wait.kind {
        WaitKind::Node => statuses.get(wait.reference.as_str()) == Some(&NodeStatus::Completed),
        WaitKind::Time => DateTime::parse_from_rfc3339(&wait.reference).is_ok_and(|at| now >= at),
        WaitKind::Issue | WaitKind::Deploy | WaitKind::Decision | WaitKind::Human => false,
    }
}
