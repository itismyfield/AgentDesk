use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};

use super::{
    Campaign, CampaignError, CampaignStatus, NODE_REARM_THRESHOLD, NODE_WARN_THRESHOLD, NodeStatus,
    StoredCampaign, WaitKind, load_locked, store_revision,
};

const LAND_RETENTION: Duration = Duration::hours(24);

fn pr_number(raw: Option<&str>) -> Option<u64> {
    let url = url::Url::parse(raw?).ok()?;
    let mut segments = url.path_segments()?.skip(2);
    if segments.next()? != "pull" {
        return None;
    }
    segments.next()?.parse().ok().filter(|number| *number > 0)
}

impl Campaign {
    pub(super) fn prune_land_nodes(&mut self, now: DateTime<Utc>) -> Vec<Value> {
        if self.status != CampaignStatus::Active {
            return Vec::new();
        }
        let mut eligible: HashSet<_> = self
            .nodes
            .iter()
            .filter(|n| {
                (n.input.id.starts_with("land-") || n.input.id.starts_with("dc-"))
                    && matches!(n.input.status, NodeStatus::Completed | NodeStatus::Skipped)
                    && n.updated_at < now - LAND_RETENTION
                    && !n
                        .deploy_verification
                        .as_ref()
                        .is_some_and(|v| v.outstanding())
            })
            .map(|n| n.input.id.clone())
            .collect();
        if eligible.is_empty() {
            return Vec::new();
        }
        for node in &self.nodes {
            for dep in &node.input.dependencies {
                eligible.remove(dep);
            }
            for wait in node
                .input
                .wait
                .iter()
                .chain(node.auto_closed_from.as_ref().and_then(|a| a.wait.as_ref()))
            {
                if wait.kind == WaitKind::Node {
                    eligible.remove(&wait.reference);
                }
            }
        }
        let mut pruned = Vec::with_capacity(eligible.len());
        self.nodes.retain(|n| {
            if !eligible.contains(&n.input.id) {
                return true;
            }
            pruned.push(
                json!({"id": n.input.id, "status": n.input.status, "completed_at": n.updated_at,
                "pr_number": pr_number(n.input.pr_url.as_deref())}),
            );
            false
        });
        pruned
    }
}

impl StoredCampaign {
    pub(super) fn prepare(campaign: Campaign, previous: Option<DateTime<Utc>>) -> (Self, bool) {
        let mut stored = Self {
            campaign,
            node_limit_warned_at: previous,
        };
        stored.rearm_warning();
        let warn = stored.campaign.nodes.len() >= NODE_WARN_THRESHOLD
            && stored.node_limit_warned_at.is_none();
        if warn {
            stored.node_limit_warned_at = Some(stored.campaign.updated_at);
        }
        (stored, warn)
    }

    fn rearm_warning(&mut self) {
        if self.campaign.nodes.len() < NODE_REARM_THRESHOLD {
            self.node_limit_warned_at = None;
        }
    }

    pub(super) async fn commit_with_pruned(
        &self,
        mut tx: Transaction<'_, Postgres>,
        expected_revision: i64,
        pruned: Vec<Value>,
    ) -> Result<(), CampaignError> {
        let count = pruned.len();
        store_revision(&mut tx, expected_revision, self).await?;
        if count > 0 {
            sqlx::query("INSERT INTO observability_events (event_type, status, payload_json)
                VALUES ('campaign_land_nodes_pruned', 'warn', $1)")
                .bind(json!({"campaign_id": self.campaign.id, "revision": self.campaign.revision, "nodes": pruned}))
                .execute(&mut *tx).await?;
        }
        tx.commit().await?;
        if count > 0 {
            tracing::warn!(campaign_id = %self.campaign.id, revision = self.campaign.revision, count, "campaign_land_nodes_pruned");
        }
        Ok(())
    }
}

pub async fn sweep(pool: &PgPool) -> Result<(), CampaignError> {
    let now = Utc::now();
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM campaigns WHERE document->>'status' = 'active' AND EXISTS (
           SELECT 1 FROM jsonb_array_elements(document->'nodes') n
           WHERE (n->>'id' LIKE 'land-%' OR n->>'id' LIKE 'dc-%') AND n->>'status' IN ('completed', 'skipped')
           AND (n->>'updated_at')::timestamptz < $1) ORDER BY id",
    )
    .bind(now - LAND_RETENTION)
    .fetch_all(pool)
    .await?;
    for id in ids {
        let mut tx = pool.begin().await?;
        let mut stored = match load_locked(&mut tx, &id).await {
            Err(CampaignError::NotFound) => continue,
            result => result?,
        };
        let pruned = stored.campaign.prune_land_nodes(now);
        if !pruned.is_empty() {
            let revision = stored.campaign.revision;
            stored.campaign.revision = revision.checked_add(1).ok_or(CampaignError::Conflict)?;
            stored.campaign.updated_at = Utc::now();
            stored.rearm_warning();
            stored.commit_with_pruned(tx, revision, pruned).await?;
        }
    }
    Ok(())
}
