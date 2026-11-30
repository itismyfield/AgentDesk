//! Recovery preserves delivery, never reconstructs a live attempt or continuation.

use super::*;
use crate::db::replay_disposition::{
    hold_notice::{self, NoticeRead, NoticeRouting},
    write,
};

pub(super) async fn resume(
    pool: Option<&sqlx::PgPool>,
    state: &inflight::InflightTurnState,
    root: Option<&crate::domain::replay_evidence::recovery::root::OwnedRuntimeRoot>,
) -> bool {
    if !state.replay_rerun_blocked()
        || matches!(
            state.runtime_kind,
            Some(
                crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui
                    | crate::services::agent_protocol::RuntimeHandoffKind::CodexTui
            )
        )
    {
        return true;
    }
    let (Some(pool), Some(id)) = (pool, state.replay_receipt_id) else {
        return false;
    };
    if state.runtime_kind_unknown_on_disk || state.version > inflight::inflight_state_version() {
        return false;
    }
    match hold_notice::read(pool, id).await {
        Ok(NoticeRead::Missing) => return false,
        Err(error) => {
            tracing::warn!(receipt=id, %error, "recovery notice unverified; keeping custody");
            return false;
        }
        Ok(NoticeRead::Notified(notice)) => {
            tracing::debug!(
                receipt = id,
                outbox = notice.outbox_id,
                "resuming existing replay notice"
            );
        }
        Ok(NoticeRead::NotNotified) => {}
    }
    let Ok(capture) = serde_json::to_value(state) else {
        return false;
    };
    let proof = crate::services::discord::replay_policy::recovery::LocalSnapshot::load(root, state);
    write::recover_hold_notice(
        pool,
        id,
        &state.provider,
        &state.channel_id.to_string(),
        proof.as_ref(),
        Some(&capture),
        NoticeRouting {
            bot: "notify",
            session_key: state.session_key.as_deref(),
        },
    )
    .await
    .inspect_err(|error| tracing::warn!(receipt=id, %error, "recovery hold not acknowledged"))
    .is_ok()
}

pub(super) fn spawn_pg_only(pool: Option<&sqlx::PgPool>, provider: &str) {
    let Some(pool) = pool.cloned() else {
        return;
    };
    let provider = provider.to_owned();
    crate::services::discord::task_supervisor::spawn_observed(
        "replay_pg_only_notice",
        async move {
            resume_pg_only(Some(&pool), &provider).await;
        },
    );
}

async fn resume_pg_only(pool: Option<&sqlx::PgPool>, provider: &str) {
    let Some(pool) = pool else {
        return;
    };
    if pool.is_closed() {
        return;
    }
    let mut cursor = 0_i64;
    loop {
        #[cfg(any(test, feature = "test-support"))]
        crate::services::discord::replay_policy::activation::record_read(&format!(
            "scan:{provider}:{}",
            pool.connect_options().get_database().unwrap_or_default()
        ));
        let page: Result<Vec<(i64, String)>, _> = sqlx::query_as(
            "SELECT id, channel_id FROM intake_outbox WHERE id>$1
               AND lower(btrim(provider))=lower(btrim($2))
               AND replay_disposition = 'withheld'
               AND replay_preserved -> 'stale_replay_notice' IS NULL
             ORDER BY id LIMIT 64",
        )
        .bind(cursor)
        .bind(provider)
        .fetch_all(pool)
        .await;
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                tracing::warn!(%error, "PG-only replay notice scan unverified");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        if page.is_empty() {
            return;
        }
        for (id, channel) in page {
            cursor = id;
            if let Err(error) = write::recover_hold_notice(
                pool,
                id,
                provider,
                &channel,
                None,
                None,
                NoticeRouting {
                    bot: "notify",
                    session_key: None,
                },
            )
            .await
            {
                tracing::warn!(receipt=id, %error, "PG-only replay hold not acknowledged");
            }
        }
    }
}

pub(super) fn observe_restore_inflight_snapshot(
    provider: &ProviderKind,
    states: &[inflight::InflightTurnState],
    boot_elapsed: std::time::Duration,
) {
    let current_generation = super::runtime_store::process_generation();
    tracing::info!(provider = %provider.as_str(), snapshot_rows = states.len(), boot_elapsed_ms = boot_elapsed.as_millis(), "restore_inflight snapshot loaded");
    for state in states
        .iter()
        .filter(|state| state.born_generation != 0 && state.born_generation == current_generation)
    {
        tracing::warn!(provider = %provider.as_str(), channel_id = state.channel_id, user_msg_id = state.user_msg_id, born_generation = state.born_generation, current_generation, boot_elapsed_ms = boot_elapsed.as_millis(), "restore_inflight snapshot contains a row authored by the running process");
    }
}
