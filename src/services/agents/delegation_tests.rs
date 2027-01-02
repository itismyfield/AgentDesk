use super::*;
use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
use serde_json::json;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn admit_origin(
    pool: &PgPool,
    from: &str,
    to: &str,
    delegation: bool,
    origin: Option<&str>,
    metadata: Option<Value>,
) -> Result<(Option<Value>, Option<Delegation>), (u16, &'static str)> {
    let HandoffOrigin {
        metadata,
        delegation,
        route,
        ..
    } = handoff_origin(pool, from, to, delegation, origin, metadata, None).await?;
    if let Some(route) = route {
        route.commit().await.unwrap();
    }
    Ok((metadata, delegation))
}

async fn end_turn(pool: &PgPool, turn_id: &str, origins: &[&str], outcome: TerminalOutcome) {
    let ids: Vec<String> = origins.iter().map(|o| o.to_string()).collect();
    let receipt = TurnReceipt {
        turn_id,
        channel_id: "7340901",
        agent_id: Some("worker-a"),
        provider: "antigravity",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &ids,
        outcome,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(pool, &receipt).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn caller_result_wakes_requester_and_preserves_transcript_parent_pg() {
    use super::super::input_result::metadata_receipt_origins;
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), Some("7000002")).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    seed_agent(&pool, "worker-b", Some("7340902"), None).await;
    let caller_id = "G-imessage".to_string();
    let HandoffOrigin {
        metadata,
        mut route,
        ..
    } = handoff_origin(
        &pool,
        "requester",
        "worker-a",
        true,
        Some(&caller_id),
        None,
        None,
    )
    .await
    .unwrap();
    record_target(
        &pool,
        metadata.as_ref(),
        7_340_901,
        &DelegationTerms::default().with_parent(Some("  discord:7000001:15  ")),
        route.as_mut(),
    )
    .await
    .unwrap();
    route.unwrap().commit().await.unwrap();
    let caller_origins = metadata_receipt_origins(metadata.as_ref()).collect::<Vec<_>>();
    let caller_turn = "discord:7340901:6";
    end_turn(
        &pool,
        caller_turn,
        &[&caller_origins[0], &caller_origins[1]],
        TerminalOutcome::Cancelled,
    )
    .await;
    let waker = FakeWaker::default();
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    assert_eq!(waker.wakes.lock().unwrap()[0].1, 7000001);
    let marker:bool=sqlx::query_scalar("SELECT EXISTS (SELECT FROM audit_logs WHERE entity_type='delegation_result' AND entity_id=$1 AND action LIKE '%(turn discord:7340901:6)')").bind(caller_id).fetch_one(&pool).await.unwrap();
    assert!(marker);
    use adk_runtime::services::transcript_view::{TranscriptListOptions, list_transcripts_page_pg};
    sqlx::query("INSERT INTO session_transcripts (turn_id, agent_id) VALUES ($1, 'worker-a')")
        .bind(caller_turn)
        .execute(&pool)
        .await
        .unwrap();
    let child = json!(
        list_transcripts_page_pg(&pool, "worker-a", TranscriptListOptions::full(1, None))
            .await
            .unwrap()
            .transcripts
    );
    assert_eq!(child[0]["parent_turn_id"], "discord:7000001:15");
    let (joined, _) = admit_origin(&pool, "requester", "worker-a", true, None, None)
        .await
        .unwrap();
    record_target(
        &pool,
        joined.as_ref(),
        7_340_901,
        &DelegationTerms::default().with_parent(Some("discord:7000001:16")),
        None,
    )
    .await
    .unwrap();
    let extra = metadata_receipt_origins(joined.as_ref()).next().unwrap();
    end_turn(&pool, caller_turn, &[&extra], TerminalOutcome::Completed).await;
    let merged = json!(
        list_transcripts_page_pg(&pool, "worker-a", TranscriptListOptions::full(1, None))
            .await
            .unwrap()
            .transcripts
    );
    assert_eq!(merged[0]["turn_id"], caller_turn);
    assert!(merged[0].get("parent_turn_id").is_none());

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_delegation_handoff_carries_the_origin_and_requester_route_pg() {
    use super::super::input_result::metadata_origin_id;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id) VALUES
         ('sec', 'sec', 'antigravity', '7100001'),
         ('other', 'other', 'claude', '7100002')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let started = admit_origin(&pool, "sec", "worker-a", true, None, Some(json!({"k": 1})));
    let (metadata, delegation) = started.await.unwrap();
    let delegation = delegation.unwrap();
    let id = delegation.origin.id();
    assert_eq!(metadata_origin_id(metadata.as_ref()), Some(id.clone()));
    assert_eq!(metadata.unwrap()["k"], 1);
    assert_eq!(
        DelegationOrigin::parse(&id),
        Some(delegation.origin.clone())
    );
    assert_eq!(
        (
            delegation.origin.requester_channel,
            delegation.origin.worker_agent.as_str()
        ),
        (7_100_001, "worker-a")
    );
    assert_eq!(delegation.requester_provider, ProviderKind::Antigravity);

    let supplied = Some("G-1");
    let HandoffOrigin {
        metadata,
        delegation,
        mut route,
        ..
    } = handoff_origin(&pool, "sec", "worker-a", true, supplied, None, None)
        .await
        .unwrap();
    record_target(
        &pool,
        metadata.as_ref(),
        9,
        &DelegationTerms::default(),
        route.as_mut(),
    )
    .await
    .unwrap();
    route.unwrap().commit().await.unwrap();
    let caller_delegation = delegation.unwrap();
    assert_eq!(metadata_origin_id(metadata.as_ref()).as_deref(), supplied);
    assert_eq!(caller_delegation.origin.id(), "G-1");
    assert_eq!(caller_delegation.origin.requester_channel, 7_100_001);
    assert_eq!(caller_delegation.origin.worker_agent, "worker-a");
    assert_eq!(
        caller_delegation.requester_provider,
        ProviderKind::Antigravity
    );
    let control = FakeControl::default();
    let actor = Actor {
        restart_allowed: false,
        owner: Some(7),
        user: 7,
        channel: 7_100_001,
    };
    {
        let (button, label) = (Click::Stop, "중단했습니다");
        let (click, route) = parse_click(&button.custom_id(&caller_delegation.origin)).unwrap();
        let origin = route.resolve(Some(&pool)).await.unwrap();
        assert_eq!(click, button);
        assert!(
            click_reply(&control, click, &origin, &actor)
                .await
                .contains(label)
        );
    }
    assert_eq!(*control.stopped.lock().unwrap(), ["G-1"]);
    let (_, retry) = admit_origin(&pool, "sec", "worker-a", true, supplied, None)
        .await
        .unwrap();
    assert_eq!(retry, Some(caller_delegation));
    for (requester, worker) in [("other", "worker-a"), ("sec", "worker-b")] {
        let refused = admit_origin(&pool, requester, worker, true, supplied, None).await;
        assert_eq!(refused.unwrap_err(), (400, "origin_id_conflict"));
    }
    let unknown = admit_origin(&pool, "nobody", "worker-a", true, None, None).await;
    assert_eq!(unknown.unwrap_err().0, 404);
    let plain = admit_origin(&pool, "sec", "worker-a", false, Some("G-9"), None).await;
    let (metadata, delegation) = plain.unwrap();
    assert_eq!(
        (metadata_origin_id(metadata.as_ref()).as_deref(), delegation),
        (Some("G-9"), None)
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn delegation_reserved_origins_do_not_block_result_cards_pg() {
    use super::super::input_result::metadata_origin_id;

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('sec', 'sec', 'antigravity', '7100001')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let (metadata, delegation) = admit_origin(&pool, "sec", "worker-a", true, None, None)
        .await
        .unwrap();
    let minted = delegation.unwrap().origin.id();
    let reserved = format!(" {minted} ");
    let body = admit_origin(&pool, "sec", "worker-a", false, Some(&reserved), None).await;
    let nested = Some(json!({"human_input": {"origin_id": reserved}}));
    let nested = admit_origin(&pool, "sec", "worker-a", false, Some(" "), nested).await;

    record_target(
        &pool,
        metadata.as_ref(),
        7340901,
        &DelegationTerms::default(),
        None,
    )
    .await
    .unwrap();
    let carried = metadata_origin_id(metadata.as_ref()).unwrap();
    end_turn(
        &pool,
        "discord:7340901:minted",
        &[&carried],
        TerminalOutcome::Cancelled,
    )
    .await;

    let staged = wake_overdue_delegations(&pool, None).await.unwrap();
    assert_eq!(staged, 1);
    assert_eq!(body.err(), Some((400, "origin_id_reserved")));
    assert_eq!(nested.err(), Some((400, "origin_id_reserved")));
    pool.close().await;
    db.drop().await;
}

#[derive(Default)]
struct FakeControl {
    stops: AtomicUsize,
    stopped: Mutex<Vec<String>>,
    answer: Mutex<Option<Value>>,
}

#[async_trait::async_trait]
impl DelegationControl for FakeControl {
    async fn control(
        &self,
        origin: &DelegationOrigin,
        _user: u64,
        _click: Click,
    ) -> Result<Value, String> {
        let origin_id = origin.id();
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.stopped.lock().unwrap().push(origin_id.to_string());
        let answer = self.answer.lock().unwrap().clone();
        Ok(answer.unwrap_or_else(|| json!({"result": "stopped"})))
    }
}

#[tokio::test(flavor = "current_thread")]
async fn card_controls_obey_only_the_owner_and_stop_only_a_running_delegation() {
    let origin = DelegationOrigin::new(42, "worker-a").unwrap();
    assert_eq!(
        parse_click(&Click::Stop.custom_id(&origin)),
        Some((Click::Stop, CardOrigin::Minted(origin.clone())))
    );
    for forged in [
        "dlg-stop|dlg:42:zz:worker-a",
        "dlg-kill|dlg:42",
        "dlg-status|G-1",
    ] {
        assert_eq!(parse_click(forged), None, "{forged}");
    }
    let control = FakeControl::default();
    let press = |click, user, channel| {
        let actor = Actor {
            restart_allowed: false,
            owner: Some(7),
            user,
            channel,
        };
        let (control, origin) = (&control, &origin);
        async move { click_reply(control, click, origin, &actor).await }
    };
    let count = |n: &AtomicUsize| n.load(Ordering::SeqCst);

    for (user, channel) in [(8, 42), (7, 43)] {
        assert!(press(Click::Stop, user, channel).await.contains("소유자만"));
    }
    let _ = press(Click::Restart, 8, 42).await;
    let outside = Actor::for_card_click(None, Some(7), 8, 43, None).with_restart_permission(true);
    let _ = click_reply(&control, Click::Restart, &origin, &outside).await;
    assert_eq!(count(&control.stops), 0);
    assert!(press(Click::Stop, 7, 42).await.contains("중단했습니다"));
    assert_eq!(*control.stopped.lock().unwrap(), [origin.id()]);
    let unconfirmed = json!({"result": "unconfirmed", "reason": "still_running"});
    *control.answer.lock().unwrap() = Some(unconfirmed);
    let unsure = press(Click::Stop, 7, 42).await;
    assert!(unsure.contains("확인하지 못했습니다"), "{unsure}");
    let refused = json!({"result": "failed", "reason": "not_recorded"});
    *control.answer.lock().unwrap() = Some(refused);
    let kept = press(Click::Stop, 7, 42).await;
    assert!(
        kept.contains("확인하지 못했습니다") && !kept.contains("not_recorded"),
        "{kept}"
    );
    *control.answer.lock().unwrap() = Some(json!({"result":"already_ended"}));
    assert!(press(Click::Stop, 7, 42).await.contains("작업 채널"));
    let removed = json!({"result": "cancelled_before_start"});
    *control.answer.lock().unwrap() = Some(removed);
    assert!(press(Click::Stop, 7, 42).await.contains("시작 전에 취소"));
}

#[tokio::test(flavor = "current_thread")]
async fn card_controls_use_channel_binding_owner_before_global_owner() {
    let config: Config = serde_yaml::from_str(
        r#"
server: {}
discord: {owner_id: 7}
agents:
  - id: secretary
    name: Secretary
    channels:
      claude: {id: "42", owner_id: " 8 "}
      codex: {id: "43", owner_id: 9}
      antigravity: {id: "44"}
"#,
    )
    .unwrap();
    let control = FakeControl::default();
    let press_in = |click, origin: &DelegationOrigin, user, channel, parent: Option<u64>| {
        let actor = Actor::for_card_click(
            Some(&config),
            config.discord.owner_id,
            user,
            channel,
            parent,
        );
        let (control, origin) = (&control, origin.clone());
        async move { click_reply(control, click, &origin, &actor).await }
    };
    let press = |click, origin: &DelegationOrigin, user, channel| {
        press_in(click, origin, user, channel, None)
    };
    let calls = || control.stops.load(Ordering::SeqCst);
    let origin = DelegationOrigin::new(42, "worker-a").unwrap();
    {
        let click = Click::Stop;
        for (user, channel) in [(7, 42), (8, 43), (9, 43)] {
            assert!(
                press(click, &origin, user, channel)
                    .await
                    .contains("소유자만")
            );
        }
    }
    assert_eq!(calls(), 0);

    assert!(
        press(Click::Stop, &origin, 8, 42)
            .await
            .contains("중단했습니다")
    );
    assert_eq!(calls(), 1);

    let fallback_origin = DelegationOrigin::new(44, "worker-a").unwrap();
    assert!(
        press(Click::Stop, &fallback_origin, 7, 44)
            .await
            .contains("중단했습니다")
    );
    assert_eq!(calls(), 2);

    let in_thread = DelegationOrigin::new(4201, "worker-a").unwrap();
    for (user, channel, parent, allowed) in [
        (8, 4201, Some(42), true),
        (7, 4201, Some(42), false),
        (8, 42, None, false),
        (7, 4201, Some(44), true),
        (8, 4201, None, false),
    ] {
        let reply = press_in(Click::Stop, &in_thread, user, channel, parent).await;
        assert_eq!(
            reply.contains("중단했습니다"),
            allowed,
            "{user} {channel} {parent:?}"
        );
    }
    assert_eq!(calls(), 4);
}

#[tokio::test(flavor = "current_thread")]
async fn a_thread_worker_is_reused_and_cannot_delegate_pg() {
    use super::thread_worker::{ThreadWorker, reuse_thread_worker};
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let seed = crate::db::agents::insert_agent_channels_for_tests;
    let (parent, asked_in, thread) = (7_100_001_u64, 7_100_002_u64, 7_100_003_u64);
    seed(&pool, "sec", Some(&parent.to_string()), None).await;
    let defaults = DelegationTerms::from_request(true, "sec", None, None, None).unwrap();
    let terms = DelegationTerms {
        thread_parent: Some(parent),
        next_check_at_ms: Some(chrono::Utc::now().timestamp_millis() + 600_000),
        ..defaults.clone()
    };
    let ask = async || {
        let reply_to = Some((asked_in, ProviderKind::Claude));
        handoff_origin(&pool, "sec", "sec", true, Some("G-1"), None, reply_to)
            .await
            .unwrap()
    };
    let first = ask().await;
    let mut route = first.route.unwrap();
    let placed = reuse_thread_worker(&mut route, first.metadata.as_ref()).await;
    assert_eq!(placed, Ok(None));
    let metadata = first.metadata.as_ref();
    record_target(&pool, metadata, thread, &terms, Some(&mut route))
        .await
        .unwrap();
    route.commit().await.unwrap();

    let retry = ask().await;
    let mut route = retry.route.unwrap();
    let placed = reuse_thread_worker(&mut route, retry.metadata.as_ref()).await;
    assert_eq!(
        placed,
        Ok(Some(ThreadWorker {
            thread,
            parent,
            terms: terms.clone()
        }))
    );
    route.commit().await.unwrap();

    let saved: sqlx::types::Json<DelegationTerms> =
        sqlx::query_scalar("SELECT detail FROM audit_logs WHERE entity_type = 'delegation_target'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(saved.0, terms);
    let incompatible = async || {
        handoff_origin(&pool, "sec", "sec", true, Some("G-2"), None, None)
            .await
            .unwrap()
    };
    let original = incompatible().await;
    let mut tx = original.route.unwrap();
    record_target(
        &pool,
        original.metadata.as_ref(),
        parent,
        &defaults,
        Some(&mut tx),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let retry = incompatible().await;
    let mut tx = retry.route.unwrap();
    assert_eq!(
        reuse_thread_worker(&mut tx, retry.metadata.as_ref()).await,
        Err((409, "delegation_target_conflict"))
    );
    tx.rollback().await.unwrap();

    let origins: Vec<String> = metadata_receipt_origins(metadata).collect();
    let ended = TurnReceipt {
        turn_id: &format!("discord:{thread}:10"),
        channel_id: &thread.to_string(),
        agent_id: Some("sec"),
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &origins,
        outcome: TerminalOutcome::Cancelled,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &ended).await.unwrap();
    sqlx::query("UPDATE turns SET agent_id = NULL, channel_id = $1, thread_id = $2")
        .bind(parent.to_string())
        .bind(thread.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let waker = FakeWaker::default();
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    assert_eq!(waker.wakes.lock().unwrap()[0].1, asked_in);
    pool.close().await;
    db.drop().await;
}

async fn delegated(pool: &PgPool, terms: &DelegationTerms) -> String {
    let (metadata, delegation) = admit_origin(pool, "requester", "worker-a", true, None, None)
        .await
        .unwrap();
    record_target(pool, metadata.as_ref(), 7_340_901, terms, None)
        .await
        .unwrap();
    delegation.unwrap().origin.id()
}

async fn assert_no_separate_post(pool: &PgPool, origin: &str) {
    let posted: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM message_outbox WHERE session_key = $1)")
            .bind(origin)
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!posted);
}

#[derive(Default)]
struct FakeWaker {
    ids: Mutex<Vec<String>>,
    edits: Mutex<Vec<(u64, u64, Value)>>,
    refuses: bool,
    deleted: bool,
    wakes: Mutex<Vec<(String, u64, String)>>,
}

#[async_trait::async_trait]
impl RequesterWaker for FakeWaker {
    async fn edit(&self, o: &DelegationOrigin, worker: u64, details: &Value) -> Result<(), String> {
        self.edits
            .lock()
            .unwrap()
            .push((o.requester_channel, worker, details.clone()));
        Ok(())
    }
    async fn wake(&self, _pool: &PgPool, wake: RequesterWake) -> Result<WakeOutcome, String> {
        self.ids.lock().unwrap().push(wake.origin_id);
        let seen = (wake.requester_agent, wake.channel, wake.prompt);
        self.wakes.lock().unwrap().push(seen);
        if self.refuses {
            return Err("no runtime".into());
        }
        if self.deleted {
            return Ok(WakeOutcome::TargetUnavailable);
        }
        Ok(WakeOutcome::Submitted)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_delegated_turn_on_a_live_peer_silences_its_deadline_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed(&pool, "requester", Some("7000001"), None).await;
    seed(&pool, "worker-a", Some("7340901"), None).await;
    let terms = DelegationTerms {
        requester_channel: 7000001,
        requester_provider: "claude".into(),
        next_check_at_ms: Some(chrono::Utc::now().timestamp_millis() - 1),
        ..Default::default()
    };
    let current = delegated(&pool, &terms).await;
    let previous = delegated(&pool, &terms).await;
    sqlx::raw_sql(r#"
        INSERT INTO worker_nodes (instance_id,status,capabilities,last_heartbeat_at)
        VALUES ('live-peer','online','{"intake_worker":{"enabled":true,"providers":["claude"]}}',now());
        INSERT INTO sessions (session_key,agent_id,provider,channel_id,instance_id,status,last_heartbeat,active_turn_nonce,hosted_execution)
        VALUES ('peer-session','worker-a','claude','7340901','live-peer','turn_active',now(),'current',
                '{"state":"bound","execution_nonce":"peer-execution"}');
    "#).execute(&pool).await.unwrap();
    for (raw, turn, nonce) in [
        (&previous, "discord:7340901:592", "previous"),
        (&current, "discord:7340901:593", "current"),
    ] {
        link_turn(&pool, std::slice::from_ref(raw), turn, nonce)
            .await
            .unwrap();
    }
    let choice = crate::db::postgres::shared_config::Setting("session_choice", "peer-execution");
    let mut card = json!({"state":"open","channel":"7340901","provider":"claude","message":"123",
                          "prompt":{"nonblocking":true}});
    choice.put(&pool, &card.to_string(), false).await.unwrap();
    wake_overdue_delegations(&pool, None).await.unwrap();
    for (raw, count) in [(&current, 0), (&previous, 1)] {
        let origin = DelegationOrigin::parse(raw).unwrap();
        let state = recorded_request(&pool, &origin, 7340901).await.unwrap();
        assert_eq!(state["overdue"], true);
        assert_eq!(state["overdue_count"], count);
    }
    let posts: Vec<String> = sqlx::query_scalar("SELECT content FROM message_outbox")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(posts.len(), 1);
    assert!(posts[0].contains("확인 못 함"));
    card["prompt"]["nonblocking"] = json!(false);
    choice.put(&pool, &card.to_string(), false).await.unwrap();
    wake_overdue_delegations(&pool, None).await.unwrap();
    let request = DelegationOrigin::parse(&current).unwrap();
    let state = recorded_request(&pool, &request, 7340901).await.unwrap();
    assert_eq!(state["overdue_count"], 1);
    assert_eq!(state["overdue_reason"], "물음이 방치됨");
    let questions: Vec<String> = sqlx::query_scalar(
        "SELECT content FROM message_outbox WHERE content LIKE '%물음이 방치됨%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(questions.len(), 1);
    assert!(questions[0].contains("(1/3)"));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_deadline_does_not_hide_a_finished_turn_without_an_answer_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let terms = DelegationTerms {
        requester_channel: 7000001,
        requester_provider: "claude".into(),
        next_check_at_ms: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
        ..Default::default()
    };
    for (turn, has_record) in [
        ("discord:7340901:581", false),
        ("discord:7340901:582", true),
    ] {
        let origin = delegated(&pool, &terms).await;
        if has_record {
            sqlx::query(
                "INSERT INTO session_transcripts (turn_id,channel_id,provider,events_json)
                 VALUES ($1,'7340901','claude',$2)",
            )
            .bind(turn)
            .bind(json!([{"kind":"tool_use","tool_name":"Read"}]))
            .execute(&pool)
            .await
            .unwrap();
        }
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id: turn,
                channel_id: "7340901",
                agent_id: Some("worker-a"),
                provider: "claude",
                session_key: None,
                started_at: None,
                consumed_origin_ids: std::slice::from_ref(&origin),
                outcome: TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now() - chrono::Duration::minutes(5),
            },
        )
        .await
        .unwrap();
    }
    let waker = FakeWaker::default();
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    let wakes = waker.wakes.into_inner().unwrap();
    assert_eq!(wakes.len(), 2);
    assert!(
        wakes
            .iter()
            .all(|wake| wake.2.contains("위임 결과 (partial)"))
    );
    let ids = waker.ids.into_inner().unwrap();
    assert_ne!(ids[0], ids[1]);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn overdue_reminders_survive_transfer_and_restart_then_deliver_one_result_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    use crate::services::cluster::intake_router_hook::owner_record::{
        OwnerIdentity, TransferOutcome, acquire_owner_in_tx, transfer_owner_in_tx,
    };
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let terms = DelegationTerms {
        requester_channel: 7000001,
        requester_provider: "claude".into(),
        next_check_at_ms: Some(chrono::Utc::now().timestamp_millis() + 500),
        ..Default::default()
    };
    let origin = delegated(&pool, &terms).await;
    let notices = async |pool: &PgPool| {
        sqlx::query_scalar::<_, String>(
            "SELECT content FROM message_outbox WHERE target='channel:7000001' ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    };
    let interval = std::time::Duration::from_millis(650);
    tokio::time::sleep(interval).await;
    let first = FakeWaker::default();
    let check = || wake_overdue_delegations(&pool, Some(&first));
    tokio::try_join!(check(), check()).unwrap();
    let posted = notices(&pool).await;
    assert_eq!(posted.len(), 1);
    assert!(posted[0].contains("(1/3) · 확인 못 함"));
    assert!(first.wakes.lock().unwrap().is_empty());

    let worker = OwnerIdentity::new("claude", "7340901");
    let mut tx = pool.begin().await.unwrap();
    acquire_owner_in_tx(&mut tx, &worker, "absent-node")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let turn = "discord:7340901:561";
    record_turn_receipt(
        &pool,
        &TurnReceipt {
            turn_id: turn,
            channel_id: "7340901",
            agent_id: Some("worker-a"),
            provider: "claude",
            session_key: None,
            started_at: None,
            consumed_origin_ids: std::slice::from_ref(&origin),
            outcome: TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now() - chrono::Duration::minutes(5),
        },
    )
    .await
    .unwrap();
    pool.close().await;
    let pool = db.connect_and_migrate().await;
    let restored = FakeWaker::default();
    let check = || wake_overdue_delegations(&pool, Some(&restored));
    tokio::time::sleep(interval).await;
    check().await.unwrap();
    let confirm = async |turn_id: &str, id: &String| {
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id,
                channel_id: "7000001",
                agent_id: Some("requester"),
                provider: "claude",
                session_key: None,
                started_at: None,
                consumed_origin_ids: std::slice::from_ref(id),
                outcome: TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap();
    };
    let partial = restored.ids.lock().unwrap().clone();
    assert_eq!(partial.len(), 1);
    assert!(
        restored.wakes.lock().unwrap()[0]
            .2
            .contains("위임 결과 (partial)")
    );
    confirm("discord:7000001:562", &partial[0]).await;
    let local = crate::services::cluster::node_registry::resolve_self_instance_id_without_config();
    let mut tx = pool.begin().await.unwrap();
    assert!(matches!(
        transfer_owner_in_tx(&mut tx, &worker, "absent-node", 0, &local)
            .await
            .unwrap(),
        TransferOutcome::Transferred { .. }
    ));
    tx.commit().await.unwrap();
    for _ in 0..2 {
        tokio::time::sleep(interval).await;
        check().await.unwrap();
    }
    let posted = notices(&pool).await;
    assert_eq!(posted.len(), 3);
    assert!(posted[1].contains("(2/3) · 다른 컴퓨터가 소식 없음"));
    assert!(posted[2].contains("(3/3) · 끝났는데 결과가 안 옴"));
    assert_eq!(restored.wakes.lock().unwrap().len(), 1);
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id,channel_id,provider,events_json)
         VALUES ($1,'7340901','claude',$2)",
    )
    .bind(turn)
    .bind(json!([{"kind":"assistant","status":"success","content":"final report"}]))
    .execute(&pool)
    .await
    .unwrap();
    check().await.unwrap();
    let ids = restored.ids.lock().unwrap().clone();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    confirm("discord:7000001:563", &ids[1]).await;
    check().await.unwrap();
    assert_eq!(posted, notices(&pool).await);
    let wakes = restored.wakes.into_inner().unwrap();
    assert_eq!(wakes.len(), 2);
    assert!(wakes[1].2.contains("final report"));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn resolved_and_stopped_requests_never_start_overdue_delivery_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let terms = DelegationTerms {
        requester_channel: 7000001,
        requester_provider: "claude".into(),
        next_check_at_ms: Some(chrono::Utc::now().timestamp_millis() - 1),
        ..Default::default()
    };
    let stopped = delegated(&pool, &terms).await;
    assert!(user_stop::stop(&pool, &stopped, 7).await.unwrap().is_some());
    let awaiting = delegated(&pool, &terms).await;
    end_turn(
        &pool,
        "discord:7340901:573",
        &[&awaiting],
        TerminalOutcome::Completed,
    )
    .await;
    let silent = delegated(
        &pool,
        &DelegationTerms {
            silent: true,
            ..terms.clone()
        },
    )
    .await;
    let silent = DelegationOrigin::parse(&silent).unwrap();
    keep_accept_card(&pool, &silent, json!({"id":"574"}))
        .await
        .unwrap();
    let (_, legacy) = admit_origin(&pool, "requester", "worker-a", true, None, None)
        .await
        .unwrap();
    let legacy = legacy.unwrap().origin;
    sqlx::query(
        "INSERT INTO audit_logs (entity_type,entity_id,action,actor,detail)
         VALUES ('delegation_target',$1,'channel=7340901','agent-handoff',
                 $2::jsonb || jsonb_build_object('original',$1::text,'overdue',true))",
    )
    .bind(legacy.id())
    .bind(json!(terms))
    .execute(&pool)
    .await
    .unwrap();
    let cancelled = delegated(&pool, &terms).await;
    end_turn(
        &pool,
        "discord:7340901:571",
        &[&cancelled],
        TerminalOutcome::Cancelled,
    )
    .await;
    let finished = delegated(&pool, &terms).await;
    let turn = "discord:7340901:572";
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id,channel_id,provider,events_json)
         VALUES ($1,'7340901','antigravity',$2)",
    )
    .bind(turn)
    .bind(json!([{"kind":"result","status":"success","content":"already finished"}]))
    .execute(&pool)
    .await
    .unwrap();
    end_turn(&pool, turn, &[&finished], TerminalOutcome::Completed).await;
    let waker = FakeWaker::default();
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    let edits = waker.edits.into_inner().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(card_status(&edits[0].2).0, "확인 기한 경과");
    assert_eq!(
        recorded_request(&pool, &silent, 7340901).await.unwrap()["overdue"],
        true
    );
    assert!(recorded_request(&pool, &legacy, 7340901).await.unwrap()["overdue_count"].is_null());
    assert!(
        !waker
            .ids
            .into_inner()
            .unwrap()
            .contains(&wake_key(&awaiting))
    );
    let wakes = waker.wakes.into_inner().unwrap();
    assert_eq!(
        wakes
            .iter()
            .filter(|wake| wake.2.contains("already finished"))
            .count(),
        1
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM message_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_claude_result_card_waits_for_its_record_and_then_shows_the_answer_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let origin = delegated(&pool, &DelegationTerms::default()).await;
    keep_accept_card(
        &pool,
        &DelegationOrigin::parse(&origin).unwrap(),
        json!({"id":"301"}),
    )
    .await
    .unwrap();
    let origins = [origin.clone()];
    let receipt = TurnReceipt {
        turn_id: "discord:7340901:401",
        channel_id: "7340901",
        agent_id: Some("worker-a"),
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &origins,
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &receipt).await.unwrap();
    let waker = FakeWaker {
        refuses: true,
        ..Default::default()
    };

    let early = wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    assert_no_separate_post(&pool, &origin).await;
    assert_eq!(early, 0);
    assert_eq!(waker.edits.lock().unwrap().len(), 1);
    assert_eq!(
        request_stage_label(&waker.edits.lock().unwrap()[0].2),
        "진행 중"
    );
    assert!(waker.edits.lock().unwrap()[0].2["done"].is_null());
    assert!(waker.wakes.lock().unwrap().is_empty());

    let events = json!([
        {"kind": "assistant", "status": "success", "content": "progress"},
        {"kind": "tool_use", "tool_name": "Read"},
        {"kind": "assistant", "status": "success", "content": concat!(
            "Calculation\npassword=sample\n\n  First operand: 6\nSecond operand: 7\n",
            "~~~txt\nSix times seven\n~~~\n```txt\nFinal: 42\n```\n```json\n",
            r#"{"status":"failed","summary":"Save failed","next_human_action":"Retry save"}"#,
            "\n```"
        )},
    ]);
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, channel_id, provider, events_json)
         VALUES ('discord:7340901:401', '7340901', 'claude', $1)",
    )
    .bind(events)
    .execute(&pool)
    .await
    .unwrap();
    for expected in [1, 0, 0] {
        let published = wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
        assert_eq!(published, expected);
    }
    let edits = waker.edits.into_inner().unwrap();
    assert_eq!(edits.len(), 2);
    assert_eq!(card_status(&edits[1].2).0, "실패");
    assert_eq!(request_stage_label(&edits[1].2), "완료");
    assert!(edits[1].2["done"].is_i64());
    assert_eq!(edits[1].2["action"], "Retry save");
    assert_eq!(edits[1].2["preview"], "Six times seven\nFinal: 42");
    assert_eq!(
        edits[1].2["result"],
        concat!(
            "Calculation\npassword=***\n\n  First operand: 6\nSecond operand: 7\n",
            "~~~txt\nSix times seven\n~~~\n```txt\nFinal: 42\n```"
        )
    );
    let attempts = waker.ids.into_inner().unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0], attempts[1]);
    let wakes = waker.wakes.into_inner().unwrap();
    assert!(wakes[0].2.contains("위임 결과 (failed)"));
    assert!(wakes[0].2.contains("Final: 42\nRetry save"));
    assert!(!wakes[0].2.contains("```"));
    assert!(wakes[0].2.ends_with(concat!(
        "Calculation\npassword=***\n\n  First operand: 6\nSecond operand: 7\n",
        "Six times seven\nFinal: 42\nRetry save"
    )));
    assert!(!wakes[0].2.contains("password=sample"));

    let full = "글".repeat(4000);
    let notice = "결과가 길어 여기까지만 보냈어요. 전체는 <#7340901>에서 확인하세요.";
    for (turn, answer, expected) in [
        (
            "discord:7340901:402",
            "한 줄\n두 줄".into(),
            "한 줄\n두 줄".into(),
        ),
        ("discord:7340901:403", full.clone(), full.clone()),
        (
            "discord:7340901:404",
            format!("{full}끝"),
            format!("{full}\n{notice}"),
        ),
    ] {
        let raw = delegated(&pool, &DelegationTerms::default()).await;
        sqlx::query(
            "INSERT INTO session_transcripts (turn_id,channel_id,provider,events_json)
             VALUES ($1,'7340901','claude',$2)",
        )
        .bind(turn)
        .bind(json!([{"kind":"assistant","status":"success","content":answer}]))
        .execute(&pool)
        .await
        .unwrap();
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id: turn,
                consumed_origin_ids: std::slice::from_ref(&raw),
                ..receipt
            },
        )
        .await
        .unwrap();
        let surface = FakeWaker::default();
        wake_overdue_delegations(&pool, Some(&surface))
            .await
            .unwrap();
        let key = wake_key(&raw);
        let messages: Vec<_> = surface
            .ids
            .into_inner()
            .unwrap()
            .into_iter()
            .zip(surface.wakes.into_inner().unwrap())
            .filter_map(|(id, (_, _, prompt))| (id == key).then_some(prompt))
            .collect();
        assert_eq!(messages.len(), 1);
        let (_, body) = messages[0]
            .split_once("위임 결과 (success). 요청자에게 알려 주세요.\n")
            .unwrap();
        assert_eq!(body.trim_end_matches('\n'), expected);
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_delegation_answers_where_it_was_asked_and_keeps_its_first_accept_card_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "sec", Some("7100001"), None).await;
    let ask = |reply_to: Option<(u64, ProviderKind)>| {
        handoff_origin(&pool, "sec", "worker-a", true, Some("G-1"), None, reply_to)
    };
    let first = ask(Some((7_100_009, ProviderKind::Codex))).await.unwrap();
    first.route.unwrap().commit().await.unwrap();
    assert_eq!(first.accept_card_message_id, None);
    let delegation = first.delegation.unwrap();
    assert_eq!(delegation.origin.requester_channel, 7_100_009);
    assert_eq!(delegation.requester_provider, ProviderKind::Codex);
    keep_accept_card(&pool, &delegation.origin, json!({"id":"88"}))
        .await
        .unwrap();

    let retry = ask(None).await.unwrap();
    retry.route.unwrap().commit().await.unwrap();
    assert_eq!(retry.accept_card_message_id.as_deref(), Some("88"));
    assert_eq!(retry.delegation, Some(delegation));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_delegation_stored_without_its_requester_belongs_to_the_channels_only_agent_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let origin = DelegationOrigin::new(7_000_001, "worker-a").unwrap().id();
    sqlx::query(
        "INSERT INTO audit_logs (entity_type, entity_id, action, actor)
         VALUES ('delegation_target', $1, 'channel=7340901', 'agent-handoff')",
    )
    .bind(&origin)
    .execute(&pool)
    .await
    .unwrap();
    let named = requester_agent(&pool, &origin).await;
    seed_agent(&pool, "sharing", Some("7000001"), None).await;
    let shared = requester_agent(&pool, &origin).await;
    pool.close().await;
    db.drop().await;
    assert_eq!(named, Ok("requester".to_string()));
    assert_eq!(shared, Err("delegation_requester_unrecorded".to_string()));
}

#[tokio::test(flavor = "current_thread")]
async fn a_retained_delegation_ends_as_kept_unsent_instead_of_failed_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    const REASON: &str = "readiness_cap: missing_launch";
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let waker = FakeWaker::default();
    for (message, reply) in [(202, Some(false)), (201, None)] {
        let terms = DelegationTerms::from_request(true, "requester", reply, None, None);
        let origin = delegated(&pool, &terms.unwrap()).await;
        keep_accept_card(
            &pool,
            &DelegationOrigin::parse(&origin).unwrap(),
            json!({"id":message.to_string()}),
        )
        .await
        .unwrap();
        let turn = format!("discord:7340901:{message}");
        end_turn(&pool, &turn, &[&origin], TerminalOutcome::Failed).await;
        sqlx::query("UPDATE turns SET retained_reason = $2 WHERE turn_id = $1")
            .bind(&turn)
            .bind(REASON)
            .execute(&pool)
            .await
            .unwrap();
        waker.wakes.lock().unwrap().clear();
        assert_eq!(
            wake_overdue_delegations(&pool, Some(&waker)).await.unwrap(),
            1
        );
        assert_eq!(
            waker.wakes.lock().unwrap().len(),
            usize::from(reply != Some(false))
        );
        assert_eq!(
            waker.edits.lock().unwrap().last().unwrap().2["phase"],
            "retained"
        );
        let moved = require_superseded_stopped(&pool, "requester", Some(&origin)).await;
        assert_eq!(moved, Ok(()));
        let fence = StopFence {
            expected_execution_id: None,
            requester_agent_id: "requester".into(),
            delegation_origin_id: origin,
        };
        let stop = fence.target(&pool, 7_340_901).await;
        assert_eq!(stop, Err((409, "delegation_already_ended")));
    }

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn delegation_retries_the_same_unconfirmed_result_without_another_post_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let mut terms = DelegationTerms::default();
    terms.set_request("Report the final answer", None);
    let origin = delegated(&pool, &terms).await;
    let turn = "discord:7340901:562";
    let card = DelegationOrigin::parse(&origin).unwrap();
    keep_accept_card(&pool, &card, json!({"id":"561"}))
        .await
        .unwrap();
    let busy = FakeWaker::default();
    let inputs = std::slice::from_ref(&origin);
    progress(&pool, inputs, 7340901, "", false, Some(564)).await;
    wake_overdue_delegations(&pool, Some(&busy)).await.unwrap();
    assert!(busy.edits.lock().unwrap().is_empty());
    let complete = async |turn: &str, origin: &str| {
        let events =
            json!([{"kind":"result","status":"success","content":"final answer for requester"}]);
        sqlx::query(
            "INSERT INTO session_transcripts (turn_id,channel_id,provider,events_json)
                 VALUES ($1,'7340901','antigravity',$2)",
        )
        .bind(turn)
        .bind(events)
        .execute(&pool)
        .await
        .unwrap();
        end_turn(&pool, turn, &[origin], TerminalOutcome::Completed).await;
    };
    complete(turn, &origin).await;
    wake_overdue_delegations(&pool, Some(&busy)).await.unwrap();
    let edits = busy.edits.into_inner().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].2["answer"], 564);
    let restored = FakeWaker::default();
    wake_overdue_delegations(&pool, Some(&restored))
        .await
        .unwrap();
    let ids = busy.ids.into_inner().unwrap();
    assert_eq!(ids, [wake_key(&origin)]);
    assert_eq!(ids, *restored.ids.lock().unwrap());
    let confirmation = TurnReceipt {
        turn_id: "discord:7000001:563",
        channel_id: "7000001",
        agent_id: Some("requester"),
        provider: "antigravity",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &ids,
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &confirmation).await.unwrap();
    wake_overdue_delegations(&pool, Some(&restored))
        .await
        .unwrap();
    assert_eq!(restored.wakes.lock().unwrap().len(), 1);
    assert!(restored.edits.into_inner().unwrap().is_empty());
    assert_eq!(ids, restored.ids.into_inner().unwrap());
    assert!(
        busy.wakes.into_inner().unwrap()[0]
            .2
            .contains("final answer for requester")
    );
    assert_no_separate_post(&pool, &origin).await;
    let second = delegated(&pool, &terms).await;
    complete("discord:7340901:565", &second).await;
    let receiver = FakeWaker::default();
    wake_overdue_delegations(&pool, Some(&receiver))
        .await
        .unwrap();
    let received = receiver.ids.lock().unwrap().clone();
    assert_eq!(received, [wake_key(&second)]);
    assert_ne!(received, ids);
    record_turn_receipt(
        &pool,
        &TurnReceipt {
            turn_id: "discord:7000001:566",
            consumed_origin_ids: &received,
            confirmed_at: chrono::Utc::now(),
            ..confirmation
        },
    )
    .await
    .unwrap();
    wake_overdue_delegations(&pool, Some(&receiver))
        .await
        .unwrap();
    assert_eq!(receiver.ids.into_inner().unwrap(), received);
    assert!(
        receiver.wakes.into_inner().unwrap()[0]
            .2
            .contains("final answer for requester")
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn background_delegation_waits_for_its_own_last_tool_and_reply_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed(&pool, "requester", Some("7000001"), None).await;
    seed(&pool, "worker-a", Some("7340901"), None).await;
    let waker = FakeWaker::default();
    let terms = DelegationTerms {
        requester_channel: 7000001,
        requester_provider: "claude".into(),
        next_check_at_ms: Some(chrono::Utc::now().timestamp_millis() - 1),
        ..Default::default()
    };
    let origin = delegated(&pool, &terms).await;
    let inputs = [origin.clone()];
    let turn = "discord:7340901:501";
    let save = async |id: &str, events: Value| {
        sqlx::query(
            "INSERT INTO session_transcripts(turn_id,channel_id,session_key,provider,events_json)
            VALUES ($1,'7340901','original','claude',$2)",
        )
        .bind(id)
        .bind(events)
        .execute(&pool)
        .await
        .unwrap();
    };
    let a = json!({"kind":"task","status":"running","span_id":"A"});
    let b = json!({"kind":"tool_use","span_id":"B","status":"running","tool_name":"Bash",
        "content":r#"{"run_in_background":true}"#});
    save(
        turn,
        json!([a,b,{"kind":"assistant","content":"started","status":"success"}]),
    )
    .await;
    let receipt = TurnReceipt {
        turn_id: turn,
        channel_id: "7340901",
        agent_id: Some("worker-a"),
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &inputs,
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &receipt).await.unwrap();
    let parent = delegated(&pool, &terms).await;
    let parent_turn = "discord:7340901:591";
    let (child, _) = admit_origin(&pool, "worker-a", "worker-b", true, None, None)
        .await
        .unwrap();
    record_target(
        &pool,
        child.as_ref(),
        7340902,
        &DelegationTerms {
            requester_agent: Some("worker-a".into()),
            requester_channel: 7340901,
            requester_provider: "claude".into(),
            parent_turn_id: Some(parent_turn.into()),
            ..Default::default()
        },
        None,
    )
    .await
    .unwrap();
    save(
        parent_turn,
        json!([{"kind":"assistant","content":"delegated","status":"success"}]),
    )
    .await;
    record_turn_receipt(
        &pool,
        &TurnReceipt {
            turn_id: parent_turn,
            consumed_origin_ids: std::slice::from_ref(&parent),
            ..receipt
        },
    )
    .await
    .unwrap();
    for id in ["unrelated", "A", "B"] {
        wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
        assert!(waker.wakes.lock().unwrap().is_empty());
        for raw in [&origin, &parent] {
            let request = DelegationOrigin::parse(raw).unwrap();
            let state = recorded_request(&pool, &request, 7340901).await.unwrap();
            assert_eq!(state["phase"], "waiting");
            assert_eq!(state["overdue"], true);
            assert_eq!(state["overdue_count"], 0);
            assert!(state["overdue_reason"].is_null());
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM message_outbox")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        save(&format!("claude-run:7340901:{id}"),json!([{"kind":"assistant","status":"success","content":format!("reply {id}")},{"kind":"task","status":"completed","span_id":id}])).await;
    }
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    let ids = waker.ids.lock().unwrap().clone();
    assert_eq!(ids.len(), 1);
    assert!(waker.wakes.lock().unwrap()[0].2.contains("reply B"));
    let started = TurnReceipt {
        turn_id: "discord:7000001:502",
        channel_id: "7000001",
        agent_id: Some("requester"),
        consumed_origin_ids: &ids,
        ..receipt
    };
    record_turn_receipt(&pool, &started).await.unwrap();
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    assert_eq!(waker.wakes.lock().unwrap().len(), 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn claude_background_followup_closed_before_parent_persist_completes_delegation_pg() {
    use crate::db::session_transcripts::{
        PersistSessionTranscript, SessionTranscriptEvent as Event,
        SessionTranscriptEventKind as Kind, begin_ticketless_run_pg, persist_turn_db,
    };
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "requester", Some("7000001"), None)
        .await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "worker-a", Some("7340901"), None)
        .await;
    let origin = delegated(&pool, &DelegationTerms::default()).await;
    let done = |id: &str| Event {
        span_id: Some(id.to_owned()),
        status: Some("completed".into()),
        ..Event::new(Kind::Task)
    };
    let answer = |text: &str| Event {
        content: text.into(),
        status: Some("success".into()),
        ..Event::new(Kind::Assistant)
    };
    let tool = |id: &str| Event {
        span_id: Some(id.into()),
        tool_name: Some("Bash".into()),
        status: Some("running".into()),
        content: r#"{"run_in_background":true}"#.into(),
        ..Event::new(Kind::ToolUse)
    };
    let next = PersistSessionTranscript {
        turn_id: "claude-run:7340901:uuid-1",
        session_key: Some("original"),
        channel_id: Some("7340901"),
        agent_id: Some("worker-a"),
        provider: Some("claude"),
        user_message: "",
        assistant_message: "bg done",
        events: &[answer("bg done"), done("quick")],
        duration_ms: Some(100),
        turn_started_at_millis: None,
    };
    begin_ticketless_run_pg(
        &pool,
        next.clone(),
        "uuid-1",
        chrono::Utc::now() - chrono::Duration::seconds(2),
        Default::default(),
    )
    .await
    .unwrap()
    .expect("new transcript")
    .commit()
    .await
    .unwrap();
    let turn = "discord:7340901:501";
    persist_turn_db(
        Some(&pool),
        PersistSessionTranscript {
            turn_id: turn,
            assistant_message: "started",
            events: &[
                tool("inside"),
                done("inside"),
                tool("quick"),
                answer("started"),
            ],
            ..next
        },
    )
    .await
    .unwrap();
    record_turn_receipt(
        &pool,
        &TurnReceipt {
            turn_id: turn,
            channel_id: "7340901",
            agent_id: Some("worker-a"),
            provider: "claude",
            session_key: Some("original"),
            started_at: None,
            consumed_origin_ids: &[origin],
            outcome: TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now(),
        },
    )
    .await
    .unwrap();
    let restored = db.connect_and_migrate().await;
    let waker = FakeWaker::default();
    wake_overdue_delegations(&restored, Some(&waker))
        .await
        .unwrap();
    let wakes = waker.wakes.into_inner().unwrap();
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].2.contains("bg done"));
    restored.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_deleted_requester_does_not_receive_an_old_reply_after_reconnect_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "requester", Some("7000001"), None)
        .await;
    let origin = delegated(&pool, &DelegationTerms::default()).await;
    end_turn(
        &pool,
        "discord:7340901:607",
        &[&origin],
        TerminalOutcome::Cancelled,
    )
    .await;
    let gone = FakeWaker {
        deleted: true,
        ..Default::default()
    };
    wake_overdue_delegations(&pool, Some(&gone)).await.unwrap();
    assert_eq!(gone.wakes.into_inner().unwrap().len(), 1);
    pool.close().await;
    let restored = db.connect_and_migrate().await;
    let owner = FakeWaker::default();
    wake_overdue_delegations(&restored, Some(&owner))
        .await
        .unwrap();
    assert!(owner.wakes.into_inner().unwrap().is_empty());
    restored.close().await;
    db.drop().await;
}

#[tokio::test]
async fn failed_non_owner_node_does_not_lock_out_capable_node_edit_or_wake_pg() {
    struct Missing;
    #[async_trait::async_trait]
    impl RequesterWaker for Missing {
        async fn edit(&self, _: &DelegationOrigin, _: u64, _: &Value) -> Result<(), String> {
            Err("original mailbox bot unavailable".into())
        }
        async fn wake(&self, _: &PgPool, _: RequesterWake) -> Result<WakeOutcome, String> {
            Err("local_blocked".into())
        }
    }
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let other = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "requester", Some("7000001"), None)
        .await;
    let origin = delegated(&pool, &DelegationTerms::default()).await;
    keep_accept_card(
        &pool,
        &DelegationOrigin::parse(&origin).unwrap(),
        json!({"id":"99","guild":1,"bot":2}),
    )
    .await
    .unwrap();
    end_turn(
        &pool,
        "discord:7340901:601",
        &[&origin],
        TerminalOutcome::Cancelled,
    )
    .await;
    wake_overdue_delegations(&pool, Some(&Missing))
        .await
        .unwrap();
    let owner = FakeWaker::default();
    wake_overdue_delegations(&other, Some(&owner))
        .await
        .unwrap();
    let edits = owner.edits.into_inner().unwrap();
    assert_eq!(
        (edits.len(), owner.wakes.into_inner().unwrap().len()),
        (1, 1)
    );
    assert_eq!(edits[0].2["card"]["id"], "99");
    other.close().await;
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn mixed_delegations_never_relay_another_answer_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "requester", Some("7000001"), None)
        .await;
    let mut keys = Vec::new();
    for (i, prompt) in (1..).zip([
        "## **Review item 1** a/**/*.rs b/**/*.rs 2*3*4",
        "- **Review item 2 with a very long bold title that clips**",
        "1. **Review item 3** **done**",
    ]) {
        let terms = DelegationTerms {
            title: request_title(prompt),
            ..Default::default()
        };
        let origin = delegated(&pool, &terms).await;
        keep_accept_card(
            &pool,
            &DelegationOrigin::parse(&origin).unwrap(),
            json!({"id":i.to_string()}),
        )
        .await
        .unwrap();
        keys.push(origin);
    }
    for (turn, ids) in [
        (
            "discord:7340901:761",
            ["dlg:discord:7340901:100#delivered", keys[0].as_str()],
        ),
        ("discord:7340901:762", [keys[1].as_str(), keys[2].as_str()]),
    ] {
        sqlx::query("INSERT INTO session_transcripts(turn_id,channel_id,provider,events_json) VALUES ($1,'7340901','antigravity',$2)")
            .bind(turn).bind(json!([{"kind":"result","status":"success","content":"unrelated answer start\nline two\nunrelated answer end"}])).execute(&pool).await.unwrap();
        end_turn(&pool, turn, &ids, TerminalOutcome::Completed).await;
    }
    let waker = FakeWaker::default();
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    let edits = waker.edits.into_inner().unwrap();
    let wakes = waker.wakes.into_inner().unwrap();
    assert_eq!((edits.len(), wakes.len()), (3, 3));
    assert!(edits.iter().all(|e| e.2["preview"] == ""));
    assert!(
        edits
            .iter()
            .all(|e| !e.2.to_string().contains("unrelated answer"))
    );
    for (i, title) in (1..).zip([
        "위임 · Review item 1 a/**/*.rs b/**/*.rs 2*3*4",
        "위임 · Review item 2 with a very long bold titl",
        "위임 · Review item 3 done",
    ]) {
        assert!(edits.iter().any(|e| e.2["title"] == title));
        assert_eq!(
            wakes
                .iter()
                .filter(|w| w.2.contains(&format!("Review item {i}")))
                .count(),
            1
        );
    }
    assert!(wakes.iter().all(|e| e.2.contains("worker-a")
        && e.2.contains("<#7340901>")
        && !e.2.contains("unrelated answer")));
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn a_user_stopped_mixed_delegation_stays_restartable_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "requester", Some("7000001"), None)
        .await;
    let mut terms = DelegationTerms::default();
    terms.set_request("original", None);
    let origin = delegated(&pool, &terms).await;
    let other = delegated(&pool, &terms).await;
    let d = DelegationOrigin::parse(&origin).unwrap();
    let key = d.reference();
    keep_accept_card(&pool, &d, json!({"id":"1"}))
        .await
        .unwrap();
    crate::db::chat_cards::publish(
        &pool,
        &key,
        (d.requester_channel, None, 1),
        ("worker-a", "antigravity"),
        json!({"handoff":{"prompt":"original"}}),
    )
    .await
    .unwrap();
    end_turn(
        &pool,
        "discord:7340901:771",
        &[&origin, &other],
        TerminalOutcome::Cancelled,
    )
    .await;
    let waker = FakeWaker::default();
    let mut pending = Vec::new();
    check_delegations(&pool, Some(&waker), |origin, worker, state| {
        pending.push((origin, worker, state))
    })
    .await
    .unwrap();
    assert_eq!(pending.len(), 2);
    assert!(
        pending
            .iter()
            .all(|(_, _, state)| state["user_stopped_at"].is_null() && state["phase"] == "partial")
    );
    user_stop::stop(&pool, &origin, 7).await.unwrap().unwrap();
    let notice = "사용자가 이 일을 멈췄어요. 다시 하지 말고, 사용자가 시키면 그때 하세요.\n";
    for (origin, worker, state) in pending {
        wake_requester(&pool, &waker, &origin, worker, &state)
            .await
            .unwrap();
    }
    let ids = waker.ids.lock().unwrap().clone();
    let wakes = waker.wakes.lock().unwrap().clone();
    assert_eq!(wakes.len(), 2);
    for (id, (_, _, prompt)) in ids.iter().zip(&wakes) {
        if id == &wake_key(&origin) {
            assert!(prompt.starts_with(notice), "{prompt}");
            assert!(prompt.contains("\n멈춘 일\noriginal"));
            assert!(!prompt.contains("\n맡긴 내용\n"));
        } else {
            assert_eq!(id, &wake_key(&other));
            assert!(!prompt.contains(notice));
            assert!(prompt.contains("\n맡긴 내용\noriginal"));
        }
    }
    let acknowledge = async |db: &PgPool, turn: &str, ids: &[String]| {
        record_turn_receipt(
            db,
            &TurnReceipt {
                turn_id: turn,
                channel_id: "7000001",
                agent_id: Some("requester"),
                provider: "antigravity",
                session_key: None,
                started_at: None,
                consumed_origin_ids: ids,
                outcome: TerminalOutcome::Completed,
                confirmed_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap();
    };
    acknowledge(&pool, "discord:7000001:772", &ids).await;
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    assert_eq!(waker.wakes.lock().unwrap().len(), 2);
    crate::db::chat_cards::clear_finished_handoffs(&pool, None)
        .await
        .unwrap();
    assert_eq!(
        crate::db::chat_cards::prepare_delegation(&pool, &key, "ticket", 7).await,
        Ok(())
    );
    user_stop::Admission::check(&pool, &terms, "worker-a", [None, None], None, Some(&key))
        .await
        .unwrap();
    let mut expected = Vec::new();
    for (index, (provider, outcome, marked)) in [
        ("claude", TerminalOutcome::Cancelled, true),
        ("codex", TerminalOutcome::Cancelled, true),
        ("antigravity", TerminalOutcome::Cancelled, true),
        ("claude", TerminalOutcome::Completed, true),
        ("codex", TerminalOutcome::Failed, true),
        ("antigravity", TerminalOutcome::Cancelled, false),
    ]
    .into_iter()
    .enumerate()
    {
        let request = format!("assignment {index}");
        let mut terms = DelegationTerms::default();
        terms.set_request(&request, None);
        let origin = delegated(&pool, &terms).await;
        if marked {
            user_stop::stop(&pool, &origin, 7).await.unwrap().unwrap();
        }
        let turn = format!("discord:7340901:{}", 780 + index);
        if outcome == TerminalOutcome::Completed {
            sqlx::query("INSERT INTO session_transcripts(turn_id,channel_id,provider,events_json) VALUES ($1,'7340901',$2,$3)")
                .bind(&turn).bind(provider).bind(json!([{"kind":"assistant","status":"success","content":"finished normally"}]))
                .execute(&pool).await.unwrap();
        }
        record_turn_receipt(
            &pool,
            &TurnReceipt {
                turn_id: &turn,
                channel_id: "7340901",
                agent_id: Some("worker-a"),
                provider,
                session_key: None,
                started_at: None,
                consumed_origin_ids: std::slice::from_ref(&origin),
                outcome,
                confirmed_at: chrono::Utc::now(),
            },
        )
        .await
        .unwrap();
        expected.push((
            wake_key(&origin),
            request,
            marked && outcome == TerminalOutcome::Cancelled,
            if outcome == TerminalOutcome::Completed {
                "success"
            } else {
                outcome.as_str()
            },
        ));
    }
    wake_overdue_delegations(&pool, None).await.unwrap();
    pool.close().await;
    let restored = db.connect_and_migrate().await;
    let waker = FakeWaker::default();
    wake_overdue_delegations(&restored, Some(&waker))
        .await
        .unwrap();
    let ids = waker.ids.lock().unwrap().clone();
    let wakes = waker.wakes.lock().unwrap().clone();
    assert_eq!(wakes.len(), expected.len());
    for (key, request, stopped, phase) in expected {
        let prompt = &wakes[ids.iter().position(|id| id == &key).unwrap()].2;
        assert_eq!(prompt.starts_with(notice), stopped, "{prompt}");
        assert!(prompt.contains(&format!("위임 결과 ({phase})")), "{prompt}");
        let title = if stopped {
            "멈춘 일"
        } else {
            "맡긴 내용"
        };
        assert!(
            prompt.contains(&format!("\n{title}\n{request}")),
            "{prompt}"
        );
    }
    acknowledge(&restored, "discord:7000001:799", &ids).await;
    wake_overdue_delegations(&restored, Some(&waker))
        .await
        .unwrap();
    assert_eq!(waker.wakes.lock().unwrap().len(), wakes.len());
    restored.close().await;
    db.drop().await;
}

#[tokio::test]
async fn agy_thread_delegation_accepts_its_wake_origin_once_pg() {
    use crate::services::{agy_acp::steering, tui_o::store::agy_delivery::TurnKey};
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "requester", Some("7000001"), None)
        .await;
    let origin = delegated(&pool, &DelegationTerms::default()).await;
    let deliver = async |destination: u64, ids: &[String]| {
        let execution = uuid::Uuid::new_v4();
        let key = TurnKey::autonomous(destination.try_into().unwrap(), execution, 1);
        let turn_id = format!("discord:{destination}:{}", key.id);
        let mut tx = pool.begin().await.unwrap();
        steering::delivered(
            &mut tx,
            key,
            execution,
            &TurnReceipt {
                turn_id: &turn_id,
                channel_id: "7000099",
                agent_id: None,
                provider: "antigravity",
                session_key: None,
                started_at: Some(&chrono::Utc::now().to_rfc3339()),
                consumed_origin_ids: ids,
                outcome: TerminalOutcome::Cancelled,
                confirmed_at: chrono::Utc::now(),
            },
            None,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    };
    deliver(7340901, &[origin]).await;
    let waker = FakeWaker::default();
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    let ids = waker.ids.lock().unwrap().clone();
    assert_eq!(ids.len(), 1);
    record_turn_receipt(
        &pool,
        &TurnReceipt {
            turn_id: "discord:7000001:807",
            channel_id: "7000099",
            agent_id: Some("requester"),
            provider: "antigravity",
            session_key: None,
            started_at: None,
            consumed_origin_ids: &ids,
            outcome: TerminalOutcome::Completed,
            confirmed_at: chrono::Utc::now(),
        },
    )
    .await
    .unwrap();
    wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    assert_eq!(waker.wakes.lock().unwrap().len(), 1);
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn failed_requester_wakes_retry_without_another_notification_pg() {
    struct Retry(tokio::sync::mpsc::UnboundedSender<String>, AtomicUsize);
    #[async_trait::async_trait]
    impl RequesterWaker for Retry {
        async fn edit(&self, _: &DelegationOrigin, _: u64, _: &Value) -> Result<(), String> {
            Ok(())
        }
        async fn wake(&self, _: &PgPool, wake: RequesterWake) -> Result<WakeOutcome, String> {
            self.0.send(wake.origin_id).unwrap();
            match self.1.fetch_add(1, Ordering::SeqCst) {
                0 => Err("busy".into()),
                1 => panic!("requester task lost"),
                _ => Ok(WakeOutcome::Submitted),
            }
        }
    }
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "requester", Some("7000001"), None)
        .await;
    let origin = delegated(&pool, &DelegationTerms::default()).await;
    end_turn(
        &pool,
        "discord:7340901:706",
        &[&origin],
        TerminalOutcome::Cancelled,
    )
    .await;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let waker = std::sync::Arc::new(Retry(tx, AtomicUsize::new(0)));
    let observe = async {
        let first = rx.recv().await.unwrap();
        for _ in 0..2 {
            assert_eq!(rx.recv().await.unwrap(), first);
        }
    };
    use std::time::Duration;
    tokio::select! {
        ()=result_card_loop_with_wakeup(pool.clone(),Some(waker),futures::stream::pending(),Duration::from_secs(60))=>panic!("worker stopped"),
        result=tokio::time::timeout(Duration::from_secs(15),observe)=>result.unwrap(),
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn delegation_edit_and_wake_do_not_hold_pg_advisory_locks_during_network_calls_pg() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::Notify;

    struct PausingWaker {
        pause_edit: AtomicBool,
        edit_entered: Arc<Notify>,
        edit_release: Arc<Notify>,
        edit_calls: AtomicUsize,
        wake_entered: Arc<Notify>,
        wake_release: Arc<Notify>,
        wake_calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl RequesterWaker for PausingWaker {
        async fn edit(&self, _: &DelegationOrigin, _: u64, _: &Value) -> Result<(), String> {
            self.edit_calls.fetch_add(1, Ordering::SeqCst);
            if self.pause_edit.load(Ordering::SeqCst) {
                self.edit_entered.notify_one();
                self.edit_release.notified().await;
            }
            Ok(())
        }
        async fn wake(&self, _: &PgPool, _: RequesterWake) -> Result<WakeOutcome, String> {
            self.wake_calls.fetch_add(1, Ordering::SeqCst);
            self.wake_entered.notify_one();
            self.wake_release.notified().await;
            Ok(WakeOutcome::Submitted)
        }
    }

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let observer = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "requester", Some("7000001"), None)
        .await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "worker-a", Some("7340901"), None)
        .await;
    let mut terms = DelegationTerms::default();
    terms.set_request("Verify delegation lock release", None);
    let origin_id = delegated(&pool, &terms).await;
    let origin = DelegationOrigin::parse(&origin_id).unwrap();
    keep_accept_card(&pool, &origin, json!({"id":"561"}))
        .await
        .unwrap();
    progress(
        &pool,
        std::slice::from_ref(&origin_id),
        7340901,
        "working line",
        false,
        None,
    )
    .await;

    let edit_entered = Arc::new(Notify::new());
    let edit_release = Arc::new(Notify::new());
    let wake_entered = Arc::new(Notify::new());
    let wake_release = Arc::new(Notify::new());
    let waker = PausingWaker {
        pause_edit: AtomicBool::new(true),
        edit_entered: Arc::clone(&edit_entered),
        edit_release: Arc::clone(&edit_release),
        edit_calls: AtomicUsize::new(0),
        wake_entered: Arc::clone(&wake_entered),
        wake_release: Arc::clone(&wake_release),
        wake_calls: AtomicUsize::new(0),
    };

    let sample_pg = async |obs: &PgPool, target: &PgPool| -> (i64, i64, usize) {
        let locks: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM pg_locks \
             WHERE locktype = 'advisory' \
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(obs)
        .await
        .unwrap();
        let idle_in_tx: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM pg_stat_activity \
             WHERE datname = current_database() AND state = 'idle in transaction'",
        )
        .fetch_one(obs)
        .await
        .unwrap();
        let checked_out = (target.size() as usize).saturating_sub(target.num_idle());
        (locks, idle_in_tx, checked_out)
    };

    let (edit_res, (edit_locks, edit_idle_in_tx, edit_checked_out)) = tokio::join!(
        check_delegations(&pool, Some(&waker), |_, _, _| {}),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(5), edit_entered.notified())
                .await
                .expect("waker.edit entered");
            let stats = sample_pg(&observer, &pool).await;
            edit_release.notify_one();
            stats
        }
    );
    edit_res.unwrap();

    waker.pause_edit.store(false, Ordering::SeqCst);
    end_turn(
        &pool,
        "discord:7340901:991",
        &[&origin_id],
        TerminalOutcome::Cancelled,
    )
    .await;
    let mut reports = Vec::new();
    check_delegations(&pool, Some(&waker), |o, w, s| reports.push((o, w, s)))
        .await
        .unwrap();
    assert_eq!(reports.len(), 1);
    let (wake_origin, wake_worker, wake_state) = reports.pop().unwrap();

    let (wake_res, (wake_locks, wake_idle_in_tx, wake_checked_out)) = tokio::join!(
        wake_requester(&pool, &waker, &wake_origin, wake_worker, &wake_state),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(5), wake_entered.notified())
                .await
                .expect("waker.wake entered");
            let stats = sample_pg(&observer, &pool).await;
            wake_release.notify_one();
            stats
        }
    );
    wake_res.unwrap();

    observer.close().await;
    pool.close().await;
    db.drop().await;

    eprintln!(
        "MEASURED[delegation] edit=(locks={edit_locks}, idle_in_tx={edit_idle_in_tx}, checked_out={edit_checked_out}) wake=(locks={wake_locks}, idle_in_tx={wake_idle_in_tx}, checked_out={wake_checked_out})"
    );
    assert_eq!(
        (
            edit_locks,
            edit_checked_out,
            wake_locks,
            wake_idle_in_tx,
            wake_checked_out
        ),
        (0, 0, 0, 0, 0),
        "PG advisory lock or transaction held during delegation network call: edit=(locks={edit_locks}, idle_in_tx={edit_idle_in_tx}, checked_out={edit_checked_out}) wake=(locks={wake_locks}, idle_in_tx={wake_idle_in_tx}, checked_out={wake_checked_out})"
    );
}
