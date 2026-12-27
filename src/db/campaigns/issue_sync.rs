use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgPool, types::Json};

use super::{
    AutoClosedFrom, Campaign, CampaignError, CampaignStatus, DriftReason, EvidenceRecord,
    IssueDrift, Node, NodeLiveStatus, NodePhase, NodeStatus, issue_identity, load_locked,
    priority::{self, GateEntry, LaunchEntry, StallEntry},
    stale::{OpenIssueWithoutNode, StaleNode, judged_waits, open_issues_without_node, stale_nodes},
    store_revision,
};
use crate::utils::github_links::normalize_github_issue_url;

pub const AUTO_COMPLETED_STAGE: &str = "완료: 이슈 닫힘 자동 반영";
pub const AUTO_SKIPPED_STAGE: &str = "건너뜀: 이슈 닫힘 자동 반영";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Closer {
    PullRequest {
        number: i64,
        url: String,
        merged: bool,
    },
    Commit {
        oid: String,
        url: String,
    },
    Nobody {
        actor: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClosingEvent {
    pub at: DateTime<Utc>,
    pub closer: Closer,
}

#[derive(Clone, Debug)]
pub struct IssueFact {
    pub open: bool,
    pub state_reason: Option<String>,
    pub closed_at: Option<DateTime<Utc>>,
    pub closing: Option<ClosingEvent>,
    pub fetched_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct IssueSyncReport {
    pub changed_nodes: usize,
    pub deferred_nodes: usize,
    pub errors: usize,
    pub fetch_errors: usize,
}

impl IssueSyncReport {
    pub fn failed(&self) -> bool {
        self.errors > 0 || self.fetch_errors > 0
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct DriftEntry {
    pub node_id: String,
    pub issue_url: String,
    pub node_status: NodeStatus,
    pub reason: DriftReason,
    pub observed_at: DateTime<Utc>,
}

pub fn drift_entries(campaign: &Campaign) -> Vec<DriftEntry> {
    campaign
        .nodes
        .iter()
        .filter(|node| is_finished(node.input.status))
        .filter_map(|node| {
            let drift = node.issue_drift.as_ref()?;
            Some(DriftEntry {
                node_id: node.input.id.clone(),
                issue_url: drift.issue_url.clone(),
                node_status: node.input.status,
                reason: drift.reason,
                observed_at: drift.observed_at,
            })
        })
        .collect()
}

#[derive(Serialize)]
#[serde(untagged)]
enum CampaignDocuments {
    Full(Vec<Campaign>),
    Summary(Vec<Box<serde_json::value::RawValue>>),
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[cfg_attr(feature = "dashboard-ts", ts(concrete(T = Vec<Campaign>)))]
#[derive(Serialize)]
pub struct CampaignListResponse<T = Vec<Campaign>> {
    campaigns: T,
    live: BTreeMap<String, BTreeMap<String, NodeLiveStatus>>,
    issue_drift: BTreeMap<String, Vec<DriftEntry>>,
    stale: CampaignStaleResponse,
    limit: i64,
    offset: i64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
struct CampaignStaleResponse {
    nodes: BTreeMap<String, Vec<StaleNode>>,
    open_issues_without_node: Vec<OpenIssueWithoutNode>,
    open_issues_refreshed_at: BTreeMap<String, DateTime<Utc>>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Serialize)]
pub struct CampaignDetailResponse<'a> {
    campaign: &'a Campaign,
    live: &'a BTreeMap<String, NodeLiveStatus>,
    issue_drift: &'a [DriftEntry],
    stale: &'a [StaleNode],
    launch_order: Vec<LaunchEntry<'a>>,
    priority_stall: Vec<StallEntry<'a>>,
    gates: Vec<GateEntry<'a>>,
}

struct CampaignDetail {
    campaign: Campaign,
    live: BTreeMap<String, NodeLiveStatus>,
    issue_drift: Vec<DriftEntry>,
    stale: Vec<StaleNode>,
}

impl Serialize for CampaignDetail {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (launch_order, priority_stall) = priority::project(&self.campaign, &self.stale);
        let gates = priority::gates(&self.campaign, &self.stale);
        CampaignDetailResponse {
            campaign: &self.campaign,
            live: &self.live,
            issue_drift: &self.issue_drift,
            stale: &self.stale,
            launch_order,
            priority_stall,
            gates,
        }
        .serialize(serializer)
    }
}

const SUMMARY_SQL: &str = concat!(
    "WITH page AS MATERIALIZED (",
    campaign_page_sql!("id, updated_at, document"),
    r#")
        SELECT ((document - 'node_limit_warned_at') || jsonb_build_object(
            'nodes', COALESCE((
                SELECT jsonb_agg(node - $3::TEXT[] ORDER BY ordinal)
                FROM jsonb_array_elements(document->'nodes') WITH ORDINALITY AS nodes(node, ordinal)
            ), '[]'::jsonb),
            'nodes_partial', true
        ))::TEXT
        FROM page "#,
    campaign_page_sql!(@order),
);

async fn list_summary(
    pool: &PgPool,
    limit: i64,
    offset: i64,
    omitted_node_fields: &[&str],
) -> Result<Vec<(Campaign, Box<serde_json::value::RawValue>)>, CampaignError> {
    let rows: Vec<String> = sqlx::query_scalar(SUMMARY_SQL)
        .bind(limit)
        .bind(offset)
        .bind(omitted_node_fields)
        .fetch_all(pool)
        .await?;
    rows.into_iter()
        .map(|document| -> Result<_, serde_json::Error> {
            let campaign: Campaign = serde_json::from_str(&document)?;
            Ok((
                campaign,
                serde_json::value::RawValue::from_string(document)?,
            ))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| CampaignError::Database(sqlx::Error::Decode(Box::new(error))))
}

pub async fn list_view(
    pool: &PgPool,
    owner: Option<u64>,
    limit: i64,
    offset: i64,
    summary: bool,
    omitted_node_fields: &[&str],
) -> Result<impl Serialize, CampaignError> {
    let (campaigns, documents) = if summary {
        let (campaigns, documents) = list_summary(pool, limit, offset, omitted_node_fields)
            .await?
            .into_iter()
            .unzip();
        (campaigns, Some(documents))
    } else {
        (super::list(pool, limit, offset).await?, None)
    };
    let live = super::live_status(pool, &campaigns).await?;
    let issue_drift = campaigns
        .iter()
        .filter_map(|campaign| {
            let entries = drift_entries(campaign);
            (!entries.is_empty()).then(|| (campaign.id.clone(), entries))
        })
        .collect();
    let now = Utc::now();
    let judged = judged_waits(pool, &campaigns, owner).await?;
    let (without_node, refreshed_at) = open_issues_without_node(pool).await?;
    let nodes = campaigns
        .iter()
        .filter_map(|campaign| {
            let entries = stale_nodes(campaign, now, &judged);
            (!entries.is_empty()).then(|| (campaign.id.clone(), entries))
        })
        .collect();
    let stale = CampaignStaleResponse {
        nodes,
        open_issues_without_node: without_node,
        open_issues_refreshed_at: refreshed_at,
    };
    let documents = match documents {
        Some(documents) => CampaignDocuments::Summary(documents),
        None => CampaignDocuments::Full(campaigns),
    };
    Ok(CampaignListResponse {
        campaigns: documents,
        live,
        issue_drift,
        stale,
        limit,
        offset,
    })
}

pub async fn detail_view(
    pool: &PgPool,
    id: &str,
    owner: Option<u64>,
) -> Result<impl Serialize, CampaignError> {
    let campaign = super::get(pool, id).await?;
    let mut live = super::live_status(pool, std::slice::from_ref(&campaign)).await?;
    let live = live.remove(&campaign.id).unwrap_or_default();
    let issue_drift = drift_entries(&campaign);
    let judged = judged_waits(pool, std::slice::from_ref(&campaign), owner).await?;
    let stale = stale_nodes(&campaign, Utc::now(), &judged);
    Ok(CampaignDetail {
        campaign,
        live,
        issue_drift,
        stale,
    })
}

pub async fn active_campaigns(pool: &PgPool) -> Result<Vec<Campaign>, CampaignError> {
    let rows: Vec<Json<Campaign>> = sqlx::query_scalar(
        "SELECT document FROM campaigns WHERE document->>'status' = 'active' ORDER BY id",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|v| v.0).collect())
}

fn is_finished(status: NodeStatus) -> bool {
    matches!(status, NodeStatus::Completed | NodeStatus::Skipped)
}

fn can_auto_close(node: &Node, fact: &IssueFact) -> bool {
    !is_finished(node.input.status)
        && node.input.post_merge_hold.is_none()
        && node.input.phase != Some(NodePhase::DeployCheck)
        && !node
            .deploy_verification
            .as_ref()
            .is_some_and(super::deploy_checks::Verification::outstanding)
        && node
            .auto_closed_from
            .as_ref()
            .is_none_or(|auto| auto.issue_closed_at != fact.closed_at)
}

fn linked_number(node: &Node, repo: &str) -> Option<i64> {
    let (node_repo, number) = issue_identity(node.input.issue_url.as_deref())?;
    (node_repo == repo.to_lowercase()).then_some(number)
}

pub fn linked_numbers(campaigns: &[Campaign], repo: &str) -> HashSet<i64> {
    campaigns
        .iter()
        .flat_map(|campaign| &campaign.nodes)
        .filter_map(|node| linked_number(node, repo))
        .collect()
}

pub fn fetch_targets(
    campaigns: &[Campaign],
    repo: &str,
    listed: &HashMap<i64, IssueFact>,
) -> Vec<i64> {
    let mut targets: Vec<i64> = campaigns
        .iter()
        .flat_map(|campaign| &campaign.nodes)
        .filter_map(|node| {
            let number = linked_number(node, repo)?;
            let Some(fact) = listed.get(&number) else {
                return Some(number);
            };
            let may_change = if fact.open {
                node.auto_closed_from.is_some()
            } else {
                node.issue_drift.is_some() || can_auto_close(node, fact)
            };
            may_change.then_some(number)
        })
        .collect();
    targets.sort_unstable();
    targets.dedup();
    targets
}

pub async fn apply_issue_facts(
    pool: &PgPool,
    repo: &str,
    facts: &HashMap<i64, IssueFact>,
    campaign_ids: &[String],
) -> IssueSyncReport {
    let mut report = IssueSyncReport::default();
    for id in campaign_ids {
        match apply_to_campaign(pool, id, repo, facts).await {
            Ok(outcome) => {
                report.changed_nodes += outcome.changed;
                report.deferred_nodes += outcome.deferred;
            }
            Err(error) => {
                report.errors += 1;
                tracing::warn!(campaign = %id, %error, "[github-sync] campaign node sync failed");
            }
        }
    }
    report
}

#[derive(Debug, Default)]
struct PlanOutcome {
    changed: usize,
    deferred: usize,
}

async fn apply_to_campaign(
    pool: &PgPool,
    id: &str,
    repo: &str,
    facts: &HashMap<i64, IssueFact>,
) -> Result<PlanOutcome, CampaignError> {
    let mut tx = pool.begin().await?;
    let mut stored = match load_locked(&mut tx, id).await {
        Ok(stored) => stored,
        Err(CampaignError::NotFound) => return Ok(PlanOutcome::default()),
        Err(error) => return Err(error),
    };
    let campaign = &mut stored.campaign;
    if campaign.status != CampaignStatus::Active {
        return Ok(PlanOutcome::default());
    }
    let locked_revision = campaign.revision;
    let now = Utc::now();
    let outcome = plan(campaign, repo, facts, now);
    if outcome.changed == 0 {
        return Ok(outcome);
    }
    campaign.revision = locked_revision
        .checked_add(1)
        .ok_or(CampaignError::Conflict)?;
    campaign.updated_at = now;
    store_revision(&mut tx, locked_revision, &stored).await?;
    tx.commit().await?;
    Ok(outcome)
}

fn plan(
    campaign: &mut Campaign,
    repo: &str,
    facts: &HashMap<i64, IssueFact>,
    now: DateTime<Utc>,
) -> PlanOutcome {
    let mut outcome = PlanOutcome::default();
    for node in &mut campaign.nodes {
        let Some(number) = linked_number(node, repo) else {
            continue;
        };
        let Some(fact) = facts.get(&number) else {
            continue;
        };
        let raw_url = node.input.issue_url.clone().unwrap_or_default();
        let issue_url = normalize_github_issue_url(&raw_url).unwrap_or(raw_url);
        let fresh = fact.fetched_at.is_some_and(|at| node.updated_at < at);
        let decision = if fact.open {
            on_open(node, &issue_url, number, fresh, now)
        } else {
            on_closed(node, &issue_url, number, fact, fresh, now)
        };
        match decision {
            Decision::Unchanged => {}
            Decision::Changed => outcome.changed += 1,
            Decision::Deferred => outcome.deferred += 1,
        }
        if decision == Decision::Changed {
            tracing::info!(
                campaign = %campaign.id,
                node = %node.input.id,
                status = ?node.input.status,
                "[github-sync] {repo}#{number}: campaign node follows its issue"
            );
        }
    }
    outcome
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Unchanged,
    Changed,
    Deferred,
}

fn on_closed(
    node: &mut Node,
    issue_url: &str,
    number: i64,
    fact: &IssueFact,
    fresh: bool,
    now: DateTime<Utc>,
) -> Decision {
    let cleared = node
        .issue_drift
        .take_if(|drift| fact.fetched_at.is_some_and(|at| at > drift.observed_at))
        .is_some();
    if !can_auto_close(node, fact) {
        return if cleared {
            Decision::Changed
        } else {
            Decision::Unchanged
        };
    }
    let (true, Some(closing)) = (fresh, fact.closing.as_ref()) else {
        return Decision::Deferred;
    };
    let reason = fact.state_reason.as_deref().unwrap_or("COMPLETED");
    let (to_status, to_stage) = if reason == "COMPLETED" {
        (NodeStatus::Completed, AUTO_COMPLETED_STAGE)
    } else {
        (NodeStatus::Skipped, AUTO_SKIPPED_STAGE)
    };
    node.auto_closed_from = Some(AutoClosedFrom {
        status: node.input.status,
        stage: node.input.stage.clone(),
        updated_at: node.updated_at,
        to_status,
        to_stage: to_stage.to_owned(),
        issue_url: issue_url.to_owned(),
        issue_closed_at: fact.closed_at,
        synced_at: now,
        manually_changed: false,
        wait: node.input.wait.take(),
        due_at: node.input.due_at,
    });
    node.input.status = to_status;
    node.input.stage = to_stage.to_owned();
    node.input.evidence_records.push(closing_record(
        number, issue_url, reason, closing, to_status,
    ));
    node.updated_at = now;
    Decision::Changed
}

fn on_open(
    node: &mut Node,
    issue_url: &str,
    number: i64,
    fresh: bool,
    now: DateTime<Utc>,
) -> Decision {
    if !fresh && node.auto_closed_from.is_some() {
        return Decision::Deferred;
    }
    if let Some(auto) = node.auto_closed_from.take() {
        node.updated_at = now;
        if auto.can_restore(&node.input) {
            node.input.status = auto.status;
            node.input.stage = auto.stage;
            if auto.status == NodeStatus::Blocked {
                node.input.wait = auto.wait;
                node.input.due_at = auto.due_at.or(node.input.due_at);
            }
            node.issue_drift = None;
            node.input.evidence_records.push(EvidenceRecord {
                summary: format!(
                    "GitHub issue #{number} reopened; node restored to {}/{} by github-sync",
                    status_label(auto.status),
                    node.input.stage
                ),
                command: None,
                result: Some("restored".into()),
                head_sha: None,
                recorded_at: Some(now),
                references: vec![issue_url.to_owned()],
            });
        } else if is_finished(node.input.status) {
            node.issue_drift = Some(IssueDrift {
                issue_url: issue_url.to_owned(),
                reason: DriftReason::ChangedAfterAutoClose,
                observed_at: now,
            });
        }
        return Decision::Changed;
    }
    if node.input.status == NodeStatus::Completed && node.issue_drift.is_none() {
        node.issue_drift = Some(IssueDrift {
            issue_url: issue_url.to_owned(),
            reason: DriftReason::OpenIssue,
            observed_at: now,
        });
        return Decision::Changed;
    }
    Decision::Unchanged
}

fn status_label(status: NodeStatus) -> &'static str {
    match status {
        NodeStatus::Pending => "pending",
        NodeStatus::Running => "running",
        NodeStatus::Blocked => "blocked",
        NodeStatus::Completed => "completed",
        NodeStatus::Failed => "failed",
        NodeStatus::Skipped => "skipped",
    }
}

fn closing_record(
    number: i64,
    issue_url: &str,
    reason: &str,
    closing: &ClosingEvent,
    to_status: NodeStatus,
) -> EvidenceRecord {
    let mut references = vec![issue_url.to_owned()];
    let mut head_sha = None;
    let by = match &closing.closer {
        Closer::PullRequest {
            number: pr,
            url,
            merged,
        } => {
            references.push(url.clone());
            let merged = if *merged { "merged" } else { "not merged" };
            format!("by PR #{pr} ({merged})")
        }
        Closer::Commit { oid, url } => {
            references.push(url.clone());
            head_sha = Some(oid.clone());
            format!("by commit {}", &oid[..oid.len().min(12)])
        }
        Closer::Nobody { actor: Some(actor) } => {
            format!("without a closing PR or commit by @{actor}")
        }
        Closer::Nobody { actor: None } => "without a closing PR or commit".to_owned(),
    };
    let status = status_label(to_status);
    EvidenceRecord {
        summary: format!(
            "GitHub issue #{number} closed ({reason}) {by}; node {status} by github-sync"
        ),
        command: None,
        result: Some(status.to_owned()),
        head_sha,
        recorded_at: Some(closing.at),
        references,
    }
}
