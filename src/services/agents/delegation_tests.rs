use super::*;
use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
use serde_json::json;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn reserve(
    pool: &PgPool,
    mut handoff: HandoffOrigin,
    (channel, message, fingerprint): (u64, u64, &str),
) -> (CallerRoute, Vec<String>) {
    let route = handoff
        .route
        .take()
        .unwrap()
        .reserve(
            pool,
            ReservedRun::new(
                channel,
                "antigravity".into(),
                format!("discord:{channel}:{message}"),
                fingerprint.into(),
                false,
            ),
        )
        .await
        .unwrap();
    let origins =
        super::super::input_result::metadata_receipt_origins(handoff.metadata.as_ref()).collect();
    (route, origins)
}

async fn end_turn(
    pool: &PgPool,
    (turn_id, channel_id, agent_id): (&str, &str, Option<&str>),
    origins: &[String],
    outcome: TerminalOutcome,
) {
    let receipt = TurnReceipt {
        turn_id,
        channel_id,
        agent_id,
        provider: "antigravity",
        session_key: None,
        started_at: None,
        consumed_origin_ids: origins,
        outcome,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(pool, &receipt).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn each_ended_delegation_gets_one_result_card_in_its_requesting_channel_pg() {
    use crate::db::agents::insert_agent_channels_for_tests as seed_agent;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    seed_agent(&pool, "requester", Some("7000001"), Some("7000002")).await;
    seed_agent(&pool, "worker-a", Some("7340901"), None).await;
    seed_agent(&pool, "worker-b", Some("7340902"), None).await;

    for (origin, channel, message, worker, outcome) in [
        (
            "G-done",
            7_340_901,
            1,
            "worker-a",
            TerminalOutcome::Completed,
        ),
        (
            "G-stop",
            7_340_901,
            2,
            "worker-a",
            TerminalOutcome::Cancelled,
        ),
        (
            "G-failed",
            7_340_902,
            3,
            "worker-b",
            TerminalOutcome::Failed,
        ),
        (
            "G-wrong-channel",
            7_340_902,
            4,
            "worker-b",
            TerminalOutcome::Completed,
        ),
        (
            "G-wrong-agent",
            7_340_902,
            5,
            "worker-b",
            TerminalOutcome::Completed,
        ),
        (
            "G-wrong-execution",
            7_340_901,
            6,
            "worker-a",
            TerminalOutcome::Completed,
        ),
        (
            "G-missing-reference",
            7_340_901,
            7,
            "worker-a",
            TerminalOutcome::Completed,
        ),
        (
            "G-old",
            7_340_901,
            8,
            "worker-a",
            TerminalOutcome::Completed,
        ),
    ] {
        let handoff = handoff_origin(&pool, "requester", worker, true, Some(origin), None)
            .await
            .unwrap();
        let (route, origins) = reserve(&pool, handoff, (channel, message, "one")).await;
        let run = route.run.as_ref().unwrap();
        let turn = if message == 6 {
            format!("discord:{channel}:63")
        } else {
            run.execution.clone()
        };
        let physical = if message == 4 {
            "7999999".into()
        } else {
            channel.to_string()
        };
        let agent = match message {
            3 => None,
            5 => Some("worker-a"),
            _ => Some(worker),
        };
        let origins = if message == 7 {
            &origins[..1]
        } else {
            &origins[..]
        };
        end_turn(&pool, (&turn, &physical, agent), origins, outcome).await;
        if message == 8 {
            sqlx::query(
                "UPDATE turns SET terminal_confirmed_at=NOW()-INTERVAL '30 hours' WHERE turn_id=$1",
            )
            .bind(&turn)
            .execute(&pool)
            .await
            .unwrap();
        }
    }
    end_turn(
        &pool,
        ("discord:7340901:9", "7340901", None),
        &["G-plain".into()],
        TerminalOutcome::Completed,
    )
    .await;
    let events = json!([
        {"kind":"thinking","content":"progress is not an answer"},
        {"kind":"result","status":"success","content":"Final: 42"}
    ]);
    sqlx::query(
        "INSERT INTO session_transcripts (turn_id, channel_id, provider, events_json)
        VALUES ('discord:7340901:1', '7340901', 'antigravity', $1)",
    )
    .bind(events)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE agents SET provider='codex',discord_channel_cc='7999997'
        WHERE id IN ('requester','worker-a','worker-b')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let (left, right) = tokio::join!(publish_result_cards(&pool), publish_result_cards(&pool));
    left.unwrap();
    right.unwrap();
    let cards: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT target, bot, session_key, content FROM message_outbox
          WHERE reason_code='delegation.result' ORDER BY session_key",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(cards.len(), 3);
    for ((target, bot, origin, text), (key, outcome, body)) in cards.iter().zip([
        ("G-done", "완료", "Final: 42"),
        ("G-failed", "실패", "<#7340902>"),
        ("G-stop", "중단됨", "<#7340901>"),
    ]) {
        assert_eq!(
            (target.as_str(), bot.as_str(), origin.as_str()),
            ("channel:7000001", "notify", key)
        );
        assert!(
            text.contains(outcome)
                && text.contains(body)
                && !text.contains("progress is not an answer")
        );
    }
    let read = lookup_by_origin(&pool, "worker-a", "G-done").await.unwrap();
    assert!(
        matches!(read, Some(Some(InputResult::Terminal(receipt))) if receipt.turn_id == "discord:7340901:1")
    );
    assert!(matches!(
        lookup_by_origin(&pool, "worker-b", "G-done").await.unwrap(),
        Some(None)
    ));
    let accept_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox
        WHERE reason_code='delegation.accept' AND session_key IN ('G-done','G-failed','G-stop')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(accept_count, 3);
    sqlx::query(
        "UPDATE message_outbox SET status='cancelled',dedupe_key=NULL WHERE session_key='G-done'",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(publish_result_cards(&pool).await.unwrap(), 0);
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM message_outbox WHERE session_key='G-done'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 2);
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_delegation_handoff_carries_the_origin_and_requester_route_pg() {
    use super::super::input_result::metadata_origin_id;
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query(
        "INSERT INTO agents (id,name,provider,discord_channel_id) VALUES
        ('sec','sec','antigravity','7100001'),('other','other','claude','7100002')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let minted = handoff_origin(&pool, "sec", "worker-a", true, None, Some(json!({"k":1})))
        .await
        .unwrap();
    let minted_id = minted.delegation.as_ref().unwrap().origin.id();
    assert_eq!(
        metadata_origin_id(minted.metadata.as_ref()),
        Some(minted_id.clone())
    );
    assert_eq!(minted.metadata.as_ref().unwrap()["k"], 1);
    assert_eq!(
        DelegationOrigin::parse(&minted_id),
        minted.delegation.map(|d| d.origin)
    );

    let request = || handoff_origin(&pool, "sec", "worker-a", true, Some("G-1"), None);
    let before = request().await.unwrap();
    let second = request().await.unwrap();
    let left = reserve(&pool, before, (7_340_901, 1, "same"));
    let right = reserve(&pool, second, (7_340_902, 2, "same"));
    let ((route, origins), (duplicate, duplicate_origins)) = tokio::join!(left, right);
    assert_eq!(
        route.run.as_ref().unwrap().execution,
        duplicate.run.as_ref().unwrap().execution
    );
    assert_eq!(origins, duplicate_origins);
    assert_eq!(origins, ["G-1", &receipt_reference("G-1")]);
    let reserved = route.run.as_ref().unwrap();
    let message = reserved.message().unwrap();
    let metadata = request().await.unwrap().metadata;
    let at = (&pool, reserved.provider.as_str(), reserved.channel, message);
    assert!(
        validate_delegated_start(
            Some(at.0),
            (at.1, at.2, at.3),
            Some("worker-a"),
            metadata.as_ref(),
        )
        .await
        .unwrap()
    );
    assert!(
        validate_delegated_start(
            Some(at.0),
            (at.1, at.2, at.3),
            Some("worker-b"),
            metadata.as_ref(),
        )
        .await
        .is_err()
    );
    assert!(
        validate_delegated_start(
            Some(at.0),
            (at.1, at.2, at.3 + 1),
            Some("worker-a"),
            metadata.as_ref(),
        )
        .await
        .is_err()
    );
    assert!(
        validate_delegated_start(Some(at.0), (at.1, at.2, at.3), Some("worker-a"), None,)
            .await
            .is_ok_and(|known| !known)
    );
    let (first, second) = tokio::join!(route.begin(&pool), duplicate.begin(&pool));
    assert_eq!(
        usize::from(first.unwrap().is_some()) + usize::from(second.unwrap().is_some()),
        1
    );
    assert_eq!(route.origin().requester_channel, 7_100_001);
    assert_eq!(
        route.delegation().requester_provider,
        ProviderKind::Antigravity
    );
    assert!(stage_accept_response(&pool, "G-1").await.is_err());
    assert!(
        route
            .clone()
            .reserve(
                &pool,
                ReservedRun::new(
                    7_340_901,
                    "antigravity".into(),
                    "discord:7340901:5".into(),
                    "changed".into(),
                    false
                )
            )
            .await
            .is_err()
    );

    let (click, card) = parse_click(&Click::Status.custom_id(&route.origin())).unwrap();
    assert_eq!(click, Click::Status);
    assert_eq!(card.resolve(Some(&pool)).await.unwrap(), route.origin());
    sqlx::query("UPDATE agents SET discord_channel_id='7999999' WHERE id='sec'")
        .execute(&pool)
        .await
        .unwrap();
    let retry = request().await.unwrap().delegation.unwrap();
    assert_eq!(retry, route.delegation());
    for (requester, worker) in [("other", "worker-a"), ("sec", "worker-b")] {
        assert_eq!(
            handoff_origin(&pool, requester, worker, true, Some("G-1"), None)
                .await
                .unwrap_err(),
            (400, "origin_id_conflict")
        );
    }
    assert_eq!(
        handoff_origin(&pool, "nobody", "worker-a", true, None, None)
            .await
            .unwrap_err()
            .0,
        404
    );
    let plain = handoff_origin(&pool, "sec", "worker-a", false, Some("G-9"), None)
        .await
        .unwrap();
    assert_eq!(
        metadata_origin_id(plain.metadata.as_ref()).as_deref(),
        Some("G-9")
    );
    assert!(plain.delegation.is_none());
    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn delegation_reserved_origins_do_not_block_result_cards_pg() {
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    crate::db::agents::insert_agent_channels_for_tests(&pool, "sec", Some("7100001"), None).await;
    let prepared = handoff_origin(&pool, "sec", "worker-a", true, None, None)
        .await
        .unwrap();
    let (route, origins) = reserve(&pool, prepared, (7_340_901, 100, "minted")).await;
    let minted = route.origin().id();
    for (body, metadata) in [
        (Some(minted.as_str()), None),
        (None, Some(json!({"human_input":{"origin_id":minted}}))),
    ] {
        assert_eq!(
            handoff_origin(&pool, "sec", "worker-a", false, body, metadata)
                .await
                .unwrap_err(),
            (400, "origin_id_reserved")
        );
    }
    for index in 0..PUBLISH_BATCH {
        end_turn(
            &pool,
            (
                &format!("discord:7340901:{index}"),
                "7340901",
                Some("worker-a"),
            ),
            &["dlg:7100001:short:worker-a".to_owned()],
            TerminalOutcome::Completed,
        )
        .await;
    }
    end_turn(
        &pool,
        ("discord:7340901:100", "7340901", Some("worker-a")),
        &origins,
        TerminalOutcome::Completed,
    )
    .await;
    assert_eq!(publish_result_cards(&pool).await.unwrap(), 1);
    let key: String = sqlx::query_scalar(
        "SELECT dedupe_key FROM message_outbox WHERE reason_code='delegation.result'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(key, format!("{RESULT_DEDUPE_PREFIX}{minted}"));
    pool.close().await;
    db.drop().await;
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
    async fn stop(&self, agent: &str, origin: &str, execution: &str) -> Result<Value, String> {
        if let Some(expected) = self.expected_input {
            assert_eq!((agent, origin), expected);
        }
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.stopped.lock().unwrap().push(execution.to_string());
        Ok(self
            .answer
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| json!({"ok":true,"execution_id":execution,"status":"stopping"})))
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
        async move { click_reply(control, click, origin, &actor, "discord:9:1").await }
    };
    let count = |n: &AtomicUsize| n.load(Ordering::SeqCst);

    for (user, channel) in [(8, 42), (7, 43)] {
        assert!(press(Click::Stop, user, channel).await.contains("소유자만"));
    }
    assert_eq!((count(&control.reads), count(&control.stops)), (0, 0));

    assert!(press(Click::Stop, 7, 42).await.contains("읽지 못했습니다"));
    let running = json!({"consumption": "consumed", "channel_id": "9", "execution_id":"discord:9:1", "terminal": null});
    *control.state.lock().unwrap() = Some(running);
    assert!(press(Click::Status, 7, 42).await.contains("실행 중"));
    assert!(
        press(Click::Stop, 7, 42)
            .await
            .contains("중단을 요청했습니다")
    );
    assert_eq!(*control.stopped.lock().unwrap(), ["discord:9:1"]);
    let refused = json!({"turn_status": "refused", "intent": "not_recorded"});
    *control.answer.lock().unwrap() = Some(refused);
    let kept = press(Click::Stop, 7, 42).await;
    assert!(kept.contains("확인되지 않았습니다"), "{kept}");

    *control.state.lock().unwrap() = Some(json!({"consumption":"consumed",
        "channel_id":"9","execution_id":"discord:9:2","terminal":null}));
    assert!(
        press(Click::Stop, 7, 42)
            .await
            .contains("중단할 실행이 없습니다")
    );
    assert_eq!(count(&control.stops), 2);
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
            json!({"consumption":"consumed","channel_id":"51","execution_id":"discord:51:2","terminal":null}),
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
        async move { click_reply(control, click, &origin, &actor, "discord:51:2").await }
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
