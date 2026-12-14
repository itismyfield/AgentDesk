use super::*;
use crate::services::discord::inflight::{
    can_join_receipts, joined_receipt_gate, record_joined_receipts,
};
use std::sync::Arc;

pub(super) struct JoinedReceipt {
    row: Box<InflightTurnState>,
    pool: Option<sqlx::PgPool>,
    actor: Option<Arc<CancelToken>>,
    origins: Vec<String>,
    routines: Vec<String>,
}

pub(super) fn routine_needs_episode(context: &Value) -> bool {
    context["origin"] == "routine"
        && context.get("metadata").is_some_and(|metadata| {
            metadata["routine_id"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty())
                && metadata["execution_strategy"] == "persistent"
        })
}

pub(super) fn named_episode(row: &InflightTurnState) -> bool {
    row.user_msg_id != 0
        && row
            .turn_nonce
            .as_deref()
            .is_some_and(|nonce| !nonce.is_empty())
}

impl JoinedReceipt {
    pub(super) async fn from_front(
        row: Option<&InflightTurnState>,
        mailbox: &ChannelMailboxHandle,
        front: &Front,
        pool: Option<&sqlx::PgPool>,
        actor: Option<&Arc<CancelToken>>,
        origin: InputOrigin,
    ) -> Result<Option<Self>, String> {
        let row = row.filter(|row| named_episode(row));
        if row.is_none() && origin != InputOrigin::Routine {
            return Ok(None);
        }
        let Some(context) = front_context(mailbox, front)
            .await
            .map_err(effect::unsent)?
        else {
            return Ok(None);
        };
        let routine = origin == InputOrigin::Routine && routine_needs_episode(&context);
        let Some(row) = row else {
            return if routine {
                Err(TARGET_WAITS.into())
            } else {
                Ok(None)
            };
        };
        let metadata = context.get("metadata");
        let origins = crate::services::agents::input_result::metadata_receipt_origins(metadata)
            .collect::<Vec<_>>();
        let mut routines = Vec::new();
        if routine {
            let channel = row.channel_id.to_string();
            let turn = crate::db::turns::discord_turn_id(row.channel_id, front.1.message_id);
            if context["turn_id"].as_str() != Some(turn.as_str())
                || !crate::db::session_transcripts::routine_attempt_owns_turn_pg(
                    pool, &turn, &channel,
                )
                .await
            {
                return Err(effect::unsent("routine_join_identity_unavailable".into()));
            }
            routines.push(turn);
        }
        if origins.is_empty() && routines.is_empty() {
            return Ok(None);
        }
        let actor = actor
            .filter(|actor| actor.turn_nonce() == row.turn_nonce.as_deref())
            .cloned();
        Ok(Some(Self {
            row: Box::new(row.clone()),
            pool: pool.cloned(),
            actor,
            origins,
            routines,
        }))
    }

    async fn has_terminal(&self, pool: &sqlx::PgPool) -> bool {
        let key = crate::db::turns::discord_turn_id(self.row.channel_id, self.row.user_msg_id);
        let read = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM turns WHERE turn_id = $1 AND terminal_outcome IS NOT NULL)"
        ).bind(key).fetch_one(pool);
        tokio::time::timeout(std::time::Duration::from_secs(2), read)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(true)
    }

    pub(super) fn wrap(self, leaf: effect::Leaf) -> effect::Leaf {
        Box::new(move |frame| {
            let runtime = tokio::runtime::Handle::current();
            let gate = runtime.block_on(joined_receipt_gate(&self.row));
            let terminal = self
                .pool
                .as_ref()
                .is_some_and(|pool| runtime.block_on(self.has_terminal(pool)));
            if gate.is_none()
                || terminal
                || self
                    .actor
                    .as_ref()
                    .is_some_and(|actor| !busy_holder_open(actor))
                || !can_join_receipts(&self.row)
            {
                scope::vetoed("busy_turn_unobserved");
                return Ok(Completion::TurnHeld("busy_turn_unobserved".into()));
            }
            let result = leaf(frame)?;
            if result == Completion::Submitted
                && let Err(error) = record_joined_receipts(&self.row, &self.origins, &self.routines)
            {
                tracing::warn!(channel_id = self.row.channel_id, %error, "submitted input receipt not attached");
                return Ok(Completion::WriteUncertain(error));
            }
            Ok(result)
        })
    }
}
