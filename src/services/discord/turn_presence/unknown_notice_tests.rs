use super::*;

fn observation(
    identity: ExecutionIdentity,
    label: Option<&str>,
    reason: &'static str,
    leaf: Option<&'static str>,
) -> NoticeObservation {
    NoticeObservation {
        identity,
        target_label: label.map(str::to_string),
        reason,
        hold_leaf: leaf,
        progress: false,
    }
}

fn nonce(value: &str, label: &str) -> NoticeObservation {
    observation(
        ExecutionIdentity::Nonce(value.into()),
        Some(label),
        "binding_unreadable",
        None,
    )
}

fn isolated(channel: u64) -> (tempfile::TempDir, Arc<Owner>) {
    let root = tempfile::tempdir().unwrap();
    let owner = Owner::get(Scope {
        root: Some(root.path().to_owned()),
        provider: "claude".into(),
        token_hash: "notice-test-token".into(),
        channel,
    });
    (root, owner)
}

type Sends = Arc<Mutex<Vec<String>>>;

async fn update(owner: &Arc<Owner>, observed: Option<NoticeObservation>, sends: &Sends) {
    if owner.observe(observed, true, None, Instant::now()) {
        let sends = sends.clone();
        owner
            .drive(move |reason| async move {
                lock(&sends).push(reason);
                Ok(())
            })
            .await;
    }
}

async fn first_notice(owner: &Arc<Owner>, observed: &NoticeObservation, sends: &Sends) {
    update(owner, Some(observed.clone()), sends).await;
    assert!(lock(sends).is_empty());
    tokio::time::advance(Duration::from_secs(61)).await;
    update(owner, Some(observed.clone()), sends).await;
    assert_eq!(lock(sends).len(), 1);
    assert!(owner.scope.load().unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn successful_http_with_save_failure_retries_only_the_dirty_receipt() {
    let (_root, owner) = isolated(7_180_107);
    let sends = Sends::default();
    let actual = nonce("A", "L1");
    update(&owner, Some(actual.clone()), &sends).await;
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(owner.observe(Some(actual.clone()), true, None, Instant::now()));
    let path = owner.scope.path().unwrap();
    let failed_path = path.clone();
    let sent = sends.clone();
    owner
        .drive(move |reason| async move {
            lock(&sent).push(reason);
            std::fs::create_dir_all(&failed_path).unwrap();
            Ok(())
        })
        .await;
    let receipt = lock(&owner.state)
        .receipt
        .clone()
        .expect("successful HTTP must be held in memory");
    assert!(lock(&owner.state).dirty);
    assert!(lock(&owner.state).store_error.is_some());
    assert_eq!(lock(&sends).len(), 1);
    std::fs::remove_dir(&path).unwrap();
    tokio::time::advance(Duration::from_secs(29)).await;
    update(&owner, Some(actual.clone()), &sends).await;
    assert!(!path.exists());
    tokio::time::advance(Duration::from_secs(1)).await;
    update(&owner, Some(actual), &sends).await;
    assert_eq!(owner.scope.load().unwrap(), Some(receipt));
    assert!(!lock(&owner.state).dirty);
    assert!(lock(&owner.state).store_error.is_none());
    assert_eq!(lock(&sends).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn unreadable_receipt_retries_after_30_seconds_and_clears_health_error_on_restore() {
    let (_root, original) = isolated(7_180_110);
    let sends = Sends::default();
    let actual = nonce("A", "L1");
    first_notice(&original, &actual, &sends).await;
    let scope = original.scope.clone();
    let mut saved = scope.load().unwrap().unwrap();
    saved.unknown_since = Utc::now() - chrono::Duration::seconds(120);
    saved.cause_since = saved.unknown_since;
    let old = Arc::downgrade(&original);
    drop(original);
    assert!(old.upgrade().is_none());
    let path = scope.path().unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let owner = Owner::get(scope.clone());
    update(&owner, Some(actual.clone()), &sends).await;
    let first_retry = lock(&owner.state).retry_at.unwrap();
    assert!(!lock(&owner.state).loaded);
    assert!(lock(&owner.state).store_error.is_some());
    assert!(owner.posted_at().is_none());
    tokio::time::advance(Duration::from_secs(29)).await;
    update(&owner, Some(actual.clone()), &sends).await;
    assert_eq!(lock(&owner.state).retry_at, Some(first_retry));
    tokio::time::advance(Duration::from_secs(1)).await;
    update(&owner, Some(actual.clone()), &sends).await;
    assert_eq!(lock(&owner.state).retry_at, Some(first_retry + RETRY));
    tokio::time::advance(Duration::from_secs(30)).await;
    update(&owner, Some(actual.clone()), &sends).await;
    let unhealthy = owner
        .snapshot(Instant::now())
        .expect("Unknown reached the health grace");
    assert_eq!(unhealthy.notice_state, "store_error");
    assert!(unhealthy.notice_store_error.is_some());
    assert_eq!(
        lock(&sends).len(),
        1,
        "load failure must not post an unrecorded duplicate"
    );
    std::fs::remove_dir(&path).unwrap();
    scope.save(Some(&saved)).unwrap();
    tokio::time::advance(Duration::from_secs(29)).await;
    update(&owner, Some(actual.clone()), &sends).await;
    assert!(
        !lock(&owner.state).loaded,
        "no early retry after repairing the file"
    );
    tokio::time::advance(Duration::from_secs(1)).await;
    update(&owner, Some(actual), &sends).await;
    let restored = owner
        .snapshot(Instant::now())
        .expect("restored UTC incident age remains degraded");
    assert_eq!(restored.notice_state, "sent");
    assert!(restored.notice_store_error.is_none());
    assert_eq!(owner.posted_at(), Some(saved.posted_at));
    assert_eq!(scope.load().unwrap(), Some(saved));
    assert_eq!(lock(&sends).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn late_http_cannot_suppress_a_changed_cause_or_a_recovered_same_cause() {
    for (channel, recovered, still_known) in [
        (7_180_113, false, false),
        (7_180_114, true, false),
        (7_180_108, true, true),
    ] {
        let (_root, owner) = isolated(channel);
        let sends = Sends::default();
        let actual = nonce("A", "L1");
        update(&owner, Some(actual.clone()), &sends).await;
        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(owner.observe(Some(actual.clone()), true, None, Instant::now()));
        let entered = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let task = {
            let (owner, entered, resume, sends) = (
                owner.clone(),
                entered.clone(),
                resume.clone(),
                sends.clone(),
            );
            tokio::spawn(async move {
                owner
                    .drive(move |reason| async move {
                        entered.notify_one();
                        resume.notified().await;
                        lock(&sends).push(reason);
                        Ok(())
                    })
                    .await;
            })
        };
        entered.notified().await;
        let mut next = actual;
        if recovered {
            assert!(!owner.observe(None, true, None, Instant::now()));
        } else {
            next.reason = "facts_halted";
        }
        if !still_known {
            assert!(!owner.observe(Some(next.clone()), true, None, Instant::now()));
        }
        resume.notify_one();
        task.await.unwrap();
        assert!(
            owner.posted_at().is_none(),
            "an old success cannot belong to a newer notice epoch"
        );
        assert!(owner.scope.load().unwrap().is_none());
        assert_eq!(lock(&sends).len(), 1);
        if still_known {
            update(&owner, Some(next.clone()), &sends).await;
        }
        tokio::time::advance(Duration::from_secs(59)).await;
        update(&owner, Some(next.clone()), &sends).await;
        assert_eq!(lock(&sends).len(), 1);
        tokio::time::advance(Duration::from_secs(2)).await;
        update(&owner, Some(next.clone()), &sends).await;
        assert_eq!(lock(&sends).len(), 2);
        assert_eq!(owner.scope.load().unwrap().unwrap().key.reason, next.reason);
    }
}
