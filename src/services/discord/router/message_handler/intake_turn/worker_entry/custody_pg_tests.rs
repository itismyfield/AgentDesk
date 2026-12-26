use super::*;
use crate::db::{intake_outbox as outbox, test_postgres_db::TestPostgresDb};
use crate::services::cluster::intake_router_hook::owner_record::{custody, output};
use custody::SwitchReadiness::{Unavailable, Wait};
use serde_json::json;

fn payload(channel: &str, message: &str, gateway: &str) -> outbox::InsertPendingPayload {
    outbox::InsertPendingPayload {
        target_instance_id: gateway.into(),
        forwarded_by_instance_id: gateway.into(),
        required_labels: json!([]),
        execution_requirements: json!({}),
        attachment_refs: json!([]),
        channel_id: channel.into(),
        user_msg_id: message.into(),
        replay_source_message_ids: Some(vec![message.into()]),
        request_owner_id: "100".into(),
        request_owner_name: Some("operator".into()),
        user_text: format!("original {message}"),
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: "foreground".into(),
        merge_consecutive: false,
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: false,
        agent_id: "custody-agent".into(),
        provider: "claude".into(),
    }
}
async fn promote_fixture(
    pool: &sqlx::PgPool,
    delivery: i64,
    target: &str,
    expected: Option<(&str, i64)>,
    readiness: custody::SwitchReadiness,
) -> Result<bool, sqlx::Error> {
    if let Some((owner, generation)) = expected
        && readiness != Wait
    {
        use crate::services::cluster::intake_router_hook::owner_record::{OwnerIdentity, cleanup};
        let (provider, channel): (String, String) =
            sqlx::query_as("SELECT provider,channel_id FROM intake_outbox WHERE id=$1")
                .bind(delivery)
                .fetch_one(pool)
                .await?;
        sqlx::query(
            "UPDATE intake_outbox SET target_instance_id=$2 WHERE id=$1 AND routing_state='held'",
        )
        .bind(delivery)
        .bind(target)
        .execute(pool)
        .await?;
        cleanup::request(
            pool,
            &OwnerIdentity::new(&provider, &channel),
            (owner, generation),
            delivery,
            target,
            12,
        )
        .await?;
        sqlx::query("UPDATE intake_session_owners SET routing_cleanup_deadline=NOW()-INTERVAL '1 second' WHERE provider=$1 AND raw_channel_id=$2 AND generation=$3").bind(provider).bind(channel).bind(generation).execute(pool).await?;
    }
    custody::promote(pool, delivery, target, expected, readiness).await
}

async fn stage(
    pool: &sqlx::PgPool,
    p: &outbox::InsertPendingPayload,
    generation: Option<i64>,
    grace: i32,
) -> i64 {
    custody::stage(
        pool,
        custody::StageRequest {
            payload: p,
            home_revision: 0,
            wait_generation: generation,
            grace_seconds: grace,
        },
    )
    .await
    .unwrap()
}
async fn claim(pool: &sqlx::PgPool, target: &str) -> outbox::IntakeOutboxRow {
    outbox::claim_pending_for_target_except(pool, target, "claude", "worker-token", &[])
        .await
        .unwrap()
        .expect("actual claim must accept routed local as well as forwarded")
}
async fn seed(pool: &sqlx::PgPool) {
    sqlx::query("INSERT INTO agents(id,name,provider) VALUES('custody-agent','custody','claude')")
        .execute(pool)
        .await
        .unwrap();
}
fn request(row: &outbox::IntakeOutboxRow) -> IntakeRequest {
    IntakeRequest {
        intake_outbox_id: Some(row.id),
        channel_id: ChannelId::new(row.channel_id.parse().unwrap()),
        user_msg_id: MessageId::new(row.user_msg_id.parse().unwrap()),
        source_message_ids: vec![MessageId::new(row.user_msg_id.parse().unwrap())],
        busy_followup_retry_user_msg_id: MessageId::new(row.user_msg_id.parse().unwrap()),
        request_owner: UserId::new(100),
        request_owner_name: "operator".into(),
        user_text: row.user_text.clone(),
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        merge_consecutive: false,
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: Some(false),
        turn_kind: crate::services::cluster::intake_turn::TurnKind::Foreground,
        prompt_origin: crate::services::cluster::intake_turn::IntakePromptOrigin::Unknown,
        preserve_on_cancel: false,
    }
}
async fn start(pool: &sqlx::PgPool, id: i64, executor: &str) {
    let status: String = sqlx::query_scalar("SELECT status FROM intake_outbox WHERE id=$1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    if status == "accepted" {
        assert!(
            outbox::mark_spawned(pool, id, "worker-token")
                .await
                .unwrap()
        );
    }
    output::tests::start_delivery(
        pool,
        id,
        (executor, "worker-token", "runtime-one"),
        &json!({"native":"exact-session","driver":"tui"}),
    )
    .await;
}

struct RuntimeRoot {
    _live: crate::config_live_reload::TestLiveGuard,
    root: tempfile::TempDir,
    previous: Option<std::ffi::OsString>,
}
impl RuntimeRoot {
    fn new() -> Self {
        let lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let live = crate::config_live_reload::test_live_guard(lock);
        let root = tempfile::tempdir().unwrap();
        let previous = std::env::var_os("AGENTDESK_ROOT_DIR");
        // SAFETY: the process-wide test environment lock is held until Drop restores the root.
        unsafe {
            std::env::set_var("AGENTDESK_ROOT_DIR", root.path());
        }
        let mut config = crate::config::Config::default();
        config.data.dir = root.path().join("data");
        crate::config_live_reload::install(config);
        Self {
            _live: live,
            root,
            previous,
        }
    }
}
impl Drop for RuntimeRoot {
    fn drop(&mut self) {
        // SAFETY: the environment lock still belongs to this fixture.
        unsafe {
            match self.previous.take() {
                Some(value) => std::env::set_var("AGENTDESK_ROOT_DIR", value),
                None => std::env::remove_var("AGENTDESK_ROOT_DIR"),
            }
        }
    }
}

#[tokio::test]
async fn custody_pg_preexisting_unreceipted_open_delivery_is_preserved_not_replayed_pg() {
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, acquire_owner_in_tx,
    };
    let runtime = RuntimeRoot::new();
    assert!(runtime.root.path().exists());
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed(&pool).await;
    for (index, (status, released)) in [("accepted", false), ("spawned", false), ("spawned", true)]
        .into_iter()
        .enumerate()
    {
        let channel = (733670 + index).to_string();
        let identity = OwnerIdentity::new("claude", &channel);
        let mut tx = pool.begin().await.unwrap();
        custody::lock(&mut tx, &identity).await.unwrap();
        acquire_owner_in_tx(&mut tx, &identity, "old")
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let old:i64=sqlx::query_scalar("INSERT INTO intake_outbox(target_instance_id,forwarded_by_instance_id,channel_id,user_msg_id,request_owner_id,user_text,turn_kind,agent_id,provider,status,claim_owner) VALUES('old','gateway',$1,'401','100','old input','foreground','custody-agent','claude',$2,'gone-control') RETURNING id")
            .bind(&channel).bind(status).fetch_one(&pool).await.unwrap();
        if released {
            sqlx::query("UPDATE intake_session_owners SET status='released' WHERE provider='claude' AND raw_channel_id=$1").bind(&channel).execute(&pool).await.unwrap();
        }
        let p = payload(&channel, "402", "gateway");
        let fresh = stage(&pool, &p, Some(0), 0).await;
        assert!(
            promote_fixture(&pool, fresh, "home", Some(("old", 0)), Unavailable)
                .await
                .unwrap()
        );
        let row = claim(&pool, "home").await;
        assert_eq!(row.id, fresh);
        assert!(
            outbox::mark_accepted(&pool, fresh, "worker-token")
                .await
                .unwrap()
        );
        start(&pool, fresh, "home").await;
        let preserved: (String, String) =
            sqlx::query_as("SELECT status,replay_disposition FROM intake_outbox WHERE id=$1")
                .bind(old)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(preserved, ("unknown".into(), "withheld".into()));
        assert!(
            outbox::claim_pending_for_target_except(&pool, "old", "claude", "old-restart", &[])
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            sqlx::query("UPDATE intake_outbox SET status='pending' WHERE id=$1")
                .bind(old)
                .execute(&pool)
                .await
                .is_err(),
            "old source cannot rearm even with old control restored"
        );
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn owner_cleanup_unclaimed_legacy_pending_keeps_fifo_and_executes_once_pg() {
    let _runtime = RuntimeRoot::new();
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, acquire_owner_in_tx,
    };
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed(&pool).await;
    for (index, (old, target)) in [("mac-a", "mac-b"), ("mac-b", "mac-a")]
        .into_iter()
        .enumerate()
    {
        let channel = (73369410 + index).to_string();
        let identity = OwnerIdentity::new("claude", &channel);
        let mut tx = pool.begin().await.unwrap();
        acquire_owner_in_tx(&mut tx, &identity, old).await.unwrap();
        tx.commit().await.unwrap();
        let original = payload(&channel, "701", old);
        let old_id = outbox::insert_pending(&pool, &original, 1, None)
            .await
            .unwrap();
        let newer = payload(&channel, "702", "gateway");
        let later = stage(&pool, &newer, Some(0), 0).await;
        assert!(
            !promote_fixture(&pool, later, target, Some((old, 0)), Unavailable)
                .await
                .unwrap(),
            "older unstarted input must remain first"
        );
        let preserved: (String, String, serde_json::Value) = sqlx::query_as(
            "SELECT status,user_text,attachment_refs FROM intake_outbox WHERE id=$1",
        )
        .bind(old_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            preserved,
            (
                "unknown".into(),
                original.user_text.clone(),
                original.attachment_refs.clone()
            )
        );
        assert!(
            outbox::claim_pending_for_target_except(&pool, old, "claude", "old-control", &[])
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            promote_fixture(&pool, old_id, target, Some((target, 1)), Wait)
                .await
                .unwrap()
        );
        let row = claim(&pool, target).await;
        assert_eq!(row.id, old_id);
        let shared =
            crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
        let http = Arc::new(serenity::Http::new("fixture"));
        assert!(matches!(
            execute_intake_turn_core(&http, &shared, "fixture", request(&row), vec![])
                .await
                .unwrap(),
            IntakeExecution::Deferred
        ));
        assert!(
            outbox::mark_accepted(&pool, old_id, "worker-token")
                .await
                .unwrap()
        );
        start(&pool, old_id, target).await;
        assert!(
            outbox::claim_pending_for_target_except(&pool, old, "claude", "old-control", &[])
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !promote_fixture(&pool, later, target, Some((target, 1)), Wait)
                .await
                .unwrap(),
            "newer source must wait while older delivery is open"
        );
    }
    pool.close().await;
}

#[tokio::test]
async fn adopted_thread_input_runs_once_on_its_own_node_pg() {
    use crate::db::dispatched_sessions::hosted_execution::external::{AdoptRow, adopt_external_pg};
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode, owner_record::snapshot::tests::Fixture,
        pg_tests::ctx_for_channel, try_route_intake,
    };
    use crate::services::discord::queue_io::cancel_backstop_test_support as wakes;

    const PARENT: &str = "826500";
    let runtime = RuntimeRoot::new();
    let _generation =
        crate::services::discord::runtime_store::allocate_and_publish_process_generation_for_tests(
            true,
        );
    let f = Fixture::new(PARENT).await;
    let pool = &f.pool;
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let http = Arc::new(serenity::Http::new("fixture"));
    let mut stopped = Vec::new();
    for (thread, node) in [(826_601_u64, "mac-a"), (826_602, "mac-b")] {
        let raw = thread.to_string();
        let sid = uuid::Uuid::new_v4().to_string();
        let transcript = runtime.root.path().join(format!("{sid}.jsonl"));
        std::fs::write(&transcript, "{}\n").unwrap();
        let mut owner = test_support::owner(&raw);
        owner.owner_node = node.into();
        owner.runtime_root = runtime.root.path().display().to_string();
        owner.logical_key = format!("AgentDesk-claude-ops-t{raw}");
        let bound = test_support::record(&owner, &format!("{thread:032}"), HostedState::Bound);
        let mut record = test_support::externally_owned(&bound, &transcript, &sid);
        let location = record.location.as_mut().unwrap();
        location.execution_node = node.into();
        location.pane_id = format!("pane-{raw}");
        let session_key = format!("claude/hash/{node}:{raw}");
        let row = AdoptRow {
            session_key: &session_key,
            agent_id: None,
            cwd: "/work",
            record: &record,
        };
        adopt_external_pg(pool, row, async { Ok(()) })
            .await
            .unwrap()
            .unwrap();

        let message = format!("{raw}01");
        let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, &raw);
        ctx.leader_instance_id = "mac-a";
        ctx.policy_channel_id = PARENT;
        ctx.user_msg_id = &message;
        let channel = ChannelId::new(thread);
        match try_route_intake(pool, &ctx).await {
            IntakeRouterDecision::RanLocal { .. } => assert_eq!(node, "mac-a"),
            IntakeRouterDecision::Forwarded {
                target_instance_id,
                outbox_id,
                ..
            } => {
                assert_eq!(target_instance_id, node);
                let row = claim(pool, node).await;
                assert_eq!(row.id, outbox_id);
                let (fence, open, _) =
                    crate::db::o_channel_activation::owner::facts(pool, "claude", &raw, node, 1)
                        .await
                        .unwrap();
                fence.release().await.unwrap();
                assert_eq!(open.open_intake, 0, "{node} may start its writer meanwhile");
                for advanced in [
                    outbox::mark_accepted(pool, outbox_id, "worker-token").await,
                    outbox::mark_spawned(pool, outbox_id, "worker-token").await,
                ] {
                    assert!(advanced.unwrap());
                }
                wakes::set_owner_wake_for_tests(channel, Some(Arc::new(|| {})));
                let ran = ingress::ADOPTS
                    .scope(
                        true,
                        execute_intake_turn_core(&http, &shared, "fixture", request(&row), vec![]),
                    )
                    .await
                    .unwrap();
                wakes::set_owner_wake_for_tests(channel, None);
                if ran != IntakeExecution::Executed {
                    stopped.push((node, ran));
                    continue;
                }
                let queued = shared
                    .mailbox(channel)
                    .v2_request(|slot| slot.as_ref().ok_or("owner absent")?.json())
                    .await
                    .unwrap();
                assert_eq!(queued["items"].as_array().unwrap().len(), 1, "{queued}");
                assert!(
                    outbox::mark_done(pool, outbox_id, "worker-token")
                        .await
                        .unwrap()
                );
                assert!(matches!(
                    try_route_intake(pool, &ctx).await,
                    IntakeRouterDecision::SkippedDuplicate { .. }
                ));
            }
            other => panic!("{node}: {other:?}"),
        }
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM intake_outbox WHERE channel_id=$1 AND status<>'done'",
        )
        .bind(&raw)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(left, 0, "{node} keeps no custody after the input ran");
        let reply = output::Scope {
            pool: pool.clone(),
            provider: "claude".into(),
        };
        assert!(
            reply.acquire_for_test(&raw, "answer", None).await.is_ok(),
            "{node} may post its reply"
        );
    }
    assert!(stopped.is_empty(), "inputs never ran: {stopped:?}");
    f.finish().await;
}

#[cfg(unix)]
#[tokio::test]
async fn adopted_first_input_reaches_its_pane_on_a_node_without_login_pg() {
    use crate::db::dispatched_sessions::hosted_execution::external::{AdoptRow, adopt_external_pg};
    use crate::db::dispatched_sessions::hosted_execution::{HostedState, test_support};
    use crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui;
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode, owner_record::snapshot::tests::Fixture,
        pg_tests::ctx_for_channel, try_route_intake,
    };
    use crate::services::discord::adk_session::build_namespaced_session_key;
    use crate::services::herdr_admission::{Admission, force_for_test as force_admission};
    use crate::services::herdr_launch::{force_writer_accepts, o_store_for_test};
    use crate::services::provider::ProviderKind::Claude;
    use crate::services::session_host::{
        HostKind, adopted,
        herdr_socket_rig_tests::{HerdrRig, PANE},
        registry::{adopted_pane, session_core_rig_tests::FakeCore},
    };

    const PARENT: &str = "826500";
    const NODE: &str = "mac-b";
    let runtime = RuntimeRoot::new();
    let f = Fixture::new(PARENT).await;
    let pool = &f.pool;
    sqlx::query("UPDATE worker_nodes SET capabilities=jsonb_set(capabilities,'{execution_readiness,providers,claude,credential_profiles,default}','false') WHERE instance_id=$1")
        .bind(NODE).execute(pool).await.unwrap();
    let shared =
        crate::services::discord::make_shared_data_for_tests_with_storage(Some(pool.clone()));
    let rig = HerdrRig::start();
    rig.show_panes(&[PANE]);
    let _registry = rig.registry_as_on_this_thread(NODE, "herdr.default", "agentdesk");
    let _hosts = crate::config::session_hosts::force_for_test(Some(NODE), &[]);
    let _admission = force_admission(Admission::new(
        true,
        Some(runtime.root.path().join("no-stop")),
    ));
    let _switch = crate::services::turn_host::force_switch_for_test(Some(true));
    let threads = [826_701, 826_702, 826_703];
    let (store, era) = o_store_for_test(&crate::config::runtime_root().unwrap(), &threads);

    for (thread, host) in [
        (826_701, HostKind::Herdr),
        (826_702, HostKind::HerdrCore),
        (826_703, HostKind::Rex),
    ] {
        let raw = u64::to_string(&thread);
        let sid = uuid::Uuid::new_v4().to_string();
        let transcript = runtime.root.path().join(format!("{sid}.jsonl"));
        std::fs::write(&transcript, "{}\n").unwrap();
        let mut owner = test_support::owner(&raw);
        owner.owner_node = NODE.into();
        owner.runtime_root = crate::config::runtime_root().unwrap().display().to_string();
        owner.discord_token_hash = shared.token_hash.clone();
        owner.logical_key = Claude.build_tmux_session_name(&format!("ops-t{raw}"));
        let bound = test_support::record(&owner, &format!("{thread:032}"), HostedState::Bound);
        let mut record = test_support::externally_owned(&bound, &transcript, &sid);
        let location = record.location.as_mut().unwrap();
        location.execution_node = NODE.into();
        location.socket_addr = rig.socket().display().to_string();
        location.pane_id = PANE.into();
        let core = (host != HostKind::Herdr).then(|| FakeCore::start(host));
        let _core = core.as_ref().map(|core| core.take_over(&mut record, &[]));
        let session_key =
            build_namespaced_session_key(&shared.token_hash, &Claude, &owner.logical_key);
        let row = AdoptRow {
            session_key: &session_key,
            agent_id: None,
            cwd: "/work",
            record: &record,
        };
        adopt_external_pg(pool, row, async { Ok(()) })
            .await
            .unwrap()
            .unwrap();

        let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, &raw);
        ctx.leader_instance_id = "mac-a";
        ctx.node_override_instance_id = Some("mac-a");
        ctx.policy_channel_id = PARENT;
        let routed = try_route_intake(pool, &ctx).await;
        assert!(
            matches!(&routed, IntakeRouterDecision::Forwarded { target_instance_id, .. } if target_instance_id == NODE),
            "{host:?}: {routed:?}"
        );

        assert!(adopted::register(record.clone(), adopted_pane, pool));
        let mut seeded = store.open_channel(&era, thread).unwrap().unwrap();
        seeded.set_binding_checkpoint(1).unwrap();
        let _owned =
            crate::services::tui_o::cutover::test_override::force_channels(&[(thread, ClaudeTui)]);
        let _writer = force_writer_accepts(Some(true));
        let channel = ChannelId::new(thread);
        let admitted = super::super::host_refusal::admitted_owner_uploads(
            &Arc::new(serenity::Http::new("fixture")),
            &shared,
            (&Claude, None),
            (channel, channel, true),
            None,
            (Vec::new(), None),
        )
        .await;
        adopted::forget(&record.execution_nonce);
        assert!(matches!(admitted, Ok(Some(_))), "{host:?}: {admitted:?}");

        let heartbeat = "UPDATE worker_nodes SET last_heartbeat_at=NOW()-make_interval(mins=>$2) WHERE instance_id=$1";
        let silent = sqlx::query(heartbeat).bind(NODE).bind(10_i32);
        silent.execute(pool).await.unwrap();
        ctx.user_msg_id = "20002";
        let outage = try_route_intake(pool, &ctx).await;
        let back = sqlx::query(heartbeat).bind(NODE).bind(0_i32);
        back.execute(pool).await.unwrap();
        let targets: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT target_instance_id FROM intake_outbox WHERE channel_id=$1",
        )
        .bind(&raw)
        .fetch_all(pool)
        .await
        .unwrap();
        assert!(
            targets == [NODE] && !matches!(outage, IntakeRouterDecision::RanLocal { .. }),
            "{host:?}: {outage:?}, {targets:?}"
        );
    }
    f.finish().await;
}
