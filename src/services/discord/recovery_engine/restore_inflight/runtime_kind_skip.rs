use std::sync::Arc;

use adk_base::domain::failure_policy::{Failure, resolve};
use poise::serenity_prelude::ChannelId;

use super::super::analytics_transcript::recovered_transcript_turn_id;
use super::finish_recovered_turn_mailbox;
use crate::services::discord::{SharedData, inflight::InflightTurnState};
use crate::services::message_outbox::{
    OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
};
use crate::services::provider::ProviderKind;

pub(super) enum SkipReason {
    Unknown,
    Missing,
}

const CONTENT: &str = "⚠️ 재시작 후 저장된 실행 형식을 복구할 수 없어 이전 작업을 이어가지 못했습니다. 계속하려면 요청을 다시 보내 주세요.";

pub(super) async fn settle(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &InflightTurnState,
    reason: SkipReason,
) {
    let channel = ChannelId::new(state.channel_id);
    let reason = match reason {
        SkipReason::Unknown => "recovery_runtime_kind_unknown_skip",
        SkipReason::Missing => "recovery_runtime_kind_missing_skip",
    };
    resolve(Failure::IsolatedItem, |alarm| {
        tracing::warn!(
            channel_id = channel.get(),
            provider = provider.as_str(),
            reason,
            ?alarm,
            "restart recovery skipped an incompatible runtime kind"
        );
    });
    finish_recovered_turn_mailbox(shared, provider, channel, reason).await;

    // Reserve the same notice for every observation of the turn before the caller clears the row.
    let failure = if let Some(pool) = shared.pg_pool.as_ref() {
        let turn_id = recovered_transcript_turn_id(
            state.channel_id,
            state.user_msg_id,
            state.session_key.as_deref(),
            state.turn_start_offset,
            &state.started_at,
        );
        let result = enqueue_outbox_pg_returning_id_with_persistent_dedupe(
            pool,
            OutboxMessage {
                target: &format!("channel:{}", channel.get()),
                content: CONTENT,
                bot: provider.as_str(),
                source: "lifecycle_notifier",
                reason_code: Some("lifecycle.recovery_runtime_kind_skipped"),
                session_key: Some(&turn_id),
            },
        )
        .await;
        result.err().map(|_| "outbox_enqueue_failed")
    } else {
        Some("outbox_pool_unavailable")
    };
    if let Some(reason) = failure {
        tracing::warn!(
            channel_id = channel.get(),
            provider = provider.as_str(),
            reason,
            "restart recovery runtime kind notice could not be enqueued"
        );
    }
}
