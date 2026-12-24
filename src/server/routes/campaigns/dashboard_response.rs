use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::db::campaigns::issue_sync::DriftEntry;
use crate::db::campaigns::priority::{GateEntry, LaunchEntry, StallEntry};
use crate::db::campaigns::stale::{OpenIssueWithoutNode, StaleNode};
use crate::db::campaigns::{Campaign, NodeLiveStatus};

pub(super) type CampaignLive = BTreeMap<String, BTreeMap<String, NodeLiveStatus>>;

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(concrete(T = Vec<Campaign>)))]
#[derive(Serialize)]
pub(crate) struct CampaignListResponse<T = Vec<Campaign>> {
    pub(super) campaigns: T,
    pub(super) live: BTreeMap<String, BTreeMap<String, NodeLiveStatus>>,
    pub(super) issue_drift: BTreeMap<String, Vec<DriftEntry>>,
    pub(super) stale: CampaignStaleResponse,
    pub(super) limit: i64,
    pub(super) offset: i64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(super) struct CampaignStaleResponse {
    pub(super) nodes: BTreeMap<String, Vec<StaleNode>>,
    pub(super) open_issues_without_node: Vec<OpenIssueWithoutNode>,
    pub(super) open_issues_refreshed_at: BTreeMap<String, DateTime<Utc>>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct CampaignWriteResponse {
    pub(super) campaign: Campaign,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct CampaignDeleteResponse {
    pub(super) deleted: String,
    pub(super) deleted_revisions: u64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Serialize)]
pub(crate) struct CampaignDetailResponse<'a> {
    pub(super) campaign: &'a Campaign,
    pub(super) live: BTreeMap<String, NodeLiveStatus>,
    pub(super) issue_drift: Vec<DriftEntry>,
    pub(super) stale: &'a [StaleNode],
    pub(super) launch_order: Vec<LaunchEntry<'a>>,
    pub(super) priority_stall: Vec<StallEntry<'a>>,
    pub(super) gates: Vec<GateEntry<'a>>,
}
