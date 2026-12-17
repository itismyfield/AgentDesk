use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use super::issue_sync::DriftEntry;
use super::priority::{LaunchEntry, StallEntry};
use super::stale::{OpenIssueWithoutNode, StaleNode};
use super::{Campaign, NodeLiveStatus};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct CampaignListResponse {
    pub campaigns: Vec<Campaign>,
    pub live: HashMap<String, HashMap<String, NodeLiveStatus>>,
    pub issue_drift: HashMap<String, Vec<DriftEntry>>,
    pub stale: CampaignStaleResponse,
    pub limit: i64,
    pub offset: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct CampaignDigestListResponse {
    pub campaigns: Vec<Value>,
    pub limit: i64,
    pub offset: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct CampaignStaleResponse {
    pub nodes: HashMap<String, Vec<StaleNode>>,
    pub open_issues_without_node: Vec<OpenIssueWithoutNode>,
    pub open_issues_refreshed_at: BTreeMap<String, DateTime<Utc>>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct CampaignDetailResponse<'a> {
    pub campaign: &'a Campaign,
    pub live: HashMap<String, NodeLiveStatus>,
    pub issue_drift: Vec<DriftEntry>,
    pub stale: &'a [StaleNode],
    pub launch_order: Vec<LaunchEntry<'a>>,
    pub priority_stall: Vec<StallEntry<'a>>,
}
