use super::*;

#[tokio::test]
async fn parked_timer_reservation_retries_the_claimed_nonce_without_taking_new_input_pg() {
    use crate::db::dispatched_sessions::hosted_execution::{
        ExpectedExecution, HostedExecution, HostedLocation, HostedOwner, HostedRecord, HostedState,
        ProcessStamp, SourceRef,
    };
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let root = tempfile::tempdir().unwrap();
    let execution = Uuid::new_v4();
    let owner = HostedOwner {
        provider: "antigravity".into(),
        channel_id: "7".into(),
        discord_token_hash: "fixture".into(),
        logical_key: "timer-boot".into(),
        owner_node: "fixture-node".into(),
        runtime_root: root.path().display().to_string(),
    };
    let source = SourceRef {
        channel: owner.channel_id.clone(),
        provider: owner.provider.clone(),
        logical_key: owner.logical_key.clone(),
        runtime_root: owner.runtime_root.clone(),
        execution_nonce: execution.simple().to_string(),
        initial_source: Some(format!(
            "{}:{}",
            Uuid::new_v4(),
            root.path().join("relay").display()
        )),
        baseline_event_seq: None,
    };
    let mut record = HostedExecution::pending(owner, source.execution_nonce.clone(), source);
    record.state = HostedState::Bound;
    record.location = Some(HostedLocation {
        host: "herdr".into(),
        execution_node: "fixture-node".into(),
        endpoint_config_key: "fixture".into(),
        socket_addr: root.path().join("sock").display().to_string(),
        named_session: "timer-boot".into(),
        pane_id: "fixture-pane".into(),
    });
    let process = ProcessStamp {
        pid: 11,
        start: "fixture-start".into(),
    };
    record.expected = Some(ExpectedExecution {
        binding_provider: record.owner.provider.clone(),
        binding_nonce: record.execution_nonce.clone(),
        root: process.clone(),
        provider_process: process,
        provenance: "fixture".into(),
    });
    assert!(matches!(
        HostedRecord::decode(Some(&serde_json::to_value(&record).unwrap())),
        HostedRecord::Known(_)
    ));
    let next = Uuid::new_v4();
    let timer = TurnLease {
        key: TurnKey {
            destination: id(7),
            id: id(crate::services::tui_input::input_key::SYNTHETIC_KEY_BASE + 7),
            nonce: Uuid::new_v4(),
        },
        revision: id(1),
    };
    sqlx::query("INSERT INTO sessions(session_key,provider,status,identity_kind,channel_id,discord_token_hash,instance_id,hosted_execution,active_turn_nonce)
                 VALUES ('timer-boot','antigravity','turn_active','discord_channel','7','fixture','fixture-node',$1,$2)")
        .bind(sqlx::types::Json(&record)).bind(next.to_string()).execute(&pool).await.unwrap();
    let claim = || boot_recovery::check_owner(&pool, &record, Some(timer));
    let read = || {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT active_turn_nonce FROM sessions WHERE session_key='timer-boot'",
        )
        .fetch_one(&pool)
    };
    assert!(!claim().await.unwrap());
    assert_eq!(read().await.unwrap(), Some(next.to_string()));
    sqlx::query(
        "UPDATE sessions SET active_turn_nonce=NULL,status='idle' WHERE session_key='timer-boot'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(claim().await.unwrap());
    assert_eq!(read().await.unwrap(), Some(timer.key.nonce.to_string()));
    assert!(unfinished(root.path(), 7).unwrap().is_empty());
    assert!(claim().await.unwrap());
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    drop(
        LiveReplay::reserve_recorded(
            root.path(),
            &gate,
            epoch,
            timer,
            (execution, &[], None),
            None,
        )
        .unwrap(),
    );
    let restored = unfinished(root.path(), 7).unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].lease, timer);
}

pub(crate) async fn check_timer_settlement(
    root: &std::path::Path,
    prompt: &crate::services::agy_acp::relay::output::RecordedPrompt,
    expected_body: &str,
) {
    let (key, execution) = prompt.ownership();
    let lease = TurnLease {
        key,
        revision: id(1),
    };
    let gate = OwnershipGate::default();
    let epoch = gate.acquired();
    let mut live =
        LiveReplay::reserve_recorded(root, &gate, epoch, lease, (execution, &[], None), None)
            .unwrap();
    let plan = live.seal(prompt, None, &[], None).unwrap();
    assert_eq!(plan.done_body(), Some(expected_body));
    let footer = plan.footer.payload.clone();
    assert_eq!(footer.is_empty(), expected_body.is_empty());
    drop(live);
    let wire = Wire::default();
    let effects = Effects::default();
    effects.active.set(Some(lease));
    effects.session.set(Some(lease));
    effects.queued.set(true);
    for _ in 0..16 {
        let states =
            crate::services::tui_o::store::agy_delivery::survey(root, key.destination.get())
                .unwrap();
        let plan = states
            .into_iter()
            .find(|s| s.lease() == lease)
            .unwrap()
            .restore_plan()
            .unwrap();
        let mut replay = Replay::recover_recorded(root, &gate, epoch, &plan).unwrap();
        if replay.advance(&wire, &Delivery, &effects).await.unwrap() == Progress::Complete {
            break;
        }
    }
    assert!(unfinished(root, key.destination.get()).unwrap().is_empty());
    let expected = if expected_body.is_empty() {
        vec![]
    } else {
        vec![expected_body, footer.as_str()]
    };
    let posts = wire.messages.lock().unwrap();
    assert_eq!(
        posts
            .iter()
            .map(|msg| msg.content.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!((effects.releases.get(), effects.claims.get()), (1, 1));
}
