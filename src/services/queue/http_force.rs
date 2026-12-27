use std::sync::Arc;

use futures::FutureExt;
use serde_json::{Value, json};
use sqlx::PgPool;

use super::cancel_effects::hosted::{HOSTED_TERMINATE, HostedForceEffects, hosted_force_effects};
use crate::db::dispatched_sessions::hosted_execution::{
    HostedRecord, HostedState, http_force::placed_execution,
};
use crate::domain::provider::ProviderKind;
use crate::domain::session_identity::tmux_name_from_session_key;
use crate::error::{AppError as ServiceError, AppResult as ServiceResult};
use crate::services::session_forwarding::{CancelTurnSessionInfo, load_cancel_turn_hosted};
use crate::services::session_host::operation_policy::terminate_enabled;
use crate::services::turn_orchestrator::{Expected, HttpTerminate};

const REASON: &str = "queue-api cancel_turn (force)";

pub(super) struct Selected {
    info: CancelTurnSessionInfo,
    identity: [Option<String>; 4],
    hosted: Option<Value>,
}

impl Selected {
    pub(super) fn needs_judged_holder(&self) -> bool {
        match HostedRecord::decode(self.hosted.as_ref()) {
            HostedRecord::Legacy => false,
            HostedRecord::Known(record) => {
                record.state != HostedState::Retired
                    && matches!(
                        ProviderKind::from_str(&record.owner.provider),
                        Some(ProviderKind::Claude | ProviderKind::Codex)
                    )
            }
            HostedRecord::Unknown(_) => true,
        }
    }

    pub(super) fn hosted(&self) -> Option<&Value> {
        self.hosted.as_ref()
    }
}

pub(super) async fn select(
    pool: &PgPool,
    channel_id: &str,
) -> ServiceResult<(Option<CancelTurnSessionInfo>, Option<Selected>)> {
    let Some((info, row)) = load_cancel_turn_hosted(pool, channel_id).await? else {
        return Ok((None, None));
    };
    let selected = row.map(|row| Selected {
        info: info.clone(),
        identity: row.identity,
        hosted: row.hosted,
    });
    Ok((Some(info), selected))
}

pub(super) async fn hosted_force<R: HttpTerminate>(
    health_registry: Option<&Arc<R>>,
    pool: &PgPool,
    channel_id: &str,
    selected: Option<Selected>,
) -> Option<ServiceResult<Value>> {
    let Selected {
        info,
        identity,
        hosted,
    } = selected.filter(|_| terminate_enabled())?;
    let registry = health_registry?;
    #[cfg(any(test, feature = "test-support"))]
    crate::services::dispatched_sessions::hosted_probe_tests::run_before_selection_probe().await;
    let record = placed_execution(hosted.as_ref(), &identity)?;
    ProviderKind::from_str(&record.owner.provider)?;
    let chosen = info.match_rank == 0 && record.owner.channel_id == channel_id;
    if !chosen {
        return None;
    }
    let expected = Expected {
        owner: record.owner,
        dispatch: info.dispatch_id.clone(),
        captured_dispatch: true,
    };
    let (effects_pool, key) = (pool.clone(), info.session_key.clone());
    let bound = (info.session_key.clone(), record.execution_nonce, expected);
    let (outcome, effects) = registry
        .terminate_for_http(pool.clone(), bound, REASON, {
            move |exclusion| hosted_force_effects(exclusion, effects_pool, key).boxed()
        })
        .await;
    Some(answer(channel_id, &info, outcome, effects))
}

fn answer(
    channel_id: &str,
    info: &CancelTurnSessionInfo,
    (name, detail): (&'static str, String),
    effects: Option<HostedForceEffects>,
) -> ServiceResult<Value> {
    let termination = json!({"result": name, "detail": detail});
    let refused = |error: ServiceError| {
        error
            .with_context("channel_id", channel_id)
            .with_context("session_key", &info.session_key)
            .with_context("termination", &termination)
    };
    let Some(effects) = effects else {
        let message = format!("hosted terminate {name}: {detail}");
        return Err(refused(if name == "indeterminate" {
            ServiceError::internal(message)
        } else {
            ServiceError::conflict(message)
        }));
    };
    let loss = effects.loss.clone().unwrap_or_default();
    let remaining = loss
        .queue_depth_after
        .or(effects.purge.and_then(|p| p.queue_len_after));
    if let Some(step) = effects.failed {
        let message = format!("hosted terminate retired the execution; {step}");
        let error = refused(ServiceError::internal(message));
        return Err(match effects.disconnected {
            false => error,
            true => error
                .with_context("session_disconnected", true)
                .with_context("queue_purged", effects.purge.map(|p| p.removed))
                .with_context(
                    "queue_dead_lettered_message_ids",
                    &loss.dead_lettered_message_ids,
                )
                .with_context(
                    "queue_unpreserved_message_ids",
                    &loss.unpreserved_message_ids,
                )
                .with_context("queued_remaining", remaining)
                .with_context("queue_loss_recorded", loss.loss_recorded()),
        });
    }
    let loss_recorded = match effects.purge {
        Some(_) => json!(loss.loss_recorded()),
        None => json!(false),
    };
    Ok(json!({
        "ok": true,
        "channel_id": channel_id,
        "agent_id": info.agent_id,
        "requested_provider": info.requested_provider,
        "exact_channel_match": true,
        "session_key": info.session_key,
        "tmux_session": tmux_name_from_session_key(&info.session_key),
        "tmux_killed": false,
        "lifecycle_path": HOSTED_TERMINATE,
        "queued_remaining": remaining,
        "queue_purged": effects.purge.map(|p| p.removed),
        "queue_dead_lettered_message_ids": loss.dead_lettered_message_ids,
        "queue_unpreserved_message_ids": loss.unpreserved_message_ids,
        "queue_loss_recorded": loss_recorded,
        "turn_status": effects.cancelled.status,
        "turn_completed_at": effects.cancelled.completed_at.to_rfc3339(),
        "termination": termination,
    }))
}
