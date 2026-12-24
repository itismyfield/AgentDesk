use super::*;
use crate::services::discord::turn_finalizer::live_turn::{changed, read};
use adk_test_support::test_support::wait::{WAIT_CAP, await_within};
use serde_json::Value;
use sqlx::postgres::PgListener;
use std::time::{Duration, Instant};

async fn notice(listener: &mut PgListener) -> Value {
    let notice = await_within(listener.recv(), WAIT_CAP).await.unwrap();
    serde_json::from_str(notice.payload()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_turn_is_announced_once_a_second_and_closes_with_its_stored_id_pg() {
    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let channel = 101_640_000;
    let (f, id, owner, run) = fixture.primary(&shared, channel, |_| {}).await;
    let mut listener = PgListener::connect_with(&fixture.pool).await.unwrap();
    listener.listen("adk_dashboard").await.unwrap();

    let live = read(&shared, channel, None).await.unwrap();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].turn.turn_id, turn(&run));
    assert_eq!(live[0].turn.user_message, run.user_text);

    let hint =
        |running: bool| json!({"agent_id":null,"channel_id":channel.to_string(),"running":running});
    let began = Instant::now();
    changed(&shared, channel);
    let created = notice(&mut listener).await;
    assert_eq!(
        created,
        json!({"topic":"turn","id":turn(&run),"project_id":null,"op":"created",
            "revision":null,"hint":hint(true)})
    );
    for _ in 0..50 {
        changed(&shared, channel);
    }
    let updated = notice(&mut listener).await;
    assert_eq!(
        (&updated["op"], &updated["hint"]),
        (&json!("updated"), &hint(true))
    );
    assert!(began.elapsed() >= Duration::from_secs(1));
    assert!(
        tokio::time::timeout(Duration::from_millis(2500), listener.recv())
            .await
            .is_err()
    );

    fixture.commit(&owner, &id, &f, Some("own answer")).await;
    let port = NativeEffectPorts::new(&shared);
    assert!(port.drive(&owner, &id).await.unwrap());
    let stored = notice(&mut listener).await;
    assert_eq!(stored["id"], turn(&run));
    assert_eq!(
        (&stored["op"], &stored["hint"]),
        (&json!("updated"), &hint(false))
    );
    assert!(transcript(&fixture.pool, &turn(&run)).await.is_some());
    assert!(read(&shared, channel, None).await.unwrap().is_empty());
    sqlx::query("UPDATE session_transcripts SET assistant_message = 'stored again'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(2500), listener.recv())
            .await
            .is_err()
    );
    drop(listener);
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_that_ends_without_a_record_is_announced_as_deleted_pg() {
    let fixture = CompletionFixture::new().await;
    let shared = fixture.shared(1);
    let channel = 101_640_100;
    let (f, id, owner, run) = fixture.primary(&shared, channel, |_| {}).await;
    let mut listener = PgListener::connect_with(&fixture.pool).await.unwrap();
    listener.listen("adk_dashboard").await.unwrap();
    changed(&shared, channel);
    assert_eq!(notice(&mut listener).await["op"], "created");
    super::super::terminal::commit_fixture_effect(
        &fixture.pool,
        &owner,
        &id,
        &f,
        None,
        Disposition::Cancelled,
    )
    .await;
    let port = NativeEffectPorts::new(&shared);
    assert!(port.drive(&owner, &id).await.unwrap());
    let ended = notice(&mut listener).await;
    assert_eq!(
        (&ended["id"], &ended["op"]),
        (&json!(turn(&run)), &json!("deleted"))
    );
    assert_eq!(ended["hint"]["running"], false);
    drop(listener);
    fixture.close().await;
}
