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
async fn each_ended_delegation_gets_one_result_card_in_its_requesting_channel_pg() {
    use super::super::input_result::{InputResult, lookup, metadata_receipt_origins};
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;

    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), Some("7000002")).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    seed_agent(&pool, "worker-b", Some("7340902"), None).await;
    let origin = |worker, channel| {
        let pool = &pool;
        async move {
            let minted = admit_origin(pool, "requester", worker, true, None, None);
            let (metadata, delegation) = minted.await.unwrap();
            record_target(
                pool,
                metadata.as_ref(),
                channel,
                &DelegationTerms::default(),
                None,
            )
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
        "discord:7340901:3",
        &[&failed],
        TerminalOutcome::Failed,
    )
    .await;
    sqlx::query("UPDATE turns SET agent_id = NULL, channel_id = '7340902' WHERE turn_id = $1")
        .bind("discord:7340901:3")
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
    let queued_before = DelegationOrigin::new(7_000_001, "worker-a").unwrap().id();
    let unrecorded = DelegationOrigin::new(7_000_001, "worker-a").unwrap().id();
    let origins = caller_origins
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let ends = [
        ("7", &[not_its_worker.as_str()][..], "worker-a", "7340901"),
        ("8", &[queued_before.as_str()][..], "", "7340901"),
        ("9", &[stray.as_str()][..], "", "7349999"),
        ("10", &[not_its_worker.as_str()][..], "worker-b", "7340902"),
        ("11", &[unrecorded.as_str()][..], "worker-b", "7340902"),
        ("12", origins.as_slice(), "", "7349999"),
    ];
    for (turn, ended, agent, channel) in ends {
        let turn_id = format!("discord:7340901:{turn}");
        end_turn(&pool, &turn_id, ended, TerminalOutcome::Completed).await;
        sqlx::query(
            "UPDATE turns SET agent_id = NULLIF($2, ''), channel_id = $3 WHERE turn_id = $1",
        )
        .bind(&turn_id)
        .bind(agent)
        .bind(channel)
        .execute(&pool)
        .await
        .unwrap();
    }
    let partial = json!({
        "status":"partial", "summary":"Draft ready", "blocked":true,
        "unresolved_items":["pending review"], "next_human_action":"Approve the draft"
    });
    let events = json!([{"kind":"result", "status":"success", "content":partial.to_string()}]);
    sqlx::query("UPDATE turns SET provider = 'claude' WHERE turn_id = 'discord:7340901:10'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, channel_id, agent_id, provider, events_json)
         VALUES ('discord:7340901:10', '7340901', 'worker-b', 'claude', $1)",
    )
    .bind(events)
    .execute(&pool)
    .await
    .unwrap();
    let caller_turn = "discord:7340901:13";
    end_turn(&pool, caller_turn, &origins, TerminalOutcome::Completed).await;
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

    for moved in [
        "UPDATE agents SET provider = 'codex' WHERE id = 'requester'",
        "UPDATE agents SET discord_channel_cc = '7349998' WHERE id = 'worker-b'",
        "UPDATE agents SET discord_channel_cc = '7349997' WHERE id = 'worker-a'",
    ] {
        sqlx::query(moved).execute(&pool).await.unwrap();
    }

    sqlx::query(
        "UPDATE turns SET terminal_confirmed_at = terminal_confirmed_at - INTERVAL '10 minutes'",
    )
    .execute(&pool)
    .await
    .unwrap();

    assert_eq!(publish_result_cards(&pool, None).await.unwrap(), 6);
    let refused = [not_its_worker.clone(), stray, unrecorded, caller_id.clone()];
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
        ("∅ 빈 응답", "실행 기록 없음", &queued_before),
        (
            "⚠️ 부분 결과 · ⛔ 막힘",
            "Draft ready\n다음 조치: Approve the draft",
            &not_its_worker,
        ),
        ("∅ 빈 응답", "<#7340901>", &caller_id),
    ];
    for ((_, _, content), (outcome, body, origin)) in staged.iter().zip(expect) {
        let has = |part: &str| content.contains(part);
        assert!(has(outcome) && has(body) && has(origin), "{content}");
    }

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
    assert_eq!(publish_result_cards(&pool, None).await.unwrap(), 0);
    sqlx::query("UPDATE message_outbox SET status = 'sent', sent_at = NOW()")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(publish_result_cards(&pool, None).await.unwrap(), 0);
    assert_eq!(cards().await, staged);
    assert_eq!(withheld().await, refused);

    use adk_runtime::services::transcript_view::list_transcripts_pg;
    sqlx::query("INSERT INTO session_transcripts (turn_id, agent_id) VALUES ($1, 'worker-a')")
        .bind(caller_turn)
        .execute(&pool)
        .await
        .unwrap();
    let child = json!(
        list_transcripts_pg(&pool, "worker-a", 1, None)
            .await
            .unwrap()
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
        list_transcripts_pg(&pool, "worker-a", 1, None)
            .await
            .unwrap()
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
        state: Mutex::new(Some(json!({"consumption": "consumed", "channel_id": "9",
                "execution_id": "discord:9:5", "terminal": null}))),
        ..Default::default()
    };
    let actor = Actor {
        owner: Some(7),
        user: 7,
        channel: 7_100_001,
    };
    for (button, label) in [(Click::Status, "실행 중"), (Click::Stop, "중단했습니다")] {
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
    let carried = metadata_origin_id(metadata.as_ref()).unwrap();
    end_turn(
        &pool,
        "discord:7340901:minted",
        &[&carried],
        TerminalOutcome::Cancelled,
    )
    .await;

    let staged = publish_result_cards(&pool, None).await.unwrap();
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
    async fn stop(&self, origin_id: &str) -> Result<Value, String> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.stopped.lock().unwrap().push(origin_id.to_string());
        let answer = self.answer.lock().unwrap().clone();
        Ok(answer.unwrap_or_else(|| json!({"result": "stopped"})))
    }
}

#[tokio::test(flavor = "current_thread")]
async fn delegation_stage_labels_distinguish_accept_start_and_completion() {
    let control = FakeControl::default();
    let origin = DelegationOrigin::new(42, "worker").unwrap();
    let actor = Actor {
        owner: Some(7),
        user: 7,
        channel: 42,
    };
    let consumed = "consumed";
    let terminal = |outcome: &str, status: &str, answer: &str| {
        json!({
            "outcome": outcome, "status": (!status.is_empty()).then_some(status),
            "final_answer_text": (!answer.is_empty()).then_some(answer), "confirmed_at": "now",
        })
    };
    let completed = |status: &str, answer: &str| terminal("completed", status, answer);
    let summary_only = json!({"outcome":"completed", "status":"success", "summary":"draft"});
    for (state, end, label) in [
        ("accepted", Value::Null, "⏳ 접수 · 대기 중"),
        (consumed, Value::Null, "▶️ 착수 · 실행 중"),
        (consumed, completed("success", "ok"), "✅ 완료"),
        (consumed, completed("partial", "draft"), "⚠️ 부분 결과"),
        (consumed, completed("partial", ""), "∅ 빈 응답"),
        (consumed, terminal("empty", "partial", ""), "∅ 빈 응답"),
        (consumed, terminal("failed", "failed", ""), "❌ 실패"),
        (consumed, completed("failed", ""), "❌ 실패"),
        (consumed, terminal("cancelled", "cancelled", ""), "⏹ 중단됨"),
        (consumed, completed("", ""), "∅ 빈 응답"),
        (consumed, completed("success", ""), "∅ 빈 응답"),
        (consumed, summary_only, "⚠️ 부분 결과"),
        (consumed, terminal("failed", "success", "draft"), "❌ 실패"),
        ("retained", Value::Null, "📥 실행하지 않고 보관"),
    ] {
        *control.state.lock().unwrap() = Some(json!({
            "origin_id": origin.id(), "channel_id": "9", "consumption": state, "terminal": end,
            "execution_id": (state == "consumed").then_some("discord:9:5"),
            "retained_reason": (state == "retained").then_some("unavailable"),
        }));
        let line = click_reply(&control, Click::Status, &origin, &actor).await;
        assert!(
            line.starts_with(label) && line.contains("<#9>"),
            "{label}: {line}"
        );
    }
    assert_eq!(control.stops.load(Ordering::SeqCst), 0);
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
    let running = json!({"consumption": "consumed", "channel_id": "9",
        "execution_id": "discord:9:5", "terminal": null});
    *control.state.lock().unwrap() = Some(running);
    assert!(press(Click::Status, 7, 42).await.contains("실행 중"));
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
    assert_eq!(count(&control.stops), 3);

    let waiting = json!({"consumption": "accepted", "channel_id": "9", "execution_id": null,
        "terminal": null});
    *control.state.lock().unwrap() = Some(waiting);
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
    let control = FakeControl {
        state: Mutex::new(Some(json!({"consumption": "consumed", "channel_id": "51",
                "execution_id": "discord:51:5", "terminal": null}))),
        ..Default::default()
    };
    let press_in = |click, origin: &DelegationOrigin, user, channel, parent: Option<u64>| {
        let actor = Actor::for_card_click(
            Some(&config),
            config.discord.owner_id,
            user,
            ChannelId::new(channel),
            parent.map(ChannelId::new),
        );
        let (control, origin) = (&control, origin.clone());
        async move { click_reply(control, click, &origin, &actor).await }
    };
    let press = |click, origin: &DelegationOrigin, user, channel| {
        press_in(click, origin, user, channel, None)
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
            .contains("중단했습니다")
    );
    assert_eq!(calls(), (2, 1));

    let fallback_origin = DelegationOrigin::new(44, "worker-a").unwrap();
    assert!(
        press(Click::Status, &fallback_origin, 7, 44)
            .await
            .contains("실행 중")
    );
    assert_eq!(calls(), (3, 1));

    let in_thread = DelegationOrigin::new(4201, "worker-a").unwrap();
    for (user, channel, parent, allowed) in [
        (8, 4201, Some(42), true),
        (7, 4201, Some(42), false),
        (8, 42, None, false),
        (7, 4201, Some(44), true),
        (8, 4201, None, false),
    ] {
        let reply = press_in(Click::Status, &in_thread, user, channel, parent).await;
        assert_eq!(
            reply.contains("실행 중"),
            allowed,
            "{user} {channel} {parent:?}"
        );
    }
    assert_eq!(calls(), (5, 1));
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
        report_by: ReportBy::WorkerDirect,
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
    assert_eq!(publish_result_cards(&pool, None).await.unwrap(), 1);
    assert_eq!(publish_result_cards(&pool, None).await.unwrap(), 0);
    let cards: Vec<String> = sqlx::query_scalar("SELECT target FROM message_outbox")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(cards, [format!("channel:{asked_in}")]);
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

async fn staged(pool: &PgPool, origin: &str, reason: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT bot, content FROM message_outbox
          WHERE session_key = $1 AND reason_code = $2 ORDER BY id",
    )
    .bind(origin)
    .bind(reason)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[derive(Default)]
struct FakeWaker {
    refuses: bool,
    wakes: Mutex<Vec<(String, u64, String)>>,
}

#[async_trait::async_trait]
impl RequesterWaker for FakeWaker {
    async fn wake(&self, _pool: &PgPool, wake: RequesterWake) -> Result<(), String> {
        let seen = (wake.requester_agent, wake.channel, wake.prompt);
        self.wakes.lock().unwrap().push(seen);
        if self.refuses {
            return Err("no runtime".into());
        }
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_requester_that_cannot_be_woken_still_gets_the_result_and_the_check_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let refusing = FakeWaker {
        refuses: true,
        ..Default::default()
    };
    let wakers: [Option<&dyn RequesterWaker>; 2] = [Some(&refusing), None];
    for (index, waker) in wakers.into_iter().enumerate() {
        let secretary = Some(ReportBy::Secretary);
        let mut terms =
            DelegationTerms::from_request(true, "requester", secretary, None, None).unwrap();
        terms.next_check_at_ms = Some(chrono::Utc::now().timestamp_millis() - 1_000);
        let origin = delegated(&pool, &terms).await;
        assert_eq!(wake_overdue_delegations(&pool, waker).await.unwrap(), 1);
        assert_eq!(wake_overdue_delegations(&pool, waker).await.unwrap(), 0);
        let checks = staged(&pool, &origin, "delegation.check").await;
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].0, "notify");

        let turn = format!("discord:7340901:{}", 301 + index);
        let events = json!([{"kind": "result", "status": "success", "content": "Final: 42"}]);
        sqlx::query(
            "INSERT INTO session_transcripts (turn_id, channel_id, provider, events_json)
             VALUES ($1, '7340901', 'antigravity', $2)",
        )
        .bind(&turn)
        .bind(events)
        .execute(&pool)
        .await
        .unwrap();
        end_turn(&pool, &turn, &[&origin], TerminalOutcome::Completed).await;
        assert_eq!(publish_result_cards(&pool, waker).await.unwrap(), 1);
        let cards = staged(&pool, &origin, "delegation.result").await;
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].0, "notify");
        assert!(cards[0].1.contains("Final: 42"), "{}", cards[0].1);
    }
    assert_eq!(refusing.wakes.lock().unwrap().len(), 2);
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
    let secretary = Some(ReportBy::Secretary);
    let terms = DelegationTerms::from_request(true, "requester", secretary, None, None);
    let origin = delegated(&pool, &terms.unwrap()).await;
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

    let early = publish_result_cards(&pool, Some(&waker)).await.unwrap();
    let early_cards = staged(&pool, &origin, "delegation.result").await;
    assert_eq!((early, early_cards), (0, Vec::new()));
    assert!(waker.wakes.lock().unwrap().is_empty());

    let events = json!([
        {"kind": "assistant", "status": "success", "content": "progress"},
        {"kind": "tool_use", "tool_name": "Read"},
        {"kind": "assistant", "status": "success", "content": "Final: 42"},
    ]);
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, channel_id, provider, events_json)
         VALUES ('discord:7340901:401', '7340901', 'claude', $1)",
    )
    .bind(events)
    .execute(&pool)
    .await
    .unwrap();
    for expected in [1, 0] {
        let published = publish_result_cards(&pool, Some(&waker)).await.unwrap();
        assert_eq!(published, expected);
    }
    let cards = staged(&pool, &origin, "delegation.result").await;
    let [(_, card)] = cards.as_slice() else {
        panic!("{cards:?}");
    };
    assert!(
        card.contains("✅ 완료") && card.contains("Final: 42"),
        "{card}"
    );
    assert_eq!(waker.wakes.lock().unwrap().len(), 1);
    pool.close().await;
    db.drop().await;
}

#[test]
fn only_the_report_owner_owes_the_requester_a_reply() {
    let terms = |delegation, report_by| {
        DelegationTerms::from_request(delegation, "sec", report_by, None, None).unwrap()
    };
    for report_by in [None, Some(ReportBy::ServerCard), Some(ReportBy::Secretary)] {
        let terms = terms(true, report_by);
        assert_eq!(terms.expect_reply(None), Ok(Some(false)));
        assert_eq!(terms.expect_reply(Some(false)), Ok(Some(false)));
        assert!(terms.expect_reply(Some(true)).is_err());
    }
    let direct = terms(true, Some(ReportBy::WorkerDirect));
    assert_eq!(direct.expect_reply(Some(false)), Ok(Some(true)));
    for requested in [None, Some(true), Some(false)] {
        assert_eq!(terms(false, None).expect_reply(requested), Ok(requested));
    }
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
    keep_accept_card(&pool, &delegation.origin, "88")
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
async fn every_ended_delegation_posts_one_card_and_one_detail_owner_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    const DETAIL: &str = "detail-body-8540";
    let secret = ["ghp", "0123456789abcdefABCDEF0123456789abcd"].join("_");
    let declared = |status: &str| {
        json!({"status": status, "summary": DETAIL, "blocked": true,
            "next_human_action": "Sign in once",
            "attempted_methods": ["saved login", secret, "vault", "fourth-method"]})
        .to_string()
    };
    let done = |text: String| json!([{"kind": "result", "status": "success", "content": text}]);
    let cut = |text: String| json!([{"kind": "assistant", "content": text}]);
    let ends = [
        (
            TerminalOutcome::Completed,
            Some(done(DETAIL.into())),
            "✅ 완료",
        ),
        (
            TerminalOutcome::Completed,
            Some(done(declared("partial"))),
            "⚠️ 부분 결과",
        ),
        (
            TerminalOutcome::Failed,
            Some(cut(declared("blocked"))),
            "❌ 실패",
        ),
        (
            TerminalOutcome::Cancelled,
            Some(cut(declared("blocked"))),
            "⏹ 중단됨",
        ),
        (TerminalOutcome::Empty, None, "∅ 빈 응답"),
    ];
    let waker = FakeWaker::default();
    let mut message = 100;
    for report_by in [
        ReportBy::ServerCard,
        ReportBy::Secretary,
        ReportBy::WorkerDirect,
    ] {
        for (outcome, events, label) in &ends {
            message += 1;
            let chosen = Some(report_by);
            let terms = DelegationTerms::from_request(true, "requester", chosen, None, None);
            let origin = delegated(&pool, &terms.unwrap()).await;
            let turn = format!("discord:7340901:{message}");
            if let Some(events) = events {
                sqlx::query(
                    "INSERT INTO session_transcripts (turn_id, channel_id, provider, events_json)
                     VALUES ($1, '7340901', 'antigravity', $2)",
                )
                .bind(&turn)
                .bind(events)
                .execute(&pool)
                .await
                .unwrap();
            }
            end_turn(&pool, &turn, &[&origin], *outcome).await;
            waker.wakes.lock().unwrap().clear();
            assert_eq!(publish_result_cards(&pool, Some(&waker)).await.unwrap(), 1);
            assert_eq!(publish_result_cards(&pool, Some(&waker)).await.unwrap(), 0);

            let case = format!("{report_by:?} {label}");
            let cards = staged(&pool, &origin, "delegation.result").await;
            let [(bot, card)] = cards.as_slice() else {
                panic!("{case}: {cards:?}");
            };
            assert_eq!(bot, "notify", "{case}");
            assert!(card.contains(label), "{case}: {card}");
            for hidden in [secret.as_str(), "fourth-method"] {
                assert!(!card.contains(hidden), "{case}: {card}");
            }
            let card_owns = match report_by {
                ReportBy::ServerCard => true,
                ReportBy::Secretary => false,
                ReportBy::WorkerDirect => *label != "✅ 완료",
            };
            assert_eq!(
                card.contains(DETAIL),
                card_owns && events.is_some(),
                "{case}: {card}"
            );
            let declares = events.is_some() && *label != "✅ 완료";
            for part in ["다음 조치: Sign in once", "시도한 방법: saved login"] {
                assert_eq!(card.contains(part), card_owns && declares, "{case}: {card}");
            }
            let wakes = waker.wakes.lock().unwrap();
            let secretary = report_by == ReportBy::Secretary;
            assert_eq!(wakes.len(), usize::from(secretary), "{case}");
            for (agent, channel, prompt) in wakes.iter() {
                assert_eq!((agent.as_str(), *channel), ("requester", 7_000_001));
                assert!(prompt.contains(&origin), "{case}: {prompt}");
                assert!(!prompt.contains(DETAIL), "{case}: {prompt}");
            }
        }
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_unfinished_delegation_wakes_its_requester_once_when_its_check_is_due_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), None).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    let now = chrono::Utc::now().timestamp_millis();
    let due = |at| DelegationTerms {
        next_check_at_ms: Some(at),
        ..Default::default()
    };
    let overdue = delegated(&pool, &due(now - 1_000)).await;
    let later = delegated(&pool, &due(now + 3_600_000)).await;
    let ended = delegated(&pool, &due(now - 1_000)).await;
    end_turn(
        &pool,
        "discord:7340901:201",
        &[&ended],
        TerminalOutcome::Cancelled,
    )
    .await;

    let waker = FakeWaker::default();
    crate::db::global_stop::stop(&pool, None).await.unwrap();
    let check = async || wake_overdue_delegations(&pool, Some(&waker)).await.unwrap();
    check().await;
    assert!(waker.wakes.lock().unwrap().is_empty());
    assert!(staged(&pool, &overdue, "delegation.check").await.is_empty());
    crate::db::global_stop::resume(&pool).await.unwrap();
    check().await;
    check().await;
    let wakes = std::mem::take(&mut *waker.wakes.lock().unwrap());
    assert_eq!(wakes.len(), 1);
    assert!(wakes[0].2.contains(&overdue));
    for origin in [&overdue, &later, &ended] {
        assert!(staged(&pool, origin, "delegation.check").await.is_empty());
    }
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
    for (message, report_by) in [
        (201, ReportBy::ServerCard),
        (202, ReportBy::Secretary),
        (203, ReportBy::WorkerDirect),
    ] {
        let terms = DelegationTerms::from_request(true, "requester", Some(report_by), None, None);
        let origin = delegated(&pool, &terms.unwrap()).await;
        let turn = format!("discord:7340901:{message}");
        end_turn(&pool, &turn, &[&origin], TerminalOutcome::Failed).await;
        sqlx::query("UPDATE turns SET retained_reason = $2 WHERE turn_id = $1")
            .bind(&turn)
            .bind(REASON)
            .execute(&pool)
            .await
            .unwrap();
        waker.wakes.lock().unwrap().clear();
        assert_eq!(publish_result_cards(&pool, Some(&waker)).await.unwrap(), 1);
        let cards = staged(&pool, &origin, "delegation.result").await;
        let [(_, card)] = cards.as_slice() else {
            panic!("{report_by:?}: {cards:?}");
        };
        assert!(!card.contains("실패") && card.contains("보관"), "{card}");
        let secretary = report_by == ReportBy::Secretary;
        assert_eq!(card.contains(REASON), !secretary, "{card}");
        let wakes = std::mem::take(&mut *waker.wakes.lock().unwrap());
        assert_eq!(wakes.len(), usize::from(secretary));
        for (_, _, prompt) in wakes {
            assert!(
                !prompt.contains("실패") && prompt.contains("보관"),
                "{prompt}"
            );
        }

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

    let control = FakeControl {
        state: Mutex::new(Some(json!({"consumption": "retained", "channel_id": "9",
            "retained_reason": REASON, "execution_id": null, "turn_id": null, "terminal": null}))),
        ..Default::default()
    };
    let origin = DelegationOrigin::new(42, "worker-a").unwrap();
    let actor = Actor {
        owner: Some(7),
        user: 7,
        channel: 42,
    };
    for click in [Click::Status, Click::Stop] {
        let line = click_reply(&control, click, &origin, &actor).await;
        assert!(line.contains("보관") && line.contains(REASON), "{line}");
    }
    assert_eq!(control.stops.load(Ordering::SeqCst), 0);
    pool.close().await;
    db.drop().await;
}
