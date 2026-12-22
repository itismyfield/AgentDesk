use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use tokio::time::{Instant, timeout_at};

use crate::app_state::AppState;
use crate::config::session_hosts::{idle_cleanup_threshold, local_node};
use crate::db::dispatched_sessions as dispatched_sessions_db;
use crate::db::dispatched_sessions::hosted_execution::{
    CleanupRow, idle_cleanup_channel_scope, load_idle_cleanup_rows_pg,
};
use crate::services::cluster::node_registry::list_worker_nodes;
use crate::services::session_forwarding::{
    ForwardCallerContext, ForwardResolution, enforce_receiver_fence, is_forwarded_request,
    resolve_forward_target, trusted_request,
};
use crate::services::session_host::herdr_host::{
    HostedIdlePolicy, HostedIdlePort, confirm_idle_cleanup_key_pg, eligible_hosted_pg,
    idle_cleanup_support,
};
use crate::services::session_host::operation_policy::terminate_enabled;

use super::{now_unix_nanos, resolve_forwarded_session};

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
        match idle_cleanup_support(row, HOSTED_IDLE_POLICY.local_owner_enabled) {
            Ok(()) if row.is_legacy() || !eligible.contains(&row.id) => {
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

const HOSTED_IDLE_POLICY: HostedIdlePolicy = HostedIdlePolicy {
    local_owner_enabled: |node| terminate_enabled() && local_node().as_deref() == Some(node),
    minimum_idle_minutes: || idle_cleanup_threshold().minutes(),
};

pub async fn cleanup_idle_session_impl<R: HostedIdlePort>(
    state: &AppState<R>,
    headers: &HeaderMap,
    session_key: &str,
    reason: &str,
    minimum_idle_minutes: Option<u64>,
) -> (StatusCode, Json<serde_json::Value>) {
    cleanup_with_context(
        &ForwardCallerContext::from(state),
        state
            .health_registry
            .as_deref()
            .map(|port| port as &dyn HostedIdlePort),
        headers,
        session_key,
        reason,
        minimum_idle_minutes,
    )
    .await
}

async fn cleanup_with_context(
    forward_context: &ForwardCallerContext,
    hosted: Option<&dyn HostedIdlePort>,
    headers: &HeaderMap,
    session_key: &str,
    reason: &str,
    minimum_idle_minutes: Option<u64>,
) -> (StatusCode, Json<serde_json::Value>) {
    let Some(pool) = forward_context.pg_pool.as_ref() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "postgres pool unavailable"})),
        );
    };
    let (current_key, session) =
        match dispatched_sessions_db::termination::load_force_kill_session_pg(pool, session_key)
            .await
        {
            Ok(Some(selected)) => selected,
            Ok(None) => {
                return (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error": "session not found"})),
                );
            }
            Err(error) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": error})),
                );
            }
        };
    let primary = current_key == session_key;
    let session_key = current_key.as_str();
    let (active_dispatch_id, _, runtime_channel_id, _, owner_instance_id) = session;
    match resolve_forwarded_session(forward_context, headers, owner_instance_id.as_deref(), pool)
        .await
    {
        Ok(ForwardResolution::Forward(target)) => {
            return crate::services::session_forwarding::forward_idle_cleanup(
                forward_context,
                &target,
                session_key,
                reason,
                minimum_idle_minutes,
            )
            .await;
        }
        Ok(_) => {}
        Err(reply) => return reply,
    }
    let channel = runtime_channel_id.as_deref().unwrap_or(session_key);
    let preserve = |reason| preserved(pool, session_key, channel, reason);
    let hosted_threshold = Some(minimum_idle_minutes.unwrap_or_default())
        .filter(|_| primary && active_dispatch_id.is_none());
    let Some(hosted_threshold) = hosted_threshold else {
        return preserve("session_occupied_or_recent").await;
    };
    let guard = match confirm_idle_cleanup_key_pg(
        pool,
        session_key,
        Some(hosted_threshold),
        HOSTED_IDLE_POLICY,
    )
    .await
    {
        Ok(Some(guard))
            if runtime_channel_id
                .as_deref()
                .is_none_or(|id| id == guard.channel_id()) =>
        {
            guard
        }
        Ok(Some(_)) => return preserve("host_row_conflict").await,
        Ok(None) => return preserve("unsupported_host").await,
        Err(refusal) => return preserve(refusal.candidate_reason()).await,
    };
    let Some(port) = hosted else {
        return preserve("idle_runtime_unavailable").await;
    };
    if let Err(reason) = port
        .terminate_idle(pool.clone(), current_key.clone(), guard)
        .await
    {
        return preserve(reason).await;
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "hosted_terminated": true,
            "session_row_disconnected": true,
            "session_row_preserved": true,
        })),
    )
}

async fn preserved(
    pool: &PgPool,
    session_key: &str,
    channel: &str,
    reason: &'static str,
) -> (StatusCode, Json<serde_json::Value>) {
    let last_seen = dispatched_sessions_db::session_last_seen_unix_nanos_pg(pool, session_key)
        .await
        .unwrap_or(0);
    crate::services::observability::record_idle_cleanup_preserved(
        session_key,
        channel,
        reason,
        runtime_activity_age_minutes(last_seen, now_unix_nanos()),
    );
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "session_row_preserved": true,
            "preserved_reason": reason,
        })),
    )
}

pub(super) fn runtime_activity_age_minutes(
    runtime_activity_nanos: i64,
    now_nanos: i64,
) -> Option<u64> {
    if runtime_activity_nanos <= 0 {
        return None;
    }
    if now_nanos <= runtime_activity_nanos {
        return Some(0);
    }
    Some(((now_nanos - runtime_activity_nanos) / 60_000_000_000) as u64)
}

const SUPPORTED_LIMIT: usize = 50;
const KILL_LIMIT: usize = 3;

type Cursor = (chrono::DateTime<chrono::Utc>, i64);

const PROMPT_RETRIES: u32 = 4;
const FIRST_DELAY: Duration = Duration::from_secs(10 * 60);
const MAX_DELAY: Duration = Duration::from_secs(60 * 60);

struct Refused {
    seen: chrono::DateTime<chrono::Utc>,
    count: u32,
    until: Instant,
}

#[derive(Default)]
struct Refusals(HashMap<String, Refused>);

impl Refusals {
    fn waits(&self, key: &str, seen: chrono::DateTime<chrono::Utc>, now: Instant) -> bool {
        self.0
            .get(key)
            .is_some_and(|last| last.seen == seen && now < last.until)
    }

    fn note(&mut self, key: &str, seen: chrono::DateTime<chrono::Utc>, now: Instant) {
        self.0.retain(|_, last| now < last.until + 2 * MAX_DELAY);
        let last = self.0.get(key).filter(|last| last.seen == seen);
        let count = last.map_or(0, |last| last.count).saturating_add(1);
        let until = match count.checked_sub(PROMPT_RETRIES + 1) {
            None => now,
            Some(step) => now + (FIRST_DELAY * 2_u32.pow(step.min(3))).min(MAX_DELAY),
        };
        self.0
            .insert(key.to_owned(), Refused { seen, count, until });
    }
}

#[derive(Default)]
pub struct IdleCleanupScan {
    refusals: Refusals,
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
                if self.refusals.waits(&key, seen, Instant::now()) {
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
                let session = key.clone();
                let (attempted, refused) = tokio::spawn(async move {
                    let (status, Json(body)) = cleanup_with_context(
                        &request_context,
                        hosted.as_deref(),
                        &HeaderMap::new(),
                        &key,
                        &reason,
                        Some(minimum_idle_minutes),
                    )
                    .await;
                    let refused = body["preserved_reason"] == "idle_terminate_refused";
                    (count_kill_attempt(&key, status, &body), refused)
                })
                .await
                .map_err(|error| error.to_string())?;
                if refused {
                    self.refusals.note(&session, seen, Instant::now());
                }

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
    let query = format!(
        "SELECT s.session_key, latest.seen, s.id
           FROM sessions s
           CROSS JOIN LATERAL (SELECT COALESCE(s.last_heartbeat, s.created_at) AS seen) latest
          WHERE s.status = 'idle'
            AND s.provider IN ('claude', 'codex')
            AND s.active_dispatch_id IS NULL
            AND s.hosted_execution->>'state' = 'bound'
            AND NULLIF(BTRIM(s.session_key), '') IS NOT NULL
            AND {}
            AND EXTRACT(EPOCH FROM latest.seen) < EXTRACT(EPOCH FROM NOW()) - $1::text::numeric * 60
            AND ($2::text IS NULL OR NULLIF(BTRIM(s.instance_id), '') IS NULL
                 OR BTRIM(s.instance_id) = ANY($3::text[]))
            AND ($4::timestamptz IS NULL OR (latest.seen, s.id) > ($4, $5))
          ORDER BY latest.seen, s.id
          LIMIT $6",
        idle_cleanup_channel_scope(),
    );
    sqlx::query_as(sqlx::AssertSqlSafe(query))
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
    if body["hosted_terminated"].as_bool() == Some(true) {
        tracing::info!(
            session_key = key,
            "[idle-kill] native tick killed idle session"
        );
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::runtime_activity_age_minutes;

    #[test]
    fn runtime_activity_age_minutes_uses_observed_last_seen() {
        let minute = 60_000_000_000i64;
        assert_eq!(
            runtime_activity_age_minutes(100 * minute, 465 * minute),
            Some(365)
        );
        assert_eq!(runtime_activity_age_minutes(0, 465 * minute), None);
        assert_eq!(
            runtime_activity_age_minutes(465 * minute, 465 * minute),
            Some(0)
        );
        assert_eq!(
            runtime_activity_age_minutes(466 * minute, 465 * minute),
            Some(0)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_refused_again_and_again_is_retried_less_often_until_it_is_used() {
        let mut refusals = Refusals::default();
        let (seen, start) = (chrono::Utc::now(), Instant::now());
        let minute = Duration::from_secs(60);
        let mut now = start;
        let mut waits = Vec::new();
        for _ in 0..9 {
            refusals.note("session", seen, now);
            let wait = (0..=60)
                .find(|wait| !refusals.waits("session", seen, now + minute * *wait))
                .unwrap();
            waits.push(wait);
            now += minute * wait.max(5);
        }
        assert_eq!(waits, [0, 0, 0, 0, 10, 20, 40, 60, 60]);
        refusals.note("session", seen, now);
        assert!(refusals.waits("session", seen, now));
        assert!(!refusals.waits("other", seen, now));
        assert!(!refusals.waits("session", seen + chrono::Duration::seconds(1), now));
    }
}
