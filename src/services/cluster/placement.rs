use chrono::Timelike;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::config::{
    ClusterBlackoutWindowConfig, ClusterConfig, ClusterNodeConfig, NOOP_CONSTRAINT_NAME,
};

pub(crate) const NODE_CONCURRENCY_CAP_CONSTRAINT_NAME: &str = "node_concurrency_cap";
pub(crate) const BLACKOUT_WINDOW_CONSTRAINT_NAME: &str = "blackout_window";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ConstraintOutcome {
    Available,
    Wait { reason: String },
    Reject { reason: String },
}

impl ConstraintOutcome {
    pub(crate) fn wait(reason: impl Into<String>) -> Self {
        Self::Wait {
            reason: reason.into(),
        }
    }

    pub(crate) fn reject(reason: impl Into<String>) -> Self {
        Self::Reject {
            reason: reason.into(),
        }
    }

    pub(crate) fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::Wait { reason } | Self::Reject { reason } => Some(reason),
        }
    }
}

#[derive(Clone, Debug)]
pub struct RoutingDispatch;
impl RoutingDispatch {
    pub fn new(_: impl Into<String>, _: Option<String>, _: Option<Value>) -> Self {
        Self
    }
}

pub(crate) trait RoutingConstraint: Send + Sync {
    fn name(&self) -> &'static str;
    fn check(&self, node: &Value, dispatch: &RoutingDispatch) -> ConstraintOutcome;
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct ConstraintCheckResult {
    pub(crate) constraint: String,
    pub(crate) outcome: ConstraintOutcome,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RoutingEngineCandidate {
    pub(crate) decision: crate::services::cluster::node_registry::CapabilityRouteDecision,
    pub score: i64,
    pub(crate) last_heartbeat_at: Option<chrono::DateTime<chrono::Utc>>,
    pub(crate) constraints: Vec<ConstraintCheckResult>,
    pub final_outcome: ConstraintOutcome,
}

impl RoutingEngineCandidate {
    pub fn instance_id(&self) -> Option<&str> {
        self.decision.instance_id.as_deref()
    }

    pub fn is_available(&self) -> bool {
        self.final_outcome.is_available()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct RoutingEngineDecision {
    pub selected: Option<RoutingEngineCandidate>,
    pub candidates: Vec<RoutingEngineCandidate>,
}

impl RoutingEngineDecision {
    pub fn selected_instance_id(&self) -> Option<&str> {
        self.selected
            .as_ref()
            .and_then(|candidate| candidate.instance_id())
    }

    pub fn candidate_for_instance(&self, instance_id: &str) -> Option<&RoutingEngineCandidate> {
        self.candidates
            .iter()
            .find(|candidate| candidate.instance_id() == Some(instance_id))
    }

    pub fn has_constraint_blocked_candidates(&self) -> bool {
        self.candidates
            .iter()
            .any(|candidate| !candidate.is_available())
    }

    pub fn constraint_results_json(&self) -> Value {
        json!(
            self.candidates
                .iter()
                .map(|candidate| {
                    json!({
                        "instance_id": candidate.instance_id(),
                        "final_outcome": candidate.final_outcome,
                        "constraints": candidate.constraints,
                    })
                })
                .collect::<Vec<_>>()
        )
    }
}

pub struct RoutingEngine {
    constraints: Vec<Box<dyn RoutingConstraint>>,
}

impl RoutingEngine {
    pub fn from_cluster_config(config: &ClusterConfig) -> Self {
        Self::new(constraints_from_cluster_config(config))
    }

    pub(crate) fn new(constraints: Vec<Box<dyn RoutingConstraint>>) -> Self {
        Self { constraints }
    }

    pub fn route(
        &self,
        nodes: &[Value],
        required_capabilities: &Value,
        dispatch: &RoutingDispatch,
    ) -> RoutingEngineDecision {
        let mut selected = None;
        let mut candidates = Vec::new();
        for (node, capability_candidate) in ranked(nodes, required_capabilities) {
            if capability_candidate.decision.instance_id.is_none() {
                continue;
            }
            let constraints = self.evaluate_constraints(node, dispatch);
            let final_outcome = aggregate_outcome(&constraints);
            let candidate = RoutingEngineCandidate {
                decision: capability_candidate.decision,
                score: capability_candidate.score,
                last_heartbeat_at: capability_candidate.last_heartbeat_at,
                constraints,
                final_outcome,
            };
            if selected.is_none() && candidate.is_available() {
                selected = Some(candidate.clone());
            }
            candidates.push(candidate);
        }

        RoutingEngineDecision {
            selected,
            candidates,
        }
    }

    fn evaluate_constraints(
        &self,
        node: &Value,
        dispatch: &RoutingDispatch,
    ) -> Vec<ConstraintCheckResult> {
        self.constraints
            .iter()
            .map(|constraint| ConstraintCheckResult {
                constraint: constraint.name().to_string(),
                outcome: constraint.check(node, dispatch),
            })
            .collect()
    }
}

#[derive(Debug, Default)]
pub(crate) struct NoOpConstraint;

impl RoutingConstraint for NoOpConstraint {
    fn name(&self) -> &'static str {
        NOOP_CONSTRAINT_NAME
    }

    fn check(&self, _node: &Value, _dispatch: &RoutingDispatch) -> ConstraintOutcome {
        ConstraintOutcome::Available
    }
}

#[derive(Debug, Default)]
pub(crate) struct NodeConcurrencyCapConstraint {
    caps_by_node: BTreeMap<String, u32>,
}

impl NodeConcurrencyCapConstraint {
    fn from_node_configs(node_configs: Option<&BTreeMap<String, ClusterNodeConfig>>) -> Self {
        let caps_by_node = node_configs
            .into_iter()
            .flat_map(|configs| configs.iter())
            .filter_map(|(node, config)| {
                config
                    .max_concurrent_dispatches
                    .map(|cap| (node.clone(), cap))
            })
            .collect();
        Self { caps_by_node }
    }

    fn cap_for_node(&self, node: &Value) -> Option<(String, u32)> {
        let instance_id = node.get("instance_id").and_then(Value::as_str);
        if let Some(instance_id) = instance_id
            && let Some(cap) = self.caps_by_node.get(instance_id)
        {
            return Some((instance_id.to_string(), *cap));
        }

        let hostname = node.get("hostname").and_then(Value::as_str);
        if let Some(hostname) = hostname
            && let Some(cap) = self.caps_by_node.get(hostname)
        {
            return Some((hostname.to_string(), *cap));
        }

        None
    }

    fn active_dispatch_count(node: &Value) -> u32 {
        node.get("active_dispatch_count")
            .and_then(Value::as_u64)
            .and_then(|count| u32::try_from(count).ok())
            .unwrap_or(0)
    }
}

impl RoutingConstraint for NodeConcurrencyCapConstraint {
    fn name(&self) -> &'static str {
        NODE_CONCURRENCY_CAP_CONSTRAINT_NAME
    }

    fn check(&self, node: &Value, _dispatch: &RoutingDispatch) -> ConstraintOutcome {
        let Some((node_key, cap)) = self.cap_for_node(node) else {
            return ConstraintOutcome::Available;
        };
        let active = Self::active_dispatch_count(node);
        if active >= cap {
            return ConstraintOutcome::wait(format!(
                "node {node_key} active dispatches {active}/{cap} at capacity"
            ));
        }
        ConstraintOutcome::Available
    }
}

#[derive(Debug, Default)]
pub(crate) struct BlackoutWindowConstraint {
    windows_by_node: BTreeMap<String, Vec<ClusterBlackoutWindowConfig>>,
    now_utc: Option<chrono::NaiveTime>,
}

impl BlackoutWindowConstraint {
    fn from_config(config: &ClusterConfig) -> Self {
        Self {
            windows_by_node: config.blackout_windows.clone(),
            now_utc: None,
        }
    }

    fn windows_for_node(&self, node: &Value) -> Option<(String, &[ClusterBlackoutWindowConfig])> {
        let instance_id = node.get("instance_id").and_then(Value::as_str);
        if let Some(instance_id) = instance_id
            && let Some(windows) = self.windows_by_node.get(instance_id)
        {
            return Some((instance_id.to_string(), windows.as_slice()));
        }

        let hostname = node.get("hostname").and_then(Value::as_str);
        if let Some(hostname) = hostname
            && let Some(windows) = self.windows_by_node.get(hostname)
        {
            return Some((hostname.to_string(), windows.as_slice()));
        }

        None
    }

    fn current_utc_time(&self) -> chrono::NaiveTime {
        self.now_utc
            .unwrap_or_else(|| chrono::Utc::now().time().with_nanosecond(0).unwrap())
    }

    fn parse_time(raw: &str) -> Option<chrono::NaiveTime> {
        chrono::NaiveTime::parse_from_str(raw.trim(), "%H:%M")
            .or_else(|_| chrono::NaiveTime::parse_from_str(raw.trim(), "%H:%M:%S"))
            .ok()
    }

    fn contains_time(
        start: chrono::NaiveTime,
        end: chrono::NaiveTime,
        now: chrono::NaiveTime,
    ) -> bool {
        if start <= end {
            now >= start && now < end
        } else {
            now >= start || now < end
        }
    }
}

impl RoutingConstraint for BlackoutWindowConstraint {
    fn name(&self) -> &'static str {
        BLACKOUT_WINDOW_CONSTRAINT_NAME
    }

    fn check(&self, node: &Value, _dispatch: &RoutingDispatch) -> ConstraintOutcome {
        let Some((node_key, windows)) = self.windows_for_node(node) else {
            return ConstraintOutcome::Available;
        };
        let now = self.current_utc_time();
        for window in windows {
            let Some(start) = Self::parse_time(&window.start) else {
                continue;
            };
            let Some(end) = Self::parse_time(&window.end) else {
                continue;
            };
            if Self::contains_time(start, end, now) {
                let reason = window
                    .reason
                    .as_deref()
                    .unwrap_or("configured blackout window");
                return ConstraintOutcome::wait(format!(
                    "node {node_key} is in blackout window {start}-{end} UTC: {reason}"
                ));
            }
        }
        ConstraintOutcome::Available
    }
}

fn noop_constraint() -> Box<dyn RoutingConstraint> {
    Box::new(NoOpConstraint)
}

pub(crate) fn constraints_from_cluster_config(
    config: &ClusterConfig,
) -> Vec<Box<dyn RoutingConstraint>> {
    let mut constraints = constraints_from_names(
        &config.dispatch_routing.constraints,
        Some(&config.nodes),
        Some(config),
    );
    if node_concurrency_caps_configured(&config.nodes)
        && !constraints
            .iter()
            .any(|constraint| constraint.name() == NODE_CONCURRENCY_CAP_CONSTRAINT_NAME)
    {
        constraints.push(Box::new(NodeConcurrencyCapConstraint::from_node_configs(
            Some(&config.nodes),
        )));
    }
    if !config.blackout_windows.is_empty()
        && !constraints
            .iter()
            .any(|constraint| constraint.name() == BLACKOUT_WINDOW_CONSTRAINT_NAME)
    {
        constraints.push(Box::new(BlackoutWindowConstraint::from_config(config)));
    }
    constraints
}

fn constraints_from_names(
    names: &[String],
    node_configs: Option<&BTreeMap<String, ClusterNodeConfig>>,
    cluster_config: Option<&ClusterConfig>,
) -> Vec<Box<dyn RoutingConstraint>> {
    names
        .iter()
        .filter_map(|name| match name.as_str() {
            NOOP_CONSTRAINT_NAME => Some(noop_constraint()),
            NODE_CONCURRENCY_CAP_CONSTRAINT_NAME => Some(Box::new(
                NodeConcurrencyCapConstraint::from_node_configs(node_configs),
            )
                as Box<dyn RoutingConstraint>),
            BLACKOUT_WINDOW_CONSTRAINT_NAME => cluster_config
                .map(BlackoutWindowConstraint::from_config)
                .map(|constraint| Box::new(constraint) as Box<dyn RoutingConstraint>)
                .or_else(|| {
                    tracing::warn!(
                        constraint = name.as_str(),
                        "[dispatch-routing] blackout_window requires full cluster config"
                    );
                    None
                }),
            _ => {
                tracing::warn!(
                    constraint = name.as_str(),
                    "[dispatch-routing] unknown routing constraint configured"
                );
                None
            }
        })
        .collect()
}

fn node_concurrency_caps_configured(nodes: &BTreeMap<String, ClusterNodeConfig>) -> bool {
    nodes
        .values()
        .any(|config| config.max_concurrent_dispatches.is_some())
}

fn aggregate_outcome(results: &[ConstraintCheckResult]) -> ConstraintOutcome {
    if let Some(result) = results
        .iter()
        .find(|result| matches!(result.outcome, ConstraintOutcome::Reject { .. }))
    {
        return ConstraintOutcome::reject(format!(
            "{}: {}",
            result.constraint,
            result.outcome.reason().unwrap_or("rejected")
        ));
    }
    if let Some(result) = results
        .iter()
        .find(|result| matches!(result.outcome, ConstraintOutcome::Wait { .. }))
    {
        return ConstraintOutcome::wait(format!(
            "{}: {}",
            result.constraint,
            result.outcome.reason().unwrap_or("waiting")
        ));
    }
    ConstraintOutcome::Available
}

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
fn ranked<'a>(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_diagnostics_report_cap_and_overnight_blackout() {
        let nodes = [
            json!({"instance_id":"a","status":"online","active_dispatch_count":2}),
            json!({"instance_id":"b","status":"online"}),
        ];
        let dispatch = RoutingDispatch::new("request", None, None);
        let route = |config: &ClusterConfig| {
            RoutingEngine::from_cluster_config(config).route(&nodes, &json!({}), &dispatch)
        };
        let mut config = ClusterConfig::default();
        assert_eq!(route(&config).selected_instance_id(), Some("a"));
        config
            .nodes
            .entry("a".into())
            .or_default()
            .max_concurrent_dispatches = Some(2);
        let capped = route(&config);
        assert_eq!(capped.selected_instance_id(), Some("b"));
        assert_eq!(
            capped.constraint_results_json()[0]["final_outcome"]["outcome"],
            "wait"
        );
        config.blackout_windows.insert(
            "b".into(),
            vec![
                ClusterBlackoutWindowConfig {
                    start: "23:00".into(),
                    end: "05:00".into(),
                    reason: None,
                },
                ClusterBlackoutWindowConfig {
                    start: "05:00".into(),
                    end: "23:00".into(),
                    reason: None,
                },
            ],
        );
        let blocked = route(&config);
        assert_eq!(blocked.selected_instance_id(), None);
        assert!(
            blocked.constraint_results_json()[1]["constraints"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["constraint"] == "blackout_window" && c["outcome"]["outcome"] == "wait")
        );
    }
}
