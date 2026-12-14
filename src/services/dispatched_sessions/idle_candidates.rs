//! Idle cleanup selection and read-only host checks on each row's current owner.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::time::{Instant, timeout_at};

use crate::app_state::AppState;
use crate::config::session_hosts::idle_cleanup_threshold;
use crate::db::dispatched_sessions::hosted_execution::{CleanupRow, load_idle_cleanup_rows_pg};
use crate::services::cluster::node_registry::list_worker_nodes;
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, enforce_receiver_fence, is_forwarded_request,
    resolve_forward_target, trusted_request,
};
use crate::services::tmux_turn_liveness::cleanup_host::{
    HostedIdlePort, eligible_hosted_pg, idle_cleanup_support,
};

use super::tmux_cleanup::kill_tmux_with_context;

const PAGE_KEYS: usize = 64;
const ENDPOINT: &str = "/api/sessions/idle-cleanup-candidates";
type DecisionMap = BTreeMap<String, Decision>;
type PageRows = Vec<(CleanupRow, Option<String>)>;
type Error = (StatusCode, Json<serde_json::Value>);

#[derive(Serialize, Deserialize)]
pub struct CandidatePage {
    keys: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct CandidateReply {
    decisions: DecisionMap,
}

#[derive(Serialize, Deserialize)]
struct Decision {
    supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

impl Decision {
    fn refused(reason: &str) -> Self {
        Self {
            supported: false,
            reason: Some(reason.to_owned()),
        }
    }

    fn for_row(row: &CleanupRow, eligible: &[i64]) -> Self {
        match idle_cleanup_support(row) {
            Ok(()) if !row.is_legacy() && !eligible.contains(&row.id) => {
                Self::refused("session_occupied_or_recent")
            }
            Ok(()) => Self {
                supported: true,
                reason: None,
            },
            Err(refusal) => Self::refused(refusal.candidate_reason()),
        }
    }
}

pub async fn idle_cleanup_candidates<R>(
    State(state): State<AppState<R>>,
    headers: HeaderMap,
    Json(page): Json<CandidatePage>,
) -> Result<Json<CandidateReply>, Error> {
    if page.keys.len() > PAGE_KEYS || page.keys.iter().any(|key| key.trim().is_empty()) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": "invalid candidate page"})),
        ));
    }
    let Some(pool) = state.pg_pool_ref() else {
        return Err(unavailable("postgres pool unavailable"));
    };
    classify_page(&ForwardCallerContext::from(&state), pool, &headers, page).await
}

async fn classify_page(
    context: &ForwardCallerContext,
    pool: &PgPool,
    headers: &HeaderMap,
    page: CandidatePage,
) -> Result<Json<CandidateReply>, Error> {
    let rows = load_idle_cleanup_rows_pg(pool, &page.keys)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "idle cleanup candidate rows unavailable");
            unavailable("candidate rows unavailable")
        })?;
    let mut decisions: DecisionMap = page
        .keys
        .into_iter()
        .map(|key| (key, Decision::refused("host_row_missing_or_conflict")))
        .collect();
    if is_forwarded_request(headers) {
        decisions.extend(
            local_decisions(pool, rows, headers, context.cluster_instance_id.as_deref()).await,
        );
        return Ok(Json(CandidateReply { decisions }));
    }

    let mut groups = BTreeMap::<Option<String>, PageRows>::new();
    for (row, owner) in rows {
        if let Some(key) = &row.session_key {
            decisions.insert(key.clone(), Decision::refused("host_owner_unavailable"));
        }
        let group = owner
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        groups
            .entry(group.map(str::to_owned))
            .or_default()
            .push((row, owner));
    }
    let local_id = context.cluster_instance_id.as_deref();
    let mut remote = BTreeMap::new();
    for (owner, rows) in groups {
        if owner.as_deref().is_none()
            || local_id.is_none()
            || owner.as_deref() == local_id.map(str::trim)
        {
            decisions.extend(local_decisions(pool, rows, headers, local_id).await);
        } else {
            remote.insert(owner, rows);
        }
    }
    // A slow owner must leave time for the eligible rows on healthy owners.
    let deadline = tokio::time::sleep(Duration::from_secs(2));
    tokio::pin!(deadline);
    let pending = stream::iter(remote)
        .map(|(owner, rows)| remote_decisions(context, pool, owner, rows))
        .buffer_unordered(8);
    tokio::pin!(pending);
    loop {
        tokio::select! {
            biased;
            answer = pending.next() => match answer {
                Some(Some(answer)) => decisions.extend(answer),
                Some(None) => {},
                None => break,
            },
            () = &mut deadline => break,
        }
    }
    Ok(Json(CandidateReply { decisions }))
}

async fn local_decisions(
    pool: &PgPool,
    rows: PageRows,
    headers: &HeaderMap,
    local_id: Option<&str>,
) -> DecisionMap {
    let ids = rows
        .iter()
        .filter(|(row, _)| !row.is_legacy())
        .map(|(row, _)| row.id)
        .collect::<Vec<_>>();
    let eligible = eligible_hosted_pg(pool, &ids, idle_cleanup_threshold().minutes()).await;
    rows.into_iter()
        .filter_map(|(row, owner)| {
            let decision = if enforce_receiver_fence(headers, owner.as_deref(), local_id).is_ok() {
                Decision::for_row(&row, &eligible)
            } else {
                Decision::refused("session_forward_owner_conflict")
            };
            row.session_key.map(|key| (key, decision))
        })
        .collect()
}

async fn remote_decisions(
    context: &ForwardCallerContext,
    pool: &sqlx::PgPool,
    owner: Option<String>,
    rows: PageRows,
) -> Option<DecisionMap> {
    let ForwardResolution::Forward(target) =
        resolve_forward_target(context, owner.as_deref(), pool).await
    else {
        return None;
    };
    let page = CandidatePage {
        keys: rows
            .into_iter()
            .filter_map(|(row, _)| row.session_key)
            .collect(),
    };
    let request = trusted_request(context, &target, reqwest::Method::POST, ENDPOINT).ok()?;
    let mut reply = request
        .json(&page)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json::<CandidateReply>()
        .await
        .ok()?;
    Some(
        page.keys
            .into_iter()
            .filter_map(|key| reply.decisions.remove(&key).map(|decision| (key, decision)))
            .collect(),
    )
}

fn unavailable(message: &str) -> Error {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(serde_json::json!({"error": message})),
    )
}

const SUPPORTED_LIMIT: usize = 50;
const KILL_LIMIT: usize = 3;

type Cursor = (chrono::DateTime<chrono::Utc>, i64);

#[derive(Default)]
pub struct IdleCleanupScan {
    after: Option<Cursor>,
    hosted: Option<Arc<dyn HostedIdlePort>>,
}

impl IdleCleanupScan {
    pub fn set_hosted_port<R: HostedIdlePort + 'static>(&mut self, registry: Option<Arc<R>>) {
        self.hosted = registry.map(|port| port as Arc<dyn HostedIdlePort>);
    }

    pub async fn tick(&mut self, context: &ForwardCallerContext, work_time: Duration) {
        let Some(pool) = context.pg_pool.as_ref() else {
            return;
        };
        let deadline = Instant::now() + work_time;
        match timeout_at(deadline, self.scan(context, pool, deadline)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(%error, "[idle-kill] native scan failed"),
            Err(_) => self.log_deadline(),
        }
    }

    fn log_deadline(&self) {
        tracing::warn!(
            resuming = self.after.is_some(),
            "[idle-kill] native deadline reached"
        );
    }

    async fn scan(
        &mut self,
        context: &ForwardCallerContext,
        pool: &PgPool,
        deadline: Instant,
    ) -> Result<(), String> {
        let local_id = context
            .cluster_instance_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let owners = eligible_owners(context, pool, local_id).await?;
        let minimum_idle_minutes = idle_cleanup_threshold().minutes();
        let headers = HeaderMap::new();
        let mut checked = 0;
        let mut kill_attempts = 0;

        loop {
            let page =
                read_scan_page(pool, minimum_idle_minutes, local_id, &owners, self.after).await?;
            if page.is_empty() {
                self.after = None;
                return Ok(());
            }
            let keys = page.iter().map(|(key, _, _)| key.clone()).collect();
            let Json(reply) = classify_page(context, pool, &headers, CandidatePage { keys })
                .await
                .map_err(|(_, Json(body))| body.to_string())?;
            let last_page = page.len() < PAGE_KEYS;
            for (key, seen, id) in page {
                if Instant::now() >= deadline {
                    self.log_deadline();
                    return Ok(());
                }
                self.after = Some((seen, id));
                let Some(decision) = reply.decisions.get(&key) else {
                    continue;
                };
                if !decision.supported {
                    tracing::debug!(session_key = %key, reason = ?decision.reason, "[idle-kill] candidate preserved");
                    continue;
                }
                checked += 1;
                // Let the executing owner finish an admitted request even if this scan times out.
                // Its rechecks and cleanup remain the same ones used for HTTP requests.
                let elapsed_seconds = (chrono::Utc::now() - seen).num_seconds().max(0) as u64;
                let idle_minutes = ((elapsed_seconds + 30) / 60).max(minimum_idle_minutes);
                let (unit_minutes, unit) = if idle_minutes >= 1_440 {
                    (1_440, "일")
                } else if idle_minutes >= 60 {
                    (60, "시간")
                } else {
                    (1, "분")
                };
                let idle_duration = idle_minutes.saturating_add(unit_minutes / 2) / unit_minutes;
                let reason = format!("idle {idle_duration}{unit} 초과 — 자동 정리");
                let request_context = context.clone();
                let hosted = self.hosted.clone();
                let attempted = tokio::spawn(async move {
                    let (status, Json(body)) = kill_tmux_with_context(
                        &request_context,
                        hosted.as_deref(),
                        &HeaderMap::new(),
                        &key,
                        &reason,
                        Some(minimum_idle_minutes),
                    )
                    .await;
                    count_kill_attempt(&key, status, &body)
                })
                .await
                .map_err(|error| error.to_string())?;

                if attempted {
                    kill_attempts += 1;
                }
                if checked == SUPPORTED_LIMIT || kill_attempts == KILL_LIMIT {
                    return Ok(());
                }
            }
            if last_page {
                self.after = None;
                return Ok(());
            }
        }
    }
}

async fn eligible_owners(
    context: &ForwardCallerContext,
    pool: &PgPool,
    local_id: Option<&str>,
) -> Result<Vec<String>, String> {
    let Some(local_id) = local_id else {
        return Ok(Vec::new());
    };
    let cluster = &context.config.cluster;
    let nodes = list_worker_nodes(pool, cluster.lease_ttl_secs).await?;
    let mut owners = vec![local_id.to_owned()];
    owners.extend(nodes.iter().filter_map(|node| {
        let owner = node["instance_id"].as_str()?;
        let configured = cluster
            .nodes
            .get(owner)?
            .trusted_forward_origin
            .as_deref()?;
        (!configured.trim().is_empty() && node["status"].as_str() == Some("online"))
            .then(|| owner.to_owned())
    }));
    Ok(owners)
}

// A raw page only bounds owner classification work. Its refused rows consume no
// supported-candidate or kill slots, so scanning can continue beyond that page.
async fn read_scan_page(
    pool: &PgPool,
    minimum_idle_minutes: u64,
    local_id: Option<&str>,
    owners: &[String],
    after: Option<Cursor>,
) -> Result<Vec<(String, chrono::DateTime<chrono::Utc>, i64)>, String> {
    sqlx::query_as(
        "SELECT s.session_key, latest.seen, s.id
           FROM sessions s
           CROSS JOIN LATERAL (SELECT COALESCE(s.last_heartbeat, s.created_at) AS seen) latest
          WHERE s.status = 'idle'
            AND s.provider IN ('claude', 'codex')
            AND s.active_dispatch_id IS NULL
            AND (s.hosted_execution IS NULL OR s.hosted_execution->>'state' = 'bound')
            AND s.thread_channel_id IS NULL
            AND NULLIF(BTRIM(s.session_key), '') IS NOT NULL
            AND BTRIM(s.session_key) !~ '-t[0-9]{15,}(-dev)?$'
            AND EXTRACT(EPOCH FROM latest.seen) < EXTRACT(EPOCH FROM NOW()) - $1::text::numeric * 60
            AND ($2::text IS NULL OR NULLIF(BTRIM(s.instance_id), '') IS NULL
                 OR BTRIM(s.instance_id) = ANY($3::text[]))
            AND ($4::timestamptz IS NULL OR (latest.seen, s.id) > ($4, $5))
          ORDER BY latest.seen, s.id
          LIMIT $6",
    )
    .bind(minimum_idle_minutes.to_string())
    .bind(local_id)
    .bind(owners)
    .bind(after.map(|(seen, _)| seen))
    .bind(after.map(|(_, id)| id))
    .bind(PAGE_KEYS as i64)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())
}

fn count_kill_attempt(key: &str, status: StatusCode, body: &serde_json::Value) -> bool {
    if !status.is_success() || body["ok"].as_bool() != Some(true) {
        tracing::warn!(session_key = key, %status, error = %body, "[idle-kill] owner cleanup request failed");
        return false;
    }
    if body["tmux_killed"].as_bool() == Some(true)
        || body["hosted_terminated"].as_bool() == Some(true)
    {
        tracing::info!(
            session_key = key,
            "[idle-kill] native tick killed idle session"
        );
        return true;
    }
    if body["tmux_was_alive"].as_bool() == Some(true)
        && [
            "skipped_provider_activity_guard",
            "skipped_live_activity_guard",
            "skipped_active_dispatch_guard",
        ]
        .iter()
        .all(|guard| body[guard].as_bool() != Some(true))
    {
        tracing::error!(session_key = key, "[idle-kill] live session kill failed");
        return true;
    }
    false
}
