use super::{SharedData, session_transition::SessionTransitionLease};
use crate::db::dispatched_sessions::hosted_execution::HostedExecution;
use crate::db::dispatched_sessions::termination;
use crate::domain::ids::ChannelId;
use crate::services::chat::session_canonical_identity::lookup_hosted;
use crate::services::{
    agy_acp::{self, IdleRelay},
    session_host::registry,
};
use sqlx::PgPool;
use std::sync::Arc;

async fn clear_specific_idle_recap_card<F>(
    pool: &PgPool,
    session_key: &str,
    channel_id: u64,
    message_id: u64,
    delete: impl FnOnce(u64, u64) -> F,
) where
    F: std::future::Future<Output = ()>,
{
    delete(channel_id, message_id).await;
    let _ = termination::clear_idle_recap_pg(pool, session_key, message_id as i64).await;
}

pub async fn spawn_clear_captured_idle_recap_for_channel<F>(
    pool: PgPool,
    channel_id: u64,
    delete: impl FnOnce(u64, u64) -> F + Send + 'static,
) where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let captured = sqlx::query_as::<_, (String, i64)>(
        "SELECT session_key, idle_recap_message_id
         FROM sessions
         WHERE idle_recap_channel_id = $1
           AND idle_recap_message_id IS NOT NULL
         LIMIT 1",
    )
    .bind(channel_id as i64)
    .fetch_optional(&pool)
    .await;
    let (session_key, message) = match captured {
        Ok(Some(row)) => row,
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
    tokio::spawn(async move {
        clear_specific_idle_recap_card(&pool, &session_key, channel_id, message as u64, delete)
            .await;
    });
}

#[cfg(any(test, feature = "test-support"))]
#[path = "idle_cleanup/test_support"]
pub mod test_support {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
#[path = "idle_cleanup/recap_cleanup_tests"]
mod recap_cleanup_tests {
    use super::test_support::{assert_cleared, pointer, seed_for_channel};
    use super::*;
    use crate::services::chat::test_fixtures::discord_http::idle_recap;
    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn next_claim_deletes_recorded_idle_card_and_clears_pointer_pg() {
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "recap_cleanup",
            "last idle card cleanup",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        seed_for_channel(&pool, 4242, 777).await;
        let (http, deletes, server) = idle_recap("📦 응답 완료 · 이어서 질문 가능", true).await;
        spawn_clear_captured_idle_recap_for_channel(
            pool.clone(),
            777,
            move |channel, message| async move {
                super::super::http::delete_captured_idle_recap_card(&http, channel, message).await;
            },
        )
        .await;
        assert_cleared(&pool, &deletes, "the next claim").await;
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
        seed_for_channel(&pool, 9999, 777).await;
        for (content, with_button, expected_deletes) in [
            ("ordinary assistant answer", true, 0),
            ("📦 quoted ordinary answer", false, 0),
            ("📦 응답 완료 · 이어서 질문 가능", true, 1),
        ] {
            let (http, deletes, server) = idle_recap(content, with_button).await;
            clear_specific_idle_recap_card(
                &pool,
                "recap-cleanup",
                777,
                4242,
                |channel, message| async move {
                    super::super::http::delete_captured_idle_recap_card(&http, channel, message)
                        .await;
                },
            )
            .await;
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

pub async fn cleanup_idle_agy(shared: &Arc<SharedData>, cutoff: std::time::SystemTime) {
    use crate::services::agy_acp::dialect::Dialect;
    use std::sync::atomic::Ordering;
    let Some(dialect) = Dialect::named(shared.provider.as_str()) else {
        return;
    };
    if !shared.restart.reconcile_done.load(Ordering::Acquire) {
        return;
    }
    let (Some(pool), Some(node), Some(root)) = (
        shared.pg_pool.as_ref(),
        crate::config::session_hosts::local_node(),
        crate::config::runtime_root(),
    ) else {
        return;
    };
    if !crate::services::chat::agy_delivery::idle_scan_complete(&root) {
        return;
    }
    let candidates: Vec<(String, String)> = match sqlx::query_as(
        "SELECT channel_id, hosted_execution->>'execution_nonce' FROM sessions
         WHERE provider=$3 AND identity_kind='discord_channel'
           AND channel_id IS NOT NULL AND discord_token_hash=$1 AND instance_id=$2
           AND status IN ('idle','disconnected') AND active_turn_nonce IS NULL
           AND hosted_execution->>'state'='bound' AND hosted_execution->'ownership' IS NULL
           AND hosted_execution->'source_ref'->>'initial_source' IS NOT NULL
           AND COALESCE(last_heartbeat,created_at) <= NOW() - make_interval(secs => $4)",
    )
    .bind(&shared.token_hash)
    .bind(&node)
    .bind(dialect.id())
    .bind(dialect.idle_limit().as_secs_f64())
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
        let Ok(id) = raw_channel.parse::<std::num::NonZeroU64>() else {
            continue;
        };
        let channel = ChannelId::from(id);
        let Ok(_transition) = SessionTransitionLease::try_acquire(shared.as_ref(), channel) else {
            continue;
        };
        let retire = retire_idle_agy(
            shared,
            dialect,
            pool,
            (&node, &root),
            channel,
            &candidate_nonce,
        );
        if let Err(error) = retire.await {
            tracing::debug!(channel_id = id.get(), %error, "recorded ACP idle execution preserved");
        }
    }
    expire_idle_conversations(shared, pool, &node, cutoff).await;
}

pub(super) async fn expire_idle_conversations(
    shared: &Arc<SharedData>,
    pool: &PgPool,
    node: &str,
    since: std::time::SystemTime,
) {
    use super::previous_provider_session::{ExpiryTarget, expire};
    use crate::db::dispatched_sessions::hosted_execution::http_force::idle_conversations;
    use crate::services::session_host::surface_policy::{Relation, known_thread_parent, relation};
    use crate::services::turn_host::ExecutionMode;
    let provider = &shared.provider;
    let rows = idle_conversations(pool, &shared.token_hash, provider.as_str(), node).await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "idle conversations unavailable");
            return;
        }
    };
    for (raw, key, cwd) in rows {
        let Ok(id) = raw.parse::<std::num::NonZeroU64>() else {
            continue;
        };
        let channel = ChannelId::from(id);
        if relation(id.get()) != Relation::NotChild
            || known_thread_parent(channel).is_some()
            || !inputs_idle(shared, channel).await
        {
            continue;
        }
        let _completion = super::input::SessionTransitionCompletion::new(shared, channel);
        let Ok(guard) = shared
            .session_transition_locks
            .lock(channel)
            .try_lock_owned()
        else {
            continue;
        };
        if shared.reset_pending(channel).await.unwrap_or(true) {
            continue;
        }
        let logical = super::session_identity::tmux_name_from_session_key(&key);
        let target = ExpiryTarget {
            mode: ExecutionMode::for_request(provider, id.get(), logical.as_deref()),
            key: Some(&key),
            logical: logical.as_deref(),
            cwd: &cwd,
            transition: &guard,
            current: None,
        };
        let selection = (&mut None, &mut false, &mut "");
        if let Err(error) = expire(shared, provider, channel, target, selection, Some(since)).await
        {
            tracing::debug!(%channel, error, "idle conversation retained");
        }
    }
}

pub(super) async fn announce(shared: &SharedData, channel: ChannelId) {
    use super::{http, outbound::bot_http};
    use poise::serenity_prelude::MessageFlags;
    let Some(bot) = bot_http::bot(&shared.http) else {
        return;
    };
    let hours = crate::config::session_idle().new_session_hours;
    let body = format!(
        "{hours}시간 동안 글이 없어 대화를 정리했어요. 다음 글부터 새 대화를 시작하고, 불러올 수 있는 최근 대화는 함께 전달해요.\n이전 대화로 돌아가려면 `/resume`을 입력해 주세요."
    );
    let mut post = Box::pin(async move {
        let message = http::outbound_text(
            &body,
            MessageFlags::SUPPRESS_NOTIFICATIONS,
            None,
            false,
            None,
        );
        let embed = crate::domain::outbound::intent::notice_embed(
            crate::services::turn_summary_line::NEW_CHAT_TITLE,
        );
        if let Err(error) = http::post_embedded(&bot, channel, message, Some(&embed)).await {
            tracing::warn!(%channel, %error, "idle conversation notice failed");
        }
    });
    if futures::poll!(&mut post).is_pending() {
        tokio::spawn(post);
    }
}

async fn retire_idle_agy(
    shared: &Arc<SharedData>,
    dialect: crate::services::agy_acp::dialect::Dialect,
    pool: &PgPool,
    (node, root): (&str, &std::path::Path),
    channel: ChannelId,
    candidate_nonce: &str,
) -> Result<(), String> {
    use crate::db::dispatched_sessions::hosted_execution::{
        self, HostedCasOutcome, HostedLookup, HostedRecord, HostedState,
    };
    use crate::domain::intake_identity::OwnerIdentity;

    let raw = channel.get().to_string();
    let HostedLookup::Found(row) =
        lookup_hosted(pool, &shared.token_hash, dialect.id(), &raw).await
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
            .map_or(!record.direct, |at| at.execution_node != node)
    {
        return Ok(());
    }
    let db = |error: sqlx::Error| error.to_string();
    let mut tx = pool.begin().await.map_err(db)?;
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(OwnerIdentity::new(dialect.id(), &raw).advisory_key())
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    if !locked {
        return Ok(());
    }
    let Some(selector) = idle_agy_selector(&mut tx, row.session_id(), record)
        .await
        .map_err(db)?
    else {
        return Ok(());
    };
    if selector
        .as_deref()
        .is_some_and(|id| !dialect.is_session_id(id))
        || !idle_agy_local(shared, dialect, channel).await
    {
        return Ok(());
    }
    if end_agy_relay(record, selector.is_none()).await? != IdleRelay::Sealed
        || !idle_agy_local(shared, dialect, channel).await
    {
        return Ok(());
    }
    if hosted_execution::retire_pg(&mut *tx, &row, &record.owner, candidate_nonce)
        .await
        .map_err(|error| format!("{error:?}"))?
        == HostedCasOutcome::Written
    {
        tx.commit().await.map_err(db)?;
        crate::services::hosted_launch::note_ended(&record.owner);
        crate::services::tui_prompt_dedupe::withhold_hosted_execution(
            &record.owner.logical_key,
            Some(candidate_nonce),
        );
    }
    Ok(())
}

pub async fn agy_custody_settled(record: &HostedExecution, setup_only: bool) -> bool {
    use crate::services::chat::agy_delivery::can_reattach;
    let record = record.clone();
    let check = move || {
        let owner = &record.owner;
        let channel = owner.channel_id.parse().ok()?;
        let nonce = record.execution_nonce.parse().ok()?;
        let root = std::path::Path::new(&owner.runtime_root);
        Some(can_reattach(root, channel, nonce, setup_only, &record))
    };
    matches!(tokio::task::spawn_blocking(check).await, Ok(Some(true)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MovePhase {
    Check,
    Release,
}

pub async fn move_relay(
    record: &HostedExecution,
    setup: bool,
    phase: MovePhase,
) -> Result<(), &'static str> {
    if record.source_ref.initial_source.is_none() || !agy_custody_settled(record, setup).await {
        return Err("custody");
    }
    let check = phase == MovePhase::Check;
    let end = async {
        if relay_ended_for_move(record).await {
            return Ok(());
        }
        let ready = if check {
            agy_acp::can_leave_quiet(record).await
        } else {
            agy_acp::leave_quiet(record).await
        };
        match ready {
            Ok(true) if check => return Ok(()),
            Ok(true) => registry::wait_ended(record).await,
            _ if relay_ended_for_move(record).await => (),
            Ok(false) => return Err("host busy"),
            Err(_) => return Err("relay_unavailable"),
        }
        agy_custody_settled(record, setup)
            .await
            .then_some(())
            .ok_or("custody")
    };
    tokio::time::timeout(std::time::Duration::from_secs(6), end)
        .await
        .unwrap_or(Err(if check {
            "relay_unavailable"
        } else {
            "retiring"
        }))
}

async fn relay_ended_for_move(record: &HostedExecution) -> bool {
    match registry::execution_ended(record).await {
        Ok(Some(true)) => true,
        Ok(Some(false)) => {
            let record = record.clone();
            tokio::task::spawn_blocking(move || {
                crate::services::hosted_launch::relay_spec(&record)
                    .is_some_and(|spec| matches!(spec.released_for_move(record.direct), Ok(true)))
            })
            .await
            .unwrap_or(false)
        }
        _ => false,
    }
}

pub async fn end_agy_relay(record: &HostedExecution, setup: bool) -> Result<IdleRelay, String> {
    use IdleRelay::*;
    if record.source_ref.initial_source.is_none() || !agy_custody_settled(record, setup).await {
        return Ok(Pending);
    }
    let end = async {
        let idle = agy_acp::end_relay(record, true)
            .await
            .map_err(|e| e.to_string())?;
        if idle == Sealed {
            registry::wait_ended(record).await;
        }
        Ok(idle)
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(6), end);
    result.await.unwrap_or(Ok(Retiring))
}

async fn idle_agy_selector(
    tx: &mut sqlx::PgConnection,
    id: i64,
    record: &HostedExecution,
) -> Result<Option<Option<String>>, sqlx::Error> {
    let provider = record.owner.provider.as_str();
    let Some(dialect) = crate::services::agy_acp::dialect::Dialect::named(provider) else {
        return Ok(None);
    };
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT raw_provider_session_id FROM sessions
         WHERE id=$1 AND hosted_execution=$2 AND provider=$6
           AND identity_kind='discord_channel' AND discord_token_hash=$3 AND channel_id=$4
           AND instance_id=$5 AND status IN ('idle','disconnected')
           AND active_turn_nonce IS NULL AND session_idle_status(sessions, NULL) = 'disconnected'
           AND COALESCE(last_heartbeat,created_at) <= NOW() - make_interval(secs => $7)
         FOR UPDATE NOWAIT",
    )
    .bind(id)
    .bind(sqlx::types::Json(record))
    .bind(&record.owner.discord_token_hash)
    .bind(&record.owner.channel_id)
    .bind(&record.owner.owner_node)
    .bind(provider)
    .bind(dialect.idle_limit().as_secs_f64())
    .fetch_optional(tx)
    .await
}

pub fn agy_delivery_idle(shared: &SharedData, channel: ChannelId, moving: bool) -> bool {
    use super::agy_delivery::{Plan, custody_for};
    use crate::services::agy_acp::{dialect::Dialect, recorded_steering::active_for};
    use crate::services::tui_o::store::agy_delivery::survey;
    let id = channel.get();
    let provider = shared.provider.as_str();
    if Dialect::ALL
        .into_iter()
        .any(|d| (moving || d.id() == provider) && active_for(id, d.id()).is_some())
        || shared.delivery_lease(channel).is_held()
    {
        return false;
    }
    if !moving {
        return !custody_for(id, provider);
    }
    crate::config::runtime_root().is_some_and(|root| {
        survey(&root, id).is_ok_and(|states| states.iter().all(Plan::delivered))
    })
}

async fn idle_agy_local(
    shared: &Arc<SharedData>,
    dialect: crate::services::agy_acp::dialect::Dialect,
    channel: ChannelId,
) -> bool {
    inputs_idle(shared, channel).await
        && shared
            .core
            .lock()
            .await
            .sessions
            .get(&channel)
            .is_none_or(|session| session.last_active.elapsed() >= dialect.idle_limit())
}

pub(super) async fn inputs_idle(shared: &Arc<SharedData>, channel: ChannelId) -> bool {
    use crate::services::turn_orchestrator::read_channel_queue;
    let mailbox_idle = match shared.mailbox_peek(channel) {
        Some(handle) => handle.try_snapshot().await.is_ok_and(|state| {
            state.cancel_token.is_none()
                && state.active_turn_nonce.is_none()
                && state.active_user_message_id.is_none()
                && !state.queued_message
                && state.recovery_started_at.is_none()
                && state
                    .v2_queue
                    .is_none_or(|(depth, held)| depth == 0 && !held)
        }),
        None => true,
    };
    mailbox_idle
        && agy_delivery_idle(shared, channel, false)
        && read_channel_queue(&shared.provider, &shared.token_hash, channel)
            .is_ok_and(|queue| queue.is_none_or(|queue| !queue.holds_input()))
}

#[cfg(all(test, unix))]
#[path = "idle_cleanup/agy_idle_tests"]
mod agy_idle_tests {
    use super::*;
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedCasOutcome, HostedLookup, HostedLookupKey, HostedRecord, HostedState,
        load_hosted_execution_pg, retire_pg, test_support::record,
    };
    use crate::domain::provider::ProviderKind::Antigravity;
    use crate::services::turn_host::expected_owner;

    #[tokio::test]
    async fn expired_agy_retire_keeps_the_selector_and_rejects_a_successor_pg() {
        let root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "idle_agy",
            "recorded ACP retire preserves selector and path",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let channel = 810900111000000001;
        let key = "antigravity/idle/test-node:AgentDesk-agy-t810900111000000001";
        let owned = expected_owner(&Antigravity, channel, Some(key)).unwrap();
        let execution = |nonce| {
            let mut value = record(&owned, nonce, HostedState::Bound);
            value.source_ref.initial_source = Some("recorded-relay".into());
            value.expected.as_mut().unwrap().binding_provider = owned.provider.clone();
            value
        };
        let current = execution("old");
        let next = execution("new");
        let session = "59744e19-74a8-409b-b7a5-f0567861cc58";
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO sessions(session_key,provider,identity_kind,channel_id,discord_token_hash,
                                  instance_id,status,raw_provider_session_id,cwd,last_heartbeat,hosted_execution)
             VALUES($1,'antigravity','discord_channel',$2,$3,$4,'idle',$5,'/workspace',
                    NOW() - INTERVAL '29 minutes',$6) RETURNING id",
        )
        .bind(key)
        .bind(&owned.channel_id)
        .bind(&owned.discord_token_hash)
        .bind(&owned.owner_node)
        .bind(session)
        .bind(sqlx::types::Json(&current))
        .fetch_one(&pool)
        .await.unwrap();
        let lookup_key = HostedLookupKey::SessionKey(key);
        let lookup = async || match load_hosted_execution_pg(&pool, lookup_key).await {
            HostedLookup::Found(row) => row,
            other => panic!("expected hosted row, got {other:?}"),
        };
        let seen = lookup().await;
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(
            idle_agy_selector(&mut tx, id, &current).await.unwrap(),
            None
        );
        tx.rollback().await.unwrap();
        sqlx::query("UPDATE sessions SET last_heartbeat=NOW()-INTERVAL '31 minutes', hosted_execution=$2 WHERE id=$1")
            .bind(id).bind(sqlx::types::Json(&next)).execute(&pool).await.unwrap();
        let status =
            || sqlx::query_scalar::<_, String>("SELECT status FROM sessions WHERE id=$1").bind(id);
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("UPDATE sessions SET active_turn_nonce='still-active' WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(idle_agy_selector(&mut tx, id, &next).await.unwrap(), None);
        assert_eq!(status().fetch_one(&mut *tx).await.unwrap(), "idle");
        tx.rollback().await.unwrap();
        let seen_next = lookup().await;
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(
            idle_agy_selector(&mut tx, id, &current).await.unwrap(),
            None
        );
        assert_eq!(
            retire_pg(&mut *tx, &seen, &owned, "old").await,
            Ok(HostedCasOutcome::Stale)
        );
        assert_eq!(status().fetch_one(&mut *tx).await.unwrap(), "idle");
        assert_eq!(
            idle_agy_selector(&mut tx, id, &next).await.unwrap(),
            Some(Some(session.to_owned()))
        );
        assert_eq!(
            retire_pg(&mut *tx, &seen_next, &owned, "new").await,
            Ok(HostedCasOutcome::Written)
        );
        assert_eq!(status().fetch_one(&mut *tx).await.unwrap(), "disconnected");
        tx.commit().await.unwrap();
        let after = lookup().await;
        assert!(
            matches!(after.record, HostedRecord::Known(ref known) if known.execution_nonce == "new" && known.state == HostedState::Retired)
        );
        let selector = after.provider_session_ids(&pool).await.unwrap().unwrap();
        assert_eq!(selector.raw_provider_session_id.as_deref(), Some(session));
        assert_eq!(selector.cwd.as_deref(), Some("/workspace"));
        let resume = crate::services::chat::agy_delivery::recorded_resume_selector(
            &pool,
            &Antigravity,
            (root.path(), &owned.discord_token_hash),
            (channel, Some(key)),
        )
        .await;
        assert_eq!(resume.as_deref(), Some(session));
        pool.close().await;
        db.drop().await;
    }
}
