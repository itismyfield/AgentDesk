use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IntakeRouteTarget {
    Local { reason: LocalRouteReason },
    Worker { instance_id: String },
}

pub(crate) struct PlacementEvidence {
    pub agent_default_matched: bool,
    pub preferred_labels_matched: bool,
    pub eligible_candidates: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LocalRouteReason {
    NoPreference,
    NoEligibleWorker,
    LeaderIsOnlyEligible,
    PreferredNodeIsLeader,
}
#[derive(Clone, Debug)]
pub(crate) struct WorkerNode {
    pub capacity_rank: Option<u64>,
    pub instance_id: String,
    pub labels: Vec<String>,
    pub status: String,
}
pub(crate) fn candidates_from_worker_nodes_json(nodes: &[Value]) -> Vec<WorkerNode> {
    nodes.iter().filter_map(WorkerNode::read).collect()
}

impl WorkerNode {
    pub(crate) fn read(node: &Value) -> Option<Self> {
        Some(Self {
            instance_id: node.get("instance_id")?.as_str()?.into(),
            capacity_rank: node.get("capacity_rank").and_then(Value::as_u64),
            status: node["status"]
                .as_str()
                .or_else(|| node["computed_status"].as_str())
                .unwrap_or("offline")
                .into(),
            labels: node["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        })
    }
}
pub(crate) fn pick_intake_target(
    candidates: &[WorkerNode],
    preferred_labels: &[String],
    leader_instance_id: &str,
) -> (IntakeRouteTarget, PlacementEvidence) {
    if preferred_labels.is_empty() {
        return (
            IntakeRouteTarget::Local {
                reason: LocalRouteReason::NoPreference,
            },
            PlacementEvidence {
                agent_default_matched: false,
                preferred_labels_matched: false,
                eligible_candidates: 0,
            },
        );
    }

    select_matching_intake_target(candidates, preferred_labels, leader_instance_id)
}
pub(crate) fn pick_required_intake_target(
    candidates: &[WorkerNode],
    preferred_labels: &[String],
    leader_instance_id: &str,
) -> (IntakeRouteTarget, PlacementEvidence) {
    let preferred = select_matching_intake_target(candidates, preferred_labels, leader_instance_id);
    if preferred.0
        == (IntakeRouteTarget::Local {
            reason: LocalRouteReason::NoEligibleWorker,
        })
    {
        select_matching_intake_target(candidates, &[], leader_instance_id)
    } else {
        preferred
    }
}
pub(crate) fn pick_preferred_node_target(
    candidates: &[WorkerNode],
    preferred_node: &str,
    preferred_labels: &[String],
    leader_instance_id: &str,
) -> (IntakeRouteTarget, PlacementEvidence) {
    if candidates
        .iter()
        .any(|c| c.instance_id == preferred_node && c.status == "online")
    {
        let target = if preferred_node == leader_instance_id {
            IntakeRouteTarget::Local {
                reason: LocalRouteReason::PreferredNodeIsLeader,
            }
        } else {
            IntakeRouteTarget::Worker {
                instance_id: preferred_node.to_owned(),
            }
        };
        (
            target,
            PlacementEvidence {
                agent_default_matched: true,
                preferred_labels_matched: false,
                eligible_candidates: candidates.iter().filter(|c| c.status == "online").count(),
            },
        )
    } else {
        pick_required_intake_target(candidates, preferred_labels, leader_instance_id)
    }
}

fn select_matching_intake_target(
    candidates: &[WorkerNode],
    preferred_labels: &[String],
    leader_instance_id: &str,
) -> (IntakeRouteTarget, PlacementEvidence) {
    let eligible: Vec<&WorkerNode> = candidates
        .iter()
        .filter(|c| c.status == "online" && labels_satisfy(&c.labels, preferred_labels))
        .collect();
    let evidence = PlacementEvidence {
        agent_default_matched: false,
        preferred_labels_matched: !eligible.is_empty() && !preferred_labels.is_empty(),
        eligible_candidates: eligible.len(),
    };

    if eligible.is_empty() {
        return (
            IntakeRouteTarget::Local {
                reason: LocalRouteReason::NoEligibleWorker,
            },
            evidence,
        );
    }

    let chosen = eligible
        .into_iter()
        .filter(|c| c.instance_id != leader_instance_id)
        .min_by(|a, b| {
            a.capacity_rank
                .cmp(&b.capacity_rank)
                .then_with(|| a.instance_id.cmp(&b.instance_id))
        });

    let target = if let Some(chosen) = chosen {
        IntakeRouteTarget::Worker {
            instance_id: chosen.instance_id.clone(),
        }
    } else {
        IntakeRouteTarget::Local {
            reason: LocalRouteReason::LeaderIsOnlyEligible,
        }
    };
    (target, evidence)
}
fn labels_satisfy(available: &[String], required: &[String]) -> bool {
    required.iter().all(|r| available.iter().any(|a| a == r))
}
