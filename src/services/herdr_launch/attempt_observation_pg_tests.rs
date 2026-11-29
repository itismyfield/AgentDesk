use super::*;
use crate::db::auto_queue::test_support::TestPostgresDb;

async fn facts(pool: &PgPool, nonce: &str, count: usize) -> Vec<String> {
    crate::test_support::wait::poll_within(
        async || {
            let facts: Vec<String> = sqlx::query_scalar(
                "SELECT fact FROM hosted_execution_attempt_observations
                 WHERE execution_nonce = $1 ORDER BY fact",
            )
            .bind(nonce)
            .fetch_all(pool)
            .await
            .map_err(|error| error.to_string())?;
            if facts.len() != count {
                return Err(format!("expected {count} observations, saw {facts:?}"));
            }
            Ok(facts)
        },
        std::time::Duration::from_secs(10),
        "durable launch observations",
    )
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn launch_observations_distinguish_lost_reply_from_placed_evidence_gap_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_row(&pool, None).await;
    let lost = Arc::new(FakeHost::new(HerdrCreateOutcome::Indeterminate(
        "reply EOF".into(),
    )));
    let launch_once =
        |host: Arc<FakeHost>| launch_herdr_session(&pool, launch(Some(endpoint())), command, host);
    let Ok(HerdrLaunchOutcome::Indeterminate {
        execution_nonce, ..
    }) = launch_once(lost.clone()).await
    else {
        panic!("the missing acknowledgement leaves the launch indeterminate");
    };
    assert_eq!(
        facts(&pool, &execution_nonce, 2).await,
        ["create_indeterminate", "pending_installed"]
    );
    let HostedRecord::Known(pending) = decoded(stored(&pool).await) else {
        panic!("the launch keeps its Pending");
    };
    assert!(pending.location.is_none() && pending.expected.is_none());
    assert_eq!(lost.creates.load(Ordering::SeqCst), 1);

    sqlx::query("DELETE FROM sessions WHERE session_key = $1")
        .bind(SESSION_KEY)
        .execute(&pool)
        .await
        .unwrap();
    seed_row(&pool, None).await;
    let host = Arc::new(FakeHost::created("placed"));
    *host.evidence.lock().unwrap() = Err(EvidenceGap::NoneYet);
    let Ok(HerdrLaunchOutcome::Launched {
        execution_nonce,
        evidence: Err(EvidenceGap::NoneYet),
        ..
    }) = launch_once(host.clone()).await
    else {
        panic!("an acknowledged create leaves a placed Pending");
    };
    assert_eq!(
        facts(&pool, &execution_nonce, 4).await,
        [
            "create_confirmed",
            "evidence_unconfirmed",
            "location_recorded",
            "pending_installed"
        ]
    );

    *host.evidence.lock().unwrap() = Ok(100);
    assert!(
        matches!(launch_once(host.clone()).await, Ok(HerdrLaunchOutcome::Launched {
            execution_nonce: nonce, evidence: Ok(()), ..
        }) if nonce == execution_nonce)
    );
    assert_eq!(host.creates.load(Ordering::SeqCst), 1);
    assert_eq!(
        facts(&pool, &execution_nonce, 6).await,
        [
            "create_confirmed",
            "evidence_recorded",
            "evidence_unconfirmed",
            "location_recorded",
            "pending_installed",
            "reobserve_placed"
        ]
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unavailable_observation_table_does_not_fail_launch_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_row(&pool, None).await;
    sqlx::query(
        "ALTER TABLE hosted_execution_attempt_observations RENAME TO unavailable_observations",
    )
    .execute(&pool)
    .await
    .unwrap();

    let host = Arc::new(FakeHost::created("pane"));
    let result = launch_herdr_session(&pool, launch(Some(endpoint())), command, host.clone()).await;
    assert!(matches!(
        result,
        Ok(HerdrLaunchOutcome::Launched {
            evidence: Ok(()),
            ..
        })
    ));
    assert_eq!(host.creates.load(Ordering::SeqCst), 1);
    pool.close().await;
    db.drop().await;
}
