use super::*;
use crate::db::test_postgres_db::TestPostgresDb;

fn mailbox() -> Mailbox {
    Mailbox {
        home_node: "single-node".into(),
        grokbot_node: String::new(),
        register: "127.0.0.1:1".parse().unwrap(),
        replies: "127.0.0.1:2".parse().unwrap(),
    }
}

fn question<'a>(mailbox: &'a Mailbox, id: u64, channel: u64, agent: &'a str) -> NewRequest<'a> {
    NewRequest {
        human_author: true,
        discord_message_id: id,
        origin_guild_id: 10,
        origin_channel_id: channel,
        reply_bot_identity: 30,
        display_name: None,
        service: "grokbot",
        grok_agent: Some(agent),
        mailbox,
        text: agent,
        timeout_secs: 2400,
    }
}

fn final_reply(request_id: Uuid, text: &str) -> Reply {
    Reply {
        request_id,
        kind: Kind::GrokFinal,
        service: None,
        text: text.to_owned(),
    }
}

async fn posted(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT target,content FROM message_outbox WHERE reason_code LIKE 'remote_agent.%' ORDER BY id")
        .fetch_all(pool).await.unwrap()
}

#[tokio::test]
async fn grok_channels_do_not_block_each_other_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let m = mailbox();
    let a = accept(&pool, question(&m, 101, 21, "first"))
        .await
        .unwrap()
        .request_id;
    let b = accept(&pool, question(&m, 102, 22, "second"))
        .await
        .unwrap()
        .request_id;
    let c = accept(&pool, question(&m, 103, 21, "first"))
        .await
        .unwrap()
        .request_id;
    assert!(begin_wake(&pool, &m, None).await.unwrap().is_empty());
    let (first, second) = tokio::join!(
        begin_wake(&pool, &m, Some("first")),
        begin_wake(&pool, &m, Some("second"))
    );
    let first = first.unwrap().pop().unwrap();
    let second = second.unwrap().pop().unwrap();
    assert_eq!((first.request_id, second.request_id), (a, b));
    assert!(first.direct && second.direct);
    finish_wake(&pool, &m, a, WakeResult::Unknown)
        .await
        .unwrap();
    pool.close().await;
    let pool = PgPool::connect(&db.database_url).await.unwrap();
    assert!(
        accept(&pool, question(&m, 101, 21, "first"))
            .await
            .unwrap()
            .duplicate
    );
    assert!(
        begin_wake(&pool, &m, Some("first"))
            .await
            .unwrap()
            .is_empty()
    );
    for _ in 0..2 {
        receive(&pool, &m, final_reply(b, "B")).await.unwrap();
    }
    receive(&pool, &m, final_reply(a, "A")).await.unwrap();
    assert_eq!(
        begin_wake(&pool, &m, Some("first"))
            .await
            .unwrap()
            .pop()
            .unwrap()
            .request_id,
        c
    );
    finish_wake(&pool, &m, c, WakeResult::Failed("grok_timeout"))
        .await
        .unwrap();
    let messages = posted(&pool).await;
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0], ("channel:22".into(), "B".into()));
    assert_eq!(messages[1], ("channel:21".into(), "A".into()));
    let id: i64 =
        sqlx::query_scalar("SELECT outbox_id FROM remote_agent_requests WHERE request_id=$1")
            .bind(c)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        destination(&pool, id, &messages[2].1)
            .await
            .unwrap()
            .unwrap()
            .channel,
        21
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn channel_wait_and_expiry_pg() {
    if std::env::var_os("ADK_PICKUP_TEST_CHILD").is_none() {
        let test = std::thread::current().name().unwrap().to_owned();
        let status = tokio::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--nocapture"])
            .env("ADK_PICKUP_TEST_CHILD", "1")
            .kill_on_drop(true)
            .status()
            .await
            .unwrap();
        assert!(status.success());
        return;
    }
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let m = mailbox();
    let service = "field-notes-2";
    let mut config = crate::config::Config::default();
    config.discord.owner_id = Some(7);
    config.remote_agents = serde_json::from_value(serde_json::json!({
        "mailbox": m,
        "bindings":[{"service":service,"channel_id":23,"ingress_bot_user_id":6,
                     "reply_bot":"reader","writer_user_id":7}],
        "callers": { (service): ["reader"] }
    }))
    .unwrap();
    install(&config, false, true);
    let request = NewRequest {
        service,
        display_name: Some("fixture-reader"),
        grok_agent: None,
        ..question(&m, 201, 23, "question")
    };
    let id = accept(&pool, request).await.unwrap().request_id;
    assert_eq!(
        posted(&pool).await,
        [(
            "channel:23".into(),
            "다음에 확인할 때 가져가요(10분마다). 받는 곳: fixture-reader".into()
        )]
    );
    let receipt: i64 = sqlx::query_scalar(
        "SELECT progress_outbox_ids[1] FROM remote_agent_requests WHERE request_id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    pool.close().await;
    let pool = PgPool::connect(&db.database_url).await.unwrap();
    let duplicate = accept(
        &pool,
        NewRequest {
            service,
            grok_agent: None,
            ..question(&m, 201, 23, "question")
        },
    )
    .await
    .unwrap();
    assert!(duplicate.duplicate && duplicate.request_id == id);
    let (tx, registered) = lock_pull_display(&pool, receipt).await.unwrap().unwrap();
    assert_eq!(
        (registered.origin, registered.state.as_str()),
        (201, "registered")
    );
    assert_eq!(registered.receipt.as_ref().unwrap().0, receipt);
    finish_pull_display(tx).await.unwrap();
    let wake = begin_wake(&pool, &m, None).await.unwrap().pop().unwrap();
    assert!(wake.direct);
    assert_eq!(wake.request_id, id);
    let mut reply = final_reply(id, "picked up");
    reply.kind = Kind::PickleProgress;
    assert_eq!(receive(&pool, &m, reply).await, Err(Error::Denied));
    let collected_at = || async {
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            "SELECT collected_at FROM remote_agent_requests WHERE request_id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap()
    };
    assert_eq!(collected_at().await, None);
    let reply = || Reply {
        request_id: id,
        kind: Kind::PickleFinal,
        service: Some(service.into()),
        text: "late".into(),
    };
    receive(
        &pool,
        &m,
        Reply {
            kind: Kind::PickleProgress,
            ..reply()
        },
    )
    .await
    .unwrap();
    let first_pickup = collected_at().await.expect("first pickup time");
    receive(
        &pool,
        &m,
        Reply {
            kind: Kind::PickleProgress,
            ..reply()
        },
    )
    .await
    .unwrap();
    assert_eq!(collected_at().await, Some(first_pickup));
    let pending = posted(&pool).await;
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[1], ("channel:23".into(), PICKED_UP.into()));
    let (tx, progress) = lock_pull_display(&pool, receipt).await.unwrap().unwrap();
    assert_eq!(
        (
            progress.origin,
            progress.state.as_str(),
            progress.receipt.as_ref().unwrap().0
        ),
        (201, "progress", receipt)
    );
    finish_pull_display(tx).await.unwrap();
    let start = wake.deadline_at - chrono::Duration::minutes(40);
    for minute in [2, 9, 10, 11, 39, 40, 41] {
        expire_at(&pool, start + chrono::Duration::minutes(minute))
            .await
            .unwrap();
        let notices = posted(&pool).await;
        assert_eq!(notices.len(), 2 + usize::from(minute >= 40));
        assert!(notices.iter().all(|(_, text)| text != WAIT_NOTICE));
        if minute >= 40 {
            assert!(notices[2].1.contains("시간이 지났어요"));
        }
    }
    assert_eq!(receive(&pool, &m, reply()).await, Err(Error::Expired));
    let untouched = accept(
        &pool,
        NewRequest {
            service,
            display_name: Some("fixture-reader"),
            grok_agent: None,
            ..question(&m, 202, 23, "no pickup")
        },
    )
    .await
    .unwrap()
    .request_id;
    let together = accept(
        &pool,
        NewRequest {
            service,
            grok_agent: None,
            ..question(&m, 203, 23, "same channel")
        },
    )
    .await
    .unwrap()
    .request_id;
    let wakes = begin_wake(&pool, &m, None).await.unwrap();
    let no_pick = wakes.iter().find(|by| by.request_id == untouched).unwrap();
    for _ in 0..2 {
        receive(
            &pool,
            &m,
            Reply {
                request_id: together,
                kind: Kind::PickleFinal,
                service: Some(service.into()),
                text: "answer".into(),
            },
        )
        .await
        .unwrap();
    }
    expire_at(&pool, no_pick.deadline_at).await.unwrap();
    let disposition: Vec<(String,String,String)> = sqlx::query_as("SELECT r.discord_message_id,r.state,o.content FROM remote_agent_requests r JOIN message_outbox o ON o.id=r.outbox_id WHERE r.request_id IN ($1,$2) ORDER BY r.discord_message_id")
        .bind(untouched).bind(together).fetch_all(&pool).await.unwrap();
    assert_eq!(disposition, [
        ("202".into(),"timed_out".into(),"fixture-reader에서 확인하러 오지 않아 전하지 못했어요. 앱이 켜져 있는지 보고 다시 보내 주세요.".into()),
        ("203".into(),"final".into(),"answer".into()),
    ]);
    let (tx, terminal) = lock_pull_display(&pool, receipt).await.unwrap().unwrap();
    assert_eq!(
        (terminal.origin, terminal.state.as_str()),
        (201, "timed_out")
    );
    finish_pull_display(tx).await.unwrap();
    let before_ask = posted(&pool).await.len();
    let start = Utc::now();
    let call = ask(
        &pool,
        Question {
            request_id: Uuid::new_v4(),
            caller_agent_id: "reader",
            service,
            mailbox: &m,
            text: "read",
        },
    )
    .await
    .unwrap();
    assert_eq!(call.state, "waiting_for_pickup");
    assert!((start..=Utc::now()).contains(&(call.deadline_at - chrono::Duration::minutes(40))));
    let wake = begin_wake(&pool, &m, None).await.unwrap().pop().unwrap();
    assert!(!wake.direct);
    assert_eq!(wake.request_id, call.request_id);
    for _ in 0..2 {
        receive(
            &pool,
            &m,
            Reply {
                request_id: call.request_id,
                text: "found".into(),
                ..reply()
            },
        )
        .await
        .unwrap();
    }
    let done = answer(&pool, "reader", call.request_id).await.unwrap();
    assert_eq!(done.reply.as_deref(), Some("found"));
    assert_eq!(posted(&pool).await.len(), before_ask);
    sqlx::query("ALTER TABLE message_outbox ADD CONSTRAINT reject_receipt CHECK(reason_code<>'remote_agent.pull_receipt') NOT VALID")
        .execute(&pool).await.unwrap();
    let without_display = accept(
        &pool,
        NewRequest {
            service,
            grok_agent: None,
            ..question(&m, 204, 23, "still delivered")
        },
    )
    .await
    .unwrap();
    assert_eq!(posted(&pool).await.len(), before_ask);
    assert_eq!(
        begin_wake(&pool, &m, None).await.unwrap()[0].request_id,
        without_display.request_id
    );
    sqlx::query("ALTER TABLE message_outbox DROP CONSTRAINT reject_receipt")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn gemini_channel_and_ask_deadlines_are_isolated_pg() {
    for service in ["gemini", "duet-2", "duet-3"] {
        assert_eq!(remote_agents::request_timeout_secs(service, true), 7200);
        assert_eq!(
            pull_receipt_prefix(service),
            "다음 정시 확인 때 가져가요. 받는 곳: "
        );
    }
    assert_eq!(remote_agents::request_timeout_secs("pickle", true), 2400);
    assert_eq!(
        pull_receipt_prefix("pickle"),
        "다음에 확인할 때 가져가요(10분마다). 받는 곳: "
    );
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let m = mailbox();
    let mut config: remote_agents::RemoteAgentsConfig = serde_json::from_value(serde_json::json!({
        "mailbox": m,
        "bindings":[{"service":"gemini","channel_id":23,"ingress_bot_user_id":6,
                     "reply_bot":"reader"}],
        "callers":{"gemini":["reader"]}
    }))
    .unwrap();
    assert!(config.validate(false, Some(7)).is_ok());
    config.bindings[0].writer_user_id = Some(7);
    assert!(config.validate(false, Some(7)).is_ok());
    config.bindings[0].writer_user_id = Some(8);
    assert!(config.validate(false, Some(7)).is_err());
    config.bindings[0].writer_user_id = None;
    config.bindings[0].reply_bot = None;
    assert!(config.validate(false, Some(7)).is_err());
    config.bindings[0].reply_bot = Some("reader".into());
    config.bindings[0].publication = Some(remote_agents::ChannelPublication {
        guild_id: 10,
        reply_bot_user_id: 30,
    });
    assert!(config.validate(false, Some(7)).is_err());
    config.bindings[0].publication = None;
    let binding = &config.bindings[0];
    assert!(binding.personal() && binding.admits_writer(7, Some(7)));
    assert!(!binding.admits_writer(8, Some(7)));
    assert!(remote_agents::is_pull(&binding.service));
    assert!(config.may_call("reader", &binding.service));
    assert!(!config.may_call("stranger", &binding.service));
    let direct = accept(
        &pool,
        NewRequest {
            service: &binding.service,
            display_name: Some("fixture-reader"),
            grok_agent: None,
            timeout_secs: remote_agents::request_timeout_secs(&binding.service, binding.personal()),
            ..question(&m, 301, binding.channel_id, "channel question")
        },
    )
    .await
    .unwrap()
    .request_id;
    assert_eq!(
        posted(&pool).await,
        [(
            "channel:23".into(),
            "다음 정시 확인 때 가져가요. 받는 곳: fixture-reader".into()
        )]
    );
    let call = ask(
        &pool,
        Question {
            request_id: Uuid::new_v4(),
            caller_agent_id: "reader",
            service: "gemini",
            mailbox: &m,
            text: "external question",
        },
    )
    .await
    .unwrap();
    assert_eq!(call.state, "waiting_for_pickup");
    let durations: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT request_id, EXTRACT(EPOCH FROM deadline_at-accepted_at)::bigint
         FROM remote_agent_requests WHERE request_id IN ($1,$2)",
    )
    .bind(direct)
    .bind(call.request_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(durations.len(), 2);
    assert!(durations.iter().all(|(_, duration)| *duration == 7200));
    let wakes = begin_wake(&pool, &m, None).await.unwrap();
    assert_eq!(wakes.len(), 2);
    let wake = wakes.iter().find(|wake| wake.request_id == direct).unwrap();
    assert!(wake.direct);
    assert!(
        wakes
            .iter()
            .any(|wake| wake.request_id == call.request_id && !wake.direct)
    );
    for request_id in [direct, call.request_id] {
        assert_eq!(
            receive(
                &pool,
                &m,
                Reply {
                    request_id,
                    kind: Kind::PickleFinal,
                    service: Some("muse".into()),
                    text: "wrong account".into(),
                },
            )
            .await,
            Err(Error::Denied)
        );
    }
    expire_at(&pool, wake.deadline_at - chrono::Duration::minutes(80))
        .await
        .unwrap();
    assert_eq!(posted(&pool).await.len(), 1);
    receive(
        &pool,
        &m,
        Reply {
            request_id: call.request_id,
            kind: Kind::PickleFinal,
            service: Some("gemini".into()),
            text: "found".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        answer(&pool, "reader", call.request_id)
            .await
            .unwrap()
            .reply
            .as_deref(),
        Some("found")
    );
    assert_eq!(posted(&pool).await.len(), 1);
    expire_at(&pool, wake.deadline_at).await.unwrap();
    assert_eq!(
        posted(&pool).await[1],
        ("channel:23".into(), "fixture-reader에서 확인하러 오지 않아 전하지 못했어요. 앱이 켜져 있는지 보고 다시 보내 주세요.".into())
    );
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn scoped_publication_once_pg() {
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let id = Uuid::new_v4();
    let target = |channel_id| remote_agents::Publication {
        channel_id,
        guild_id: 10,
        reply_bot_user_id: 30,
    };
    let targets = [
        ("dot", 20),
        ("pickle", 21),
        ("pickle-b", 22),
        ("muse", 23),
        ("field-notes-2", 24),
    ];
    for (scope, channel) in targets {
        for _ in 0..2 {
            publish(&pool, scope, &target(channel), id, scope)
                .await
                .unwrap();
        }
        assert_eq!(
            publish(&pool, scope, &target(channel), id, "changed").await,
            Err(Error::Conflict)
        );
    }
    assert_eq!(posted(&pool).await.len(), targets.len());
    for _ in 0..10 {
        publish(
            &pool,
            "pickle",
            &target(21),
            Uuid::new_v4(),
            &"x".repeat(7400),
        )
        .await
        .unwrap();
    }
    let long = "x".repeat(8000);
    assert_eq!(
        publish(&pool, "pickle", &target(21), Uuid::new_v4(), &long).await,
        Ok(())
    );
    assert_eq!(
        publish(&pool, "pickle", &target(21), Uuid::new_v4(), &long).await,
        Err(Error::Busy)
    );
    publish(&pool, "pickle-b", &target(22), Uuid::new_v4(), &long)
        .await
        .unwrap();
    let rows:Vec<(i64,String)>=sqlx::query_as("SELECT id,content FROM message_outbox WHERE reason_code='remote_agent.publish' ORDER BY id LIMIT $1").bind(targets.len() as i64).fetch_all(&pool).await.unwrap();
    for (i, (outbox, body)) in rows.into_iter().enumerate() {
        let dest = destination(&pool, outbox, &body).await.unwrap().unwrap();
        assert_eq!(dest.channel, 20 + i as u64);
        assert_eq!(dest.publication.as_deref(), Some(body.as_str()));
    }
    pool.close().await;
    db.drop().await;
}

#[tokio::test]
async fn grok_notices_start_at_enable_and_survive_restart_once_pg() {
    use crate::services::remote_agent_mailbox::grokbot::{Body, Feed, Notice, publish_notices};
    let db = TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let feed = |agent: &str, channel_id| Feed {
        agent: agent.into(),
        scope: format!("grokbot:{agent}"),
        target: remote_agents::Publication {
            channel_id,
            guild_id: 10,
            reply_bot_user_id: 30,
        },
    };
    let feeds = [feed("first", 21), feed("second", 22)];
    let scopes = feeds.each_ref().map(|feed| feed.scope.clone());
    let enabled = publication_starts(&pool, &scopes).await.unwrap();
    let start = enabled[0].timestamp_millis();
    let notice = |agent: &str, id: &str, timestamp_ms, text: &str| Notice {
        agent: agent.into(),
        id: id.into(),
        timestamp_ms,
        body: Body::Text(text.into()),
    };
    let form = serde_json::json!({"agent":"first","id":"form:x","timestampMs":start + 2,"form":"user-form"});
    let mut notices = vec![
        notice("first", "a", start - 1, "before enabling"),
        notice("first", "b", start + 1, "one"),
        notice("first", "c", start + 1, "two"),
        serde_json::from_value(form).unwrap(),
        notice("first", "d", start + 2, "204"),
        notice("first", "e", start + 2, "새 일 없음"),
        notice(
            "second",
            "b",
            enabled[1].timestamp_millis() + 1,
            "204 found",
        ),
    ];
    for _boot in 0..2 {
        let starts = publication_starts(&pool, &scopes).await.unwrap();
        assert_eq!(starts, enabled);
        publish_notices(&pool, &feeds, &starts, &notices, &mut HashSet::new())
            .await
            .unwrap();
        notices.push(notice("first", "f", start + 3, "while down"));
    }
    let expected = [
        (21, "one"),
        (21, "two"),
        (21, "입력 양식: 개인 정보가 있어 앱에만 남겼어요"),
        (22, "204 found"),
        (21, "while down"),
    ]
    .map(|(channel, text)| (format!("channel:{channel}"), text.to_owned()));
    assert_eq!(posted(&pool).await, expected);
    publication_starts(&pool, &scopes[1..]).await.unwrap();
    let again = publication_starts(&pool, &scopes).await.unwrap();
    assert!(again[0] > enabled[0]);
    assert_eq!(again[1], enabled[1]);
    pool.close().await;
    db.drop().await;
}
