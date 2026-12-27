use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{PgPool, Postgres, Transaction, types::Json};
use uuid::Uuid;

use super::{
    Campaign, CampaignError, CampaignStatus, NodeLiveStatus, NodePhase, NodeStatus, NodeWait,
    WaitKind, issue_identity,
    issue_sync::{DriftEntry, drift_entries},
    priority::{self, GateEntry, LaunchEntry, StallEntry},
};

pub const OPEN_ISSUES_REFRESHED_AT_KEY: &str = "github_sync.open_issues_refreshed_at:";

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StaleReason {
    WaitSatisfied,
    WaitRejected,
    Overdue,
    BlockedWithoutWait,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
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

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct OpenIssueWithoutNode {
    pub repo: String,
    pub number: i64,
    pub url: String,
    pub title: String,
    pub observed_at: DateTime<Utc>,
    pub finished_nodes: Vec<String>,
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
    let stale = stale_nodes(&campaign, chrono::Utc::now(), &judged);
    Ok(CampaignDetail {
        campaign,
        live,
        issue_drift,
        stale,
    })
}

pub type JudgedWaits = HashMap<String, HashMap<String, StaleReason>>;

#[derive(sqlx::FromRow)]
struct SnapshotRow {
    repo_id: String,
    refreshed_at: Option<DateTime<Utc>>,
    issue_number: Option<i64>,
    title: Option<String>,
    url: Option<String>,
    observed_at: Option<DateTime<Utc>>,
}

pub fn stale_nodes(
    campaign: &Campaign,
    now: DateTime<Utc>,
    judged_waits: &JudgedWaits,
) -> Vec<StaleNode> {
    if campaign.status != CampaignStatus::Active {
        return Vec::new();
    }
    let judged = judged_waits.get(&campaign.id);
    let statuses: HashMap<&str, NodeStatus> = campaign
        .nodes
        .iter()
        .map(|node| (node.input.id.as_str(), node.input.status))
        .collect();
    campaign
        .nodes
        .iter()
        .filter(|node| {
            !matches!(
                node.input.status,
                NodeStatus::Completed | NodeStatus::Skipped
            )
        })
        .filter_map(|stored| {
            let node = &stored.input;
            let deploy_wait = |wait: &NodeWait| {
                stored.deploy_verification.as_ref().is_some_and(|planned| {
                    wait.kind == WaitKind::Deploy
                        && wait.reference == planned.merge_sha
                        && campaign
                            .nodes
                            .iter()
                            .filter_map(|peer| peer.deploy_verification.as_ref())
                            .any(|peer| {
                                peer.merge_sha == planned.merge_sha
                                    && peer.deploy_target == planned.deploy_target
                                    && peer.targets == planned.targets
                                    && peer.observation.as_ref().is_some_and(|witness| {
                                        witness.rollout.started_at >= planned.armed_at
                                            && witness.verified_at < planned.deployment_deadline
                                    })
                            })
                })
            };
            let blocked = node.status == NodeStatus::Blocked;
            let judged = judged.and_then(|nodes| nodes.get(&node.id));
            let reasons: Vec<StaleReason> = [
                (
                    blocked
                        && (node.wait.as_ref().is_some_and(|wait| {
                            wait_satisfied(wait, &statuses, now) || deploy_wait(wait)
                        }) || judged == Some(&StaleReason::WaitSatisfied)),
                    StaleReason::WaitSatisfied,
                ),
                (
                    blocked && judged == Some(&StaleReason::WaitRejected),
                    StaleReason::WaitRejected,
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

pub async fn judged_waits(
    pool: &PgPool,
    campaigns: &[Campaign],
    owner: Option<u64>,
) -> Result<JudgedWaits, CampaignError> {
    let mut judged = closed_issue_waits(pool, campaigns).await?;
    for (campaign_id, node_id, approved) in decided_decision_waits(pool, campaigns, owner).await? {
        let reason = match approved {
            true => StaleReason::WaitSatisfied,
            false => StaleReason::WaitRejected,
        };
        judged
            .entry(campaign_id)
            .or_default()
            .insert(node_id, reason);
    }
    Ok(judged)
}

struct DecisionHold {
    request: Uuid,
    binding: Json<serde_json::Value>,
    due_at: Option<DateTime<Utc>>,
}

fn decision_holds(campaign: &Campaign) -> Vec<DecisionHold> {
    if campaign.status != CampaignStatus::Active {
        return Vec::new();
    }
    let blocked = campaign
        .nodes
        .iter()
        .filter(|node| node.input.status == NodeStatus::Blocked);
    blocked
        .filter_map(|node| {
            let wait = node.input.wait.as_ref()?;
            let request = (wait.kind == WaitKind::Decision)
                .then(|| Uuid::parse_str(&wait.reference).ok())??;
            Some(DecisionHold {
                request,
                binding: Json(serde_json::json!({
                    "campaign_id": campaign.id,
                    "node_id": node.input.id,
                    "phase": node.input.phase,
                    "head_sha": node.input.head_sha.as_deref().map(str::to_ascii_lowercase),
                    "attempt": node.attempts.unwrap_or(0),
                })),
                due_at: node.input.due_at,
            })
        })
        .collect()
}

impl Campaign {
    pub(super) async fn store_decision_deadlines(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<(), sqlx::Error> {
        let holds = decision_holds(self);
        if holds.is_empty() {
            return Ok(());
        }
        let requests: Vec<_> = holds.iter().map(|hold| hold.request).collect();
        let bindings: Vec<_> = holds.iter().map(|hold| &hold.binding).collect();
        let deadlines: Vec<_> = holds.iter().map(|hold| hold.due_at).collect();
        sqlx::query(
            "WITH dated AS (
             UPDATE decision_requests r SET expires_at = k.due_at
             FROM UNNEST($1::UUID[], $2::JSONB[], $3::TIMESTAMPTZ[])
                  AS k(request_id, binding, due_at)
             WHERE r.request_id = k.request_id AND r.campaign_wait - 'approve' = k.binding
               AND r.closed_at IS NULL AND r.expires_at IS DISTINCT FROM k.due_at
             RETURNING r.request_id)
         UPDATE decision_publications SET moderated_at = NULL
         WHERE request_id IN (SELECT request_id FROM dated)",
        )
        .bind(&requests)
        .bind(&bindings)
        .bind(&deadlines)
        .execute(&mut **tx)
        .await
        .map(drop)
    }
}

pub async fn blocked_until(
    conn: &mut sqlx::PgConnection,
    wait: &serde_json::Value,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT (node->>'due_at')::TIMESTAMPTZ
         FROM campaigns c CROSS JOIN LATERAL jsonb_array_elements(c.document->'nodes') AS node
         WHERE c.id = $1::JSONB->>'campaign_id' AND c.document->>'status' = 'active'
           AND node->>'status' = 'blocked' AND $1 - 'approve' = JSONB_BUILD_OBJECT(
               'campaign_id', c.id, 'node_id', node->'id', 'phase', node->'phase',
               'head_sha', LOWER(node->>'head_sha'), 'attempt', COALESCE((node->>'attempts')::BIGINT, 0))
           AND (node->>'due_at')::TIMESTAMPTZ > NOW()",
    )
    .bind(wait)
    .fetch_optional(conn)
    .await
}

async fn decided_decision_waits(
    pool: &PgPool,
    campaigns: &[Campaign],
    owner: Option<u64>,
) -> Result<Vec<(String, String, bool)>, CampaignError> {
    let Some(owner) = owner.filter(|id| *id != 0) else {
        return Ok(Vec::new());
    };
    let (requests, bindings): (Vec<_>, Vec<_>) = campaigns
        .iter()
        .flat_map(decision_holds)
        .map(|hold| (hold.request, hold.binding))
        .unzip();
    if requests.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(
        "SELECT k.binding->>'campaign_id', k.binding->>'node_id',
                COALESCE(r.campaign_wait->>'approve' = o.option_key, FALSE)
         FROM UNNEST($1::UUID[], $2::JSONB[]) AS k(request_id, binding)
         JOIN decision_requests r
           ON r.request_id = k.request_id AND r.campaign_wait - 'approve' = k.binding
         LEFT JOIN decision_input_events s
           ON s.request_id = r.request_id AND s.kind = 'selection'
         LEFT JOIN decision_options o
           ON o.request_id = r.request_id AND o.ordinal = ANY(s.option_ordinals)
         WHERE s.actor_user_id = $3 OR (s.event_id IS NULL AND r.closed_at IS NOT NULL)",
    )
    .bind(&requests)
    .bind(&bindings)
    .bind(owner.to_string())
    .fetch_all(pool)
    .await?)
}

async fn closed_issue_waits(
    pool: &PgPool,
    campaigns: &[Campaign],
) -> Result<JudgedWaits, CampaignError> {
    let mut waiting = Vec::new();
    for campaign in campaigns
        .iter()
        .filter(|c| c.status == CampaignStatus::Active)
    {
        for node in &campaign.nodes {
            let issue = node
                .input
                .wait
                .as_ref()
                .filter(|wait| {
                    node.input.status == NodeStatus::Blocked && wait.kind == WaitKind::Issue
                })
                .and_then(|wait| issue_identity(Some(&wait.reference)));
            if let Some(issue) = issue {
                waiting.push((
                    (campaign.id.clone(), node.input.id.clone()),
                    issue,
                    node.updated_at,
                ));
            }
        }
    }
    if waiting.is_empty() {
        return Ok(HashMap::new());
    }
    let repos: Vec<&str> = waiting
        .iter()
        .map(|(_, (repo, _), _)| repo.as_str())
        .collect();
    let numbers: Vec<i64> = waiting.iter().map(|(_, (_, number), _)| *number).collect();
    let waited_at: Vec<DateTime<Utc>> = waiting.iter().map(|(_, _, at)| *at).collect();
    let closed: Vec<i64> = sqlx::query_scalar(
        "SELECT k.idx FROM UNNEST($1::TEXT[], $2::BIGINT[], $3::TIMESTAMPTZ[])
             WITH ORDINALITY AS k(repo_id, issue_number, waited_at, idx)
         JOIN kv_meta m ON m.key = $4 || k.repo_id
         WHERE m.value::TIMESTAMPTZ > k.waited_at
           AND NOT EXISTS (SELECT 1 FROM github_open_issues o
                           WHERE o.repo_id = k.repo_id AND o.issue_number = k.issue_number)",
    )
    .bind(&repos)
    .bind(&numbers)
    .bind(&waited_at)
    .bind(OPEN_ISSUES_REFRESHED_AT_KEY)
    .fetch_all(pool)
    .await?;
    let mut satisfied = JudgedWaits::new();
    for ((campaign_id, node_id), _, _) in closed
        .into_iter()
        .filter_map(|idx| waiting.get(usize::try_from(idx - 1).ok()?))
    {
        satisfied
            .entry(campaign_id.clone())
            .or_default()
            .insert(node_id.clone(), StaleReason::WaitSatisfied);
    }
    Ok(satisfied)
}

pub async fn open_issues_without_node(
    pool: &PgPool,
) -> Result<(Vec<OpenIssueWithoutNode>, BTreeMap<String, DateTime<Utc>>), CampaignError> {
    let linked_nodes: Vec<(String, String, Json<NodeStatus>)> = sqlx::query_as(
        "SELECT n->>'id', n->>'issue_url', n->'status'
         FROM campaigns c CROSS JOIN LATERAL jsonb_array_elements(c.document->'nodes') n
         WHERE c.document->>'status' = 'active' AND n->>'issue_url' IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    let mut repos = BTreeSet::new();
    let mut linked: HashMap<(String, i64), (bool, Vec<String>)> = HashMap::new();
    for (node_id, url, Json(status)) in linked_nodes {
        let Some(issue) = issue_identity(Some(&url)) else {
            continue;
        };
        repos.insert(issue.0.clone());
        let entry = linked.entry(issue).or_default();
        if matches!(status, NodeStatus::Completed | NodeStatus::Skipped) {
            entry.1.push(node_id);
        } else {
            entry.0 = true;
        }
    }
    let repos: Vec<String> = repos.into_iter().collect();
    let rows: Vec<SnapshotRow> = sqlx::query_as(
        "SELECT r.repo_id, m.value::TIMESTAMPTZ AS refreshed_at,
                o.issue_number, o.title, o.url, o.observed_at
         FROM UNNEST($1::TEXT[]) AS r(repo_id)
         LEFT JOIN kv_meta m ON m.key = $2 || r.repo_id
         LEFT JOIN github_open_issues o ON o.repo_id = r.repo_id
         ORDER BY r.repo_id, o.issue_number",
    )
    .bind(&repos)
    .bind(OPEN_ISSUES_REFRESHED_AT_KEY)
    .fetch_all(pool)
    .await?;
    let mut refreshed_at = BTreeMap::new();
    let mut without_node = Vec::new();
    for row in rows {
        let repo = row.repo_id;
        if let Some(at) = row.refreshed_at {
            refreshed_at.insert(repo.clone(), at);
        }
        let (Some(number), Some(title), Some(url), Some(observed_at)) =
            (row.issue_number, row.title, row.url, row.observed_at)
        else {
            continue;
        };
        let (open_node, finished_nodes) =
            linked.remove(&(repo.clone(), number)).unwrap_or_default();
        if !open_node {
            without_node.push(OpenIssueWithoutNode {
                repo,
                number,
                url,
                title,
                observed_at,
                finished_nodes,
            });
        }
    }
    Ok((without_node, refreshed_at))
}
