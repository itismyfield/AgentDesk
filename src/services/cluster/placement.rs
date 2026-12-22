use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CapabilityRouteDecision {
    pub instance_id: Option<String>,
    pub eligible: bool,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CapabilityRouteCandidate {
    pub decision: CapabilityRouteDecision,
    pub score: i64,
    pub last_heartbeat_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub fn explain_capability_match(
    node: &Value,
    required_capabilities: &Value,
) -> CapabilityRouteDecision {
    let worker = WorkerNode::read(node);
    let instance_id = worker.as_ref().map(|n| n.instance_id.clone());
    let mut reasons = Vec::new();

    let hard_required = hard_required_capabilities(required_capabilities);
    if !hard_required.is_object() {
        return CapabilityRouteDecision {
            instance_id,
            eligible: true,
            reasons,
        };
    }

    let labels = worker.map(|n| n.labels).unwrap_or_default();
    if let Some(required_labels) = hard_required
        .get("labels")
        .and_then(|value| value.as_array())
    {
        for label in required_labels.iter().filter_map(|value| value.as_str()) {
            if !labels.iter().any(|l| l == label) {
                reasons.push(format!("missing label '{label}'"));
            }
        }
    }

    if let Some(required) = hard_required.get("execution") {
        match super::execution_requirements::ExecutionRequirements::parse(required.clone()) {
            Ok(policy) => {
                reasons.extend(policy.explain(node, chrono::Utc::now().timestamp_millis()))
            }
            Err(reason) => reasons.push(reason),
        }
    }

    let capabilities = node.get("capabilities").unwrap_or(&Value::Null);
    let providers = capabilities
        .get("providers")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    let providers = providers
        .iter()
        .filter_map(|value| value.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    if let Some(required_providers) = hard_required
        .get("providers")
        .and_then(|value| value.as_array())
    {
        for provider in required_providers.iter().filter_map(|value| value.as_str()) {
            if !providers.contains(provider) {
                reasons.push(format!("missing provider '{provider}'"));
            }
        }
    }

    if let Some(required_mcp) = hard_required.get("mcp") {
        match required_mcp {
            Value::Array(names) => {
                for endpoint in names.iter().filter_map(|value| value.as_str()) {
                    if capabilities
                        .get("mcp")
                        .and_then(|mcp| mcp.get(endpoint))
                        .is_none()
                    {
                        reasons.push(format!("missing MCP endpoint '{endpoint}'"));
                    }
                }
            }
            Value::Object(map) => {
                for (endpoint, requirement) in map {
                    let actual = capabilities.get("mcp").and_then(|mcp| mcp.get(endpoint));
                    let Some(actual) = actual else {
                        reasons.push(format!("missing MCP endpoint '{endpoint}'"));
                        continue;
                    };
                    let requires_healthy = requirement
                        .get("healthy")
                        .and_then(|value| value.as_bool())
                        .or_else(|| requirement.as_bool())
                        .unwrap_or(false);
                    let actual_healthy = actual
                        .get("healthy")
                        .and_then(|value| value.as_bool())
                        .or_else(|| actual.as_bool())
                        .unwrap_or(false);
                    if requires_healthy && !actual_healthy {
                        reasons.push(format!("MCP endpoint '{endpoint}' is not healthy"));
                    }
                }
            }
            _ => {}
        }
    }

    CapabilityRouteDecision {
        instance_id,
        eligible: reasons.is_empty(),
        reasons,
    }
}

pub fn select_capability_route(
    nodes: &[Value],
    required_capabilities: &Value,
) -> Vec<CapabilityRouteCandidate> {
    ranked(nodes, required_capabilities)
        .into_iter()
        .map(|(_, candidate)| candidate)
        .collect()
}
pub(super) fn ranked<'a>(
    nodes: &'a [Value],
    required_capabilities: &Value,
) -> Vec<(&'a Value, CapabilityRouteCandidate)> {
    let preferred = preferred_capabilities(required_capabilities);
    let mut candidates = nodes
        .iter()
        .filter(|node| node.get("status").and_then(|value| value.as_str()) == Some("online"))
        .map(|node| {
            let decision = explain_capability_match(node, required_capabilities);
            let score = if decision.eligible {
                capability_preference_score(node, preferred)
            } else {
                0
            };
            (
                node,
                CapabilityRouteCandidate {
                    decision,
                    score,
                    last_heartbeat_at: parse_last_heartbeat(node),
                },
            )
        })
        .filter(|(_, candidate)| candidate.decision.eligible)
        .collect::<Vec<_>>();

    candidates.sort_by(|(_, left), (_, right)| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| right.last_heartbeat_at.cmp(&left.last_heartbeat_at))
            .then_with(|| left.decision.instance_id.cmp(&right.decision.instance_id))
    });
    candidates
}

fn hard_required_capabilities(capabilities: &Value) -> &Value {
    capabilities
        .get("required")
        .filter(|value| value.is_object())
        .unwrap_or(capabilities)
}

fn preferred_capabilities(capabilities: &Value) -> Option<&Value> {
    capabilities
        .get("preferred")
        .filter(|value| value.is_object())
}

fn capability_preference_score(node: &Value, preferred: Option<&Value>) -> i64 {
    let Some(preferred) = preferred else {
        return 0;
    };
    let mut score = 0;

    let labels = string_set(node.get("labels"));
    if let Some(preferred_labels) = preferred.get("labels").and_then(|value| value.as_array()) {
        let preferred_count = preferred_labels.len() as i64;
        score += preferred_labels
            .iter()
            .enumerate()
            .filter_map(|(index, value)| value.as_str().map(|label| (index, label)))
            .filter(|(_, label)| labels.contains(label))
            .map(|(index, _)| preferred_count.saturating_sub(index as i64))
            .sum::<i64>();
    }

    let capabilities = node.get("capabilities").unwrap_or(&Value::Null);
    let providers = string_set(capabilities.get("providers"));
    if let Some(preferred_providers) = preferred
        .get("providers")
        .and_then(|value| value.as_array())
    {
        score += preferred_providers
            .iter()
            .filter_map(|value| value.as_str())
            .filter(|provider| providers.contains(provider))
            .count() as i64;
    }

    if let Some(preferred_mcp) = preferred.get("mcp") {
        match preferred_mcp {
            Value::Array(names) => {
                score += names
                    .iter()
                    .filter_map(|value| value.as_str())
                    .filter(|endpoint| {
                        capabilities
                            .get("mcp")
                            .and_then(|mcp| mcp.get(*endpoint))
                            .is_some()
                    })
                    .count() as i64;
            }
            Value::Object(map) => {
                for (endpoint, preference) in map {
                    let actual = capabilities.get("mcp").and_then(|mcp| mcp.get(endpoint));
                    let Some(actual) = actual else {
                        continue;
                    };
                    let prefers_healthy = preference
                        .get("healthy")
                        .and_then(|value| value.as_bool())
                        .or_else(|| preference.as_bool())
                        .unwrap_or(false);
                    let actual_healthy = actual
                        .get("healthy")
                        .and_then(|value| value.as_bool())
                        .or_else(|| actual.as_bool())
                        .unwrap_or(false);
                    if !prefers_healthy || actual_healthy {
                        score += 1;
                    }
                }
            }
            _ => {}
        }
    }

    score
}

fn string_set(value: Option<&Value>) -> std::collections::BTreeSet<&str> {
    value
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .collect()
}

fn parse_last_heartbeat(node: &Value) -> Option<chrono::DateTime<chrono::Utc>> {
    node.get("last_heartbeat_at")
        .and_then(|value| value.as_str())
        .and_then(|value| {
            chrono::DateTime::parse_from_rfc3339(value)
                .ok()
                .map(|value| value.with_timezone(&chrono::Utc))
        })
}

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
