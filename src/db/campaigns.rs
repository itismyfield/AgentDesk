use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, types::Json};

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
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub benefit: Option<String>,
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

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Node {
    #[serde(flatten)]
    pub input: NodeInput,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub phase_entered_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub attempts: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_closed_from: Option<AutoClosedFrom>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_drift: Option<IssueDrift>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deploy_verification: Option<deploy_checks::Verification>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct AutoClosedFrom {
    pub status: NodeStatus,
    pub stage: String,
    pub updated_at: DateTime<Utc>,
    pub to_status: NodeStatus,
    pub to_stage: String,
    pub issue_url: String,
    pub issue_closed_at: Option<DateTime<Utc>>,
    pub synced_at: DateTime<Utc>,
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
    OpenIssue,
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
    #[error("campaign node not found")]
    NodeNotFound,
    #[error("invalid stored campaign node")]
    InvalidStoredNode,
    #[error("active campaign or unresolved deploy verification cannot be deleted")]
    DeleteConflict,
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

pub async fn get(pool: &PgPool, id: &str) -> Result<Campaign, CampaignError> {
    sqlx::query_scalar::<_, Json<Campaign>>("SELECT document FROM campaigns WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .map(|v| v.0)
        .ok_or(CampaignError::NotFound)
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Serialize, PartialEq, Eq, sqlx::FromRow)]
pub struct NodeLiveStatus {
    pub card_id: String,
    pub card_status: String,
    pub dispatch_id: Option<String>,
    pub dispatch_type: Option<String>,
    pub dispatch_status: Option<String>,
    pub session_status: Option<String>,
    pub session_seen_at: Option<DateTime<Utc>>,
    pub running: bool,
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

pub fn issue_ref(raw: &str) -> Option<(String, i64)> {
    let url = normalize_github_issue_url(raw)?;
    let number = url.rsplit('/').next()?.parse().ok()?;
    Some((normalize_github_repo_id(&url)?, number))
}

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
                NULL::TEXT AS dispatch_id, NULL::TEXT AS dispatch_type, NULL::TEXT AS dispatch_status,
                NULL::TEXT AS session_status, NULL::TIMESTAMPTZ AS session_seen_at,
                FALSE AS running,
                NULL::TEXT AS working_dispatch_id, NULL::TEXT AS working_dispatch_type,
                NULL::TEXT AS working_session_id, NULL::TEXT AS working_session_status,
                NULL::TIMESTAMPTZ AS working_session_seen_at,
                NULL::TEXT AS queue_status
         FROM UNNEST($1::TEXT[], $2::BIGINT[]) AS k(repo_id, issue_number)
         JOIN kanban_cards c
           ON LOWER(c.repo_id) = k.repo_id AND c.github_issue_number = k.issue_number",
    )
    .bind(&repos)
    .bind(&numbers)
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

pub const REVISION_RETENTION: i64 = 10;

const _: () = assert!(REVISION_RETENTION > 0);

pub async fn history(pool: &PgPool, id: &str) -> Result<Vec<Campaign>, CampaignError> {
    get(pool, id).await?;
    let rows: Vec<Json<Campaign>> = sqlx::query_scalar(
        "SELECT document FROM campaign_revisions WHERE campaign_id = $1 ORDER BY revision DESC LIMIT $2")
        .bind(id).bind(REVISION_RETENTION).fetch_all(pool).await?;
    Ok(rows.into_iter().map(|v| v.0).collect())
}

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
    campaign.store_decision_deadlines(&mut tx).await?;
    tx.commit().await?;
    Ok(CampaignWrite {
        campaign: stored.campaign,
        warn_node_limit,
    })
}

pub async fn patch_node(
    pool: &PgPool,
    id: &str,
    node_id: &str,
    expected_revision: i64,
    fields: serde_json::Map<String, serde_json::Value>,
    targets: &deploy_checks::Targets,
) -> Result<CampaignWrite, CampaignError> {
    let mut campaign = get(pool, id).await?;
    if campaign.revision != expected_revision {
        return Err(CampaignError::Conflict);
    }
    let node = campaign
        .nodes
        .iter_mut()
        .find(|node| node.input.id == node_id)
        .ok_or(CampaignError::NodeNotFound)?;
    let serde_json::Value::Object(mut merged) = serde_json::json!(&node.input) else {
        return Err(CampaignError::InvalidStoredNode);
    };
    for (field, value) in fields {
        if matches!(
            field.as_str(),
            "deploy_verification" | "launch_order" | "priority_stall" | "phase_entered_at"
        ) {
            let message = format!("read-only node field: {field}");
            return Err(CampaignError::Unprocessable(message));
        }
        let priority_field = priority::is_field(&field);
        if field == "id"
            || (!priority_field && field != "deploy_target" && !merged.contains_key(&field))
        {
            let message = format!("unknown or read-only node field: {field}");
            return Err(invalid(message));
        }
        if value.is_null() && !priority_field {
            merged.remove(&field);
        } else {
            merged.insert(field, value);
        }
    }
    node.input = serde_json::from_value(serde_json::Value::Object(merged))
        .map_err(|error| invalid(format!("invalid node patch: {error}")))?;
    let input = CampaignInput {
        title: campaign.title,
        description: campaign.description,
        status: campaign.status,
        round: campaign.round,
        auto_queue: Some(campaign.auto_queue),
        nodes: campaign.nodes.into_iter().map(|node| node.input).collect(),
    };
    replace_with_warning(pool, id, expected_revision, input, targets).await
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
        return Err(CampaignError::DeleteConflict);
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
    campaign.store_decision_deadlines(tx).await?;
    Ok(())
}

pub mod deploy_checks;
pub mod issue_sync;
pub mod land_prune;
pub mod priority;
pub mod stale;

#[cfg(test)]
mod tests;
