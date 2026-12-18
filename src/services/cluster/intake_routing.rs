//! Pure routing decision logic for intake-node-routing
//! (docs/design/intake-node-routing.md). Given a snapshot of
//! `worker_nodes` and the agent's `preferred_intake_node_labels`, picks a
//! `target_instance_id` to forward a Discord intake message to — or
//! returns `Local` if the leader should keep handling it.
//!
//! No DB access, no async, no Discord types: easy to unit-test exhaustively
//! and reason about under contention. Phase 4 wires this into the leader
//! intake hook.

use serde_json::Value;

/// Decision returned by `pick_intake_target`. The caller persists the
/// chosen target into `intake_outbox.target_instance_id` (when forwarded)
/// or runs the turn locally (when `Local`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IntakeRouteTarget {
    /// Run on the local leader. Either the agent has no preference
    /// (`preferred_intake_node_labels` empty), no eligible worker node
    /// matched, or the only eligible target is the leader itself.
    Local { reason: LocalRouteReason },
    /// Forward to the specified worker instance. The leader inserts a
    /// row into `intake_outbox` with `target_instance_id = instance_id`
    /// and the worker's poll loop claims it.
    Worker { instance_id: String },
}

pub(crate) struct PlacementEvidence {
    pub agent_default_matched: bool,
    pub preferred_labels_matched: bool,
    pub eligible_candidates: usize,
}

/// Diagnostic enum explaining why `Local` was picked. Phase 4 records
/// this into the observability log so operators can spot mis-configured
/// label preferences.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LocalRouteReason {
    /// Agent did not opt in (`preferred_intake_node_labels` empty).
    NoPreference,
    /// Preferences were set but no worker node had matching labels +
    /// online status. The intake stays on leader as a safety fallback.
    NoEligibleWorker,
    /// The only eligible target IS the leader itself (e.g., leader's
    /// own labels happen to match the preference).
    LeaderIsOnlyEligible,
    /// The eligible leader is the agent's explicitly preferred device.
    PreferredNodeIsLeader,
}

/// Inputs needed by the routing decision. Decoupled from `worker_nodes`
/// JSON shape so the routing fn can be unit-tested without DB fixtures.
#[derive(Clone, Debug)]
pub(crate) struct CandidateNode {
    pub capacity_rank: Option<u64>,
    pub instance_id: String,
    pub labels: Vec<String>,
    /// "online" / "offline" / "stale" — strings used by the existing
    /// dispatch routing pipeline. Only "online" is eligible for intake
    /// forwarding (round-2 P0 #2 — never claim through offline nodes).
    pub status: String,
}

/// Build `CandidateNode` rows from the JSON snapshot returned by
/// `crate::services::cluster::node_registry::list_worker_nodes`. Defensive against missing
/// fields — bad rows simply do not become candidates.
///
/// `list_worker_nodes` emits the staleness-corrected status under JSON
/// key `"status"` (the underlying SQL column is `computed_status`). We
/// read `"status"` first; the legacy `"computed_status"` key is also
/// accepted as a fallback for tests / non-canonical JSON producers.
pub(crate) fn candidates_from_worker_nodes_json(nodes: &[Value]) -> Vec<CandidateNode> {
    nodes
        .iter()
        .filter_map(|node| {
            let instance_id = node.get("instance_id")?.as_str()?.to_string();
            let status = node
                .get("status")
                .and_then(Value::as_str)
                .or_else(|| node.get("computed_status").and_then(Value::as_str))
                .unwrap_or("offline")
                .to_string();
            let labels = node
                .get("labels")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            Some(CandidateNode {
                capacity_rank: node.get("capacity_rank").and_then(Value::as_u64),
                instance_id,
                labels,
                status,
            })
        })
        .collect()
}

/// Picks the routing target for a Discord intake message.
///
/// Algorithm (matches the design doc §B routing rules):
/// 1. If `preferred_labels` is empty, return `Local { NoPreference }`.
/// 2. Filter candidates to those whose `status == "online"` AND whose
///    `labels` are a superset of `preferred_labels`.
/// 3. If `leader_instance_id` is present in the eligible set AND the
///    leader is the only eligible node, return
///    `Local { LeaderIsOnlyEligible }`.
/// 4. If no eligible candidates remain, return `Local { NoEligibleWorker }`.
/// 5. Otherwise, deterministically pick the eligible candidate (excluding
///    the leader) with the lexicographically smallest `instance_id`.
///    Deterministic ordering keeps the decision stable under retries
///    and during sweep races.
pub(crate) fn pick_intake_target(
    candidates: &[CandidateNode],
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

/// Every candidate has already passed hard requirements. Preferences may choose
/// among them, but cannot authorize fallback to an incompatible local node.
pub(crate) fn pick_required_intake_target(
    candidates: &[CandidateNode],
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

/// The caller supplies only ready, compatible nodes with available capacity.
/// A primary device takes precedence over labels, including a preferred leader.
/// If absent from that set, reuse the normal compatible fallback selection.
pub(crate) fn pick_preferred_node_target(
    candidates: &[CandidateNode],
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
    candidates: &[CandidateNode],
    preferred_labels: &[String],
    leader_instance_id: &str,
) -> (IntakeRouteTarget, PlacementEvidence) {
    let eligible: Vec<&CandidateNode> = candidates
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

/// Returns true when every label in `required` is present in `available`.
/// Order-insensitive; duplicate entries on either side are tolerated.
fn labels_satisfy(available: &[String], required: &[String]) -> bool {
    required.iter().all(|r| available.iter().any(|a| a == r))
}
