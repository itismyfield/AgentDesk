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
