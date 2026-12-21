use super::*;

#[cfg(unix)]
pub(super) fn verified(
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
