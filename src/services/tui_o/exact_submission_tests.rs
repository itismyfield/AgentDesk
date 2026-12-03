use crate::db::auto_queue::test_support::TestPostgresDb;
use crate::services::tui_o::exact_episode::{
    Authority, EpisodeEvidence, EpisodeMetadata, ExactEpisodePin, SubmissionBasis,
};
use crate::services::tui_o::exact_pg::{record_episode_evidence, resolve_in_tx};
use uuid::Uuid;

fn pin() -> ExactEpisodePin {
    let record = crate::services::tui_o::exact_episode::tests::fixture().remove(0);
    let EpisodeEvidence::Pin(mut pin) = record.evidence else {
        panic!("fixture pin");
    };
    pin.episode = Uuid::new_v4();
    pin.source = None;
    pin
}

async fn persist_pin(pool: &sqlx::PgPool, pin: &ExactEpisodePin) {
    crate::services::discord::health::test_support::install_runtime_ports_for_tests();
    record_episode_evidence(
        true,
        pool,
        &EpisodeMetadata::new(
            pin.episode,
            Uuid::new_v4(),
            EpisodeEvidence::Pin(pin.clone()),
        ),
    )
    .await
    .unwrap()
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn exact_submission_pg_attempt_before_closure_never_becomes_no_attempt() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let pin = pin();
    persist_pin(&pool, &pin).await;
    let attempt = EpisodeMetadata::new(
        pin.episode,
        Uuid::new_v4(),
        EpisodeEvidence::InputAttemptBegun {
            nonce: Uuid::new_v4(),
        },
    );
    record_episode_evidence(true, &pool, &attempt)
        .await
        .unwrap();
    let closure = EpisodeMetadata::new(
        pin.episode,
        Uuid::new_v4(),
        EpisodeEvidence::SubmissionClosed {
            generation: pin.born_generation,
            basis: SubmissionBasis::NoAttempt,
            policy_version: pin.context.policy_version,
        },
    );
    assert!(
        record_episode_evidence(true, &pool, &closure)
            .await
            .is_err()
    );
    let mut connection = pool.acquire().await.unwrap();
    assert_eq!(
        resolve_in_tx(&mut connection, pin.episode)
            .await
            .unwrap()
            .authority(),
        Authority::Pending
    );
}
