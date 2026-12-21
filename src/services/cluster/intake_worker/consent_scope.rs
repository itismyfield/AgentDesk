use super::*;

#[cfg(unix)]
pub(super) mod scope_key {
    pub struct WorkerScopeKey(pub(super) ());
}

#[cfg(unix)]
fn verified(
    proof: BeforeEffects,
    request: &IntakeRequest,
    waits: CheckpointWaits,
) -> Option<BeforeEffects> {
    intake_request_from_row(proof.row(), waits)
        .is_ok_and(|original| original == *request)
        .then_some(proof)
}

impl WorkerTurn {
    pub fn into_request(self) -> Result<IntakeRequest, &'static str> {
        #[cfg(unix)]
        verified(self.proof, &self.request, self.waits)
            .ok_or("worker request does not match spawned intake")?;
        Ok(self.request)
    }
}

pub(super) async fn execute_before_effects<S, T: From<WorkerTurn>>(
    row: &IntakeOutboxRow,
    (execute, waits): (ExecuteIntakeTurn<S, T>, CheckpointWaits),
    http: &Arc<serenity::http::Http>,
    shared: &Arc<S>,
    token: &str,
    request: IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
) -> Result<IntakeExecution, Box<dyn std::error::Error + Send + Sync>> {
    #[cfg(not(unix))]
    let _ = (row, waits);
    execute(
        http,
        shared,
        token,
        WorkerTurn {
            request,
            #[cfg(unix)]
            proof: BeforeEffects::issue(scope_key::WorkerScopeKey(()), row),
            #[cfg(unix)]
            waits,
        }
        .into(),
        uploads,
    )
    .await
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
        let proof = verified(
            BeforeEffects::issue(scope_key::WorkerScopeKey(()), original),
            &request,
            test_executor::CHECKPOINT_WAITS,
        )
        .unwrap();
        assert!(
            consent_handoff::return_before_record(&pool, proof)
                .await
                .unwrap()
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
        let proof = verified(
            BeforeEffects::issue(scope_key::WorkerScopeKey(()), &claimed),
            &reclaimed_request,
            test_executor::CHECKPOINT_WAITS,
        )
        .unwrap();
        assert!(
            !consent_handoff::return_before_record(&pool, proof)
                .await
                .unwrap()
        );
        assert_eq!(snapshot(&pool, original.id).await, before);
        drop(fixture);
    }
    pool.close().await;
    db.drop().await;
}
