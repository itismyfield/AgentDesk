use super::*;

struct Release(Option<std::sync::mpsc::Sender<()>>);

impl Release {
    fn now(&mut self) {
        if let Some(release) = self.0.take() {
            let _ = release.send(());
        }
    }
}

impl Drop for Release {
    fn drop(&mut self) {
        self.now();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn clear_waits_for_pane_projection_after_authorized_create_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_row(&pool, None).await;
    let owner = owner(CHANNEL);
    let wait = std::time::Duration::from_secs(10);
    let (projecting, arrived) = std::sync::mpsc::channel();
    let (resume, resumed) = std::sync::mpsc::channel();
    let mut release = Release(Some(resume));
    let resumed = Mutex::new(resumed);
    let _watch = clear_epoch::test_support::watch(
        &owner,
        clear_epoch::test_support::Point::Projecting,
        move || {
            projecting.send(()).unwrap();
            tokio::task::block_in_place(|| {
                resumed
                    .lock()
                    .unwrap()
                    .recv_timeout(wait)
                    .expect("projection barrier is released");
            });
        },
    );
    let host = core();
    let task_endpoint = endpoint(&host);
    let task_pool = pool.clone();
    let launch = tokio::spawn(async move {
        start_session(&task_pool, launch(Some(task_endpoint)), command, None).await
    });
    arrived
        .recv_timeout(wait)
        .expect("create returned before the pane projection");
    assert_eq!(host.world().sessions.len(), 1);
    let HostedRecord::Known(pending) = decoded(stored(&pool).await) else {
        panic!("missing Pending")
    };
    assert_eq!(pending.state, HostedState::Pending);
    assert!(pending.location.is_none(), "the pane is not projected yet");
    let clear = Arc::new(clear_epoch::begin_clear(
        &owner.provider,
        &owner.discord_token_hash,
        owner.channel_id.parse().unwrap(),
    ));
    let (polled, first_poll) = tokio::sync::oneshot::channel();
    let waiter = tokio::spawn(async move {
        let idle = clear.wait_idle();
        tokio::pin!(idle);
        let pending = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(idle.as_mut(), cx).is_pending())
        })
        .await;
        let _ = polled.send(pending);
        if pending {
            idle.await;
        }
    });
    let first_pending = tokio::time::timeout(wait, first_poll)
        .await
        .expect("the independent clear waiter was polled")
        .unwrap();
    assert!(
        first_pending,
        "clear must remain pending after I/O until pane projection finishes"
    );
    assert!(!waiter.is_finished());
    release.now();
    assert!(
        tokio::time::timeout(wait, launch)
            .await
            .unwrap()
            .unwrap()
            .is_ok()
    );
    tokio::time::timeout(wait, waiter)
        .await
        .expect("clear observes launch completion")
        .unwrap();
    let HostedRecord::Known(projected) = decoded(stored(&pool).await) else {
        panic!("missing projection")
    };
    assert_eq!(projected.execution_nonce, pending.execution_nonce);
    assert_eq!(projected.location.unwrap().pane_id, "t0");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_launch_caller_leaves_the_core_create_exclusive_until_projection_pg() {
    use crate::services::hosted_launch::unplaced::launch_in_flight;
    use crate::services::session_host::{HostKindMarker, read_host_kind_marker};
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_row(&pool, None).await;
    let host = core();
    let owner = owner(CHANNEL);
    let wait = std::time::Duration::from_secs(10);
    let (entered, received) = std::sync::mpsc::channel();
    let (resume, resumed) = std::sync::mpsc::channel();
    let mut release = Release(Some(resume));
    host.world().on_create = Some(Box::new(move |session| {
        entered.send(session.key.clone()).unwrap();
        resumed.recv_timeout(wait).unwrap();
    }));
    let request = launch(Some(endpoint(&host)));
    let task_pool = pool.clone();
    let caller =
        tokio::spawn(async move { start_session(&task_pool, request, command, None).await });
    let nonce = received.recv_timeout(wait).unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    let HostedRecord::Known(row) = decoded(stored(&pool).await) else {
        panic!("missing pending launch")
    };
    assert_eq!(row.state, HostedState::Pending);
    assert_eq!(row.execution_nonce, nonce);
    assert_eq!(
        read_host_kind_marker(&owner.logical_key),
        HostKindMarker::Known(HostKind::HerdrCore)
    );
    assert!(launch_in_flight(&nonce));
    let clear = clear_epoch::begin_clear(
        &owner.provider,
        &owner.discord_token_hash,
        CHANNEL.parse().unwrap(),
    );
    release.now();
    tokio::time::timeout(wait, clear.wait_idle()).await.unwrap();
    drop(clear);
    let rival = start_session(&pool, launch(Some(endpoint(&host))), command, None).await;
    assert!(
        matches!(
            rival,
            Err(HostedLaunchError::Occupied(Some(HostedState::Pending)))
        ),
        "{rival:?}"
    );
    assert_eq!(host.world().sessions.len(), 1);
    let HostedRecord::Known(placed) = decoded(stored(&pool).await) else {
        panic!("missing projection")
    };
    assert_eq!(placed.expected.unwrap().binding_nonce, nonce);
    assert_eq!(placed.location.unwrap().pane_id, "t0");
    assert!(!launch_in_flight(&nonce));
}

#[tokio::test]
async fn a_placed_pending_keeps_its_first_evidence_despite_a_late_unsent_result_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        HostedLookup, HostedLookupKey, load_hosted_execution_pg, record_launch_evidence_pg,
    };
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let owner = owner(CHANNEL);
    let mut placed = pending(&owner, "n1");
    let at = location("t0");
    placed.location = Some(at.clone());
    seed_row(&pool, Some(wire(&placed))).await;
    let unsent = HostedLaunchError::NotSent("connect refused".into());
    assert_eq!(
        retire_unsent_for_test(&pool, &owner, "n1", unsent.clone()).await,
        unsent
    );
    assert_eq!(stored(&pool).await, Some(wire(&placed)));
    for pid in [100, 500] {
        let key = HostedLookupKey::SessionKey(SESSION_KEY);
        let HostedLookup::Found(row) = load_hosted_execution_pg(&pool, key).await else {
            panic!("missing placed launch")
        };
        let result =
            record_launch_evidence_pg(&pool, &row, &owner, "n1", at.clone(), expected("n1", pid))
                .await;
        assert_eq!(result.is_ok(), pid == 100);
    }
    placed.expected = Some(expected("n1", 100));
    assert_eq!(stored(&pool).await, Some(wire(&placed)));
}
