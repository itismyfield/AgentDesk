use super::*;
use crate::domain::provider::ProviderKind;
use crate::services::session_host::surface_policy::uses_relay;
use crate::services::tui_o::cutover::intake_route::IntakeRoute;

async fn o_home_ready(row: &IntakeOutboxRow, provider: &str, channel: u64, target: &str) -> bool {
    let Some(proof) = row
        .routing_plan
        .as_ref()
        .map(|plan| &plan["home_proof"])
        .filter(|proof| proof["o_home"].is_string())
    else {
        return intake_route::routed_home(provider, channel).is_none()
            && (row.routing_plan.is_none()
                || !crate::services::tui_o::cutover::manages_output(channel)
                || row.owner_generation.is_some_and(|generation| {
                    intake_route::execution_generation(provider, channel, &row.channel_id, target)
                        == Some(generation)
                }));
    };
    let Some(parent) = proof["policy_channel"]
        .as_str()
        .and_then(|id| id.parse::<u64>().ok())
    else {
        return false;
    };
    if proof["o_home"] != target || row.owner_instance_id.as_deref() != Some(target) {
        return false;
    }
    intake_route::routed_home_ready(
        provider,
        channel,
        &row.channel_id,
        parent,
        target,
        row.owner_generation,
    )
    .await
}

pub(super) async fn hold_off_o_gateway(
    pool: &PgPool,
    row: &IntakeOutboxRow,
    claim_owner: &str,
    provider: &str,
    channel_id: ChannelId,
    target: &str,
    phase: &'static str,
) -> Result<bool, sqlx::Error> {
    let selected = intake_route::selected_codex_input(provider, channel_id.get());
    #[cfg(any(test, feature = "test-support"))]
    if selected && phase == "final" {
        test_executor::checkpoint(test_executor::Checkpoint::PreAccept).await;
    }
    let exact = if selected {
        let current = sqlx::query_as::<_, (String, String, String, String, Option<String>)>(
            "SELECT provider, channel_id, target_instance_id, status, claim_owner
         FROM intake_outbox WHERE id=$1",
        )
        .bind(row.id)
        .fetch_optional(pool)
        .await?;
        row.provider == provider
            && row.channel_id == channel_id.get().to_string()
            && row.target_instance_id == target
            && row.status == IntakeOutboxStatus::Claimed
            && row.claim_owner.as_deref() == Some(claim_owner)
            && current.is_some_and(|(kind, channel, node, status, owner)| {
                kind == row.provider
                    && channel == row.channel_id
                    && node == row.target_instance_id
                    && status == "claimed"
                    && owner.as_deref() == Some(claim_owner)
            })
    } else {
        true
    };
    let detail = if !exact {
        Some("claimed input identity changed".to_owned())
    } else if !o_home_ready(row, provider, channel_id.get(), target).await {
        Some("O home is waiting for its execution permit".to_owned())
    } else {
        let route = if selected {
            intake_route::for_claimed_input(provider, channel_id.get(), row.id, phase).await
        } else {
            intake_route::route_claimed(provider, channel_id.get()).await
        };
        match route {
            IntakeRoute::Hold(detail) => Some(detail),
            IntakeRoute::Unselected
                if row
                    .routing_plan
                    .as_ref()
                    .is_some_and(|plan| plan["home_proof"]["o_home"].is_string())
                    && !(uses_relay(
                        &ProviderKind::from_str_or_unsupported(provider),
                        channel_id.get(),
                    ) && intake_route::execution_generation(
                        provider,
                        channel_id.get(),
                        &row.channel_id,
                        target,
                    )
                    .is_some_and(|generation| row.owner_generation == Some(generation))) =>
            {
                Some("O home writer lost its execution view".into())
            }
            IntakeRoute::Unselected | IntakeRoute::Gateway => None,
        }
    };
    let Some(detail) = detail else {
        return Ok(false);
    };
    let released = return_claimed_to_pending(pool, row.id, claim_owner).await?;
    tracing::warn!(
        row_id = row.id,
        channel_id = row.channel_id,
        released,
        "[intake_worker] O channel held before accept: {detail}"
    );
    Ok(true)
}

#[cfg(unix)]
pub(super) mod scope_key {
    pub struct WorkerScopeKey(pub(super) ());
}

pub(super) async fn execute_before_effects<S, T: From<WorkerTurn>>(
    row: &IntakeOutboxRow,
    execute: ExecuteIntakeTurn<S, T>,
    shared: &Arc<S>,
    token: &str,
    request: IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Result<IntakeExecution, Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(not(unix))]
    let _ = row;
    execute(
        shared,
        token,
        WorkerTurn {
            request,
            #[cfg(unix)]
            proof: BeforeEffects::issue(scope_key::WorkerScopeKey(()), row),
        }
        .into(),
        uploads,
    )
    .await
}

#[cfg(all(test, unix))]
#[path = "consent_scope_tests.rs"]
mod tests;
