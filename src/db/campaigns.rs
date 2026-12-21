//! Durable, revision-fenced campaign DAGs on the canonical PostgreSQL pool.
//! Callers write node state; github-sync also makes linked nodes follow their issue (`issue_sync`).
use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, types::Json};

use super::search::{SearchRow, search_rows};
use crate::domain::lifecycle::STALE_TURN_GRACE;
use crate::utils::github_links::{normalize_github_issue_url, normalize_github_repo_id};

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CampaignStatus {
    Planned,
    Active,
    Paused,
    Completed,
    Cancelled,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Pending,
    Running,
    Blocked,
    Completed,
    Failed,
    Skipped,
}

/// Structured workflow step, separate from the free-text `stage` note.
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodePhase {
    Design,
    Implement,
    Review,
    Repair,
    LandingPrep,
    Ci,
    DeployCheck,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WaitKind {
    Node,
    Issue,
    Deploy,
    Decision,
    Time,
    Human,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct NodeWait {
    pub kind: WaitKind,
    #[serde(rename = "ref")]
    pub reference: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CheckKind {
    Ci,
    Log,
    Api,
    E2e,
    Human,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct DeployCheck {
    pub kind: CheckKind,
    pub cmd: String,
    pub due_h: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct EvidenceRecord {
    pub summary: String,
    pub command: Option<String>,
    pub result: Option<String>,
    pub head_sha: Option<String>,
    pub recorded_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub references: Vec<String>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct NodeInput {
    pub id: String,
    pub title: String,
    pub status: NodeStatus,
    pub stage: String,
    /// Null on documents written before the field existed.
    #[serde(default)]
    pub phase: Option<NodePhase>,
    #[serde(default)]
    pub group: Option<String>,
    pub round: u32,
    pub assignee: Option<String>,
    pub session_id: Option<String>,
    pub provider: Option<String>,
    #[serde(default)]
    pub dependencies: Vec<String>,
    pub issue_url: Option<String>,
    pub pr_url: Option<String>,
    pub head_sha: Option<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
    pub next_action: Option<String>,
    pub blocker: Option<String>,
    /// Plain-language one-line gist and expected benefit for the dashboard's first screen.
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub benefit: Option<String>,
    /// Work left after merge (deploy, observation); while set, a closed issue does not complete the node.
    #[serde(default)]
    pub post_merge_hold: Option<String>,
    #[serde(default)]
    pub details: String,
    #[serde(default)]
    pub acceptance: Vec<String>,
    #[serde(default)]
    pub findings: Vec<String>,
    #[serde(default)]
    pub evidence_records: Vec<EvidenceRecord>,
    #[serde(default)]
    pub wait: Option<NodeWait>,
    #[serde(default)]
    pub due_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub checks: Vec<DeployCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy_target: Option<String>,
    #[cfg_attr(feature = "dashboard-ts", ts(as = "Option<priority::Slot>", optional = nullable))]
    #[serde(default, skip_serializing_if = "priority::Field::is_missing")]
    pub priority: priority::Field<priority::Slot>,
    #[cfg_attr(feature = "dashboard-ts", ts(as = "Option<u8>", optional = nullable))]
    #[serde(default, skip_serializing_if = "priority::Field::is_missing")]
    pub roi: priority::Field<u8>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct CampaignInput {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub status: CampaignStatus,
    pub round: u32,
    #[serde(default)]
    pub nodes: Vec<NodeInput>,
    #[serde(default)]
    pub auto_queue: Option<bool>,
}

/// Server-owned node fields are absent from `NodeInput`, so a whole-document PUT
/// can neither drop nor forge them; `checkpoint` carries them over.
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Node {
    #[serde(flatten)]
    pub input: NodeInput,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub phase_entered_at: Option<DateTime<Utc>>,
    /// Repair legs started: each write that moves `phase` into `repair` adds one.
    #[serde(default)]
    pub attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_closed_from: Option<AutoClosedFrom>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_drift: Option<IssueDrift>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy_verification: Option<deploy_checks::Verification>,
}

/// What github-sync replaced when the linked issue closed, so a reopen can put it back.
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AutoClosedFrom {
    pub status: NodeStatus,
    pub stage: String,
    pub updated_at: DateTime<Utc>,
    pub to_status: NodeStatus,
    pub to_stage: String,
    pub issue_url: String,
    /// Identifies the closing, so a node a person reopened is not closed again for it.
    pub issue_closed_at: Option<DateTime<Utc>>,
    pub synced_at: DateTime<Utc>,
    /// A later write changed status or stage; stays set even if the values come back.
    #[serde(default)]
    pub manually_changed: bool,
    #[serde(default)]
    pub wait: Option<NodeWait>,
    #[serde(default)]
    pub due_at: Option<DateTime<Utc>>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DriftReason {
    /// Saved as completed while the linked issue is open.
    OpenIssue,
    /// The issue reopened after an automatic close, but a person had changed the node.
    ChangedAfterAutoClose,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct IssueDrift {
    pub issue_url: String,
    pub reason: DriftReason,
    pub observed_at: DateTime<Utc>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Campaign {
    pub id: String,
    pub title: String,
    pub description: String,
    pub status: CampaignStatus,
    pub round: u32,
    pub revision: i64,
    #[serde(default)]
    pub auto_queue: bool,
    pub nodes: Vec<Node>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
pub enum CampaignError {
    #[error("{0}")]
    Validation(String),
    #[error("{0}")]
    Unprocessable(String),
    #[error("campaign not found")]
    NotFound,
    #[error("campaign revision conflict; reload before retrying")]
    Conflict,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

fn invalid(message: impl Into<String>) -> CampaignError {
    CampaignError::Validation(message.into())
}

pub fn validate_id(id: &str) -> Result<(), CampaignError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(invalid(
            "id must be 1..128 ASCII letters, digits, '-', '_' or '.'",
        ));
    }
    Ok(())
}

pub fn validate(input: &CampaignInput) -> Result<(), CampaignError> {
    validate_with_limit(input, MAX_CAMPAIGN_NODES)
}

fn capacity_error() -> CampaignError {
    invalid(format!(
        "campaign exceeds {MAX_CAMPAIGN_NODES} nodes or 64000 description bytes"
    ))
}

fn validate_with_limit(input: &CampaignInput, limit: usize) -> Result<(), CampaignError> {
    if input.title.trim().is_empty() || input.title.len() > 512 || input.round == 0 {
        return Err(invalid(
            "title must be 1..512 bytes and round must be positive",
        ));
    }
    if input.nodes.len() > limit || input.description.len() > 64_000 {
        return Err(capacity_error());
    }
    let mut ids = HashMap::new();
    for node in &input.nodes {
        validate_id(&node.id)?;
        priority::validate(node)?;
        crate::utils::dag::insert_node(&mut ids, &node.id).map_err(dag_error)?;
        if node
            .post_merge_hold
            .as_ref()
            .is_some_and(|hold| hold.len() > 512)
        {
            return Err(invalid(format!(
                "node {} post_merge_hold exceeds 512 bytes",
                node.id
            )));
        }
        if let Some(wait) = &node.wait {
            validate_wait(&node.id, wait, &input.nodes)?;
        }
        if node.checks.iter().any(|check| {
            check.cmd.trim().is_empty()
                || check.cmd.len() > 2000
                || !(1..=720).contains(&check.due_h)
        }) {
            return Err(invalid(format!(
                "node {} checks require cmd of 1..2000 bytes and due_h of 1..720",
                node.id
            )));
        }
        if node.title.trim().is_empty()
            || node.title.len() > 512
            || node.stage.trim().is_empty()
            || node.stage.len() > 128
            || node.round == 0
        {
            return Err(invalid(format!(
                "node {} requires title, stage and positive round",
                node.id
            )));
        }
    }
    crate::utils::dag::validate_dependencies(
        &ids,
        input
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node.dependencies.as_slice())),
    )
    .map_err(dag_error)?;
    if input.status == CampaignStatus::Completed
        && (input.nodes.is_empty()
            || input
                .nodes
                .iter()
                .any(|n| !matches!(n.status, NodeStatus::Completed | NodeStatus::Skipped)))
    {
        return Err(invalid(
            "completed campaign requires all nodes completed or skipped",
        ));
    }
    Ok(())
}

fn validate_wait(id: &str, wait: &NodeWait, nodes: &[NodeInput]) -> Result<(), CampaignError> {
    let reference = wait.reference.as_str();
    let valid = !reference.is_empty()
        && reference.len() <= 512
        && match wait.kind {
            WaitKind::Node => reference != id && nodes.iter().any(|other| other.id == reference),
            WaitKind::Issue => issue_ref(reference).is_some(),
            WaitKind::Deploy => {
                (7..=40).contains(&reference.len())
                    && reference.bytes().all(|b| b.is_ascii_hexdigit())
            }
            WaitKind::Decision => uuid::Uuid::parse_str(reference).is_ok(),
            WaitKind::Time => DateTime::parse_from_rfc3339(reference).is_ok(),
            WaitKind::Human => !reference.contains(['\n', '\r']),
        };
    if !valid {
        return Err(invalid(format!(
            "node {id} wait ref is not a valid {:?} reference",
            wait.kind
        )));
    }
    Ok(())
}

fn previous_nodes(previous: Option<&Campaign>) -> HashMap<&str, &Node> {
    previous
        .into_iter()
        .flat_map(|p| &p.nodes)
        .map(|node| (node.input.id.as_str(), node))
        .collect()
}

fn validate_transitions(
    input: &CampaignInput,
    previous: Option<&Campaign>,
) -> Result<(), CampaignError> {
    let previous_nodes = previous_nodes(previous);
    for node in &input.nodes {
        let old = previous_nodes.get(node.id.as_str()).copied();
        if let Some(old) = old
            && let Some(auto) = &old.auto_closed_from
            && let Some(wait) = &auto.wait
            && auto.can_restore(node)
            && old.input.same_issue(node)
        {
            validate_wait(&node.id, wait, &input.nodes)?;
        }
        let unplanned_hold = |node: &NodeInput| {
            node.status == NodeStatus::Blocked && (node.wait.is_none() || node.due_at.is_none())
        };
        if unplanned_hold(node) && !old.is_some_and(|old| unplanned_hold(&old.input)) {
            return Err(invalid(format!(
                "node {} blocked requires wait and due_at",
                node.id
            )));
        }
        if node.enters_deploy_check(old)
            && (trimmed(node.head_sha.as_deref()).is_none() || node.checks.is_empty())
        {
            return Err(invalid(format!(
                "node {} deploy_check requires head_sha and checks",
                node.id
            )));
        }
    }
    Ok(())
}

fn settle_node_plan(input: &mut NodeInput, old: Option<&Node>, now: DateTime<Utc>) {
    if input.status != NodeStatus::Blocked {
        input.wait = None;
    }
    if let Some(wait) = input
        .wait
        .as_mut()
        .filter(|wait| wait.kind == WaitKind::Issue)
        && let Some(url) = normalize_github_issue_url(&wait.reference)
    {
        wait.reference = url;
    }
    if input.enters_deploy_check(old) && input.due_at.is_none() {
        let hours = input
            .checks
            .iter()
            .map(|check| check.due_h)
            .max()
            .unwrap_or(0);
        input.due_at = Some(now + chrono::Duration::hours(i64::from(hours)));
    }
}

fn dag_error(error: crate::utils::dag::DagError) -> CampaignError {
    use crate::utils::dag::DagError;
    invalid(match error {
        DagError::DuplicateNode(id) => format!("duplicate node id: {id}"),
        DagError::MissingDependency { node, dependency } => {
            format!("node {node} has missing dependency {dependency}")
        }
        DagError::RepeatedDependency { node, dependency } => {
            format!("node {node} repeats dependency {dependency}")
        }
        DagError::Cycle(_) => "campaign dependencies contain a cycle".into(),
    })
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// The issue a node links to, as one comparable identity.
pub(crate) fn issue_identity(issue_url: Option<&str>) -> Option<(String, i64)> {
    issue_url
        .and_then(issue_ref)
        .map(|(repo, number)| (repo.to_lowercase(), number))
}

impl AutoClosedFrom {
    fn can_restore(&self, node: &NodeInput) -> bool {
        !self.manually_changed && node.status == self.to_status && node.stage == self.to_stage
    }
}

impl NodeInput {
    fn enters_deploy_check(&self, old: Option<&Node>) -> bool {
        self.phase == Some(NodePhase::DeployCheck)
            && old.is_none_or(|old| old.input.phase != self.phase)
    }

    fn same_issue(&self, other: &Self) -> bool {
        issue_identity(self.issue_url.as_deref()) == issue_identity(other.issue_url.as_deref())
    }
}

fn carry_server_fields(
    old: &Node,
    input: &NodeInput,
) -> (Option<AutoClosedFrom>, Option<IssueDrift>) {
    if !old.input.same_issue(input) {
        return (None, None);
    }
    let mut auto_closed_from = old.auto_closed_from.clone();
    if let Some(auto) = &mut auto_closed_from {
        auto.manually_changed = !auto.can_restore(input);
        auto.due_at = auto.due_at.or(old.input.due_at);
    }
    let issue_drift = old
        .issue_drift
        .clone()
        .filter(|_| matches!(input.status, NodeStatus::Completed | NodeStatus::Skipped));
    (auto_closed_from, issue_drift)
}

fn phase_transition(
    old: Option<&Node>,
    phase: Option<NodePhase>,
    now: DateTime<Utc>,
) -> (Option<DateTime<Utc>>, Option<u32>) {
    let attempts = old.and_then(|node| node.attempts);
    let Some(phase) = phase else {
        return (None, attempts);
    };
    if let Some(node) = old.filter(|node| node.input.phase == Some(phase)) {
        return (node.phase_entered_at, attempts);
    }
    let increment = u32::from(phase == NodePhase::Repair);
    let attempts = attempts.unwrap_or(0).saturating_add(increment);
    (Some(now), Some(attempts))
}

fn checkpoint_with_deploy_plan(
    id: String,
    mut input: CampaignInput,
    previous: Option<&Campaign>,
    mut planned: std::collections::BTreeMap<String, deploy_checks::Verification>,
) -> Campaign {
    for node in &mut input.nodes {
        node.group = trimmed(node.group.as_deref());
        node.post_merge_hold = trimmed(node.post_merge_hold.as_deref());
    }
    let now = Utc::now();
    let previous_nodes = previous_nodes(previous);
    Campaign {
        id,
        title: input.title,
        description: input.description,
        status: input.status,
        round: input.round,
        revision: previous.map_or(1, |p| p.revision + 1),
        auto_queue: input
            .auto_queue
            .unwrap_or_else(|| previous.is_some_and(|p| p.auto_queue)),
        nodes: input
            .nodes
            .into_iter()
            .map(|mut input| {
                let old = previous_nodes.get(input.id.as_str());
                settle_node_plan(&mut input, old.copied(), now);
                priority::inherit(&mut input, old.copied());
                let updated_at = old
                    .filter(|old| old.input == input)
                    .map_or(now, |old| old.updated_at);
                let (auto_closed_from, issue_drift) =
                    old.map_or((None, None), |old| carry_server_fields(old, &input));
                let (phase_entered_at, attempts) = phase_transition(old.copied(), input.phase, now);
                let deploy_verification = planned.remove(&input.id);
                Node {
                    input,
                    updated_at,
                    phase_entered_at,
                    attempts,
                    auto_closed_from,
                    issue_drift,
                    deploy_verification,
                }
            })
            .collect(),
        created_at: previous.map_or(now, |p| p.created_at),
        updated_at: now,
    }
}

pub async fn search_legacy_campaigns(
    pool: &PgPool,
    term: &str,
) -> Result<Vec<SearchRow>, sqlx::Error> {
    search_rows(
        pool,
        term,
        "SELECT id, COALESCE(document->>'title', id) AS title, document->>'status' AS status,
                NULL::text AS alternate_title, NULL::text AS repo, NULL::bigint AS number
         FROM campaigns",
    )
    .await
}

macro_rules! campaign_page_sql {
    ($columns:literal) => {
        concat!(
            "SELECT ",
            $columns,
            " FROM campaigns ",
            campaign_page_sql!(@order),
            " LIMIT $1 OFFSET $2"
        )
    };
    (@order) => {
        "ORDER BY updated_at DESC, id"
    };
}

pub async fn list(pool: &PgPool, limit: i64, offset: i64) -> Result<Vec<Campaign>, CampaignError> {
    let rows: Vec<Json<Campaign>> = sqlx::query_scalar(campaign_page_sql!("document"))
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    Ok(rows.into_iter().map(|v| v.0).collect())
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

pub async fn list_summary(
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

pub async fn get(pool: &PgPool, id: &str) -> Result<Campaign, CampaignError> {
    sqlx::query_scalar::<_, Json<Campaign>>("SELECT document FROM campaigns WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .map(|v| v.0)
        .ok_or(CampaignError::NotFound)
}

/// What the card behind a node's `issue_url` is doing now, read per request and never
/// stored. A dispatch row can outlive its session, so only `running` claims live work.
#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Serialize, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeLiveStatus {
    pub card_id: String,
    pub card_status: String,
    /// Latest dispatch and its session, independently of any older work still running.
    pub dispatch_id: Option<String>,
    pub dispatch_type: Option<String>,
    pub dispatch_status: Option<String>,
    /// The session holding that dispatch, if any, and its last heartbeat.
    pub session_status: Option<String>,
    pub session_seen_at: Option<DateTime<Utc>>,
    /// A dispatched task has a mid-turn session inside the stale-turn grace window.
    pub running: bool,
    /// A currently working dispatch/session pair; newer sidecars cannot hide it.
    pub working_dispatch_id: Option<String>,
    pub working_dispatch_type: Option<String>,
    pub working_session_id: Option<String>,
    pub working_session_status: Option<String>,
    pub working_session_seen_at: Option<DateTime<Utc>>,
    pub queue_status: Option<String>,
}

#[derive(sqlx::FromRow)]
struct LiveRow {
    repo_id: String,
    issue_number: i64,
    #[sqlx(flatten)]
    status: NodeLiveStatus,
}

/// `(owner/repo, issue number)` for a GitHub issue link.
pub fn issue_ref(raw: &str) -> Option<(String, i64)> {
    let url = normalize_github_issue_url(raw)?;
    let number = url.rsplit('/').next()?.parse().ok()?;
    Some((normalize_github_repo_id(&url)?, number))
}

/// Campaign id -> node id -> live status. Nodes without a GitHub issue link, or
/// whose issue has no card, are absent.
pub async fn live_status(
    pool: &PgPool,
    campaigns: &[Campaign],
) -> Result<BTreeMap<String, BTreeMap<String, NodeLiveStatus>>, CampaignError> {
    let mut nodes_by_issue: HashMap<(String, i64), Vec<(&str, &str)>> = HashMap::new();
    for campaign in campaigns {
        for node in &campaign.nodes {
            if let Some((repo, number)) = node.input.issue_url.as_deref().and_then(issue_ref) {
                nodes_by_issue
                    .entry((repo.to_lowercase(), number))
                    .or_default()
                    .push((&campaign.id, &node.input.id));
            }
        }
    }
    let mut live: BTreeMap<String, BTreeMap<String, NodeLiveStatus>> = BTreeMap::new();
    if nodes_by_issue.is_empty() {
        return Ok(live);
    }
    let (repos, numbers): (Vec<String>, Vec<i64>) = nodes_by_issue.keys().cloned().unzip();
    let rows: Vec<LiveRow> = sqlx::query_as(
        "SELECT k.repo_id, k.issue_number, c.id AS card_id,
                COALESCE(c.status, 'backlog') AS card_status,
                d.id AS dispatch_id, d.dispatch_type, d.status AS dispatch_status,
                s.status AS session_status, s.last_heartbeat AS session_seen_at,
                w.dispatch_id IS NOT NULL AS running,
                w.dispatch_id AS working_dispatch_id, w.dispatch_type AS working_dispatch_type,
                w.session_id AS working_session_id, w.session_status AS working_session_status,
                w.session_seen_at AS working_session_seen_at,
                q.status AS queue_status
         FROM UNNEST($1::TEXT[], $2::BIGINT[]) AS k(repo_id, issue_number)
         JOIN kanban_cards c
           ON LOWER(c.repo_id) = k.repo_id AND c.github_issue_number = k.issue_number
         LEFT JOIN LATERAL (
             SELECT id, dispatch_type, status FROM task_dispatches
             WHERE kanban_card_id = c.id ORDER BY created_at DESC, id DESC LIMIT 1
         ) d ON TRUE
         LEFT JOIN LATERAL (
             SELECT status, last_heartbeat FROM sessions
             WHERE active_dispatch_id = d.id ORDER BY last_heartbeat DESC NULLS LAST LIMIT 1
         ) s ON TRUE
         LEFT JOIN LATERAL (
             SELECT wd.id AS dispatch_id, wd.dispatch_type, ws.id::TEXT AS session_id,
                    ws.status AS session_status, ws.last_heartbeat AS session_seen_at
             FROM task_dispatches wd
             JOIN sessions ws ON ws.active_dispatch_id = wd.id
             WHERE wd.kanban_card_id = c.id AND wd.status = 'dispatched'
               AND ws.status IN ('turn_active', 'awaiting_bg')
               AND ws.last_heartbeat >= NOW() - ($3::BIGINT * INTERVAL '1 second')
             ORDER BY ws.last_heartbeat DESC, wd.created_at DESC, wd.id DESC, ws.id DESC
             LIMIT 1
         ) w ON TRUE
         LEFT JOIN LATERAL (
             SELECT status FROM auto_queue_entries
             WHERE kanban_card_id = c.id ORDER BY created_at DESC, id DESC LIMIT 1
         ) q ON TRUE",
    )
    .bind(&repos)
    .bind(&numbers)
    .bind(STALE_TURN_GRACE.as_secs() as i64)
    .fetch_all(pool)
    .await?;
    for row in rows {
        let key = (row.repo_id, row.issue_number);
        for (campaign_id, node_id) in nodes_by_issue.get(&key).into_iter().flatten() {
            live.entry((*campaign_id).to_owned())
                .or_default()
                .insert((*node_id).to_owned(), row.status.clone());
        }
    }
    Ok(live)
}

/// Every revision snapshots the whole DAG, so long campaigns keep only the newest ones.
pub const REVISION_RETENTION: i64 = 10;

/// A retention below one empties the keep-set, so the prune would delete the
/// revision its own transaction just inserted. Refuse to build such a binary.
const _: () = assert!(REVISION_RETENTION > 0);

pub async fn history(pool: &PgPool, id: &str) -> Result<Vec<Campaign>, CampaignError> {
    get(pool, id).await?;
    let rows: Vec<Json<Campaign>> = sqlx::query_scalar(
        "SELECT document FROM campaign_revisions WHERE campaign_id = $1 ORDER BY revision DESC LIMIT $2")
        .bind(id).bind(REVISION_RETENTION).fetch_all(pool).await?;
    Ok(rows.into_iter().map(|v| v.0).collect())
}

/// Drops every snapshot outside the newest `REVISION_RETENTION` by rank, so a gap in
/// revision numbers cannot widen the deletion.
async fn prune_revisions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: &str,
) -> Result<u64, CampaignError> {
    Ok(sqlx::query(
        "DELETE FROM campaign_revisions WHERE campaign_id = $1 AND revision NOT IN \
         (SELECT revision FROM campaign_revisions WHERE campaign_id = $1 \
          ORDER BY revision DESC LIMIT $2)",
    )
    .bind(id)
    .bind(REVISION_RETENTION)
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

pub(crate) const MAX_CAMPAIGN_NODES: usize = 1000;
pub(crate) const NODE_WARN_THRESHOLD: usize = 850;
const NODE_REARM_THRESHOLD: usize = 750;

#[derive(Deserialize, Serialize)]
struct StoredCampaign {
    #[serde(flatten)]
    campaign: Campaign,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    node_limit_warned_at: Option<DateTime<Utc>>,
}

pub struct CampaignWrite {
    pub campaign: Campaign,
    pub warn_node_limit: bool,
}

async fn load_locked(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: &str,
) -> Result<StoredCampaign, CampaignError> {
    sqlx::query_scalar::<_, Json<StoredCampaign>>(
        "SELECT document FROM campaigns WHERE id = $1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .map(|value| value.0)
    .ok_or(CampaignError::NotFound)
}

pub async fn create(
    pool: &PgPool,
    id: String,
    input: CampaignInput,
) -> Result<Campaign, CampaignError> {
    let targets = deploy_checks::Targets::default();
    Ok(create_with_warning(pool, id, input, &targets)
        .await?
        .campaign)
}

pub async fn create_with_warning(
    pool: &PgPool,
    id: String,
    input: CampaignInput,
    targets: &deploy_checks::Targets,
) -> Result<CampaignWrite, CampaignError> {
    validate_id(&id)?;
    validate(&input)?;
    validate_transitions(&input, None)?;
    let plan = deploy_checks::plan(&input, None, targets, Utc::now())?;
    let campaign = checkpoint_with_deploy_plan(id, input, None, plan);
    let mut tx = pool.begin().await?;
    let (stored, warn_node_limit) = StoredCampaign::prepare(campaign, None);
    let campaign = &stored.campaign;
    let inserted = sqlx::query(
        "INSERT INTO campaigns (id, revision, document, updated_at) VALUES ($1, 1, $2, $3) ON CONFLICT (id) DO NOTHING")
        .bind(&campaign.id).bind(Json(&stored)).bind(campaign.updated_at)
        .execute(&mut *tx).await?.rows_affected();
    if inserted == 0 {
        return Err(CampaignError::Conflict);
    }
    sqlx::query(
        "INSERT INTO campaign_revisions (campaign_id, revision, document) VALUES ($1, 1, $2)",
    )
    .bind(&campaign.id)
    .bind(Json(campaign))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(CampaignWrite {
        campaign: stored.campaign,
        warn_node_limit,
    })
}

pub async fn replace(
    pool: &PgPool,
    id: &str,
    expected_revision: i64,
    input: CampaignInput,
) -> Result<Campaign, CampaignError> {
    let targets = deploy_checks::Targets::default();
    let write = replace_with_warning(pool, id, expected_revision, input, &targets).await?;
    Ok(write.campaign)
}

pub async fn replace_with_warning(
    pool: &PgPool,
    id: &str,
    expected_revision: i64,
    input: CampaignInput,
    targets: &deploy_checks::Targets,
) -> Result<CampaignWrite, CampaignError> {
    if expected_revision < 1 || expected_revision == i64::MAX {
        return Err(invalid(
            "expected_revision must be a positive incrementable integer",
        ));
    }
    let mut tx = pool.begin().await?;
    let StoredCampaign {
        campaign: previous,
        node_limit_warned_at,
    } = load_locked(&mut tx, id).await?;
    if previous.revision != expected_revision {
        return Err(CampaignError::Conflict);
    }
    let active =
        previous.status == CampaignStatus::Active && input.status == CampaignStatus::Active;
    let allowance = if active { previous.nodes.len() } else { 0 };
    validate_with_limit(&input, MAX_CAMPAIGN_NODES + allowance)?;
    validate_transitions(&input, Some(&previous))?;
    let plan = deploy_checks::plan(&input, Some(&previous), targets, Utc::now())?;
    let mut campaign = checkpoint_with_deploy_plan(id.to_owned(), input, Some(&previous), plan);
    let pruned = if active {
        campaign.prune_land_nodes(campaign.updated_at)
    } else {
        Vec::new()
    };
    if campaign.nodes.len() > MAX_CAMPAIGN_NODES {
        return Err(capacity_error());
    }
    let (stored, warn_node_limit) = StoredCampaign::prepare(campaign, node_limit_warned_at);
    stored
        .commit_with_pruned(tx, expected_revision, pruned)
        .await?;
    Ok(CampaignWrite {
        campaign: stored.campaign,
        warn_node_limit,
    })
}

/// Removes a campaign and its revision history, returning how many revisions went with it;
/// an active campaign is refused as a conflict.
pub async fn delete(pool: &PgPool, id: &str) -> Result<u64, CampaignError> {
    let mut tx = pool.begin().await?;
    let current = load_locked(&mut tx, id).await?.campaign;
    if current.status == CampaignStatus::Active
        || current.nodes.iter().any(|node| {
            node.deploy_verification
                .as_ref()
                .is_some_and(deploy_checks::Verification::outstanding)
        })
    {
        return Err(CampaignError::Conflict);
    }
    let revisions = sqlx::query("DELETE FROM campaign_revisions WHERE campaign_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    sqlx::query("DELETE FROM campaigns WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(revisions)
}

/// Writes `campaign` over the locked row still at `expected_revision`, with its history snapshot.
async fn store_revision(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    expected_revision: i64,
    stored: &StoredCampaign,
) -> Result<(), CampaignError> {
    let campaign = &stored.campaign;
    let id = campaign.id.as_str();
    let affected = sqlx::query(
        "UPDATE campaigns SET revision = $2, document = $3, updated_at = $4 WHERE id = $1 AND revision = $5")
        .bind(id).bind(campaign.revision).bind(Json(stored)).bind(campaign.updated_at)
        .bind(expected_revision).execute(&mut **tx).await?.rows_affected();
    if affected != 1 {
        return Err(CampaignError::Conflict);
    }
    sqlx::query(
        "INSERT INTO campaign_revisions (campaign_id, revision, document) VALUES ($1, $2, $3)",
    )
    .bind(id)
    .bind(campaign.revision)
    .bind(Json(campaign))
    .execute(&mut **tx)
    .await?;
    prune_revisions(tx, id).await?;
    Ok(())
}

pub mod deploy_checks;
mod digest;
pub use digest::list_digest;
pub mod issue_sync;
pub mod land_prune;
pub mod priority;
pub mod stale;

#[cfg(test)]
mod tests;
