use std::sync::Arc;

#[path = "recovery_text/replay.rs"]
pub mod replay;

use crate::services::discord::SharedData;
use crate::services::observability::recovery_audit::{
    RecoveryAuditDraft, RecoveryAuditRecord, insert_recovery_audit_record,
    mark_recovery_audit_consumed,
};
use crate::services::observability::turn_lifecycle::{
    RecoveryContextDetails, RecoveryDetails, TurnEvent, TurnLifecycleEmit, emit_turn_lifecycle,
};
use crate::services::provider::ProviderKind;
use serenity::all::{ChannelId, MessageId};

const SESSION_RETRY_CONTEXT_ITEM_CHAR_LIMIT: usize = 300;
const DISCORD_RECENT_MESSAGES_RECOVERY_SOURCE: &str = "discord_recent_messages";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRetryContext {
    pub raw_context: String,
    pub audit_record: Option<RecoveryAuditRecord>,
}

fn session_retry_context_key(channel_id: u64) -> String {
    format!("session_retry_context:{channel_id}")
}

fn direct_runtime_context_unavailable(error: &str) -> bool {
    error.contains("direct runtime API context is unavailable")
        || error.contains("direct runtime pg context is unavailable")
}

async fn store_kv_meta_value_pg(
    pg_pool: &sqlx::PgPool,
    key: &str,
    history: &str,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO kv_meta (key, value)
         VALUES ($1, $2)
         ON CONFLICT (key) DO UPDATE
             SET value = EXCLUDED.value",
    )
    .bind(key)
    .bind(history)
    .execute(pg_pool)
    .await
    .map_err(|error| format!("store retry context {key}: {error}"))?;
    Ok(())
}

async fn take_kv_meta_value_pg(
    pool: &sqlx::PgPool,
    key: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("DELETE FROM kv_meta WHERE key = $1 RETURNING value")
        .bind(key)
        .fetch_optional(pool)
        .await
}

async fn store_session_retry_context_kv_only(
    pg_pool: Option<&sqlx::PgPool>,
    channel_id: u64,
    history: &str,
) -> Result<(), String> {
    store_stash(pg_pool, &session_retry_context_key(channel_id), history).await
}

async fn store_stash(
    pg_pool: Option<&sqlx::PgPool>,
    key: &str,
    content: &str,
) -> Result<(), String> {
    let content = content.trim();
    if content.is_empty() {
        return Ok(());
    }
    match super::super::internal_api::set_kv_value(key, content).await {
        Ok(()) => Ok(()),
        Err(err) if direct_runtime_context_unavailable(&err) => match pg_pool {
            Some(pool) => store_kv_meta_value_pg(pool, key, content).await,
            None => Err(err),
        },
        Err(err) => Err(err),
    }
}

async fn take_stash(pg_pool: Option<&sqlx::PgPool>, key: &str) -> Option<String> {
    let value = match super::super::internal_api::take_kv_value(key).await {
        Ok(value) => value,
        Err(err) if direct_runtime_context_unavailable(&err) => {
            let pool = pg_pool.or_else(|| crate::db::cancel_tombstones::global_pool())?;
            take_kv_meta_value_pg(pool, key).await.ok().flatten()
        }
        Err(_) => None,
    }?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// Store the session retry (recovery) context together with its recovery
/// audit record (keyed by `session_key`).
///
/// #3418 D1: the lifecycle notification that used to fire here
/// (`lifecycle.recovery_context` → "📋 최근 Discord 메시지를 복원
/// 컨텍스트로 저장했습니다…") was pure duplication of the status panel's
/// inline `(최근 대화 N개를 읽어들였습니다)` suffix (rendered from
/// `recovery_message_count`, independent of any notification). The notify
/// enqueue was dropped; the audit-bearing store path is retained so the
/// prompt manifest sha256 validation keeps working.
pub async fn store_session_retry_context_with_audit(
    pg_pool: Option<&sqlx::PgPool>,
    channel_id: u64,
    history: &str,
    session_key: Option<&str>,
) -> Result<(), String> {
    let history = history.trim();
    if history.is_empty() {
        return Ok(());
    }
    store_session_retry_context_kv_only(pg_pool, channel_id, history).await?;
    if let Some(pool) = pg_pool {
        let draft = RecoveryAuditDraft::discord_recent(
            channel_id.to_string(),
            session_key.map(str::to_owned),
            history.to_owned(),
            SESSION_RETRY_CONTEXT_ITEM_CHAR_LIMIT,
        );
        insert_recovery_audit_record(pool, draft)
            .await
            .map_err(|error| format!("insert recovery audit record: {error}"))?;
    }
    Ok(())
}

pub async fn restore_session_retry_context_after_take(
    pg_pool: Option<&sqlx::PgPool>,
    channel_id: u64,
    history: &str,
) -> Result<(), String> {
    // Blind upsert race: `intake_turn.rs:2201` releases the mailbox before
    // the put-back call at `intake_turn.rs:2339`, so a same-channel turn could
    // store a fresh context in that tiny gap and this stale snapshot would
    // clobber it. Accepted risk: the window is negligible, both payloads are
    // equivalent recent-message snapshots, and no locking should be added here.
    store_session_retry_context_kv_only(pg_pool, channel_id, history).await
}

pub async fn take_session_retry_context_for_turn_with_audit(
    pg_pool: Option<&sqlx::PgPool>,
    channel_id: u64,
    consumed_by_turn_id: Option<&str>,
) -> Option<SessionRetryContext> {
    let key = session_retry_context_key(channel_id);
    let history = take_stash(pg_pool, &key).await?;
    let mut audit_record = None;
    if let (Some(pg_pool), Some(turn_id)) = (pg_pool, consumed_by_turn_id) {
        match mark_recovery_audit_consumed(pg_pool, &channel_id.to_string(), turn_id).await {
            Ok(record) => {
                audit_record = record;
            }
            Err(error) => {
                tracing::warn!("failed to stamp recovery audit consumed_by_turn_id: {error}");
            }
        }
    }

    Some(SessionRetryContext {
        raw_context: history,
        audit_record,
    })
}

// Provider-scoped KV stash for turn-end WIP warnings injected on the next turn.
fn turn_end_wip_warning_key(provider: &ProviderKind, channel_id: u64) -> String {
    format!("turn_end_wip_warning:{}:{channel_id}", provider.as_str())
}

pub async fn store_turn_end_wip_warning(
    pg_pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    warning: &str,
) -> Result<(), String> {
    store_stash(
        pg_pool,
        &turn_end_wip_warning_key(provider, channel_id),
        warning,
    )
    .await
}

/// One-shot take: reads and deletes the stashed WIP warning so it is injected
/// into exactly one turn. If the worktree is still dirty at that turn's end a
/// fresh warning is re-stashed, so the nudge self-refreshes while WIP persists.
#[cfg(test)]
pub(in crate::services::discord) async fn take_turn_end_wip_warning(
    pg_pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
) -> Option<String> {
    take_stash(pg_pool, &turn_end_wip_warning_key(provider, channel_id)).await
}

/// Put the stashed WIP warning back after a turn took it but failed to establish
/// (TUI-busy enqueue refusal). Blind upsert, matching the sibling put-backs.
pub async fn restore_turn_end_wip_warning_after_take(
    pg_pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    channel_id: u64,
    warning: &str,
) -> Result<(), String> {
    store_turn_end_wip_warning(pg_pool, provider, channel_id, warning).await
}

fn build_discord_recent_recovery_context_from_parts<'a>(
    messages: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<(String, usize)> {
    let mut lines = Vec::new();
    for (author, content) in messages {
        let content = content
            .chars()
            .take(SESSION_RETRY_CONTEXT_ITEM_CHAR_LIMIT)
            .collect::<String>();
        if !content.trim().is_empty() {
            lines.push(format!("{author}: {content}"));
        }
    }

    if lines.is_empty() {
        None
    } else {
        let message_count = lines.len();
        Some((lines.join("\n"), message_count))
    }
}

async fn emit_session_resume_failed_with_recovery(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    user_message_id: MessageId,
    reason: String,
    recovery: Option<RecoveryContextDetails>,
) {
    let Some(pg_pool) = shared.pg_pool.as_ref() else {
        return;
    };
    let session_key =
        super::super::adk_session::build_adk_session_key(shared, channel_id, provider, None).await;
    let recovery_action = if recovery.is_some() {
        "fresh_session_with_discord_history_context"
    } else {
        "fresh_session_without_recovery_context"
    };
    let turn_id = format!("discord:{}:{}", channel_id.get(), user_message_id.get());
    let mut emit = TurnLifecycleEmit::new(
        turn_id,
        channel_id.get().to_string(),
        TurnEvent::SessionResumeFailedWithRecovery(RecoveryDetails {
            reason: reason.clone(),
            recovery_action: recovery_action.to_string(),
            previous_session_key: session_key.clone(),
            recovered_session_key: None,
            recovery,
        }),
        format!("session resume failed; recovery decision: {recovery_action}; reason: {reason}"),
    );
    if let Some(session_key) = session_key {
        emit = emit.session_key(session_key);
    }
    if let Err(error) = emit_turn_lifecycle(pg_pool, emit).await {
        tracing::warn!(
            "failed to emit session resume recovery lifecycle event for channel {}: {error}",
            channel_id
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        build_discord_recent_recovery_context_from_parts, direct_runtime_context_unavailable,
        restore_session_retry_context_after_take, restore_turn_end_wip_warning_after_take,
        store_session_retry_context_with_audit, store_turn_end_wip_warning,
        take_session_retry_context_for_turn_with_audit, take_turn_end_wip_warning,
    };

    #[test]
    fn direct_runtime_context_unavailable_matches_api_and_pg_errors() {
        assert!(direct_runtime_context_unavailable(
            "direct runtime API context is unavailable"
        ));
        assert!(direct_runtime_context_unavailable(
            "direct runtime pg context is unavailable"
        ));
        assert!(!direct_runtime_context_unavailable("other runtime error"));
    }

    #[test]
    fn discord_recent_recovery_context_preserves_existing_format_and_limits() {
        let long = "x".repeat(305);
        let built = build_discord_recent_recovery_context_from_parts([
            ("alice", "hello"),
            ("bot", ""),
            ("bob", long.as_str()),
        ])
        .expect("non-empty context");

        assert_eq!(built.1, 2);
        assert_eq!(built.0, format!("alice: hello\nbob: {}", "x".repeat(300)));
    }

    #[tokio::test]
    async fn direct_kv_uses_the_scoped_pool_and_takes_once_pg() {
        use crate::services::discord::internal_api::{
            clear_kv_prefix, get_kv_value_async, set_kv_value, take_kv_value, with_scoped_for_tests,
        };

        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_direct_kv",
            "async runtime KV scope and one-shot take",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let closed = sqlx::postgres::PgPoolOptions::new()
            .connect_with((*pool.connect_options()).clone())
            .await
            .unwrap();
        closed.close().await;
        let key = "direct-kv:case";
        let result = with_scoped_for_tests(0, Some(closed), set_kv_value(key, "wrong")).await;
        assert!(
            result.unwrap_err().contains("pool"),
            "closed scoped pool must fail closed"
        );
        with_scoped_for_tests(0, Some(pool.clone()), async {
            assert_eq!(get_kv_value_async(None, key).await.unwrap(), None);
            set_kv_value(key, "once").await.unwrap();
            let (one, two) = tokio::join!(take_kv_value(key), take_kv_value(key));
            assert!(matches!(
                (one.unwrap().as_deref(), two.unwrap().as_deref()),
                (Some("once"), None) | (None, Some("once"))
            ));
            set_kv_value(key, "cleared").await.unwrap();
            set_kv_value("different:case", "retained").await.unwrap();
            clear_kv_prefix("direct-kv:").await.unwrap();
            assert_eq!(get_kv_value_async(None, key).await.unwrap(), None);
            assert_eq!(
                get_kv_value_async(None, "different:case")
                    .await
                    .unwrap()
                    .as_deref(),
                Some("retained")
            );
        })
        .await;
        pool.close().await;
        db.drop().await;
    }

    #[tokio::test]
    async fn session_retry_context_restore_after_take_round_trips_raw_context_pg() {
        let pg_db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_recovery_text",
            "recovery text session retry context round trip",
        )
        .await;
        let pool = pg_db.connect_and_migrate().await;

        let channel_id = 9_000_000_000_004_148;
        let original_context =
            "alice: first recovered message\nbot: retry context survives\nalice: final message";
        store_session_retry_context_with_audit(
            Some(&pool),
            channel_id,
            original_context,
            Some("session-retry-round-trip"),
        )
        .await
        .expect("store session retry context");

        let first_take =
            take_session_retry_context_for_turn_with_audit(Some(&pool), channel_id, None)
                .await
                .expect("first take returns stored context");
        assert_eq!(first_take.raw_context, original_context);

        restore_session_retry_context_after_take(Some(&pool), channel_id, &first_take.raw_context)
            .await
            .expect("restore session retry context after take");

        let second_take =
            take_session_retry_context_for_turn_with_audit(Some(&pool), channel_id, None)
                .await
                .expect("second take returns restored context");
        assert_eq!(second_take.raw_context, original_context);

        pool.close().await;
        pg_db.drop().await;
    }

    /// #4196: the turn-end WIP warning must survive the stash → take → put-back →
    /// take round trip on its own kv_meta key, and a one-shot take must consume it
    /// so a clean next turn is not re-nudged with a stale warning.
    #[tokio::test]
    async fn turn_end_wip_warning_stash_take_and_put_back_round_trips_pg() {
        use crate::services::provider::ProviderKind;

        let pg_db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_wip_warning",
            "recovery text turn-end WIP warning round trip",
        )
        .await;
        let pool = pg_db.connect_and_migrate().await;

        let provider = ProviderKind::Claude;
        let channel_id = 9_000_000_000_004_196;
        let warning = "⚠️ **턴을 완료하기 전에 커밋되지 않은 변경사항을 확인하세요.**\n\
             작업공간: `/tmp/wt`\n\
             파일 수: 스테이징됨 1개 · 스테이징 안 됨 0개 · 추적되지 않음 2개\n\
             턴을 끝내기 전에 변경사항을 커밋하거나 명시적으로 폐기하세요.";

        // Nothing stashed → take yields nothing (clean worktree case).
        assert!(
            take_turn_end_wip_warning(Some(&pool), &provider, channel_id)
                .await
                .is_none(),
            "take without a stash must be None"
        );

        store_turn_end_wip_warning(Some(&pool), &provider, channel_id, warning)
            .await
            .expect("stash turn-end WIP warning");

        let first_take = take_turn_end_wip_warning(Some(&pool), &provider, channel_id)
            .await
            .expect("first take returns the stashed WIP warning");
        assert_eq!(first_take, warning);

        // One-shot: the stash is consumed by the successful take.
        assert!(
            take_turn_end_wip_warning(Some(&pool), &provider, channel_id)
                .await
                .is_none(),
            "WIP warning must be consumed by the take (no duplicate injection)"
        );

        // Put-back after a take that failed to establish a turn.
        restore_turn_end_wip_warning_after_take(Some(&pool), &provider, channel_id, &first_take)
            .await
            .expect("put the WIP warning back after a refused turn");
        let second_take = take_turn_end_wip_warning(Some(&pool), &provider, channel_id)
            .await
            .expect("second take returns the restored WIP warning");
        assert_eq!(second_take, warning);

        pool.close().await;
        pg_db.drop().await;
    }
}

/// #2452 H6: dedup guard for `auto_retry_with_history`. Kept at module
/// scope so the explicit-release path
/// (`TurnGateway::schedule_retry_with_history_with_completion` →
/// `release_retry_pending`) can drop the entry as soon as the matching
/// retry-turn finishes scheduling. The previous design used a hardcoded
/// 30s sleep on a detached task; that gave a 30s lockout window even
/// when scheduling succeeded in <100ms.
use std::sync::LazyLock;
static RETRY_PENDING: LazyLock<dashmap::DashSet<u64>> = LazyLock::new(dashmap::DashSet::new);

/// #2452 H6: explicit release for the auto-retry dedup lockout. Callers
/// using `schedule_retry_with_history_with_completion` invoke this once
/// the retry-spawn future has resolved (or the 120s safety net fires).
pub fn release_retry_pending(channel_id: ChannelId) {
    RETRY_PENDING.remove(&channel_id.get());
}

/// #2452 H6: test-only helper to inspect the dedup set without exposing
/// its internals broadly.
#[cfg(any(test, feature = "test-support"))]
pub fn retry_pending_contains(channel_id: ChannelId) -> bool {
    RETRY_PENDING.contains(&channel_id.get())
}

/// Auto-retry a failed resume by fetching recent Discord history,
/// storing it in kv_meta for the router to inject into the LLM prompt,
/// and queueing the original message as an internal intervention.
/// Discord only sees the next provider reply — the full history is LLM-only.
pub async fn auto_retry_with_history(
    http: &serenity::http::Http,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel_id: ChannelId,
    user_message_id: MessageId,
    user_text: &str,
) {
    let ts = chrono::Local::now().format("%H:%M:%S");
    // A protected request reruns only through its exact continuation, never this history retry.
    if replay::blocked(shared, provider, channel_id.get(), user_message_id.get()).await {
        tracing::warn!("  [{ts}] ⏭ auto-retry: protected request held for channel {channel_id}");
        return;
    }

    // Dedup guard: prevent turn_bridge + watcher from both firing
    // auto-retry for the same channel simultaneously.
    if !RETRY_PENDING.insert(channel_id.get()) {
        tracing::info!("  [{ts}] ⏭ auto-retry: skipped (dedup) for channel {channel_id}");
        return;
    }
    // #2452 H6 graduation: the lockout release is now driven by an
    // explicit completion oneshot wired through `TurnGateway::
    // schedule_retry_with_history_with_completion`. The 30s sleep that
    // used to live here remains only as a 120s safety net on the
    // explicit-completion path below; this fire-and-forget legacy
    // wrapper (no caller-visible completion) keeps the original
    // sleep-based release so the public surface stays compatible for
    // callers that don't care about prompt release.
    let ch_id = channel_id.get();
    super::super::task_supervisor::spawn_observed("auto_retry_pending_release", async move {
        // Capped at 30s for back-compat — callers wanting prompt release
        // should use the `_with_completion` variant.
        tokio::time::sleep(tokio::time::Duration::from_secs(30)).await;
        RETRY_PENDING.remove(&ch_id);
    });

    tracing::info!("  [{ts}] ↻ auto-retry: fetching last 10 messages for channel {channel_id}");

    // Fetch last 10 messages from Discord
    let recovery_context = match channel_id
        .messages(http, serenity::builder::GetMessages::new().limit(10))
        .await
    {
        Ok(msgs) => build_discord_recent_recovery_context_from_parts(
            msgs.iter()
                .rev()
                .map(|msg| (msg.author.name.as_str(), msg.content.as_str())),
        )
        .map(|(history, message_count)| (history, message_count, None::<String>))
        .or_else(|| {
            Some((
                String::new(),
                0,
                Some("discord recent messages were empty".to_string()),
            ))
        }),
        Err(e) => {
            tracing::warn!("  [{ts}] ⚠ auto-retry: failed to fetch history: {e}");
            Some((
                String::new(),
                0,
                Some(format!("failed to fetch Discord history: {e}")),
            ))
        }
    };

    // The history write and enqueue run only if the protected decision has not barred it since.
    let claim = crate::services::discord::replay_policy::claim_legacy_retry;
    if replay::blocked(shared, provider, channel_id.get(), user_message_id.get()).await
        || !claim(channel_id.get(), user_message_id.get())
    {
        tracing::warn!("  [{ts}] ⏭ auto-retry: protected request held for channel {channel_id}");
        return;
    }

    // Store history in kv_meta for the router to inject into LLM prompt.
    // Key: session_retry_context:{channel_id} — consumed on next turn start.
    if let Some((ref hist, message_count, ref skip_reason)) = recovery_context
        && skip_reason.is_none()
    {
        let session_key =
            super::super::adk_session::build_adk_session_key(shared, channel_id, provider, None)
                .await
                .unwrap_or_else(|| format!("channel:{}", channel_id.get()));
        let stored = store_session_retry_context_with_audit(
            shared.pg_pool.as_ref(),
            channel_id.get(),
            hist,
            Some(session_key.as_str()),
        )
        .await;
        match stored {
            Ok(_) => {
                emit_session_resume_failed_with_recovery(
                    shared,
                    provider,
                    channel_id,
                    user_message_id,
                    "provider-native resume failed; Discord recovery context built".to_string(),
                    Some(RecoveryContextDetails {
                        source: DISCORD_RECENT_MESSAGES_RECOVERY_SOURCE.to_string(),
                        message_count,
                        max_chars: SESSION_RETRY_CONTEXT_ITEM_CHAR_LIMIT,
                    }),
                )
                .await;
            }
            Err(error) => {
                emit_session_resume_failed_with_recovery(
                    shared,
                    provider,
                    channel_id,
                    user_message_id,
                    format!("failed to store Discord recovery context: {error}"),
                    None,
                )
                .await;
            }
        }
    } else if let Some((_, _, Some(reason))) = recovery_context {
        emit_session_resume_failed_with_recovery(
            shared,
            provider,
            channel_id,
            user_message_id,
            reason,
            None,
        )
        .await;
    }

    // Discord message: short notice only — history stays LLM-side
    let retry_content = format!(
        "[이전 대화 복원 — 세션이 만료되어 최근 대화를 컨텍스트로 제공합니다]\n\n{}",
        user_text
    );
    let outcome = super::super::enqueue_internal_followup(
        shared,
        provider,
        channel_id,
        user_message_id,
        retry_content,
        "auto-retry with history",
    )
    .await;
    if !outcome.enqueued || outcome.persistence_error.is_some() {
        tracing::info!("  [{ts}] ⏭ auto-retry: follow-up deduped for channel {channel_id}");
    }
    // Only a source already queued, reserved or claimed still runs; any other refusal ends the
    // execution whose origins this retry carries.
    use crate::services::turn_orchestrator::EnqueueRefusalReason as Refusal;
    if !outcome.enqueued
        && !matches!(
            outcome.refusal_reason,
            Some(
                Refusal::SourceIdAlreadyQueued
                    | Refusal::SourceIdPendingOrActive
                    | Refusal::ClaimedSinceObservation
            )
        )
    {
        crate::services::discord::receipt_settle::retry_refused(
            shared.pg_pool.as_ref(),
            provider,
            channel_id.get(),
            user_message_id.get(),
        )
        .await;
    }
}

#[cfg(test)]
mod retry_pending_tests {
    use super::{RETRY_PENDING, release_retry_pending, retry_pending_contains};
    use serenity::all::ChannelId;

    /// #2452 H6 acceptance — first probe is the spec line "Test: simulate
    /// retry that resolves completion_rx -> lockout released immediately".
    /// We exercise the release path directly because the surrounding
    /// scheduling future requires a live Discord HTTP / SharedData fixture that
    /// is outside the default test suite.
    #[test]
    fn release_retry_pending_removes_dedup_entry() {
        // Use an arbitrary channel id unlikely to collide with other tests
        // (the static set is process-global). We insert first to model the
        // pre-existing lockout, then assert release drops it.
        let channel = ChannelId::new(900_000_000_000_002_452);
        RETRY_PENDING.insert(channel.get());
        assert!(retry_pending_contains(channel));

        release_retry_pending(channel);

        assert!(!retry_pending_contains(channel));
    }

    /// #2452 H6: releasing a not-pending channel must be a safe no-op.
    /// Re-running the release path after the 120s safety net would
    /// otherwise double-remove on the dashmap.
    #[test]
    fn release_retry_pending_is_idempotent() {
        let channel = ChannelId::new(900_000_000_000_002_453);
        // Ensure not present.
        RETRY_PENDING.remove(&channel.get());
        assert!(!retry_pending_contains(channel));

        release_retry_pending(channel);
        release_retry_pending(channel);

        assert!(!retry_pending_contains(channel));
    }
}
