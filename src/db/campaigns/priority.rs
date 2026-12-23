use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer, de::DeserializeOwned};
use serde_json::Value;

use super::{
    Campaign, CampaignError, CampaignStatus, Node, NodeInput, NodePhase, NodeStatus, WaitKind,
    deploy_checks,
    stale::{StaleNode, StaleReason},
};
use crate::utils::dag;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum Slot {
    #[serde(rename = "0")]
    Zero,
    #[serde(rename = "0'")]
    ZeroPrime,
    #[serde(rename = "1")]
    One,
    #[serde(rename = "2")]
    Two,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Field<T> {
    Missing,
    Null,
    Set(T),
    Invalid,
}

impl<T> Default for Field<T> {
    fn default() -> Self {
        Self::Missing
    }
}

impl<T> Field<T> {
    pub(super) fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    fn inherit(self, old: Option<Self>) -> Self {
        if self.is_missing() {
            old.unwrap_or(Self::Null)
        } else {
            self
        }
    }

    fn value(self) -> Option<T> {
        match self {
            Self::Set(value) => Some(value),
            Self::Missing | Self::Null | Self::Invalid => None,
        }
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Field<T> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(input)?;
        Ok(if value.is_null() {
            Self::Null
        } else {
            serde_json::from_value(value).map_or(Self::Invalid, Self::Set)
        })
    }
}

impl<T: Serialize> Serialize for Field<T> {
    fn serialize<S: Serializer>(&self, output: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Set(value) => value.serialize(output),
            Self::Missing | Self::Null => output.serialize_none(),
            Self::Invalid => Err(serde::ser::Error::custom("invalid campaign priority field")),
        }
    }
}

pub fn is_field(name: &str) -> bool {
    matches!(name, "priority" | "roi")
}

pub(super) fn validate(node: &NodeInput) -> Result<(), CampaignError> {
    if node.priority == Field::Invalid {
        return Err(CampaignError::Unprocessable(format!(
            "node {} priority requires 0, 0', 1, 2 or null",
            node.id
        )));
    }
    if node.roi == Field::Invalid || node.roi.value().is_some_and(|roi| roi > 100) {
        return Err(CampaignError::Unprocessable(format!(
            "node {} roi requires an integer from 0 to 100 or null",
            node.id
        )));
    }
    Ok(())
}

pub(super) fn inherit(node: &mut NodeInput, old: Option<&Node>) {
    node.priority = node.priority.inherit(old.map(|old| old.input.priority));
    node.roi = node.roi.inherit(old.map(|old| old.input.roi));
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Serialize)]
struct Rank {
    priority: Option<Slot>,
    roi: Option<u8>,
    newly_unblocked: usize,
}

impl Rank {
    fn order(
        self,
        id: &str,
    ) -> (
        bool,
        Option<Slot>,
        Reverse<Option<u8>>,
        Reverse<usize>,
        &str,
    ) {
        (
            self.priority.is_none(),
            self.priority,
            Reverse(self.roi),
            Reverse(self.newly_unblocked),
            id,
        )
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct LaunchEntry<'a> {
    node_id: &'a str,
    #[serde(flatten)]
    rank: Rank,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct StallEntry<'a> {
    #[serde(flatten)]
    stale: &'a StaleNode,
    #[serde(flatten)]
    rank: Rank,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct GateEntry<'a> {
    node_id: &'a str,
    required_inputs: &'a [String],
    satisfied_inputs: Vec<&'a str>,
    awaiting_human: bool,
}

fn held(node: &Node) -> bool {
    node.input.wait.is_some()
        || node.input.post_merge_hold.is_some()
        || node.input.phase == Some(NodePhase::Repair)
        || deploy_checks::dependency_held(node)
}

/// The nodes that release their dependents: finished, with nothing left to settle.
fn completed_ids(campaign: &Campaign) -> HashSet<&str> {
    campaign
        .nodes
        .iter()
        .filter(|node| {
            matches!(
                node.input.status,
                NodeStatus::Completed | NodeStatus::Skipped
            ) && !held(node)
        })
        .map(|node| node.input.id.as_str())
        .collect()
}

/// The inputs of every node that depends on others or waits for a person.
pub fn gates<'a>(campaign: &'a Campaign, stale: &[StaleNode]) -> Vec<GateEntry<'a>> {
    let completed = completed_ids(campaign);
    let decided = |id: &str| {
        stale.iter().any(|entry| {
            entry.node_id == id
                && (entry.reasons.contains(&StaleReason::WaitSatisfied)
                    || entry.reasons.contains(&StaleReason::WaitRejected))
        })
    };
    let gate = |node: &'a Node| {
        let input = &node.input;
        let awaiting_human = campaign.status == CampaignStatus::Active
            && input.status == NodeStatus::Blocked
            && (input.wait.as_ref())
                .is_some_and(|wait| matches!(wait.kind, WaitKind::Human | WaitKind::Decision))
            && !decided(&input.id);
        let inputs = input.dependencies.iter().map(String::as_str);
        (awaiting_human || !input.dependencies.is_empty()).then(|| GateEntry {
            node_id: &input.id,
            required_inputs: &input.dependencies,
            satisfied_inputs: inputs.filter(|id| completed.contains(id)).collect(),
            awaiting_human,
        })
    };
    campaign.nodes.iter().filter_map(gate).collect()
}

pub fn project<'a>(
    campaign: &'a Campaign,
    stale: &'a [StaleNode],
) -> (Vec<LaunchEntry<'a>>, Vec<StallEntry<'a>>) {
    if campaign.status != CampaignStatus::Active {
        return (Vec::new(), Vec::new());
    }
    let completed = completed_ids(campaign);
    let by_id: HashMap<_, _> = campaign
        .nodes
        .iter()
        .map(|node| (node.input.id.as_str(), node))
        .collect();
    let readiness = dag::ready(
        campaign
            .nodes
            .iter()
            .filter(|node| node.input.status == NodeStatus::Pending && !held(node))
            .map(|node| (node.input.id.as_str(), node.input.dependencies.as_slice())),
        |id| completed.contains(id),
        |_| false,
    );
    let waiting_on = readiness.sole_blockers();
    let rank = |node: &Node| Rank {
        priority: node.input.priority.value(),
        roi: node.input.roi.value(),
        newly_unblocked: waiting_on.get(node.input.id.as_str()).copied().unwrap_or(0),
    };
    let mut launches: Vec<_> = (readiness.ready.iter())
        .map(|id| LaunchEntry {
            node_id: id,
            rank: rank(by_id[id]),
        })
        .collect();
    launches.sort_unstable_by_key(|item| item.rank.order(item.node_id));
    let mut stalls: Vec<_> = stale
        .iter()
        .filter_map(|entry| {
            let rank = rank(by_id.get(entry.node_id.as_str())?);
            rank.priority.map(|_| StallEntry { stale: entry, rank })
        })
        .collect();
    stalls.sort_unstable_by(|left, right| {
        left.rank
            .order(&left.stale.node_id)
            .cmp(&right.rank.order(&right.stale.node_id))
    });
    (launches, stalls)
}
