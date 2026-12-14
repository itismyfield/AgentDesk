use crate::logging::intake_stage::{self, Span};
use crate::services::discord::adk_session;
use crate::services::discord::mailbox_finish::mailbox_clear_channel_without_spawn;
use crate::services::discord::session_runtime::cleanup_git_worktree;
use crate::services::discord::{
    SESSION_CLEANUP_INTERVAL, SESSION_MAX_IDLE, SharedData, saturating_decrement_global_active,
};
use poise::serenity_prelude::{self as serenity, ButtonKind, ChannelId, MessageId};
use sqlx::PgPool;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IdleSessionWatcherCleanup {
    ExpireSession,
    DeferToTmuxLiveness,
}

fn idle_session_watcher_cleanup(has_watcher: bool) -> IdleSessionWatcherCleanup {
    if has_watcher {
        IdleSessionWatcherCleanup::DeferToTmuxLiveness
    } else {
        IdleSessionWatcherCleanup::ExpireSession
    }
}

/// Periodically clean up idle sessions and their associated data.
/// Called from handle_event; uses a static Mutex to track the last cleanup time.
///
/// 호출부는 `router/intake_gate.rs` 하나뿐이고, 그 파일의 `use super::super::*`
/// 가 부모 `mod.rs` 의 재수출 바인딩을 집어간다. 따라서 `mod.rs` 쪽 `use` 는
/// 그 파일 안에서 호출되지 않더라도 load-bearing 이다 — 제거하면 호출부가
/// 이름을 해석하지 못한다.
pub async fn maybe_cleanup_sessions(shared: &Arc<SharedData>) {
    use std::sync::OnceLock;
    static LAST_CLEANUP: OnceLock<tokio::sync::Mutex<tokio::time::Instant>> = OnceLock::new();
    let last = LAST_CLEANUP.get_or_init(|| tokio::sync::Mutex::new(tokio::time::Instant::now()));
    let mut last_guard = intake_stage::lock_wait("maintenance_timer_lock", last.lock()).await;
    if last_guard.elapsed() < SESSION_CLEANUP_INTERVAL {
        return;
    }
    **last_guard = tokio::time::Instant::now();
    drop(last_guard);
    cleanup_expired_sessions(shared).await;
}

pub async fn cleanup_expired_sessions(shared: &Arc<SharedData>) {
    struct ExpiredSessionCleanup {
        channel_id: ChannelId,
        channel_name: Option<String>,
        session_key: Option<String>,
    }

    let provider = shared.settings.read().await.provider.clone();
    let scan = Span::current("maintenance_scan");
    let expired: Vec<ExpiredSessionCleanup> = {
        let data = intake_stage::lock_wait("maintenance_scan_lock", shared.core.lock()).await;
        let now = tokio::time::Instant::now();
        data.sessions
            .iter()
            .filter(|(channel_id, s)| {
                now.duration_since(s.last_active) > SESSION_MAX_IDLE
                    && matches!(
                        idle_session_watcher_cleanup(shared.tmux_watchers.contains_key(channel_id)),
                        IdleSessionWatcherCleanup::ExpireSession
                    )
            })
            .map(|(ch, s)| ExpiredSessionCleanup {
                channel_id: *ch,
                channel_name: s.channel_name.clone(),
                session_key: None,
            })
            .collect()
    };
    scan.finish(if expired.is_empty() {
        "none"
    } else {
        "candidates"
    });
    let probe = Span::current("maintenance_probe");
    let mut safe_expired = Vec::new();
    for mut candidate in expired {
        // A Herdr-configured channel keeps its session, returned input, mailbox and worktree.
        let configured = super::host_defer_gate::configured_refusal;
        if configured(shared, &provider, candidate.channel_id.get())
            .await
            .is_some()
        {
            continue;
        }
        // A missing watcher/inflight record can be a relay failure while the
        // actual provider still works. Do not clear its mailbox or worktree.
        let Some(pool) = shared.pg_pool.as_ref() else {
            continue;
        };
        if super::mailbox_has_active_turn(shared, candidate.channel_id).await {
            continue;
        }
        // The channel's canonical row is checked before a tmux name is built from its name.
        let tmux_name = |name: &String| provider.build_tmux_session_name(name);
        let host =
            crate::services::tmux_turn_liveness::cleanup_host::confirm_legacy_tmux_channel_pg(
                pool,
                provider.as_str(),
                &shared.token_hash,
                &candidate.channel_id.get().to_string(),
                || {
                    let tmux_name = tmux_name(candidate.channel_name.as_ref()?);
                    let key = adk_session::build_namespaced_session_key(
                        &shared.token_hash,
                        &provider,
                        &tmux_name,
                    );
                    Some(key)
                },
            )
            .await;
        let key = match host {
            Ok(key) => key,
            Err(refusal) => {
                tracing::info!(
                    channel_id = candidate.channel_id.get(),
                    preserved_reason = refusal.reason(),
                    "idle cleanup preserved session: not a legacy tmux session"
                );
                continue;
            }
        };
        if !crate::services::tmux_turn_liveness::idle_cleanup_session_is_unoccupied(pool, &key)
            .await
        {
            continue;
        }
        let Some(tmux_name) = candidate.channel_name.as_ref().map(tmux_name) else {
            continue;
        };
        candidate.session_key = Some(key);
        let safe = tokio::task::spawn_blocking(move || {
            use crate::services::platform::tmux::session_presence;
            use crate::services::session_host::SessionPresence;
            match session_presence(&tmux_name) {
                SessionPresence::Missing => true,
                SessionPresence::Present => {
                    crate::services::tmux_turn_liveness::provider_session_is_proven_idle(&tmux_name)
                }
                SessionPresence::ProbeFailed => false,
            }
        })
        .await
        .unwrap_or(false);
        if safe {
            safe_expired.push(candidate);
        }
    }
    probe.finish(if safe_expired.is_empty() {
        "none_safe"
    } else {
        "ready"
    });
    let mut expired = safe_expired;
    if expired.is_empty() {
        return;
    }
    intake_stage::after(async {
        let mut data = intake_stage::lock_wait("maintenance_apply_lock", shared.core.lock()).await;
        expired.retain(|candidate| {
            !shared.tmux_watchers.contains_key(&candidate.channel_id)
                && data
                    .sessions
                    .get(&candidate.channel_id)
                    .is_some_and(|session| session.last_active.elapsed() > SESSION_MAX_IDLE)
        });
        for expired_session in &expired {
            let ch = expired_session.channel_id;
            // Clean up worktree if session had one
            if let Some(session) = data.sessions.get(&ch) {
                if let Some(ref wt) = session.worktree {
                    let git = Span::current("maintenance_git");
                    cleanup_git_worktree(shared.pg_pool.as_ref(), wt);
                    git.defer("attempt_completed");
                }
            }
            data.sessions.remove(&ch);
        }
    })
    .await;
    // #3588: idle 정리는 in-memory/worktree 메모리 회수만 수행하고 provider
    // session(claude resume id)은 DB에 보존한다. 다음 턴에서
    // `fetch_provider_session_id`로 복원되어 `--resume`으로 transcript가 이어진다.
    // retry_context(session_retry_context_key) kv는 의도적으로 저장하지 않는다 —
    // 같은 키를 `take_session_retry_context`가 다음 턴에 무조건 take/주입하므로,
    // resume이 성공하는 idle 경로에서 저장하면 transcript 중복 + "새 세션 시작"
    // 레이블 오표시가 발생한다. (#3591에서 100턴 세션 리셋도 제거되어 reset 기반
    // 저장 경로는 없다; resume 실패 복구만 auto_retry_with_history가 별도로 저장한다.)
    // 명시적 세션 초기화는 !clear 또는 /clear 명령으로 한다.
    let finalize = Span::current("maintenance_finalize");
    for expired_session in &expired {
        let channel_id = expired_session.channel_id;
        let cleared = mailbox_clear_channel_without_spawn(shared, &provider, channel_id).await;
        if cleared.removed_token.is_some() {
            saturating_decrement_global_active(shared);
        }
        shared.api_timestamps.remove(&expired_session.channel_id);
    }
    // Record termination audit for cleaned-up sessions
    for expired_session in &expired {
        if let Some(session_key) = expired_session.session_key.as_deref() {
            let should_record =
                mark_session_disconnected_for_idle_cleanup(shared.pg_pool.as_ref(), session_key)
                    .await;
            if !should_record {
                continue;
            }

            crate::services::termination_audit::record_termination_with_handles(
                shared.pg_pool.as_ref(),
                session_key,
                None,
                "cleanup",
                "idle_session_expiry",
                Some("in-memory session expired due to idle timeout"),
                None,
                None,
                None,
            );
        }
    }
    finalize.finish("completed");
    tracing::info!("  [cleanup] Removed {} idle session(s)", expired.len());
}

pub async fn mark_session_disconnected_for_idle_cleanup(
    pg_pool: Option<&sqlx::PgPool>,
    session_key: &str,
) -> bool {
    let Some(pool) = pg_pool else {
        return false;
    };
    // A row that gained a hosted record after the host check keeps its status and dispatch.
    let prior_status = sqlx::query_scalar::<_, String>(
        "SELECT status FROM sessions WHERE session_key = $1 AND hosted_execution IS NULL",
    )
    .bind(session_key)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let _ = sqlx::query(
        "UPDATE sessions
         SET status = 'disconnected', active_dispatch_id = NULL
         WHERE session_key = $1 AND hosted_execution IS NULL",
    )
    .bind(session_key)
    .execute(pool)
    .await;

    prior_status.is_some_and(|status| status != "disconnected")
}

// Unix-gated: the test installs a fake `tmux` on PATH, which needs `PermissionsExt`.

// Old cards keep their captured-id delete and pointer CAS until the next user turn.
const IDLE_RECAP_CLEAR_BUTTON_PREFIX: &str = "idle_recap:clear:";

pub(super) fn content_looks_like_idle_recap_card(content: &str) -> bool {
    let trimmed = content.trim_start();
    trimmed == "📦" || trimmed.starts_with("📦 ")
}

fn component_is_idle_recap_clear_button(component: &serenity::ActionRowComponent) -> bool {
    match component {
        serenity::ActionRowComponent::Button(button) => match &button.data {
            ButtonKind::NonLink { custom_id, .. } => {
                custom_id.starts_with(IDLE_RECAP_CLEAR_BUTTON_PREFIX)
            }
            _ => false,
        },
        _ => false,
    }
}

fn message_is_idle_recap_card(message: &serenity::Message) -> bool {
    content_looks_like_idle_recap_card(&message.content)
        && message.components.iter().any(|row| {
            row.components
                .iter()
                .any(component_is_idle_recap_clear_button)
        })
}

pub(crate) async fn delete_previous_card(http: &serenity::Http, channel_id: u64, message_id: u64) {
    let channel = ChannelId::new(channel_id);
    let message = MessageId::new(message_id);
    match http.get_message(channel, message).await {
        Ok(current) if message_is_idle_recap_card(&current) => {
            let result = super::http::delete_channel_message(http, channel, message).await;
            crate::services::observability::emit_relay_delete_result(
                "",
                channel_id,
                message_id,
                "idle_recap_previous_card",
                "delete_nonterminal",
                &result,
            );
        }
        Ok(current) => {
            tracing::warn!(
                channel_id = channel_id,
                message_id = message_id,
                author_id = current.author.id.get(),
                "idle_recap: preserving recorded message because it is not an idle recap card"
            );
        }
        Err(error) => {
            tracing::debug!(
                channel_id = channel_id,
                message_id = message_id,
                error = %error,
                "idle_recap: previous card probe failed; skipping destructive delete"
            );
        }
    }
}

pub(crate) async fn clear_recap_pointer(
    pool: &PgPool,
    session_key: &str,
    expected_message_id: u64,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE sessions
         SET idle_recap_message_id = NULL,
             idle_recap_channel_id = NULL
         WHERE session_key = $1
           AND idle_recap_message_id = $2",
    )
    .bind(session_key)
    .bind(expected_message_id as i64)
    .execute(pool)
    .await
    .map(|result| result.rows_affected() > 0)
}

pub(crate) async fn lookup_active_recap_for_channel(
    pool: &PgPool,
    channel_id: u64,
) -> Result<Option<(String, u64, u64)>, sqlx::Error> {
    let row = sqlx::query_as::<_, (String, i64, i64)>(
        "SELECT session_key, idle_recap_channel_id, idle_recap_message_id
         FROM sessions
         WHERE idle_recap_channel_id = $1
           AND idle_recap_message_id IS NOT NULL
         LIMIT 1",
    )
    .bind(channel_id as i64)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(k, c, m)| (k, c as u64, m as u64)))
}

pub async fn spawn_clear_captured_idle_recap_for_channel(
    http: std::sync::Arc<serenity::Http>,
    pool: PgPool,
    channel_id: u64,
) {
    let captured = match lookup_active_recap_for_channel(&pool, channel_id).await {
        Ok(Some((session_key, chan, msg))) => (session_key, chan, msg),
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(
                error = %e,
                channel_id = channel_id,
                "idle_recap captured-clear lookup failed"
            );
            return;
        }
    };
    let (session_key, chan, msg) = captured;
    tokio::spawn(async move {
        clear_specific_idle_recap_card(&http, &pool, &session_key, chan, msg).await;
    });
}

async fn clear_specific_idle_recap_card(
    http: &serenity::Http,
    pool: &sqlx::PgPool,
    session_key: &str,
    channel_id: u64,
    message_id: u64,
) {
    delete_previous_card(http, channel_id, message_id).await;
    let _ = clear_recap_pointer(pool, session_key, message_id).await;
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use axum::{
        Json, Router,
        http::{Method, StatusCode},
        response::IntoResponse,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub async fn discord(
        content: &str,
        with_button: bool,
    ) -> (
        Arc<serenity::Http>,
        Arc<AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let deletes = Arc::new(AtomicUsize::new(0));
        let observed = deletes.clone();
        let content = content.to_owned();
        let app = Router::new().fallback(move |method: Method| {
            let observed = observed.clone();
            let content = content.clone();
            async move {
                if method == Method::DELETE {
                    observed.fetch_add(1, Ordering::SeqCst);
                    return StatusCode::NO_CONTENT.into_response();
                }
                assert_eq!(method, Method::GET, "cleanup must never create or edit a message");
                let components = if with_button {
                    serde_json::json!([{"type":1,"components":[{"type":2,"style":2,"label":"새 세션 시작","custom_id":"idle_recap:clear:4242"}]}])
                } else { serde_json::json!([]) };
                Json(serde_json::json!({
                    "id":"4242", "channel_id":"777", "content":content,
                    "author":{"id":"1","username":"test","discriminator":"0001","avatar":null},
                    "timestamp":"2026-09-27T00:00:00+00:00", "edited_timestamp":null,
                    "tts":false, "mention_everyone":false, "mentions":[], "mention_roles":[],
                    "attachments":[], "embeds":[], "pinned":false, "type":0,
                    "components":components
                })).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http = Arc::new(
            serenity::HttpBuilder::new("test-token")
                .proxy(format!("http://{}", listener.local_addr().unwrap()))
                .ratelimiter_disabled(true)
                .build(),
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (http, deletes, server)
    }

    pub async fn seed_for_channel(pool: &PgPool, message: i64, channel: u64) {
        sqlx::query("INSERT INTO sessions (session_key, provider, idle_recap_message_id, idle_recap_channel_id) VALUES ('recap-cleanup', 'claude', $1, $2)")
            .bind(message).bind(channel as i64).execute(pool).await.unwrap();
    }

    pub async fn assert_cleared(pool: &PgPool, deletes: &AtomicUsize, boundary: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while pointer(pool).await.is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{boundary} must clear the recorded idle-card pointer"));
        assert_eq!(
            deletes.load(Ordering::SeqCst),
            1,
            "{boundary} must delete the captured idle card exactly once"
        );
    }

    pub async fn pointer(pool: &PgPool) -> Option<i64> {
        sqlx::query_scalar(
            "SELECT idle_recap_message_id FROM sessions WHERE session_key = 'recap-cleanup'",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }
}

#[cfg(test)]
mod recap_cleanup_tests {
    use super::test_support::{discord, pointer, seed_for_channel};
    use super::*;
    use std::sync::atomic::Ordering;

    async fn seed(pool: &PgPool, message: i64) {
        seed_for_channel(pool, message, 777).await;
    }

    #[tokio::test]
    async fn next_claim_deletes_recorded_idle_card_and_clears_pointer_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "recap_cleanup",
            "last idle card cleanup",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        seed(&pool, 4242).await;
        let (http, deletes, server) = discord("📦 응답 완료 · 이어서 질문 가능", true).await;
        spawn_clear_captured_idle_recap_for_channel(http, pool.clone(), 777).await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while pointer(&pool).await.is_some() {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the next claim must clear its recorded idle-card pointer");
        assert_eq!(
            deletes.load(Ordering::SeqCst),
            1,
            "the next claim must delete its recorded idle card exactly once"
        );
        let channel: Option<i64> = sqlx::query_scalar(
            "SELECT idle_recap_channel_id FROM sessions WHERE session_key = 'recap-cleanup'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(channel, None);
        server.abort();
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn cleanup_preserves_normal_messages_and_a_successor_pointer_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "recap_cleanup_guard",
            "idle card deletion boundary",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        seed(&pool, 9999).await;
        for (content, with_button, expected_deletes) in [
            ("ordinary assistant answer", true, 0),
            ("📦 quoted ordinary answer", false, 0),
            ("📦 응답 완료 · 이어서 질문 가능", true, 1),
        ] {
            let (http, deletes, server) = discord(content, with_button).await;
            clear_specific_idle_recap_card(&http, &pool, "recap-cleanup", 777, 4242).await;
            assert_eq!(
                deletes.load(Ordering::SeqCst),
                expected_deletes,
                "only a recorded idle card with both markers may be deleted"
            );
            assert_eq!(
                pointer(&pool).await,
                Some(9999),
                "a captured old card must never clear a successor pointer"
            );
            server.abort();
        }
        pool.close().await;
        db.drop().await;
    }
}

#[cfg(unix)]
pub async fn cleanup_idle_agy(shared: &Arc<SharedData>) {
    use crate::services::agy_acp;
    use crate::services::provider::ProviderKind;
    use std::sync::atomic::Ordering;
    if shared.provider != ProviderKind::Antigravity
        || !agy_acp::ENABLED.load(Ordering::Relaxed)
        || !shared.restart.reconcile_done.load(Ordering::Acquire)
    {
        return;
    }
    let (Some(pool), Some(node), Some(root)) = (
        shared.pg_pool.as_ref(),
        crate::config::session_hosts::local_node(),
        crate::config::runtime_root(),
    ) else {
        return;
    };
    if !crate::services::tui_o::writer::agy_delivery::idle_scan_complete(&root) {
        return;
    }
    let candidates: Vec<(String, String)> = match sqlx::query_as(
        "SELECT channel_id, hosted_execution->>'execution_nonce' FROM sessions
         WHERE provider='antigravity' AND identity_kind='discord_channel'
           AND channel_id IS NOT NULL AND discord_token_hash=$1 AND instance_id=$2
           AND status IN ('idle','disconnected') AND active_dispatch_id IS NULL
           AND hosted_execution->>'state'='bound'
           AND hosted_execution->'source_ref'->>'initial_source' IS NOT NULL
           AND COALESCE(last_heartbeat,created_at) <= NOW() - INTERVAL '6 hours'",
    )
    .bind(&shared.token_hash)
    .bind(&node)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::debug!(%error, "recorded ACP idle candidates not available");
            return;
        }
    };
    for (raw_channel, candidate_nonce) in candidates {
        let Ok(id) = raw_channel.parse::<u64>() else {
            continue;
        };
        if id == 0 {
            continue;
        }
        let channel = ChannelId::new(id);
        let Ok(transition) = shared
            .session_transition_locks
            .lock(channel)
            .try_lock_owned()
        else {
            continue;
        };
        if let Err(error) =
            retire_idle_agy(shared, pool, &node, &root, channel, &candidate_nonce).await
        {
            tracing::debug!(channel_id = id, %error, "recorded ACP idle execution preserved");
        }
        drop(transition);
    }
}

#[cfg(unix)]
async fn retire_idle_agy(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    node: &str,
    root: &std::path::Path,
    channel: ChannelId,
    candidate_nonce: &str,
) -> Result<(), String> {
    use crate::db::dispatched_session_canonical_identity::{
        CanonicalSessionIdentity, SessionIdentityKind,
    };
    use crate::db::dispatched_sessions::hosted_execution::{
        self, HostedCasOutcome, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
    };
    use crate::domain::intake_identity::OwnerIdentity;
    use crate::services::agy_acp::{self, IdleRelay};
    use crate::services::tui_o::writer::agy_delivery;

    let raw = channel.get().to_string();
    let identity = CanonicalSessionIdentity {
        kind: SessionIdentityKind::DiscordChannel,
        discord_token_hash: &shared.token_hash,
        channel_id: &raw,
    };
    let HostedLookup::Found(row) = hosted_execution::load_hosted_execution_pg(
        pool,
        HostedLookupKey::Canonical {
            provider: "antigravity",
            identity,
        },
    )
    .await
    else {
        return Ok(());
    };
    let HostedRecord::Known(record) = &row.record else {
        return Ok(());
    };
    if record.state != HostedState::Bound
        || record.execution_nonce != candidate_nonce
        || record.owner.owner_node != node
        || std::path::Path::new(&record.owner.runtime_root) != root
        || record
            .location
            .as_ref()
            .is_none_or(|location| location.execution_node != node)
    {
        return Ok(());
    }
    let (Ok(nonce), Some(source)) = (
        uuid::Uuid::parse_str(candidate_nonce),
        record.source_ref.initial_source.as_deref(),
    ) else {
        return Ok(());
    };
    let db = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(db)?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(OwnerIdentity::new("antigravity", &raw).advisory_key())
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    if !locked {
        return Ok(());
    }
    let selector = idle_agy_selector(&mut tx, row.session_id(), record)
        .await
        .map_err(db)?;
    if !selector
        .as_deref()
        .is_some_and(agy_acp::session_files::is_native_session_id)
        || !idle_agy_local(shared, channel).await
    {
        return Ok(());
    }
    let open_sql = sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS(SELECT 1 FROM intake_outbox WHERE provider='antigravity' AND channel_id=$1
                          AND (status IN ({}) OR routing_state='held'))",
        crate::db::intake_outbox_open_status::INTAKE_OUTBOX_OPEN_STATUSES_SQL,
    ));
    if sqlx::query_scalar::<_, bool>(open_sql)
        .bind(&raw)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?
    {
        return Ok(());
    }
    let has_custody = {
        let root = root.to_owned();
        let id = channel.get();
        tokio::task::spawn_blocking(move || agy_delivery::idle_clear(&root, id, nonce))
            .await
            .unwrap_or(false)
    };
    if !has_custody {
        return Ok(());
    }
    if agy_acp::poll_idle_relay(root, source, channel.get(), node, nonce)
        .await
        .map_err(|error| error.to_string())?
        != IdleRelay::Sealed
    {
        return Ok(());
    }
    let observed = record.clone();
    let ended = tokio::task::spawn_blocking(move || {
        crate::services::session_host::agy_process_ended(&observed)
    })
    .await
    .unwrap_or(false);
    if !ended || !idle_agy_local(shared, channel).await {
        return Ok(());
    }
    if hosted_execution::retire_pg(&mut *tx, &row, &record.owner, candidate_nonce)
        .await
        .map_err(|error| format!("{error:?}"))?
        == HostedCasOutcome::Written
    {
        tx.commit().await.map_err(db)?;
        crate::services::tui_prompt_dedupe::withhold_herdr_execution(
            &record.owner.logical_key,
            Some(candidate_nonce),
        );
    }
    Ok(())
}

#[cfg(unix)]
async fn idle_agy_selector(
    tx: &mut sqlx::PgConnection,
    id: i64,
    record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT raw_provider_session_id FROM sessions
         WHERE id=$1 AND hosted_execution=$2 AND provider='antigravity'
           AND identity_kind='discord_channel' AND discord_token_hash=$3 AND channel_id=$4
           AND instance_id=$5 AND status IN ('idle','disconnected')
           AND active_dispatch_id IS NULL AND raw_provider_session_id IS NOT NULL
           AND COALESCE(last_heartbeat,created_at) <= NOW() - INTERVAL '6 hours'
         FOR UPDATE NOWAIT",
    )
    .bind(id)
    .bind(sqlx::types::Json(record))
    .bind(&record.owner.discord_token_hash)
    .bind(&record.owner.channel_id)
    .bind(&record.owner.owner_node)
    .fetch_optional(tx)
    .await
}

#[cfg(unix)]
async fn idle_agy_local(shared: &Arc<SharedData>, channel: ChannelId) -> bool {
    use crate::services::provider::ProviderKind::Antigravity;
    use crate::services::turn_orchestrator::{
        load_channel_pending_dispatch_marker_checked, load_channel_pending_queue_checked,
    };
    let mailbox_idle = match shared.mailbox_peek(channel) {
        Some(handle) => handle.try_snapshot().await.is_ok_and(|state| {
            state.cancel_token.is_none()
                && state.active_turn_nonce.is_none()
                && state.active_user_message_id.is_none()
                && state.pending_user_dispatch.is_none()
                && state.intervention_queue.is_empty()
                && state
                    .v2_queue
                    .is_none_or(|(depth, held)| depth == 0 && !held)
        }),
        None => true,
    };
    mailbox_idle
        && !shared.relay_emission_in_flight(channel)
        && shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel)
            .is_none_or(|session| {
                session.last_active.elapsed() >= std::time::Duration::from_secs(6 * 60 * 60)
            })
        && matches!(
            load_channel_pending_dispatch_marker_checked(&Antigravity, &shared.token_hash, channel),
            Ok(None)
        )
        && load_channel_pending_queue_checked(&Antigravity, &shared.token_hash, channel)
            .is_ok_and(|(items, _)| items.is_empty())
        && matches!(
            super::inflight::load_inflight_state_read_only_result(&Antigravity, channel.get()),
            Ok(None)
        )
        && super::terminal_delivery_custody::retains_channel(channel.get()) == Ok(false)
}

#[cfg(all(test, unix))]
mod agy_idle_tests {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::{
        self, HostedCasOutcome, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
        test_support::{owner, record},
    };

    #[tokio::test]
    async fn expired_agy_retire_keeps_the_selector_and_rejects_a_successor_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "idle_agy",
            "recorded ACP retire preserves selector and path",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let owned = hosted_execution::HostedOwner {
            provider: "antigravity".into(),
            ..owner("810900111")
        };
        let execution = |nonce| {
            let mut value = record(&owned, nonce, HostedState::Bound);
            value.expected.as_mut().unwrap().binding_provider = owned.provider.clone();
            value
        };
        let current = execution("old");
        let next = execution("new");
        let session = "59744e19-74a8-409b-b7a5-f0567861cc58";
        let key = &owned.logical_key;
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO sessions(session_key,provider,identity_kind,channel_id,discord_token_hash,
                                  instance_id,status,raw_provider_session_id,cwd,last_heartbeat,hosted_execution)
             VALUES($1,'antigravity','discord_channel',$2,$3,$4,'idle',$5,'/workspace',
                    NOW() - INTERVAL '5 hours 59 minutes',$6) RETURNING id",
        )
        .bind(key)
        .bind(&owned.channel_id)
        .bind(&owned.discord_token_hash)
        .bind(&owned.owner_node)
        .bind(session)
        .bind(sqlx::types::Json(&current))
        .fetch_one(&pool)
        .await.unwrap();
        let lookup =
            || hosted_execution::load_hosted_execution_pg(&pool, HostedLookupKey::SessionKey(key));
        let HostedLookup::Found(seen) = lookup().await else {
            panic!("canonical hosted row must be visible");
        };
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(
            idle_agy_selector(&mut tx, id, &current).await.unwrap(),
            None
        );
        tx.rollback().await.unwrap();
        sqlx::query("UPDATE sessions SET last_heartbeat=NOW()-INTERVAL '6 hours 1 minute', hosted_execution=$2 WHERE id=$1")
            .bind(id).bind(sqlx::types::Json(&next)).execute(&pool).await.unwrap();
        let HostedLookup::Found(seen_next) = lookup().await else {
            panic!("successor must be visible");
        };
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(
            idle_agy_selector(&mut tx, id, &current).await.unwrap(),
            None
        );
        assert_eq!(
            hosted_execution::retire_pg(&mut *tx, &seen, &owned, "old")
                .await
                .unwrap(),
            HostedCasOutcome::Stale
        );
        assert_eq!(
            idle_agy_selector(&mut tx, id, &next)
                .await
                .unwrap()
                .as_deref(),
            Some(session)
        );
        assert_eq!(
            hosted_execution::retire_pg(&mut *tx, &seen_next, &owned, "new")
                .await
                .unwrap(),
            HostedCasOutcome::Written
        );
        tx.commit().await.unwrap();
        let HostedLookup::Found(after) = lookup().await else {
            panic!("idle retire must not delete the original row");
        };
        assert!(
            matches!(after.record, HostedRecord::Known(ref known) if known.execution_nonce == "new" && known.state == HostedState::Retired)
        );
        let selector = after.provider_session_ids(&pool).await.unwrap().unwrap();
        assert_eq!(selector.raw_provider_session_id.as_deref(), Some(session));
        assert_eq!(selector.cwd.as_deref(), Some("/workspace"));
        pool.close().await;
        db.drop().await;
    }
}
