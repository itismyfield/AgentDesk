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
    } = handoff_origin(pool, from, to, delegation, origin, metadata).await?;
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

/// Every terminal end of a delegated execution, whichever writer committed it, stages one card in
/// the requesting channel; repeated or late terminals and a later pass after a restart add none.
#[tokio::test(flavor = "current_thread")]
async fn each_ended_delegation_gets_one_result_card_in_its_requesting_channel_pg() {
    use super::super::input_result::{InputResult, lookup, metadata_receipt_origins};
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), Some("7000002")).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    seed_agent(&pool, "worker-b", Some("7340902"), None).await;
    // A delegation as the handoff makes it: minted, then its start channel recorded.
    let origin = |worker, channel| {
        let pool = &pool;
        async move {
            let minted = admit_origin(pool, "requester", worker, true, None, None);
            let (metadata, delegation) = minted.await.unwrap();
            record_target(pool, metadata.as_ref(), channel, None, None)
                .await
                .unwrap();
            delegation.unwrap().origin.id()
        }
    };
    let done = origin("worker-a", 7_340_901).await;
    let stopped = origin("worker-a", 7_340_901).await;
    let failed = origin("worker-b", 7_340_902).await;
    let caller_id = "G-imessage".to_string();
    let HandoffOrigin {
        metadata,
        mut route,
        ..
    } = handoff_origin(&pool, "requester", "worker-a", true, Some(&caller_id), None)
        .await
        .unwrap();
    record_target(
        &pool,
        metadata.as_ref(),
        7_340_901,
        Some("  discord:7000001:15  "),
        route.as_mut(),
    )
    .await
    .unwrap();
    route.unwrap().commit().await.unwrap();
    let caller_origins = metadata_receipt_origins(metadata.as_ref()).collect::<Vec<_>>();
    let events = json!([{"kind": "result", "status": "success", "content": "Final: 42"}]);
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, channel_id, provider, events_json)
         VALUES ('discord:7340901:1', '7340901', 'antigravity', $1)",
    )
    .bind(events)
    .execute(&pool)
    .await
    .unwrap();
    end_turn(
        &pool,
        "discord:7340901:1",
        &[&done],
        TerminalOutcome::Completed,
    )
    .await;
    end_turn(
        &pool,
        "discord:7340901:2",
        &[&stopped],
        TerminalOutcome::Cancelled,
    )
    .await;
    end_turn(
        &pool,
        "discord:7340902:3",
        &[&failed],
        TerminalOutcome::Failed,
    )
    .await;
    // A receipt that names no agent, as a Discord one, reports from its recorded start channel.
    sqlx::query("UPDATE turns SET agent_id = NULL WHERE turn_id = $1")
        .bind("discord:7340902:3")
        .execute(&pool)
        .await
        .unwrap();
    end_turn(
        &pool,
        "discord:7340901:4",
        &["G-plain"],
        TerminalOutcome::Completed,
    )
    .await;
    let old = origin("worker-a", 7_340_901).await;
    end_turn(
        &pool,
        "discord:7340901:5",
        &[&old],
        TerminalOutcome::Completed,
    )
    .await;
    sqlx::query("UPDATE turns SET finished_at = NOW() - INTERVAL '30 hours' WHERE turn_id = $1")
        .bind("discord:7340901:5")
        .execute(&pool)
        .await
        .unwrap();

    let not_its_worker = origin("worker-b", 7_340_902).await;
    let stray = origin("worker-b", 7_340_902).await;
    let queued_before = origin("worker-a", 7_340_901).await;
    let unrecorded = DelegationOrigin::new(7_000_001, "worker-a").unwrap().id();
    let misdirected = origin("worker-a", 7_340_902).await;
    let untrusted = DelegationOrigin::new(7_000_001, "worker-a").unwrap().id();
    let ambiguous = origin("worker-a", 7_340_901).await;
    for (id, action, actor) in [
        (&untrusted, "channel=7340901", "not-agent-handoff"),
        (&ambiguous, "channel=7340902", "agent-handoff"),
    ] {
        sqlx::query("INSERT INTO audit_logs (entity_type, entity_id, action, actor) VALUES ('delegation_target', $1, $2, $3)")
            .bind(id).bind(action).bind(actor).execute(&pool).await.unwrap();
    }
    let origins = caller_origins
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let ends = [
        ("7", &[not_its_worker.as_str()][..], "worker-a", "7340902"),
        ("8", &[queued_before.as_str()][..], "", "7340901"),
        ("9", &[stray.as_str()][..], "", "7349999"),
        ("10", &[not_its_worker.as_str()][..], "worker-b", "7340902"),
        ("11", &[unrecorded.as_str()][..], "worker-a", "7340901"),
        ("12", origins.as_slice(), "", "7349999"),
    ];
    for (turn, ended, agent, channel) in ends {
        let turn_id = format!("discord:{channel}:{turn}");
        end_turn(&pool, &turn_id, ended, TerminalOutcome::Completed).await;
        sqlx::query("UPDATE turns SET agent_id = NULLIF($2, '') WHERE turn_id = $1")
            .bind(&turn_id)
            .bind(agent)
            .execute(&pool)
            .await
            .unwrap();
    }
    let partial = json!({
        "status":"partial", "summary":"Draft ready", "blocked":true,
        "unresolved_items":["pending review"], "next_human_action":"Approve the draft"
    });
    let events = json!([{"kind":"result", "status":"success", "content":partial.to_string()}]);
    sqlx::query("UPDATE turns SET provider = 'claude' WHERE turn_id = 'discord:7340902:10'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, channel_id, agent_id, provider, events_json)
         VALUES ('discord:7340902:10', '7340902', 'worker-b', 'claude', $1)",
    )
    .bind(events)
    .execute(&pool)
    .await
    .unwrap();
    let caller_turn = "discord:7340901:13";
    end_turn(&pool, caller_turn, &origins, TerminalOutcome::Completed).await;
    for (message, invalid) in [(14, &misdirected), (15, &untrusted), (16, &ambiguous)] {
        end_turn(
            &pool,
            &format!("discord:7340901:{message}"),
            &[invalid.as_str()],
            TerminalOutcome::Completed,
        )
        .await;
    }
    let wrong_reference = format!("dlg:ref:{}", "0".repeat(64));
    let invalid_id = "invalid-proof";
    let (invalid_metadata, _) =
        admit_origin(&pool, "requester", "worker-a", true, Some(invalid_id), None)
            .await
            .unwrap();
    let valid_reference = metadata_receipt_origins(invalid_metadata.as_ref())
        .find(|origin| is_receipt_reference(origin))
        .unwrap();
    sqlx::query("INSERT INTO kv_meta (key, value) SELECT $1, value FROM kv_meta WHERE key = $2")
        .bind(&wrong_reference)
        .bind(valid_reference)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO audit_logs (entity_type, entity_id, action, actor) VALUES ('delegation_target', $1, 'channel=7340901', 'agent-handoff')")
        .bind(&wrong_reference).execute(&pool).await.unwrap();
    end_turn(
        &pool,
        "discord:7340901:17",
        &[invalid_id, &wrong_reference],
        TerminalOutcome::Completed,
    )
    .await;
    let result = lookup(&pool, "worker-a", &caller_id, &[]).await.unwrap();
    assert!(
        matches!(result, Some(InputResult::Terminal(receipt)) if receipt.turn_id == caller_turn)
    );
    let withheld = || async {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT entity_id FROM audit_logs WHERE entity_type = 'delegation_result' ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        rows
    };

    // Agent settings changing after the handoff move none of its results.
    for moved in [
        "UPDATE agents SET provider = 'codex' WHERE id = 'requester'",
        "UPDATE agents SET discord_channel_cc = '7349998' WHERE id = 'worker-b'",
        "UPDATE agents SET discord_channel_cc = '7349997' WHERE id = 'worker-a'",
    ] {
        sqlx::query(moved).execute(&pool).await.unwrap();
    }

    assert_eq!(publish_result_cards(&pool).await.unwrap(), 6);
    let refused = [
        not_its_worker.clone(),
        stray,
        unrecorded,
        caller_id.clone(),
        misdirected,
        untrusted,
        ambiguous,
        invalid_id.to_string(),
    ];
    assert_eq!(withheld().await, refused);
    let cards = || async {
        let rows: Vec<(String, String, String)> = sqlx::query_as(
            "SELECT target, bot, content FROM message_outbox
              WHERE reason_code = 'delegation.result' ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        rows
    };
    let staged = cards().await;
    assert_eq!(staged.len(), 6, "{staged:?}");
    for (target, bot, _) in &staged {
        assert_eq!(
            (target.as_str(), bot.as_str()),
            ("channel:7000001", "notify")
        );
    }
    let expect = [
        ("✅ 완료", "Final: 42", &done),
        ("⏹ 중단됨", "<#7340901>", &stopped),
        ("❌ 실패", "<#7340902>", &failed),
        ("⚠️ 빈 결과", "<#7340901>", &queued_before),
        (
            "⚠️ 부분 결과 · ⛔ 막힘",
            "Draft ready\n다음 조치: Approve the draft",
            &not_its_worker,
        ),
        ("⚠️ 빈 결과", "<#7340901>", &caller_id),
    ];
    for ((_, _, content), (outcome, body, origin)) in staged.iter().zip(expect) {
        let has = |part: &str| content.contains(part);
        assert!(has(outcome) && has(body) && has(origin), "{content}");
    }

    // A repeated terminal, a late completion of the stopped delegation, and a pass after the cards
    // went out (as after a restart) stage nothing more.
    end_turn(
        &pool,
        "discord:7340901:1",
        &[&done],
        TerminalOutcome::Completed,
    )
    .await;
    end_turn(
        &pool,
        "discord:7340901:6",
        &[&stopped],
        TerminalOutcome::Completed,
    )
    .await;
    assert_eq!(publish_result_cards(&pool).await.unwrap(), 0);
    sqlx::query("UPDATE message_outbox SET status = 'sent', sent_at = NOW()")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(publish_result_cards(&pool).await.unwrap(), 0);
    assert_eq!(cards().await, staged);
    assert_eq!(withheld().await, refused);

    use adk_runtime::services::transcript_view::list_transcripts_pg;
    sqlx::query("INSERT INTO session_transcripts (turn_id, agent_id) VALUES ($1, 'worker-a')")
        .bind(caller_turn)
        .execute(&pool)
        .await
        .unwrap();
    let child = json!(list_transcripts_pg(&pool, "worker-a", 1).await.unwrap());
    assert_eq!(child[0]["parent_turn_id"], "discord:7000001:15");
    let (joined, _) = admit_origin(&pool, "requester", "worker-a", true, None, None)
        .await
        .unwrap();
    record_target(
        &pool,
        joined.as_ref(),
        7_340_901,
        Some("discord:7000001:16"),
        None,
    )
    .await
    .unwrap();
    let extra = metadata_receipt_origins(joined.as_ref()).next().unwrap();
    end_turn(&pool, caller_turn, &[&extra], TerminalOutcome::Completed).await;
    let merged = json!(list_transcripts_pg(&pool, "worker-a", 1).await.unwrap());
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
    let (metadata, caller_delegation) =
        admit_origin(&pool, "sec", "worker-a", true, supplied, None)
            .await
            .unwrap();
    let caller_delegation = caller_delegation.unwrap();
    assert_eq!(metadata_origin_id(metadata.as_ref()).as_deref(), supplied);
    assert_eq!(caller_delegation.origin.id(), "G-1");
    assert_eq!(caller_delegation.origin.requester_channel, 7_100_001);
    assert_eq!(caller_delegation.origin.worker_agent, "worker-a");
    assert_eq!(
        caller_delegation.requester_provider,
        ProviderKind::Antigravity
    );
    let control = FakeControl {
        expected_input: Some(("worker-a", "G-1")),
        state: Mutex::new(Some(
            json!({"consumption": "consumed", "channel_id": "9", "execution_id":"discord:9:12", "terminal": null}),
        )),
        ..Default::default()
    };
    let actor = Actor {
        owner: Some(7),
        user: 7,
        channel: 7_100_001,
    };
    for (button, label) in [
        (Click::Status, "실행 중"),
        (Click::Stop, "중단을 요청했습니다"),
    ] {
        let (click, route) = parse_click(&button.custom_id(&caller_delegation.origin)).unwrap();
        let origin = route.resolve(Some(&pool)).await.unwrap();
        assert_eq!(click, button);
        assert!(
            click_reply(&control, click, &origin, &actor)
                .await
                .contains(label)
        );
    }
    assert_eq!(*control.stopped.lock().unwrap(), ["9"]);
    assert_eq!(
        control.fences.lock().unwrap().last().unwrap().as_deref(),
        Some("discord:9:12")
    );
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

    for index in 0..PUBLISH_BATCH {
        end_turn(
            &pool,
            &format!("discord:7340901:{index}"),
            &["dlg:7100001:short:worker-a"],
            TerminalOutcome::Completed,
        )
        .await;
    }
    sqlx::query("UPDATE turns SET finished_at = NOW() - INTERVAL '1 hour'")
        .execute(&pool)
        .await
        .unwrap();
    record_target(&pool, metadata.as_ref(), 7_340_901, None, None)
        .await
        .unwrap();
    let carried = metadata_origin_id(metadata.as_ref()).unwrap();
    end_turn(
        &pool,
        "discord:7340901:minted",
        &[&carried],
        TerminalOutcome::Completed,
    )
    .await;

    let staged = publish_result_cards(&pool).await.unwrap();
    let cards: Vec<(String, String)> = sqlx::query_as(
        "SELECT target, dedupe_key FROM message_outbox WHERE reason_code = 'delegation.result'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    pool.close().await;
    db.drop().await;

    assert_eq!(
        (body.err(), nested.err(), staged, cards),
        (
            Some((400, "origin_id_reserved")),
            Some((400, "origin_id_reserved")),
            1,
            vec![(
                "channel:7100001".into(),
                format!("{RESULT_DEDUPE_PREFIX}{minted}")
            )],
        ),
        "plain handoff body, plain handoff metadata, first-pass count, and staged cards"
    );
}

#[derive(Default)]
struct FakeControl {
    expected_input: Option<(&'static str, &'static str)>,
    state: Mutex<Option<Value>>,
    reads: AtomicUsize,
    stops: AtomicUsize,
    stopped: Mutex<Vec<String>>,
    fences: Mutex<Vec<Option<String>>>,
    answer: Mutex<Option<Value>>,
}

#[async_trait::async_trait]
impl DelegationControl for FakeControl {
    async fn input_result(&self, agent: &str, origin: &str) -> Result<Value, String> {
        if let Some(expected) = self.expected_input {
            assert_eq!((agent, origin), expected);
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.state
            .lock()
            .unwrap()
            .clone()
            .ok_or("input_result_unavailable".into())
    }
    async fn stop(
        &self,
        channel_id: &str,
        origin: &str,
        expected: Option<&str>,
    ) -> Result<Value, String> {
        assert!(!origin.is_empty());
        self.fences
            .lock()
            .unwrap()
            .push(expected.map(str::to_owned));
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.stopped.lock().unwrap().push(channel_id.to_string());
        Ok(self.answer.lock().unwrap().clone().unwrap_or_default())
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
    assert_eq!((count(&control.reads), count(&control.stops)), (0, 0));

    assert!(
        press(Click::Stop, 7, 42)
            .await
            .contains("중단하지 않았습니다")
    );
    let running = json!({"consumption": "consumed", "channel_id": "9", "execution_id":"discord:9:12", "terminal": null});
    *control.state.lock().unwrap() = Some(running);
    assert!(press(Click::Status, 7, 42).await.contains("실행 중"));
    assert!(
        press(Click::Stop, 7, 42)
            .await
            .contains("중단을 요청했습니다")
    );
    assert_eq!(*control.stopped.lock().unwrap(), ["9"]);
    assert_eq!(
        control.fences.lock().unwrap().last().unwrap().as_deref(),
        Some("discord:9:12")
    );
    let refused = json!({"turn_status": "refused", "intent": "not_recorded"});
    *control.answer.lock().unwrap() = Some(refused);
    let kept = press(Click::Stop, 7, 42).await;
    assert!(
        kept.contains("받아들여지지 않았습니다: not_recorded"),
        "{kept}"
    );

    let ended = json!({"consumption": "consumed", "channel_id": "9",
        "terminal": {"outcome": "cancelled", "confirmed_at": "2026-11-21T00:00:00Z"}});
    *control.state.lock().unwrap() = Some(ended);
    let again = press(Click::Stop, 7, 42).await;
    assert!(
        again.contains("중단할 실행이 없습니다") && again.contains("중단됨"),
        "{again}"
    );
    assert_eq!(count(&control.stops), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn card_stop_cancels_accepted_delegation_only() {
    let origin = DelegationOrigin::new(42, "worker-a").unwrap();
    let actor = Actor {
        owner: Some(7),
        user: 7,
        channel: 42,
    };
    let control = FakeControl::default();
    *control.state.lock().unwrap() =
        Some(json!({"consumption":"accepted","channel_id":"9","terminal":null}));
    assert!(
        click_reply(&control, Click::Stop, &origin, &actor)
            .await
            .contains("중단을 요청했습니다")
    );
    *control.state.lock().unwrap() =
        Some(json!({"consumption":"consumed","channel_id":"9","terminal":null}));
    assert!(
        click_reply(&control, Click::Stop, &origin, &actor)
            .await
            .contains("중단하지 않았습니다")
    );
    assert_eq!(*control.stopped.lock().unwrap(), ["9"]);
    assert_eq!(control.fences.lock().unwrap().as_slice(), &[None]);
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
    let control = FakeControl {
        state: Mutex::new(Some(
            json!({"consumption": "consumed", "channel_id": "51", "execution_id":"discord:51:2", "terminal": null}),
        )),
        ..Default::default()
    };
    let press = |click, origin: &DelegationOrigin, user, channel| {
        let actor = Actor::for_card_click(
            Some(&config),
            config.discord.owner_id,
            user,
            ChannelId::new(channel),
        );
        let (control, origin) = (&control, origin.clone());
        async move { click_reply(control, click, &origin, &actor).await }
    };
    let calls = || {
        (
            control.reads.load(Ordering::SeqCst),
            control.stops.load(Ordering::SeqCst),
        )
    };
    let origin = DelegationOrigin::new(42, "worker-a").unwrap();
    for click in [Click::Status, Click::Stop] {
        for (user, channel) in [(7, 42), (8, 43), (9, 43)] {
            assert!(
                press(click, &origin, user, channel)
                    .await
                    .contains("소유자만")
            );
        }
    }
    assert_eq!(calls(), (0, 0));

    assert!(
        press(Click::Status, &origin, 8, 42)
            .await
            .contains("실행 중")
    );
    assert_eq!(calls(), (1, 0));
    assert!(
        press(Click::Stop, &origin, 8, 42)
            .await
            .contains("중단을 요청했습니다")
    );
    assert_eq!(calls(), (2, 1));

    let fallback_origin = DelegationOrigin::new(44, "worker-a").unwrap();
    assert!(
        press(Click::Status, &fallback_origin, 7, 44)
            .await
            .contains("실행 중")
    );
    assert_eq!(calls(), (3, 1));
}

#[tokio::test(flavor = "current_thread")]
async fn single_reporter_contract_deduplicates_accept_result_and_worker_reply_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "sec", Some("7000001"), None).await;
    let accepted = AtomicUsize::new(0);
    let wakes = Mutex::new(Vec::new());
    let wake = |wake: RequesterWake| {
        let acknowledged = wake.origin != "dlg-wake:worker-start-7";
        wakes.lock().unwrap().push(wake);
        std::future::ready(if acknowledged {
            Ok(true)
        } else {
            Err("admission unknown".into())
        })
    };
    let mut expected = Vec::new();
    for report_by in [
        ReportBy::ServerCard,
        ReportBy::Secretary,
        ReportBy::WorkerDirect,
    ] {
        for (outcome, body, label) in [
            (
                TerminalOutcome::Completed,
                Some("Verified payload"),
                "✅ 완료",
            ),
            (
                TerminalOutcome::Completed,
                Some(r#"{"status":"partial","summary":"Verified payload"}"#),
                "⚠️ 부분 결과",
            ),
            (TerminalOutcome::Failed, None, "❌ 실패"),
            (TerminalOutcome::Cancelled, None, "⏹ 중단됨"),
            (TerminalOutcome::Empty, None, "∅ 빈 응답"),
        ] {
            let serial = expected.len() + 1;
            let origin = format!("worker-start-{serial}");
            let mut prepared = handoff_origin_with_reporting(
                &pool,
                "sec",
                "worker-a",
                true,
                Some(&origin),
                None,
                (
                    Some((7_000_002, ProviderKind::Claude)),
                    Reporting {
                        report_by,
                        next_check_at: None,
                    },
                ),
            )
            .await
            .unwrap();
            let delegation = prepared.delegation.take().unwrap();
            record_target_with_reporting(
                &pool,
                prepared.metadata.as_ref(),
                7_340_901,
                None,
                prepared.route.as_mut(),
                Some(&delegation),
            )
            .await
            .unwrap();
            prepared.route.unwrap().commit().await.unwrap();
            let post = || async { Ok(accepted.fetch_add(1, Ordering::SeqCst) as u64 + 1) };
            let first = accept_card_once(&pool, &delegation.origin, post())
                .await
                .unwrap();
            assert_eq!(
                accept_card_once(&pool, &delegation.origin, post())
                    .await
                    .unwrap(),
                first
            );
            let rejected =
                stage_worker_report(&pool, "other-worker", "sec", &origin, "Do not disclose");
            assert_eq!(rejected.await.unwrap_err().0, 403);
            let staged =
                stage_worker_report(&pool, "worker-a", "sec", &origin, "Direct detail").await;
            if report_by == ReportBy::WorkerDirect {
                staged.unwrap();
                stage_worker_report(&pool, "worker-a", "sec", &origin, "Repeated detail")
                    .await
                    .unwrap();
            } else {
                assert_eq!(staged.unwrap_err().0, 403);
            }
            let turn_id = format!("discord:7340901:{serial}");
            let ids: Vec<_> = metadata_receipt_origins(prepared.metadata.as_ref()).collect();
            let ids: Vec<_> = ids.iter().map(String::as_str).collect();
            end_turn(&pool, &turn_id, &ids, outcome).await;
            if let Some(body) = body {
                sqlx::query("UPDATE turns SET provider = 'claude' WHERE turn_id = $1")
                    .bind(&turn_id)
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query(
                    "INSERT INTO session_transcripts (turn_id, channel_id, agent_id, provider, events_json)
                     VALUES ($1, '7340901', 'worker-a', 'claude', $2)",
                )
                .bind(&turn_id)
                .bind(json!([{"kind":"result","status":"success","content":body}]))
                .execute(&pool).await.unwrap();
            }
            let full = report_by == ReportBy::ServerCard
                || (report_by == ReportBy::WorkerDirect && label != "✅ 완료");
            expected.push((origin, report_by, label, full && body.is_some()));
        }
    }
    assert_eq!(accepted.load(Ordering::SeqCst), 15);
    assert_eq!(
        publish_result_card_batch(&pool, &wake).await.unwrap(),
        (15, 0)
    );
    assert_eq!(
        publish_result_card_batch(&pool, &wake).await.unwrap(),
        (0, 0)
    );
    for (origin, report_by, label, has_detail) in expected {
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT target, content FROM message_outbox WHERE dedupe_key = $1")
                .bind(format!("delegation-result:{origin}"))
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "channel:7000002");
        assert!(rows[0].1.contains(label), "{}", rows[0].1);
        assert_eq!(rows[0].1.contains("Verified payload"), has_detail);
        let direct: Vec<(String, String)> =
            sqlx::query_as("SELECT target, content FROM message_outbox WHERE dedupe_key = $1")
                .bind(format!("delegation-direct:{origin}"))
                .fetch_all(&pool)
                .await
                .unwrap();
        if report_by == ReportBy::WorkerDirect && label == "✅ 완료" {
            assert_eq!(
                direct,
                [("channel:7000002".to_owned(), "Direct detail".to_owned())]
            );
        } else {
            assert!(direct.is_empty());
        }

        assert_eq!(
            wakes
                .lock()
                .unwrap()
                .iter()
                .filter(|wake| wake.origin == format!("dlg-wake:{origin}"))
                .count(),
            if origin == "worker-start-7" {
                2
            } else {
                usize::from(report_by == ReportBy::Secretary)
            },
        );
    }
    let refused = |_| std::future::ready(Ok(false));
    assert_eq!(
        publish_result_card_batch(&pool, &refused).await.unwrap(),
        (0, 0)
    );
    assert_eq!(
        publish_result_card_batch(&pool, &refused).await.unwrap(),
        (0, 0)
    );
    let fallback: Vec<(String, String)> = sqlx::query_as(
        "SELECT reason_code, content FROM message_outbox
          WHERE dedupe_key IN ('delegation-result:worker-start-7', 'delegation-detail:worker-start-7')
          ORDER BY reason_code",
    ).fetch_all(&pool).await.unwrap();
    assert_eq!(fallback.len(), 2);
    assert_eq!(fallback[0].0, "delegation.detail");
    assert!(!fallback[0].1.contains("📬 **위임 결과**"));
    assert!(fallback[0].1.contains("Verified payload"));
    assert_eq!(fallback[1].0, "delegation.result");
    assert!(fallback[1].1.contains("📬 **위임 결과**"));
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn stale_delegation_wakes_requester_once_without_auto_cancel_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "sec", Some("7000001"), None).await;
    let past = chrono::Utc::now() - chrono::Duration::minutes(1);
    for (serial, deadline) in [
        past,
        past,
        chrono::Utc::now() + chrono::Duration::hours(1),
        past,
    ]
    .into_iter()
    .enumerate()
    {
        let prepared = handoff_origin_with_reporting(
            &pool,
            "sec",
            "worker-a",
            true,
            None,
            None,
            (
                None,
                Reporting {
                    report_by: ReportBy::ServerCard,
                    next_check_at: Some(deadline),
                },
            ),
        )
        .await
        .unwrap();
        let delegation = prepared.delegation.as_ref().unwrap();
        record_target_with_reporting(
            &pool,
            prepared.metadata.as_ref(),
            7_340_901,
            None,
            None,
            Some(delegation),
        )
        .await
        .unwrap();
        if serial != 3 {
            record_admitted_target(&pool, delegation).await.unwrap();
        }
        if serial == 1 {
            end_turn(
                &pool,
                "discord:7340901:40",
                &[&delegation.origin.id()],
                TerminalOutcome::Cancelled,
            )
            .await;
            sqlx::query(
                "WITH retired AS (DELETE FROM turns WHERE turn_id = 'discord:7340901:40' RETURNING *)
                 INSERT INTO turns_archive (turn_id, channel_id, agent_id, provider, started_at, finished_at,
                     terminal_outcome, terminal_confirmed_at, consumed_origin_ids)
                 SELECT turn_id, channel_id, agent_id, provider, NOW(), NOW(),
                     terminal_outcome, terminal_confirmed_at, consumed_origin_ids FROM retired",
            ).execute(&pool).await.unwrap();
        }
    }
    let wakes = Mutex::new(Vec::new());
    let wake = |wake: RequesterWake| {
        wakes.lock().unwrap().push(wake.origin);
        std::future::ready(Ok(true))
    };
    let ambiguous = |pending: RequesterWake| {
        wakes.lock().unwrap().push(pending.origin);
        std::future::ready(Err("wake acknowledgement lost".to_owned()))
    };
    publish_stale_delegations(&pool, &ambiguous).await.unwrap();
    let premature: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(premature, 0);
    publish_stale_delegations(&pool, &wake).await.unwrap();
    pool.close().await;
    let pool = db.connect_and_migrate().await;
    publish_stale_delegations(&pool, &wake).await.unwrap();
    let observed = wakes.into_inner().unwrap();
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0], observed[1]);
    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM audit_logs WHERE entity_type = 'delegation_stale'),
                (SELECT COUNT(*) FROM turns WHERE terminal_outcome = 'cancelled')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(counts, (1, 0));
    pool.close().await;
    db.drop().await;
}

#[test]
fn status_line_does_not_call_an_empty_completion_success() {
    let state = json!({
        "channel_id": "7340901", "consumption": "consumed",
        "terminal": {"outcome": "completed", "status": "partial", "answer_absence_reason": "empty_body"}
    });
    assert!(status_line(&state).contains("⚠️ 빈 결과"));
    assert!(!status_line(&state).contains("✅ 완료"));
}
