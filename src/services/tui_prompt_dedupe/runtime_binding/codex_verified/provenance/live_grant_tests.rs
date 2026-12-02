use super::super::decisions::*;
use super::super::dormant::construction::{
    EpisodeEvidenceSnapshot, LiveGrantRequest, submit_warm, submitted_episode,
};
use super::*;
use crate::services::codex_tui::input::{
    CodexFollowupPromptSubmitOutcome as Outcome, PromptReadinessSnapshot,
};
use crate::services::tui_o::writer::actor::codex_submission::Prepared;
use crate::services::tui_o::writer::actor::p5a2_tests::Fixture;

fn evidence(f: &Fixture) -> (Arc<CancelToken>, EpisodeEvidenceSnapshot) {
    let token = Arc::new(CancelToken::from_persisted_turn_nonce(Some(
        f.launch.episode.turn_nonce.clone(),
    )));
    let evidence =
        EpisodeEvidenceSnapshot::capture(token.clone(), f.launch.episode.clone()).unwrap();
    (token, evidence)
}
fn open(f: &Fixture, prepared: &Prepared, through: u64) -> (LiveGrant, Arc<CancelToken>) {
    let (token, evidence) = evidence(f);
    let receipt = submit_warm(&evidence, &token, &f.launch.context, || Outcome::Submitted).unwrap();
    let submitted = submitted_episode(&evidence, &token, &f.launch.context, &receipt).unwrap();
    let grant = receipt
        .issue_live(
            &f.ready,
            LiveGrantRequest {
                evidence: &evidence,
                submitted: &submitted,
                prepared,
                source: &f.source,
                through,
            },
        )
        .unwrap();
    (grant, token)
}

#[tokio::test(start_paused = true)]
async fn p5a2_closed_buffered_tail_survives_unavailable_and_restore() {
    let f = Fixture::new(true).await;
    let prepared = f.prepare().await;
    let opener = f.append("task_started", "t1");
    let (mut grant, token) = open(&f, &prepared, opener);
    let terminal = f.append("task_complete", "t1");
    grant.close(terminal).unwrap();
    grant.close(terminal).unwrap();
    let closed = Lifecycle::Closed {
        final_frontier: terminal,
    };
    assert_eq!(grant.lifecycle(), closed);
    grant.unavailable(LiveReadReason::TemporarilyUnavailable);
    assert!(matches!(
        grant.range(opener..terminal),
        LiveReadDecision::Held(LiveReadReason::TemporarilyUnavailable)
    ));
    grant.restore().unwrap();
    assert_eq!(grant.lifecycle(), closed);
    assert_eq!(grant.frontier(), terminal);
    let LiveReadDecision::Granted(first) = grant.range(opener..terminal) else {
        panic!("closed buffered tail must survive")
    };
    let id = first.identity().clone();
    let successor = f.append("task_started", "t2");
    assert_eq!(
        grant.advance(terminal..successor),
        Err(E::FiniteCloseExceeded.into())
    );
    let LiveReadDecision::Granted(buffered) = grant.range(opener..terminal) else {
        panic!("original buffered range remains")
    };
    assert!(Arc::ptr_eq(&id, buffered.identity()));
    token.publish_cancel("cancel buffered output");
    assert!(matches!(
        grant.range(opener..terminal),
        LiveReadDecision::Held(LiveReadReason::Evidence(E::Cancelled))
    ));
    grant.unavailable(LiveReadReason::TemporarilyUnavailable);
    assert_eq!(grant.restore(), Err(E::Cancelled.into()));
    assert_eq!(grant.lifecycle(), closed);
    f.stop().await;
}
