use super::*;

#[tokio::test]
async fn before_effects_authority_is_exact_consumed_and_scoped_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let id = crate::db::intake_outbox::owner_fence_pg_tests::seed(&pool, "891213", "spawned", true)
        .await;
    let row = sqlx::query_as::<_, IntakeOutboxRow>("SELECT * FROM intake_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let request = intake_request_from_row(&row, |_| false).unwrap();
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
    let port: (_, CheckpointWaits) = (execute, |_| false);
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

#[tokio::test(flavor = "current_thread")]
async fn configured_o_home_admission_waits_for_matching_execution_writer_pg() {
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode,
        owner_record::{output, snapshot::tests::Fixture},
        pg_tests::ctx_for_channel,
        try_route_intake,
    };
    use crate::services::tui_o::{channel_policy::BootChannels, cutover, ownership::execution};

    let root = crate::config::TestRuntimeRootGuard::new();
    let f = Fixture::new("8486001").await;
    let channel = f.channel.parse().unwrap();
    let boot = |local: &str| {
        let config = serde_json::from_value(serde_json::json!({
            "server": {},
            "cluster": {"enabled":true,"instance_id":local,"gateway_preferred_instance_id":"mac-a"},
            "agents":[{"id":"custody-agent","name":"fixture",
                "channels":{"claude":{"id":f.channel,"runtime":"tui","o_home":"mac-b"}}}],
            "tui_o":{"writer":{"all_tui":true}}
        }))
        .unwrap();
        BootChannels::validate(&config).unwrap()
    };
    let gateway = boot("mac-a");
    let gateway_guard = cutover::test_override::force_boot(gateway.clone());
    let mut ctx = ctx_for_channel(IntakeRoutingMode::Disabled, &f.channel);
    ctx.leader_instance_id = "mac-a";
    assert!(intake_route::unread_writer("claude", channel).is_none());
    let decision = try_route_intake(&f.pool, &ctx).await;
    let IntakeRouterDecision::Forwarded {
        target_instance_id,
        outbox_id,
        ..
    } = decision
    else {
        panic!("expected durable O home delivery, got {decision:?}")
    };
    assert_eq!(target_instance_id, "mac-b");
    assert!(matches!(
        try_route_intake(&f.pool, &ctx).await,
        IntakeRouterDecision::Forwarded { outbox_id: same, .. } if same == outbox_id
    ));
    assert!(sqlx::query_scalar::<_,bool>(
        "SELECT routing_receipt_id IS NOT NULL AND owner_instance_id=target_instance_id AND owner_generation=0 FROM intake_outbox WHERE id=$1"
    ).bind(outbox_id).fetch_one(&f.pool).await.unwrap());
    let scope = output::Scope {
        pool: f.pool.clone(),
        provider: "claude".into(),
    };
    let acquire_output = || output::acquire(Some(&scope), &f.channel, "body", None);
    gateway.install_execution_observation(
        channel,
        execution::read_observation(&f.pool, "claude", channel, "mac-a", || Ok(false)).await,
    );
    assert!(intake_route::remote_writer("claude", channel).is_some());
    assert!(intake_route::unread_writer("claude", channel).is_none());
    let worker = boot("mac-b");
    let worker_guard = cutover::test_override::force_boot(worker.clone());
    assert!(intake_route::worker_required("claude"));
    let row = claim_pending_for_worker(&f.pool, "mac-b", "claude", "worker-token", &[], true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.id, outbox_id);
    assert!(!o_home_ready(&row, "claude", channel, "mac-b").await);
    assert!(acquire_output().await.is_err());
    let permit = execution::read_observation(&f.pool, "claude", channel, "mac-b", || Ok(false))
        .await
        .map_err(|error| error.reason)
        .unwrap()
        .unwrap();
    let (fence, facts, _) = crate::db::o_channel_activation::owner::facts(
        &f.pool,
        "claude",
        &f.channel,
        "mac-b",
        permit.generation,
    )
    .await
    .unwrap();
    assert_eq!(facts.open_intake, 0);
    fence.release().await.unwrap();
    worker.install_execution(channel, Some(Ok(permit)));
    assert!(o_home_ready(&row, "claude", channel, "mac-b").await);
    assert!(
        cutover::boot_ownership()
            .iter()
            .any(|(id, _, candidate)| *id == channel && candidate.is_some())
    );
    let accept = intake_route::test_probe::answers(&[true]);
    assert!(
        !hold_off_o_gateway(
            &f.pool,
            &row,
            "worker-token",
            "claude",
            ChannelId::new(channel),
            "mac-b",
            "final"
        )
        .await
        .unwrap()
    );
    assert!(acquire_output().await.is_err());
    let mut stale = row;
    stale.owner_generation = None;
    assert!(!o_home_ready(&stale, "claude", channel, "mac-b").await);
    drop(accept);
    drop(worker_guard);
    drop(gateway_guard);
    f.finish().await;
    drop(root);
}
