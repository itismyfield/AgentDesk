use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::db::campaigns::issue_sync::DriftEntry;
use crate::db::campaigns::priority::{LaunchEntry, StallEntry};
use crate::db::campaigns::stale::{OpenIssueWithoutNode, StaleNode};
use crate::db::campaigns::{Campaign, NodeLiveStatus};

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct CampaignListResponse {
    pub(super) campaigns: Vec<Campaign>,
    pub(super) live: HashMap<String, HashMap<String, NodeLiveStatus>>,
    pub(super) issue_drift: HashMap<String, Vec<DriftEntry>>,
    pub(super) stale: CampaignStaleResponse,
    pub(super) limit: i64,
    pub(super) offset: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct CampaignDigestListResponse {
    pub(super) campaigns: Vec<Value>,
    pub(super) limit: i64,
    pub(super) offset: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(super) struct CampaignStaleResponse {
    pub(super) nodes: HashMap<String, Vec<StaleNode>>,
    pub(super) open_issues_without_node: Vec<OpenIssueWithoutNode>,
    pub(super) open_issues_refreshed_at: BTreeMap<String, DateTime<Utc>>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct CampaignDetailResponse<'a> {
    pub(super) campaign: &'a Campaign,
    pub(super) live: HashMap<String, NodeLiveStatus>,
    pub(super) issue_drift: Vec<DriftEntry>,
    pub(super) stale: &'a [StaleNode],
    pub(super) launch_order: Vec<LaunchEntry<'a>>,
    pub(super) priority_stall: Vec<StallEntry<'a>>,
}
