//! Claimed input keeps its SQL identity while the writer observes fresh eligibility.

use super::*;
use crate::services::tui_o::cutover::intake_route::IntakeRoute;

async fn o_home_ready(row: &IntakeOutboxRow, provider: &str, channel: u64, target: &str) -> bool {
    use crate::services::tui_o::cutover;
    let Some(proof) = row
        .routing_plan
        .as_ref()
        .map(|plan| &plan["home_proof"])
        .filter(|proof| proof["o_home"].is_string())
    else {
        return intake_route::routed_home(provider, channel).is_none();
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
    if parent != channel
        && cutover::record_thread_child_by_id(channel, parent)
            .await
            .is_err()
    {
        return false;
    }
    if !intake_route::routed_home(provider, channel)
        .is_some_and(|(policy, home)| parent == policy && home == target)
    {
        return false;
    }
    cutover::with_boot_channels(|snapshot| {
        snapshot.is_some_and(|boot| {
            if boot.child_dormant(channel) && boot.child_input_arrived(channel).is_err() {
                return false;
            }
            boot.execution(channel)
                .and_then(|view| view.permit.ok())
                .is_some_and(|permit| {
                    permit.executor == target
                        && Some(permit.generation) == row.owner_generation
                        && permit.identity.provider() == provider
                        && permit.identity.raw_channel_id() == row.channel_id
                })
        })
    })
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
                    .is_some_and(|plan| plan["home_proof"]["o_home"].is_string()) =>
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

/// The first entry consumes the slot even when the request does not match.
#[cfg(unix)]
pub fn take_before_effects(
    request: &IntakeRequest,
    checkpoint_waits: CheckpointWaits,
) -> Option<BeforeEffects> {
    crate::intake_consent_authority::issuer::take(scope_key::WorkerScopeKey(())).filter(|proof| {
        intake_request_from_row(proof.row(), checkpoint_waits)
            .is_ok_and(|original| original == *request)
    })
}

#[cfg(unix)]
async fn scope_before_effects<T>(
    row: &IntakeOutboxRow,
    execution: impl std::future::Future<Output = T>,
) -> T {
    crate::intake_consent_authority::issuer::scope(scope_key::WorkerScopeKey(()), row, execution)
        .await
}

pub(super) async fn execute_before_effects<S>(
    row: &IntakeOutboxRow,
    execute: ExecuteIntakeTurn<S>,
    http: &Arc<serenity::http::Http>,
    shared: &Arc<S>,
    token: &str,
    request: IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Result<IntakeExecution, Box<dyn std::error::Error + Send + Sync>> {
    let execution = execute(http, shared, token, request, uploads);
    #[cfg(unix)]
    {
        scope_before_effects(row, execution).await
    }
    #[cfg(not(unix))]
    {
        let _ = row;
        execution.await
    }
}

#[cfg(all(test, unix))]
#[path = "consent_scope_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[tokio::test]
async fn scoped_reclaim_preserves_once_marker_across_process_tokens_pg() {
    use crate::db::intake_outbox::{
        claim_pending_for_target, consent_handoff, mark_accepted, mark_spawned,
        owner_fence_pg_tests::snapshot,
    };

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    for (channel, fresh_incarnation) in [("891290", false), ("891291", true)] {
        let fixture = consent_handoff::tests::setup(&pool, channel).await;
        let original = &fixture.0;
        let request = intake_request_from_row(original, test_executor::CHECKPOINT_WAITS).unwrap();
        let original_token = original.claim_owner.as_deref().unwrap();
        let next_incarnation = format!("{original_token}-fresh-incarnation");
        let token = if fresh_incarnation {
            next_incarnation.as_str()
        } else {
            original_token
        };
        assert_eq!(token == original_token, !fresh_incarnation);
        assert!(take_before_effects(&request, test_executor::CHECKPOINT_WAITS).is_none());
        assert!(
            scope_before_effects(original, async {
                let proof = take_before_effects(&request, test_executor::CHECKPOINT_WAITS).unwrap();
                assert!(take_before_effects(&request, test_executor::CHECKPOINT_WAITS).is_none());
                consent_handoff::return_before_record(&pool, proof)
                    .await
                    .unwrap()
            })
            .await
        );
        let rearmed = snapshot(&pool, original.id).await;
        assert_eq!(rearmed["status"], "pending");
        assert!(rearmed["claim_owner"].is_null());
        let claimed = claim_pending_for_target(&pool, "fence-worker", "claude", token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.id, original.id);
        assert_eq!(claimed.claim_owner.as_deref(), Some(token));
        assert!(mark_accepted(&pool, original.id, token).await.unwrap());
        assert!(mark_spawned(&pool, original.id, token).await.unwrap());
        let before = snapshot(&pool, original.id).await;
        assert_eq!(before["status"], "spawned");
        assert_eq!(before["last_error"], rearmed["last_error"]);
        let reclaimed_request =
            intake_request_from_row(&claimed, test_executor::CHECKPOINT_WAITS).unwrap();
        assert!(take_before_effects(&reclaimed_request, test_executor::CHECKPOINT_WAITS).is_none());
        assert!(
            !scope_before_effects(&claimed, async {
                let proof =
                    take_before_effects(&reclaimed_request, test_executor::CHECKPOINT_WAITS)
                        .unwrap();
                assert!(
                    take_before_effects(&reclaimed_request, test_executor::CHECKPOINT_WAITS)
                        .is_none()
                );
                consent_handoff::return_before_record(&pool, proof)
                    .await
                    .unwrap()
            })
            .await
        );
        assert!(take_before_effects(&reclaimed_request, test_executor::CHECKPOINT_WAITS).is_none());
        assert_eq!(snapshot(&pool, original.id).await, before);
        drop(fixture);
    }
    pool.close().await;
    db.drop().await;
}
