use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction, types::Json};
use uuid::Uuid;

use super::{
    Campaign, CampaignError, CampaignInput, CampaignStatus, CheckKind, Node, NodeInput, NodePhase,
    NodeStatus, StoredCampaign, WaitKind, load_locked, store_revision,
};

const CLAIM_LEASE_SECONDS: i64 = 20;
pub const MAX_TARGETS: usize = 16;

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    MainCi,
    HealthDetail,
    FailClosedWarnRate,
    RelayRoundTrip,
    Human,
}

impl Probe {
    fn from_check(kind: CheckKind, value: &str) -> Option<Self> {
        match (kind, value) {
            (CheckKind::Ci, "main_ci") => Some(Self::MainCi),
            (CheckKind::Api, "health_detail") => Some(Self::HealthDetail),
            (CheckKind::Log, "fail_closed_warn_rate") => Some(Self::FailClosedWarnRate),
            (CheckKind::E2e, "relay_round_trip") => Some(Self::RelayRoundTrip),
            (CheckKind::Human, "human") => Some(Self::Human),
            _ => None,
        }
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    Failed,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CheckReceipt {
    pub verdict: Verdict,
    pub evidence_ref: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HostRollout {
    pub previous_boot: String,
    pub boot: String,
    pub binary_digest: String,
    #[serde(default)]
    pub checks: BTreeMap<Probe, CheckReceipt>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Rollout {
    pub rollout_id: Uuid,
    pub release_sha: String,
    pub deploy_target: String,
    pub started_at: DateTime<Utc>,
    pub hosts: BTreeMap<String, HostRollout>,
}

impl Rollout {
    pub fn validate(&self, now: DateTime<Utc>) -> Result<(), CampaignError> {
        if self.rollout_id.is_nil()
            || !lower_hex(&self.release_sha, 40)
            || self.started_at >= now
            || super::validate_id(&self.deploy_target).is_err()
            || !(1..=MAX_TARGETS).contains(&self.hosts.len())
            || self.hosts.iter().any(|(id, host)| {
                super::validate_id(id).is_err()
                    || !boot_id(&host.previous_boot)
                    || !boot_id(&host.boot)
                    || host.previous_boot == host.boot
                    || !lower_hex(&host.binary_digest, 64)
                    || host.checks.iter().any(|(probe, receipt)| {
                        !matches!(probe, Probe::FailClosedWarnRate | Probe::RelayRoundTrip)
                            || !valid_receipt(receipt)
                    })
            })
        {
            return Err(unsupported("malformed deploy-rollout evidence"));
        }
        Ok(())
    }
}

pub fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn boot_id(value: &str) -> bool {
    Uuid::parse_str(value).is_ok()
}

fn valid_receipt(receipt: &CheckReceipt) -> bool {
    (1..=160).contains(&receipt.evidence_ref.len())
        && receipt
            .evidence_ref
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b":-_./".contains(&byte))
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct HostEvidence {
    pub boot: String,
    pub boot_started_at_ms: i64,
    pub binary_digest: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Observation {
    pub rollout: Rollout,
    pub verified_at: DateTime<Utc>,
    pub hosts: BTreeMap<String, HostEvidence>,
}

impl Observation {
    pub fn matches_hosts(rollout: &Rollout, hosts: &BTreeMap<String, HostEvidence>) -> bool {
        rollout.hosts.len() == hosts.len()
            && rollout.hosts.iter().all(|(id, expected)| {
                hosts.get(id).is_some_and(|host| {
                    host.boot == expected.boot
                        && host.boot != expected.previous_boot
                        && host.binary_digest == expected.binary_digest
                        && host.boot_started_at_ms > rollout.started_at.timestamp_millis()
                })
            })
    }
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Armed,
    Observed,
    Passed,
    Repair,
    Expired,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Check {
    pub probe: Probe,
    pub due_h: u32,
    pub deadline: Option<DateTime<Utc>>,
    pub receipt: Option<CheckReceipt>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Claim {
    pub id: Uuid,
    pub expires_at: DateTime<Utc>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Verification {
    pub attempt_id: Uuid,
    pub stage: Stage,
    pub merge_sha: String,
    pub deploy_target: String,
    pub targets: BTreeSet<String>,
    pub armed_at: DateTime<Utc>,
    pub deployment_deadline: DateTime<Utc>,
    pub checks: Vec<Check>,
    pub observation: Option<Observation>,
    pub claim: Option<Claim>,
    #[serde(default)]
    last_claimed_at: Option<DateTime<Utc>>,
}

impl Verification {
    pub fn outstanding(&self) -> bool {
        self.stage != Stage::Passed
    }

    fn matches_candidate(&self, rollout: &Rollout, now: DateTime<Utc>) -> bool {
        self.stage == Stage::Armed
            && self.deploy_target == rollout.deploy_target
            && self.targets.iter().eq(rollout.hosts.keys())
            && self.armed_at <= rollout.started_at
            && now < self.deployment_deadline
    }

    fn next_deadline(&self) -> Option<DateTime<Utc>> {
        self.checks
            .iter()
            .filter(|check| check.receipt.is_none())
            .filter_map(|check| check.deadline)
            .min()
    }
}

fn unsupported(message: impl Into<String>) -> CampaignError {
    CampaignError::Unprocessable(message.into())
}

#[derive(Default)]
pub struct Targets {
    pub local: Option<String>,
    pub configured: BTreeSet<String>,
}

impl Targets {
    fn members(&self, name: &str) -> Result<BTreeSet<String>, CampaignError> {
        let members = if name == "cluster" {
            self.configured
                .iter()
                .chain(self.local.iter())
                .cloned()
                .collect()
        } else if self.configured.contains(name) || self.local.as_deref() == Some(name) {
            BTreeSet::from([name.to_owned()])
        } else {
            BTreeSet::new()
        };
        if !(1..=MAX_TARGETS).contains(&members.len()) {
            return Err(unsupported("deploy_target is not configured"));
        }
        Ok(members)
    }
}

fn same_plan(left: &NodeInput, right: &NodeInput) -> bool {
    left.head_sha == right.head_sha
        && left.deploy_target == right.deploy_target
        && left.checks == right.checks
        && left.post_merge_hold == right.post_merge_hold
        && left.same_issue(right)
}

fn setup(
    node: &NodeInput,
    targets: &Targets,
    now: DateTime<Utc>,
) -> Result<Verification, CampaignError> {
    let target = node
        .deploy_target
        .as_ref()
        .ok_or_else(|| unsupported("deploy_target is required"))?;
    let sha = node
        .head_sha
        .as_ref()
        .filter(|sha| lower_hex(sha, 40))
        .ok_or_else(|| unsupported("a managed deploy check needs the full merge SHA"))?;
    let matching_wait = node
        .wait
        .as_ref()
        .is_some_and(|wait| wait.kind == WaitKind::Deploy && wait.reference == *sha);
    if node.phase != Some(NodePhase::DeployCheck)
        || node.status != NodeStatus::Blocked
        || !matching_wait
        || node.post_merge_hold.is_some()
        || !(1..=16).contains(&node.checks.len())
    {
        return Err(unsupported("invalid managed deploy-check plan"));
    }
    let deadline = node
        .due_at
        .filter(|due| *due > now)
        .ok_or_else(|| unsupported("managed deploy-check requires a future due_at"))?;
    let mut seen = BTreeSet::new();
    let mut checks = Vec::new();
    for check in &node.checks {
        let probe = check
            .probe
            .as_deref()
            .and_then(|value| Probe::from_check(check.kind, value))
            .filter(|probe| seen.insert(*probe))
            .ok_or_else(|| unsupported("unknown or duplicate managed deploy probe"))?;
        checks.push(Check {
            probe,
            due_h: check.due_h,
            deadline: None,
            receipt: None,
        });
    }
    Ok(Verification {
        attempt_id: Uuid::new_v4(),
        stage: Stage::Armed,
        merge_sha: sha.clone(),
        deploy_target: target.clone(),
        targets: targets.members(target)?,
        armed_at: now,
        deployment_deadline: deadline,
        checks,
        observation: None,
        claim: None,
        last_claimed_at: None,
    })
}

pub(super) fn plan(
    input: &CampaignInput,
    previous: Option<&Campaign>,
    targets: &Targets,
    now: DateTime<Utc>,
) -> Result<BTreeMap<String, Verification>, CampaignError> {
    let old = super::previous_nodes(previous);
    let incoming: BTreeMap<_, _> = input
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node))
        .collect();
    let outstanding: BTreeSet<_> = old
        .values()
        .filter(|node| {
            node.deploy_verification
                .as_ref()
                .is_some_and(Verification::outstanding)
        })
        .map(|node| node.input.id.as_str())
        .collect();
    for old in old.values() {
        let retained = incoming.get(old.input.id.as_str());
        if outstanding.contains(old.input.id.as_str()) && retained.is_none() {
            return Err(CampaignError::Conflict);
        }
        if let Some(next) = retained
            && old
                .input
                .dependencies
                .iter()
                .any(|dep| outstanding.contains(dep.as_str()) && !next.dependencies.contains(dep))
        {
            return Err(CampaignError::Conflict);
        }
    }
    let mut planned = BTreeMap::new();
    for node in &input.nodes {
        let previous_node = old.get(node.id.as_str()).copied();
        let previous_verification =
            previous_node.and_then(|node| node.deploy_verification.as_ref());
        let unchanged = previous_node.is_some_and(|old| {
            same_plan(&old.input, node)
                && old.input.phase == node.phase
                && old.input.status == node.status
                && old.input.wait == node.wait
                && old.input.due_at == node.due_at
        });
        let arming = node.deploy_target.is_some()
            && node.phase == Some(NodePhase::DeployCheck)
            && node.status == NodeStatus::Blocked;
        let next = match previous_verification {
            Some(before) if unchanged => Some(before.clone()),
            Some(before) if matches!(before.stage, Stage::Armed | Stage::Observed) => {
                return Err(CampaignError::Conflict);
            }
            Some(before) if arming => {
                if previous_node.is_none_or(|old| !old.input.same_issue(node)) {
                    return Err(CampaignError::Conflict);
                }
                let next = setup(node, targets, now)?;
                if before.observation.is_some() && next.merge_sha == before.merge_sha {
                    return Err(unsupported(
                        "re-arm needs a new merge SHA after an observed rollout",
                    ));
                }
                Some(next)
            }
            Some(before) => {
                let old = previous_node.ok_or(CampaignError::Conflict)?;
                if !same_plan(&old.input, node)
                    || (before.outstanding()
                        && matches!(node.status, NodeStatus::Completed | NodeStatus::Skipped))
                {
                    return Err(CampaignError::Conflict);
                }
                Some(before.clone())
            }
            None if node.deploy_target.is_some() => {
                if previous_node.is_some_and(|old| old.input.post_merge_hold.is_some()) {
                    return Err(CampaignError::Conflict);
                }
                Some(setup(node, targets, now)?)
            }
            None => {
                if node.checks.iter().any(|check| check.probe.is_some()) {
                    return Err(unsupported("a deploy probe needs deploy_target"));
                }
                None
            }
        };
        if let Some(next) = next {
            planned.insert(node.id.clone(), next);
        }
    }
    Ok(planned)
}

pub fn dependency_held(node: &Node) -> bool {
    node.deploy_verification
        .as_ref()
        .is_some_and(Verification::outstanding)
        || (node.input.phase == Some(NodePhase::DeployCheck)
            && !matches!(
                node.input.status,
                NodeStatus::Completed | NodeStatus::Skipped
            ))
}

async fn save(
    mut tx: Transaction<'_, Postgres>,
    stored: &mut StoredCampaign,
    now: DateTime<Utc>,
) -> Result<(), CampaignError> {
    let campaign = &mut stored.campaign;
    let revision = campaign.revision;
    campaign.revision = revision.checked_add(1).ok_or(CampaignError::Conflict)?;
    campaign.updated_at = now;
    store_revision(&mut tx, revision, stored).await?;
    tx.commit().await?;
    Ok(())
}

async fn save_claim_metadata(
    mut tx: Transaction<'_, Postgres>,
    stored: &StoredCampaign,
) -> Result<(), CampaignError> {
    let affected = sqlx::query("UPDATE campaigns SET document = $2 WHERE id = $1")
        .bind(&stored.campaign.id)
        .bind(Json(stored))
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if affected != 1 {
        return Err(CampaignError::Conflict);
    }
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize)]
pub struct Seen {
    pub accepted: usize,
    pub duplicate: bool,
    pub revision: i64,
}

pub fn candidates(campaign: &Campaign, rollout: &Rollout, now: DateTime<Utc>) -> BTreeSet<String> {
    campaign
        .nodes
        .iter()
        .filter_map(|node| node.deploy_verification.as_ref())
        .filter(|check| check.matches_candidate(rollout, now))
        .map(|check| check.merge_sha.clone())
        .collect()
}

pub fn duplicate(campaign: &Campaign, rollout: &Rollout) -> Result<Option<Seen>, CampaignError> {
    let mut duplicates = 0;
    for verification in campaign
        .nodes
        .iter()
        .filter_map(|node| node.deploy_verification.as_ref())
    {
        let Some(before) = &verification.observation else {
            continue;
        };
        if before.rollout.rollout_id == rollout.rollout_id {
            if before.rollout != *rollout {
                return Err(CampaignError::Conflict);
            }
            duplicates += 1;
        }
    }
    Ok((duplicates > 0).then_some(Seen {
        accepted: duplicates,
        duplicate: true,
        revision: campaign.revision,
    }))
}

pub async fn observe(
    pool: &PgPool,
    id: &str,
    observation: Observation,
    ancestors: &BTreeSet<String>,
    now: DateTime<Utc>,
) -> Result<Seen, CampaignError> {
    observation.rollout.validate(now)?;
    if observation.verified_at > now
        || observation.verified_at < observation.rollout.started_at
        || !Observation::matches_hosts(&observation.rollout, &observation.hosts)
    {
        return Err(CampaignError::Conflict);
    }
    let mut tx = pool.begin().await?;
    let mut stored = load_locked(&mut tx, id).await?;
    let campaign = &mut stored.campaign;
    if let Some(seen) = duplicate(campaign, &observation.rollout)? {
        return Ok(seen);
    }
    if campaign.status != CampaignStatus::Active {
        return Err(CampaignError::Conflict);
    }
    let mut changed = 0;
    for node in &mut campaign.nodes {
        let Some(check) = &mut node.deploy_verification else {
            continue;
        };
        if !check.matches_candidate(&observation.rollout, now)
            || !ancestors.contains(&check.merge_sha)
        {
            continue;
        }
        check.stage = Stage::Observed;
        for step in &mut check.checks {
            step.deadline = Some(observation.verified_at + Duration::hours(i64::from(step.due_h)));
        }
        check.observation = Some(observation.clone());
        project_remaining(node);
        node.updated_at = now;
        changed += 1;
    }
    if changed == 0 {
        return Err(CampaignError::Conflict);
    }
    save(tx, &mut stored, now).await?;
    Ok(Seen {
        accepted: changed,
        duplicate: false,
        revision: stored.campaign.revision,
    })
}

pub struct Work {
    pub campaign_id: String,
    pub node_id: String,
    pub attempt_id: Uuid,
    pub claim: Claim,
    pub observation: Observation,
    pub probes: Vec<Probe>,
}

pub async fn due_campaigns(
    pool: &PgPool,
    now: DateTime<Utc>,
) -> Result<Vec<String>, CampaignError> {
    let rows = sqlx::query_scalar(
        "SELECT campaign.id FROM campaigns campaign
         CROSS JOIN LATERAL jsonb_array_elements(campaign.document->'nodes') AS due(entry)
         WHERE campaign.document->>'status' = 'active'
           AND entry->'deploy_verification'->>'stage' IN ('armed', 'observed')
           AND ((entry->>'due_at')::timestamptz <= $1 OR
               (entry->'deploy_verification'->>'stage' = 'observed'
                AND COALESCE((entry->'deploy_verification'->'claim'->>'expires_at')::timestamptz,
                             '-infinity'::timestamptz) <= $1
                AND EXISTS (
                    SELECT 1 FROM jsonb_array_elements(entry->'deploy_verification'->'checks') check_row
                    WHERE check_row->>'probe' <> 'human' AND check_row->>'receipt' IS NULL
                )))
         GROUP BY campaign.id
         ORDER BY MIN(COALESCE((entry->'deploy_verification'->>'last_claimed_at')::timestamptz,
                               '-infinity'::timestamptz)), campaign.id LIMIT 4",
    )
    .bind(now)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

fn expired(check: &mut Verification, now: DateTime<Utc>) -> bool {
    let due = match check.stage {
        Stage::Armed => Some(check.deployment_deadline),
        Stage::Observed => check.next_deadline(),
        Stage::Passed | Stage::Repair | Stage::Expired => None,
    };
    if due.is_some_and(|due| now >= due) {
        check.stage = Stage::Expired;
        check.claim = None;
        return true;
    }
    false
}

pub async fn claim(
    pool: &PgPool,
    id: &str,
    now: DateTime<Utc>,
) -> Result<Option<Work>, CampaignError> {
    advance(pool, id, now, true).await
}

pub async fn expire(pool: &PgPool, id: &str, now: DateTime<Utc>) -> Result<(), CampaignError> {
    advance(pool, id, now, false).await.map(drop)
}

async fn advance(
    pool: &PgPool,
    id: &str,
    now: DateTime<Utc>,
    can_probe: bool,
) -> Result<Option<Work>, CampaignError> {
    let mut tx = pool.begin().await?;
    let mut stored = load_locked(&mut tx, id).await?;
    let campaign = &mut stored.campaign;
    let mut pending = None;
    let mut expired_any = false;
    if campaign.status != CampaignStatus::Active {
        return Ok(None);
    }
    let mut order: Vec<_> = campaign
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| {
            node.deploy_verification
                .as_ref()
                .map(|check| (check.last_claimed_at, index))
        })
        .collect();
    order.sort_unstable();
    for (_, index) in order {
        let node = &mut campaign.nodes[index];
        let Some(verification) = &mut node.deploy_verification else {
            continue;
        };
        if expired(verification, now) {
            node.updated_at = now;
            expired_any = true;
            continue;
        }
        if !can_probe
            || verification.stage != Stage::Observed
            || pending.is_some()
            || verification
                .claim
                .as_ref()
                .is_some_and(|claim| claim.expires_at > now)
        {
            continue;
        }
        let Some(observation) = &verification.observation else {
            continue;
        };
        let probes: Vec<_> = verification
            .checks
            .iter()
            .filter(|check| check.receipt.is_none() && check.probe != Probe::Human)
            .map(|check| check.probe)
            .collect();
        if probes.is_empty() {
            continue;
        }
        let claim = Claim {
            id: Uuid::new_v4(),
            expires_at: now + Duration::seconds(CLAIM_LEASE_SECONDS),
        };
        pending = Some(Work {
            campaign_id: id.to_owned(),
            node_id: node.input.id.clone(),
            attempt_id: verification.attempt_id,
            claim: claim.clone(),
            observation: observation.clone(),
            probes,
        });
        verification.claim = Some(claim);
        verification.last_claimed_at = Some(now);
    }
    if expired_any {
        save(tx, &mut stored, now).await?;
    } else if pending.is_some() {
        save_claim_metadata(tx, &stored).await?;
    }
    Ok(pending)
}

fn project_remaining(node: &mut Node) {
    let Some(check) = &node.deploy_verification else {
        return;
    };
    let mut pending = check.checks.iter().filter(|step| step.receipt.is_none());
    let awaiting_human = pending
        .next()
        .is_some_and(|step| step.probe == Probe::Human)
        && pending.next().is_none();
    node.input.status = if awaiting_human {
        NodeStatus::Blocked
    } else {
        NodeStatus::Running
    };
    node.input.wait = awaiting_human.then(|| super::NodeWait {
        kind: WaitKind::Human,
        reference: format!("deploy:{}/human", check.attempt_id),
    });
    node.input.due_at = check.next_deadline();
}

fn apply_verdict(node: &mut Node, now: DateTime<Utc>) {
    let Some(check) = &mut node.deploy_verification else {
        return;
    };
    if check.checks.iter().any(|step| {
        step.receipt
            .as_ref()
            .is_some_and(|receipt| receipt.verdict == Verdict::Failed)
    }) {
        check.stage = Stage::Repair;
        check.claim = None;
        let phase = Some(NodePhase::Repair);
        (node.phase_entered_at, node.attempts) = super::phase_transition(Some(node), phase, now);
        node.input.phase = phase;
        node.input.status = NodeStatus::Running;
        node.input.wait = None;
        node.input.due_at = None;
    } else if check.checks.iter().all(|step| step.receipt.is_some()) {
        check.stage = Stage::Passed;
        check.claim = None;
        node.input.status = NodeStatus::Completed;
        node.input.wait = None;
        node.input.due_at = None;
    } else {
        project_remaining(node);
    }
    node.updated_at = now;
}

pub async fn settle(
    pool: &PgPool,
    work: &Work,
    results: BTreeMap<Probe, CheckReceipt>,
    now: DateTime<Utc>,
) -> Result<Option<Campaign>, CampaignError> {
    if results
        .iter()
        .any(|(probe, receipt)| !work.probes.contains(probe) || !valid_receipt(receipt))
    {
        return Err(unsupported("invalid deploy-check result"));
    }
    let mut tx = pool.begin().await?;
    let mut stored = load_locked(&mut tx, &work.campaign_id).await?;
    let campaign = &mut stored.campaign;
    if campaign.status != CampaignStatus::Active {
        return Err(CampaignError::Conflict);
    }
    let node = campaign
        .nodes
        .iter_mut()
        .find(|node| node.input.id == work.node_id)
        .ok_or(CampaignError::NotFound)?;
    let check = node
        .deploy_verification
        .as_mut()
        .ok_or(CampaignError::Conflict)?;
    if check.attempt_id != work.attempt_id
        || check.observation.as_ref() != Some(&work.observation)
        || check.stage != Stage::Observed
        || check.claim.as_ref() != Some(&work.claim)
        || now >= work.claim.expires_at
        || check.next_deadline().is_none_or(|due| now >= due)
    {
        return Err(CampaignError::Conflict);
    }
    if results.keys().any(|probe| {
        !check
            .checks
            .iter()
            .any(|step| step.probe == *probe && step.receipt.is_none())
    }) {
        return Err(CampaignError::Conflict);
    }
    check.claim = None;
    if results.is_empty() {
        save_claim_metadata(tx, &stored).await?;
        return Ok(None);
    }
    for step in &mut check.checks {
        if let Some(receipt) = results.get(&step.probe) {
            step.receipt = Some(receipt.clone());
        }
    }
    apply_verdict(node, now);
    save(tx, &mut stored, now).await?;
    Ok(Some(stored.campaign))
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HumanResult {
    pub node_id: String,
    pub attempt_id: Uuid,
    pub probe: Probe,
    pub verdict: Verdict,
    pub evidence_ref: String,
}

pub async fn settle_human(
    pool: &PgPool,
    id: &str,
    result: &HumanResult,
    verified_observation: &Observation,
    now: DateTime<Utc>,
) -> Result<Seen, CampaignError> {
    let receipt = CheckReceipt {
        verdict: result.verdict,
        evidence_ref: result.evidence_ref.clone(),
    };
    if result.probe != Probe::Human || !valid_receipt(&receipt) {
        return Err(unsupported("invalid human deploy evidence"));
    }
    let mut tx = pool.begin().await?;
    let mut stored = load_locked(&mut tx, id).await?;
    let campaign = &mut stored.campaign;
    if campaign.status != CampaignStatus::Active {
        return Err(CampaignError::Conflict);
    }
    let node = campaign
        .nodes
        .iter_mut()
        .find(|node| node.input.id == result.node_id)
        .ok_or(CampaignError::NotFound)?;
    let verification = node
        .deploy_verification
        .as_mut()
        .ok_or(CampaignError::Conflict)?;
    if verification.attempt_id != result.attempt_id
        || verification.observation.as_ref() != Some(verified_observation)
    {
        return Err(CampaignError::Conflict);
    }
    let deadline = verification.next_deadline();
    let step = verification
        .checks
        .iter_mut()
        .find(|step| step.probe == Probe::Human)
        .ok_or(CampaignError::Conflict)?;
    if let Some(before) = &step.receipt {
        return if before == &receipt {
            Ok(Seen {
                accepted: 1,
                duplicate: true,
                revision: campaign.revision,
            })
        } else {
            Err(CampaignError::Conflict)
        };
    }
    if verification.stage != Stage::Observed || deadline.is_none_or(|due| now >= due) {
        return Err(CampaignError::Conflict);
    }
    step.receipt = Some(receipt);
    apply_verdict(node, now);
    save(tx, &mut stored, now).await?;
    Ok(Seen {
        accepted: 1,
        duplicate: false,
        revision: stored.campaign.revision,
    })
}
