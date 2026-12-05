use crate::domain::campaign::candidate_seal::*;
use crate::domain::campaign::workspace::WorkspaceObservation;
use crate::services::campaign_execution::{
    control::test_support as domain,
    evidence_gate::{
        test_support::{REPO, claim, workspace},
        tests::{OUTPUT, seal},
    },
};

#[test]
fn seal_rejects_moved_dirty_foreign_or_unbound_claims_and_any_replacement() {
    let binding = domain::binding(&domain::running());
    let claim_h1 = claim(&binding, OUTPUT);
    let attempt = |workspace: &WorkspaceObservation, identity: &str| {
        CandidateSeal::seal(
            &binding,
            &claim_h1,
            identity,
            workspace,
            "pin",
            domain::now(),
        )
    };
    assert_eq!(
        attempt(&workspace("editing-h2"), REPO),
        Err(SealError::WrongHead)
    );
    let mut dirty = workspace(OUTPUT);
    dirty.untracked_dirty = true;
    assert_eq!(attempt(&dirty, REPO), Err(SealError::Dirty));
    assert_eq!(
        attempt(&workspace(OUTPUT), "github.com/fork/AgentDesk"),
        Err(SealError::RepositoryMismatch)
    );
    let mut other = binding.clone();
    other.attempt_id = "other".into();
    let foreign_claim = claim(&other, OUTPUT);
    assert_eq!(
        CandidateSeal::seal(
            &binding,
            &foreign_claim,
            REPO,
            &workspace(OUTPUT),
            "pin",
            domain::now()
        ),
        Err(SealError::ClaimMismatch)
    );
    let first = seal(&binding);
    let mut later = workspace(OUTPUT);
    later.observed_at = domain::now() + chrono::Duration::minutes(5);
    let retry = CandidateSeal::seal(&binding, &claim_h1, REPO, &later, "pin", later.observed_at);
    retry.unwrap().confirm_retry(&first).unwrap();
    let replacement = CandidateSeal::seal(
        &binding,
        &claim(&binding, "output-h2"),
        REPO,
        &workspace("output-h2"),
        "pin",
        domain::now(),
    )
    .unwrap();
    assert_eq!(replacement.seal_id, first.seal_id);
    assert_eq!(
        replacement.confirm_retry(&first),
        Err(SealError::AlreadySealed)
    );
}
