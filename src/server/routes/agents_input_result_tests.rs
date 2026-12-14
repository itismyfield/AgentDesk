use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::super::{AppState, domains};

fn router_with(config: crate::config::Config, pg_pool: Option<sqlx::PgPool>) -> Router {
    let broadcast_tx = crate::eventbus::new_broadcast();
    let batch_buffer = crate::eventbus::spawn_batch_flusher(broadcast_tx.clone());
    let state = AppState {
        pg_pool,
        config: Arc::new(config),
        broadcast_tx,
        batch_buffer,
        health_registry: None,
        cluster_instance_id: None,
    };
    domains::runtime::router(state.clone())
        .merge(domains::ops::router(state.clone()))
        .with_state(state)
}

async fn get_from(
    app: &Router,
    uri: &str,
    peer: Option<&str>,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut request = Request::builder().uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    if let Some(peer) = peer {
        request = request.extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

async fn local_get(app: &Router, uri: &str) -> (StatusCode, Value) {
    get_from(app, uri, Some("127.0.0.1:50000"), &[]).await
}

/// A request's peer, its headers and the status and error it gets back.
type Case<'a> = (
    Option<&'a str>,
    Vec<(&'a str, &'a str)>,
    (StatusCode, Option<&'a str>),
);

/// The human-input caller check stands on the route itself: without a configured token the
/// API middleware admits everyone, and only the extractor refuses a remote caller.
#[tokio::test]
async fn only_a_local_process_or_the_server_token_reaches_the_lookup() {
    let open = router_with(crate::config::Config::default(), None);
    let uri = "/agents/a/input-result?origin_id=G-1";
    let looked_up = (
        StatusCode::SERVICE_UNAVAILABLE,
        Some("postgres pool unavailable"),
    );
    let refused = (StatusCode::FORBIDDEN, Some("caller_not_allowed"));
    #[rustfmt::skip]
    let cases: Vec<Case> = vec![
        (Some("127.0.0.1:50000"), vec![], looked_up),
        (Some("[::1]:50000"), vec![], looked_up),
        (Some("100.71.169.10:50000"), vec![], refused),
        (None, vec![], refused),
        (Some("127.0.0.1:50000"), vec![("x-forwarded-for", "100.71.169.10")], refused),
        (Some("127.0.0.1:50000"), vec![("origin", "https://evil.example")], refused),
    ];
    for (peer, headers, expected) in cases {
        let (status, body) = get_from(&open, uri, peer, &headers).await;
        assert_eq!(
            (status, body["error"].as_str()),
            expected,
            "{peer:?} {headers:?}"
        );
    }
    let mut config = crate::config::Config::default();
    config.server.auth_token = Some("server-token".into());
    let guarded = router_with(config, None);
    let remote = Some("100.71.169.10:50000");
    #[rustfmt::skip]
    let cases = [
        ("Bearer server-token", looked_up),
        ("Bearer other-token", (StatusCode::UNAUTHORIZED, Some("unauthorized"))),
    ];
    for (authorization, expected) in cases {
        let headers = [("authorization", authorization)];
        let (status, body) = get_from(&guarded, uri, remote, &headers).await;
        assert_eq!(
            (status, body["error"].as_str()),
            expected,
            "{authorization}"
        );
    }
}

#[tokio::test]
async fn an_origin_the_contract_cannot_name_is_refused_before_any_lookup() {
    let app = router_with(crate::config::Config::default(), None);
    let long = "x".repeat(257);
    for (query, error) in [
        ("", "origin_id_required"),
        ("?origin_id=", "origin_id_required"),
        ("?origin_id=%20%20", "origin_id_required"),
        (&*format!("?origin_id={long}"), "origin_id_too_long"),
    ] {
        let (status, body) = local_get(&app, &format!("/agents/a/input-result{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(body, json!({"ok": false, "error": error}), "{query}");
    }
}

/// An inflight row in the runtime the server reads, written as the execution's owner leaves it.
fn write_row(provider: &str, channel: u64, contents: &str) {
    let dir = crate::config::runtime_root()
        .unwrap()
        .join("runtime/discord_inflight")
        .join(provider);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{channel}.json")), contents).unwrap();
}

fn running_row(message: u64, origins: &[&str]) -> String {
    json!({"version": 1, "provider": "claude", "user_msg_id": message, "input_origin_ids": origins})
        .to_string()
}

/// Every answer comes from an owner record: the inflight row on any bound channel, then the
/// committed receipt in either table. A delivery status kept elsewhere is never read as one.
#[tokio::test(flavor = "current_thread")]
async fn owner_records_alone_answer_for_every_bound_channel_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (primary, counterpart) = (7_340_101_u64, 7_340_102_u64);
    crate::db::agents::insert_agent_channels_for_tests(
        &pool,
        "origin-agent",
        Some(&primary.to_string()),
        Some(&counterpart.to_string()),
    )
    .await;
    let app = router_with(crate::config::Config::default(), Some(pool.clone()));
    let ask = |origin: &str| format!("/agents/origin-agent/input-result?origin_id={origin}");

    write_row("claude", primary, &running_row(55, &["G-primary"]));
    write_row(
        "codex",
        counterpart,
        &running_row(66, &["G-counter", "G-both"]),
    );
    for (origin, channel, message) in [
        ("G-primary", primary, 55),
        ("G-counter", counterpart, 66),
        ("G-both", counterpart, 66),
    ] {
        let (status, body) = local_get(&app, &ask(origin)).await;
        let execution = format!("discord:{channel}:{message}");
        assert_eq!(status, StatusCode::OK, "{origin}: {body}");
        assert_eq!(
            body,
            json!({"ok": true, "contract": "input-result-v1", "origin_id": origin,
                "agent_id": "origin-agent", "channel_id": channel.to_string(),
                "consumption": "consumed", "execution_id": execution, "turn_id": execution,
                "terminal": null}),
            "{origin}"
        );
    }

    let confirmed = chrono::DateTime::parse_from_rfc3339("2026-10-28T01:02:03Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let ids = vec!["G-primary".to_string()];
    let done = crate::db::turns::TurnReceipt {
        turn_id: &format!("discord:{primary}:55"),
        channel_id: &primary.to_string(),
        agent_id: Some("origin-agent"),
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &ids,
        outcome: crate::db::turns::TerminalOutcome::Cancelled,
        confirmed_at: confirmed,
    };
    crate::db::turns::record_turn_receipt(&pool, &done)
        .await
        .unwrap();
    let (status, body) = local_get(&app, &ask("G-primary")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["terminal"],
        json!({"outcome": "cancelled", "confirmed_at": "2026-10-28T01:02:03+00:00",
            "status": "cancelled", "summary": null, "artifacts": [], "unresolved_items": [],
            "final_answer_text": null, "final_answer_boundary": null, "final_answer_source": null}),
        "a committed receipt answers even while the row is still on disk"
    );

    sqlx::query(
        "INSERT INTO turns_archive (turn_id, channel_id, agent_id, started_at, finished_at,
            consumed_origin_ids, terminal_outcome, terminal_confirmed_at)
         VALUES ($1, $2, 'origin-agent', $3, $3, ARRAY['G-archived'], 'empty', $3)",
    )
    .bind(format!("discord:{counterpart}:9"))
    .bind(counterpart.to_string())
    .bind(confirmed)
    .execute(&pool)
    .await
    .unwrap();
    let (status, body) = local_get(&app, &ask("G-archived")).await;
    assert_eq!(
        (status, body["terminal"]["outcome"].as_str()),
        (StatusCode::OK, Some("empty")),
        "{body}"
    );

    // A delivery that answered `started` but left no owner record: its stored status is no
    // evidence of an execution or of an end.
    sqlx::query(
        "INSERT INTO imsg_reply_obligations (origin_id, agent_id, channel_id, person_id,
            request_hash, opened_at, expires_at, admission, admission_kind, admission_result,
            delivery_confirmed, admitted_turn_id)
         VALUES ('G-status-only', 'origin-agent', $1, 200, 'h', NOW(), NOW() + INTERVAL '24 hours',
            'admitted', 'started', $2, TRUE, $3)",
    )
    .bind(primary.to_string())
    .bind(json!({"status": 200, "body": {"ok": true, "delivery": "started"}}))
    .bind(format!("discord:{primary}:77"))
    .execute(&pool)
    .await
    .unwrap();
    for origin in ["G-status-only", "G-never"] {
        let (status, body) = local_get(&app, &ask(origin)).await;
        assert_eq!(
            (status, body["error"].as_str()),
            (StatusCode::NOT_FOUND, Some("origin_not_found")),
            "{origin}: {body}"
        );
    }
    let (status, body) = local_get(
        &app,
        "/agents/no-such-agent/input-result?origin_id=G-primary",
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::NOT_FOUND, Some("agent_not_found"))
    );

    // An unreadable owner record is an error, never "unknown".
    write_row("claude", primary, "{not json");
    let (status, body) = local_get(&app, &ask("G-never")).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("input_result_unavailable")
        )
    );
    pool.close().await;
    db.drop().await;
}

/// An origin still queued reads accepted, one its owner removed unrun reads the owed cancelled
/// receipt before any database write, and a pool that cannot read the binding is 503, never 404.
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_queued_origin_reads_accepted_then_its_owed_receipt_pg() {
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, QueuePersistenceContext};
    use poise::serenity_prelude::ChannelId;
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_340_601_u64;
    let insert = crate::db::agents::insert_agent_channels_for_tests;
    insert(&pool, "owed-agent", Some(&channel.to_string()), None).await;
    let app = router_with(crate::config::Config::default(), Some(pool.clone()));
    let uri = "/agents/owed-agent/input-result?origin_id=G-owed";

    let persistence =
        QueuePersistenceContext::new(&crate::services::provider::ProviderKind::Claude, "", None);
    let (path, namespace) =
        crate::services::turn_orchestrator::v2_queue(&persistence, ChannelId::new(channel))
            .unwrap();
    let handle = ChannelMailboxRegistry::default().handle(ChannelId::new(channel));
    handle.v2_adopt(path, namespace).await.unwrap();
    let id = 8_000_000_000_000_340_601_u64;
    let original = serde_json::from_value(json!({"author_id":1,"message_id":id,
        "source_message_ids":[id],"channel_id":channel,"queued_generation":5,"text":"start"}))
    .unwrap();
    let context = json!({"origin":"headless","metadata":{"human_input":{"origin_id":"G-owed"}}});
    let admitted = handle.v2_admit_ticket_with_context(original, "t-owed".into(), context);
    admitted.await.unwrap();
    let (status, body) = local_get(&app, uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"ok": true, "contract": "input-result-v1", "origin_id": "G-owed",
            "agent_id": "owed-agent", "channel_id": channel.to_string(), "consumption": "accepted",
            "execution_id": null, "turn_id": null, "terminal": null})
    );

    assert_eq!(
        handle.clear(persistence).await.discarded_message_ids.len(),
        1
    );
    let owed = handle.v2_request(|slot| Ok(slot.as_ref().ok_or("no owner")?.owed_drops()));
    let at = owed.await.unwrap()[0].at_ms as i64;
    let at = chrono::DateTime::from_timestamp_millis(at).unwrap();
    let (status, body) = local_get(&app, uri).await;
    let execution = format!("discord:{channel}:{id}");
    assert_eq!(
        (status, &body["execution_id"]),
        (StatusCode::OK, &json!(execution)),
        "{body}"
    );
    assert_eq!(body["terminal"]["outcome"], "cancelled");
    let confirmed = body["terminal"]["confirmed_at"].as_str().unwrap();
    let confirmed = chrono::DateTime::parse_from_rfc3339(confirmed).unwrap();
    assert_eq!(confirmed, at);

    pool.close().await;
    let (status, body) = local_get(&app, uri).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Some("input_result_unavailable")
        )
    );
    db.drop().await;
}

fn agy_done_body(text: &str) -> String {
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::stream_json_cli::codec::{AgyCodec, StreamJsonCodec};
    let session = "c0ffee00-0000-4000-8000-000000000001";
    let mut codec = AgyCodec::new();
    for line in [
        json!({"event": "init", "init": {"conversation_id": session}}),
        json!({"event": "step_update", "step_update": {"step_type": "agent_response", "text_delta": text}}),
        json!({"event": "result", "result": {"status": "SUCCESS", "conversation_id": session}}),
    ] {
        drop(codec.push_stdout_line(&line.to_string()).unwrap());
    }
    match codec.finish(Some(0), "").unwrap().pop() {
        Some(StreamMessage::Done { result, .. }) => result,
        other => panic!("agy stream did not finish: {other:?}"),
    }
}

async fn persist_transcript(
    pool: &sqlx::PgPool,
    turn_id: &str,
    provider: &str,
    key: Option<&str>,
    results: &[&str],
) {
    use crate::db::session_transcripts::{
        PersistSessionTranscript, SessionTranscriptEvent, SessionTranscriptEventKind as Kind,
        persist_turn_db_in_context,
    };
    let event = |kind, content: &str, status: Option<&str>| SessionTranscriptEvent {
        content: content.to_string(),
        status: status.map(str::to_string),
        ..SessionTranscriptEvent::new(kind)
    };
    let mut events = vec![
        event(Kind::Assistant, "progress note", None),
        event(Kind::ToolUse, "ls", None),
    ];
    if provider == "codex" {
        events.push(event(Kind::Assistant, "codex final", None));
    }
    events.extend(
        results
            .iter()
            .map(|r| event(Kind::Result, r, Some("success"))),
    );
    let channel = turn_id.split(':').nth(1).unwrap();
    let entry = PersistSessionTranscript {
        turn_id,
        session_key: None,
        channel_id: Some(channel),
        agent_id: Some("answer-agent"),
        provider: Some(provider),
        dispatch_id: None,
        user_message: "question",
        assistant_message: "progress note final",
        events: &events,
        duration_ms: Some(1),
        turn_started_at_millis: None,
    };
    assert!(
        persist_turn_db_in_context(Some(pool), entry, None, true, key)
            .await
            .unwrap()
    );
}

async fn commit_receipt(
    pool: &sqlx::PgPool,
    turn_id: &str,
    provider: &str,
    origin: &str,
    outcome: crate::db::turns::TerminalOutcome,
    key: Option<&str>,
) {
    let channel = turn_id.split(':').nth(1).unwrap();
    let ids = vec![origin.to_string()];
    let receipt = crate::db::turns::TurnReceipt {
        turn_id,
        channel_id: channel,
        agent_id: Some("answer-agent"),
        provider,
        session_key: None,
        started_at: None,
        consumed_origin_ids: &ids,
        outcome,
        confirmed_at: chrono::Utc::now(),
    };
    crate::db::turns::record_turn_receipt_with_transcript(pool, &receipt, key)
        .await
        .unwrap();
}

async fn ask_answer(app: &Router, origin: &str) -> Value {
    let uri = format!("/agents/answer-agent/input-result?origin_id={origin}");
    let (status, body) = local_get(app, &uri).await;
    assert_eq!(status, StatusCode::OK, "{origin}: {body}");
    body
}

#[tokio::test(flavor = "current_thread")]
async fn a_completed_agy_execution_reports_its_terminal_answer_pg() {
    use crate::db::turns::TerminalOutcome;
    let root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_340_801_u64;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('answer-agent', 'answer-agent', 'antigravity', $1),
                ('sibling-agent', 'sibling-agent', 'antigravity', $1)",
    )
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let app = router_with(crate::config::Config::default(), Some(pool.clone()));
    let turn = |message: u64| format!("discord:{channel}:{message}");

    let answer = agy_done_body("The answer is 42.");
    let first = turn(10);
    let first_key = "recorded-episode-10";
    write_row("antigravity", channel, &running_row(10, &["G-running"]));
    persist_transcript(&pool, &first, "antigravity", Some(first_key), &[&answer]).await;
    assert_eq!(ask_answer(&app, "G-running").await["terminal"], Value::Null);
    std::fs::remove_file(root.path().join(format!(
        "runtime/discord_inflight/antigravity/{channel}.json"
    )))
    .unwrap();
    commit_receipt(
        &pool,
        &first,
        "antigravity",
        "G-running",
        TerminalOutcome::Completed,
        Some(first_key),
    )
    .await;
    let body = ask_answer(&app, "G-running").await;
    assert_eq!(
        body["terminal"],
        json!({
            "outcome": "completed", "confirmed_at": body["terminal"]["confirmed_at"],
            "status": "success", "summary": "The answer is 42.",
            "artifacts": [], "unresolved_items": [],
            "final_answer_text": answer, "final_answer_boundary": {"turn_id": first, "result_event_index": 2},
            "final_answer_source": "agy_terminal_result"
        }),
        "{body}"
    );
    let (status, body) = local_get(
        &app,
        "/agents/sibling-agent/input-result?origin_id=G-running",
    )
    .await;
    assert_eq!(
        (status, body["error"].as_str()),
        (StatusCode::NOT_FOUND, Some("origin_not_found"))
    );

    let partial = json!({
        "status": "partial", "summary": "표는 완료, 검토 대기",
        "artifacts": ["report.csv"], "unresolved_items": ["검토"]
    })
    .to_string();
    for (message, origin, outcome, status, text) in [
        (
            11,
            "G-partial",
            TerminalOutcome::Completed,
            "partial",
            partial.as_str(),
        ),
        (
            12,
            "G-failed",
            TerminalOutcome::Failed,
            "failed",
            "The tests failed.",
        ),
        (
            13,
            "G-cancelled",
            TerminalOutcome::Cancelled,
            "cancelled",
            "I saved the draft.",
        ),
    ] {
        let turn_id = turn(message);
        let key = format!("recorded-episode-{message}");
        let answer = agy_done_body(text);
        persist_transcript(&pool, &turn_id, "antigravity", Some(&key), &[&answer]).await;
        commit_receipt(&pool, &turn_id, "antigravity", origin, outcome, Some(&key)).await;
        let body = ask_answer(&app, origin).await;
        let terminal = &body["terminal"];
        assert_eq!(terminal["status"], status, "{body}");
        assert_eq!(terminal["outcome"], outcome.as_str(), "{body}");
        assert_eq!(terminal["final_answer_text"], answer, "{body}");
        assert_eq!(
            terminal["final_answer_source"], "agy_terminal_result",
            "{body}"
        );
        assert_eq!(
            terminal["final_answer_boundary"],
            json!({"turn_id": turn_id, "result_event_index": 2})
        );
        if status == "partial" {
            assert_eq!(terminal["summary"], "표는 완료, 검토 대기");
            assert_eq!(terminal["artifacts"], json!(["report.csv"]));
            assert_eq!(terminal["unresolved_items"], json!(["검토"]));
        }
    }

    let answer_fields = |body: &Value| {
        let terminal = &body["terminal"];
        json!([
            terminal["final_answer_text"],
            terminal["final_answer_boundary"],
            terminal["final_answer_source"]
        ])
    };
    for (message, origin, outcome, provider, transcript, receipt) in [
        (
            20,
            "G-other-turn",
            TerminalOutcome::Completed,
            "antigravity",
            None,
            Some("other-turn"),
        ),
        (
            21,
            "G-two-results",
            TerminalOutcome::Completed,
            "antigravity",
            Some(("antigravity", "two-results", &["one", "two"][..])),
            Some("two-results"),
        ),
        (
            22,
            "G-legacy",
            TerminalOutcome::Completed,
            "antigravity",
            Some(("antigravity", "wrong-episode", &["unproved"][..])),
            None,
        ),
        (
            23,
            "G-wrong-provider",
            TerminalOutcome::Completed,
            "codex",
            Some(("antigravity", "different-provider", &["other provider"][..])),
            Some("different-provider"),
        ),
        (
            24,
            "G-no-reply",
            TerminalOutcome::Completed,
            "claude",
            Some(("claude", "no-reply", &["NO_REPLY NO_REPLY"][..])),
            Some("no-reply"),
        ),
        (
            25,
            "G-cancelled-without-result",
            TerminalOutcome::Cancelled,
            "antigravity",
            Some(("antigravity", "cancelled-without-result", &[][..])),
            Some("cancelled-without-result"),
        ),
        (
            26,
            "G-failed-before-submission",
            TerminalOutcome::Failed,
            "antigravity",
            None,
            None,
        ),
        (
            27,
            "G-empty",
            TerminalOutcome::Empty,
            "antigravity",
            Some((
                "antigravity",
                "empty",
                &["not an answer to the empty execution"][..],
            )),
            Some("empty"),
        ),
    ] {
        let turn_id = turn(message);
        if let Some((provider, key, results)) = transcript {
            persist_transcript(&pool, &turn_id, provider, Some(key), results).await;
        }
        commit_receipt(&pool, &turn_id, provider, origin, outcome, receipt).await;
        assert_eq!(
            answer_fields(&ask_answer(&app, origin).await),
            json!([null, null, null]),
            "{origin}"
        );
    }

    for (message, provider, source, text, raw, index) in [
        (
            28,
            "claude",
            "claude_terminal_result",
            "claude final",
            "claude final",
            2,
        ),
        (
            29,
            "codex",
            "codex_terminal_message",
            "codex final",
            "progress note\n\ncodex final",
            3,
        ),
    ] {
        let origin = format!("G-{provider}");
        let key = format!("recorded-episode-{message}");
        let turn_id = turn(message);
        persist_transcript(&pool, &turn_id, provider, Some(&key), &[raw]).await;
        commit_receipt(
            &pool,
            &turn_id,
            provider,
            &origin,
            TerminalOutcome::Completed,
            Some(&key),
        )
        .await;
        let body = ask_answer(&app, &origin).await;
        assert_eq!(body["terminal"]["final_answer_text"], text, "{body}");
        assert_eq!(body["terminal"]["final_answer_source"], source);
        assert_eq!(
            body["terminal"]["final_answer_boundary"]["result_event_index"],
            index
        );
        if provider == "codex" {
            assert_eq!(
                body["terminal"]["final_answer_boundary"]["assistant_event_index"],
                2
            );
        }
    }

    let repeat = turn(30);
    persist_transcript(
        &pool,
        &repeat,
        "antigravity",
        Some("first-30"),
        &["original"],
    )
    .await;
    commit_receipt(
        &pool,
        &repeat,
        "antigravity",
        "G-repeat",
        TerminalOutcome::Completed,
        Some("first-30"),
    )
    .await;
    persist_transcript(
        &pool,
        &repeat,
        "antigravity",
        Some("later-30"),
        &["new attempt"],
    )
    .await;
    commit_receipt(
        &pool,
        &repeat,
        "antigravity",
        "G-repeat",
        TerminalOutcome::Completed,
        Some("later-30"),
    )
    .await;
    assert_eq!(
        answer_fields(&ask_answer(&app, "G-repeat").await),
        json!([null, null, null])
    );

    for sql in [
        "UPDATE session_transcripts SET created_at = NOW() - INTERVAL '91 days' WHERE turn_id = $1",
        "UPDATE turns SET finished_at = NOW() - INTERVAL '91 days' WHERE turn_id = $1",
    ] {
        sqlx::query(sql).bind(&first).execute(&pool).await.unwrap();
    }
    crate::services::maintenance::jobs::db_retention::db_retention_job(&pool, false)
        .await
        .unwrap();
    for table in ["session_transcripts", "turns"] {
        let remaining = sqlx::query_scalar::<_, i64>(&format!(
            "SELECT count(*) FROM {table} WHERE turn_id = $1"
        ))
        .bind(&first)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(remaining, 0, "{table}");
    }
    sqlx::query(
        "INSERT INTO session_transcripts_archive (id, turn_id, channel_id, agent_id, provider, events_json, input_result_key)
         VALUES (9000002, $1, $2, 'sibling-agent', 'antigravity', $3, $4),
                (9000003, $1, '998', 'answer-agent', 'antigravity', $3, $4)",
    )
    .bind(&first)
    .bind(channel.to_string())
    .bind(json!([{"kind": "result", "status": "success", "content": "wrong owner or channel"}]))
    .bind(first_key)
    .execute(&pool)
    .await
    .unwrap();
    persist_transcript(
        &pool,
        &first,
        "antigravity",
        Some("unrelated-live"),
        &["wrong live attempt"],
    )
    .await;
    assert_eq!(
        ask_answer(&app, "G-running").await["terminal"]["final_answer_text"],
        "The answer is 42."
    );

    let replay = turn(31);
    persist_transcript(
        &pool,
        &replay,
        "antigravity",
        Some("original-31"),
        &["only the original"],
    )
    .await;
    commit_receipt(
        &pool,
        &replay,
        "antigravity",
        "G-original-31",
        TerminalOutcome::Completed,
        Some("original-31"),
    )
    .await;
    commit_receipt(
        &pool,
        &replay,
        "antigravity",
        "G-later-31",
        TerminalOutcome::Completed,
        Some("later-31"),
    )
    .await;
    assert_eq!(
        ask_answer(&app, "G-original-31").await["terminal"]["final_answer_text"],
        "only the original"
    );
    assert_eq!(
        answer_fields(&ask_answer(&app, "G-later-31").await),
        json!([null, null, null])
    );

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn agent_transcripts_get_preserves_child_parent_span_from_postgres_pg() {
    use crate::db::session_transcripts::{
        PersistSessionTranscript, SessionTranscriptEvent, SessionTranscriptEventKind,
        persist_turn_db,
    };

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::query("INSERT INTO agents (id, name) VALUES ('span-agent', 'Span agent')")
        .execute(&pool)
        .await
        .unwrap();
    let event = |name: &str, span: &str, parent: Option<&str>| SessionTranscriptEvent {
        tool_name: Some(name.to_owned()),
        span_id: Some(span.to_owned()),
        parent_span_id: parent.map(str::to_owned),
        ..SessionTranscriptEvent::new(SessionTranscriptEventKind::ToolUse)
    };
    let events = [
        event("Agent", "toolu_parent", None),
        event("Read", "toolu_child", Some("toolu_parent")),
        event("Bash", "toolu_top", None),
    ];
    assert!(
        persist_turn_db(
            Some(&pool),
            PersistSessionTranscript {
                turn_id: "span-turn",
                session_key: None,
                channel_id: Some("42"),
                agent_id: Some("span-agent"),
                provider: Some("claude"),
                dispatch_id: None,
                user_message: "question",
                assistant_message: "answer",
                events: &events,
                duration_ms: None,
                turn_started_at_millis: None,
            }
        )
        .await
        .unwrap()
    );

    let stored: Value =
        sqlx::query_scalar("SELECT events_json FROM session_transcripts WHERE turn_id = $1")
            .bind("span-turn")
            .fetch_one(&pool)
            .await
            .unwrap();
    let app = Router::new().nest(
        "/api",
        router_with(crate::config::Config::default(), Some(pool.clone())),
    );
    let (status, body) = local_get(&app, "/api/agents/span-agent/transcripts").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let transcript = &body["transcripts"][0];
    assert_eq!(transcript["turn_id"], "span-turn");
    assert_eq!(transcript["events"], stored);
    assert_eq!(stored[1]["parent_span_id"], stored[0]["span_id"]);
    assert_eq!(stored[1]["parent_span_id"], "toolu_parent");
    assert!(stored[0].get("parent_span_id").is_none());
    assert!(stored[2].get("parent_span_id").is_none());

    pool.close().await;
    db.drop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn completed_transcript_token_usage_matches_agent_and_card_routes_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    sqlx::raw_sql(
        "INSERT INTO agents (id, name) VALUES ('usage-agent', 'Usage agent');
         INSERT INTO turns (turn_id, channel_id, started_at, finished_at,
                            terminal_outcome, terminal_confirmed_at, input_tokens, output_tokens,
                            cache_create_tokens, cache_read_tokens)
         VALUES ('measured', '42', NOW(), NOW(), 'completed', NOW(), 1234, 56, 234, 345),
                ('partial', '42', NOW(), NOW(), 'completed', NOW(), DEFAULT, 12, DEFAULT, 456),
                ('unmeasured', '42', NOW(), NOW(), 'completed', NOW(), DEFAULT, DEFAULT, DEFAULT, DEFAULT);
         INSERT INTO session_transcripts (id, turn_id, agent_id,
                                          user_message, assistant_message, events_json)
         SELECT id, turn_id, 'usage-agent', 'question', 'answer',
                '[{\"kind\":\"result\",\"content\":\"answer\",\"status\":\"success\"}]'::jsonb
         FROM (VALUES (4, 'measured'), (3, 'partial'), (2, 'unmeasured'), (1, 'legacy'))
              AS fixture(id, turn_id)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let app = Router::new().nest(
        "/api",
        router_with(crate::config::Config::default(), Some(pool.clone())),
    );

    let uri = "/api/agents/usage-agent/transcripts";
    let (status, body) = local_get(&app, uri).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {body}");
    let transcripts = body["transcripts"].as_array().unwrap();
    let expected = [
        ("measured", [Some(1234), Some(56), Some(234), Some(345)]),
        ("partial", [None, Some(12), None, Some(456)]),
        ("unmeasured", [None; 4]),
        ("legacy", [None; 4]),
    ];
    assert_eq!(transcripts.len(), expected.len(), "{uri}: {body}");
    for (row, (turn_id, counts)) in transcripts.iter().zip(expected) {
        assert_eq!(row["turn_id"], turn_id, "{uri}");
        for (field, count) in [
            "input_tokens",
            "output_tokens",
            "cache_create_tokens",
            "cache_read_tokens",
        ]
        .into_iter()
        .zip(counts)
        {
            assert_eq!(
                row.get(field),
                count.map(|value| json!(value)).as_ref(),
                "{uri}: {row}"
            );
        }
        assert_eq!(row["user_message"], "question", "{uri}: {row}");
        assert_eq!(row["assistant_message"], "answer", "{uri}: {row}");
        assert_eq!(
            row["events"],
            json!([{"kind": "result", "content": "answer", "status": "success"}]),
            "{uri}: {row}"
        );
    }

    pool.close().await;
    db.drop().await;
}
