use super::*;

#[tokio::test]
async fn before_effects_authority_is_exact_consumed_and_scoped_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (row, _root, _store, _consent, _intent) =
        crate::db::intake_outbox::consent_handoff::tests::setup(&pool, "891213").await;
    let request = intake_request_from_row(&row, test_executor::CHECKPOINT_WAITS).unwrap();
    let http = Arc::new(serenity::Http::new("fixture"));
    let expected = Arc::new(row.id);
    let execute: ExecuteIntakeTurn<i64, WorkerTurn> = |_, expected, _, turn, _| {
        Box::pin(async move {
            assert_eq!(turn.proof.row().id, **expected);
            assert_eq!(turn.proof.row().status, IntakeOutboxStatus::Spawned);
            assert_eq!(turn.into_request()?.intake_outbox_id, Some(**expected));
            Ok(IntakeExecution::Executed)
        })
    };
    let port = (execute, test_executor::CHECKPOINT_WAITS);
    let mut changed = request.clone();
    changed.user_text.push('!');
    assert!(
        execute_before_effects(&row, port, &http, &expected, "", changed, vec![])
            .await
            .is_err()
    );
    assert!(matches!(
        execute_before_effects(&row, port, &http, &expected, "", request, vec![]).await,
        Ok(IntakeExecution::Executed)
    ));
    pool.close().await;
    db.drop().await;
}
