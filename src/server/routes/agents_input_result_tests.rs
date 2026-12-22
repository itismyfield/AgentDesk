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
        (Some("100.64.0.11:50000"), vec![], refused),
        (None, vec![], refused),
        (Some("127.0.0.1:50000"), vec![("x-forwarded-for", "100.64.0.11")], refused),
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
    let remote = Some("100.64.0.11:50000");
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
        json!({
            "outcome": body["terminal"]["outcome"],
            "confirmed_at": body["terminal"]["confirmed_at"],
            "final_answer_text": body["terminal"]["final_answer_text"],
            "final_answer_boundary": body["terminal"]["final_answer_boundary"],
            "final_answer_source": body["terminal"]["final_answer_source"],
        }),
        json!({"outcome": "cancelled", "confirmed_at": "2026-10-28T01:02:03+00:00",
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

/// The body the agy headless codec reports as its terminal `Done`, from a real stream.
fn agy_done_body(lines: &[Value]) -> String {
    use crate::services::agent_protocol::StreamMessage;
    use crate::services::stream_json_cli::codec::{AgyCodec, StreamJsonCodec};
    let mut codec = AgyCodec::new();
    let mut out = Vec::new();
    for line in lines {
        out.extend(codec.push_stdout_line(&line.to_string()).unwrap());
    }
    out.extend(codec.finish(Some(0), "").unwrap());
    match out.pop() {
        Some(StreamMessage::Done { result, .. }) => result,
        other => panic!("agy stream did not finish: {other:?}"),
    }
}

async fn commit_receipt(
    pool: &sqlx::PgPool,
    turn_id: &str,
    channel: &str,
    provider: &str,
    origin: &str,
    outcome: crate::db::turns::TerminalOutcome,
) {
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
    crate::db::turns::record_turn_receipt(pool, &receipt)
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_completed_agy_execution_reports_its_terminal_answer_pg() {
    use crate::db::turns::TerminalOutcome::{Cancelled, Completed, Empty, Failed};

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let channel = 7_340_811_u64;
    sqlx::query(
        "INSERT INTO agents (id, name, provider, discord_channel_id)
         VALUES ('answer-agent', 'answer-agent', 'antigravity', $1)",
    )
    .bind(channel.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let app = Router::new().nest(
        "/api",
        router_with(crate::config::Config::default(), Some(pool.clone())),
    );
    let result = |text: &str| json!({"kind":"result", "status":"success", "content":text});
    let assistant = |text: &str| json!({"kind":"assistant", "content":text});
    let commentary = assistant("intermediate text never returned");
    let tool = json!({"kind":"tool_use", "tool_name":"Read"});
    let tool_error = json!({"kind":"error", "content":"Read failed"});
    let agy_answer = agy_done_body(&[
        json!({"event":"init", "init":{"conversation_id":"c0ffee00-0000-4000-8000-000000000001"}}),
        json!({"event":"step_update", "step_update":{"step_type":"agent_response", "text_delta":"The answer is 42."}}),
        json!({"event":"result", "result":{"status":"SUCCESS","conversation_id":"c0ffee00-0000-4000-8000-000000000001"}}),
    ]);
    assert_eq!(agy_answer, "The answer is 42.");
    let answer = "Actual final answer.";
    let no_reply = json!({"kind":"result", "status":"no_reply", "content":answer});
    let error = json!({"kind":"result", "status":"success", "is_error":true, "content":answer});
    let codex_final = format!("\n\n{answer}");
    let codex_done = format!("intermediate text never returned{codex_final}");
    let declared = json!({
        "status":"partial", "summary":"Draft ready",
        "artifacts":["report.txt"], "unresolved_items":["pending review"], "blocked":true,
        "next_human_action":"Approve the draft", "attempted_methods":["Checked the draft"]
    })
    .to_string();
    let partial_only = r#"{"status":"partial","summary":"Not finished"}"#;
    let open_items = r#"{"status":"success","unresolved_items":["review"]}"#;
    let claude = |text, index| Some((text, "claude_terminal_result", "result_event_index", index));
    let agy = Some((
        agy_answer.as_str(),
        "agy_terminal_result",
        "result_event_index",
        1,
    ));
    let codex = Some((answer, "codex_terminal_message", "assistant_event_index", 2));
    #[rustfmt::skip]
    let cases = [
        ("claude-boundary", "claude", Completed, json!([commentary, tool, result(answer)]), claude(answer, 2), "success"),
        ("codex-boundary", "codex", Completed, json!([commentary, tool, assistant(&codex_final), result(&codex_done)]), codex, "success"),
        ("agy-compatibility", "antigravity", Completed, json!([commentary, result(&agy_answer)]), agy, "success"),
        ("archive-single", "antigravity", Completed, json!([commentary, result(&agy_answer)]), agy, "success"),
        ("worker-declared-partial", "claude", Completed, json!([result(&declared)]), claude(&declared, 0), "partial"),
        ("worker-partial-alone", "claude", Completed, json!([result(partial_only)]), claude(partial_only, 0), "partial"),
        ("worker-unresolved-alone", "claude", Completed, json!([result(open_items)]), claude(open_items, 0), "partial"),
        ("failed", "claude", Failed, json!([result(&declared)]), None, "failed"),
        ("cancelled", "codex", Cancelled, json!([assistant(&declared), result(answer)]), None, "cancelled"),
        ("cancelled-after-other-input", "codex", Cancelled, json!([assistant(&declared), {"kind":"user","content":&declared}, {"kind":"tool_result","content":&declared}, result(answer)]), None, "cancelled"),
        ("empty", "antigravity", Empty, json!([result(answer)]), None, "partial"),
        ("no-reply-body", "claude", Completed, json!([result("NO_REPLY")]), None, "partial"),
        ("no-reply-status", "codex", Completed, json!([assistant(answer), no_reply]), None, "partial"),
        ("failed-event", "claude", Completed, json!([error]), None, "failed"),
        ("empty-body", "claude", Completed, json!([result("  ")]), None, "partial"),
        ("two-results", "codex", Completed, json!([assistant(answer), result(answer), result(answer)]), None, "partial"),
        ("post-terminal-assistant", "codex", Completed, json!([result(answer), assistant(answer)]), None, "partial"),
        ("foreign-transcript-channel", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("foreign-transcript-agent", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("foreign-transcript-provider", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("archive-duplicate", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("no-archive-fallback", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("live-wins", "claude", Completed, json!([result(answer)]), claude(answer, 0), "success"),
        ("no-record", "antigravity", Completed, json!([result(answer)]), None, "partial"),
        ("claude-tool-error", "claude", Completed, json!([commentary, tool, tool_error, result(answer)]), claude(answer, 3), "success"),
        ("codex-tool-error", "codex", Completed, json!([commentary, tool_error, assistant(&codex_final), result(&codex_done)]), codex, "success"),
        ("codex-error-after-commentary", "codex", Completed, json!([assistant(answer), tool_error, result(answer)]), None, "partial"),
        ("claude-error-after-result", "claude", Completed, json!([result(answer), tool_error]), None, "partial"),
        ("thread-claude", "claude", Completed, json!([commentary, tool, result(answer)]), claude(answer, 2), "success"),
        ("thread-codex", "codex", Completed, json!([commentary, tool, assistant(&codex_final), result(&codex_done)]), codex, "success"),
        ("thread-agy", "antigravity", Completed, json!([commentary, result(&agy_answer)]), agy, "success"),
        ("thread-foreign-thread", "claude", Completed, json!([result(answer)]), None, "partial"),
        ("thread-parent-transcript", "claude", Completed, json!([result(answer)]), None, "partial"),
    ];
    for (index, (origin, provider, outcome, events, expected, terminal_status)) in
        cases.into_iter().enumerate()
    {
        let thread = if origin.starts_with("thread-") {
            channel + 100
        } else {
            channel
        };
        let turn_id = format!("discord:{thread}:{}", index + 20);
        let uri = format!("/api/agents/answer-agent/input-result?origin_id={origin}");
        let mut stored_channel = thread;
        let mut stored_provider = provider;
        if matches!(
            origin,
            "foreign-transcript-channel" | "thread-foreign-thread"
        ) {
            stored_channel += 1;
        }
        if origin == "thread-parent-transcript" {
            stored_channel = channel;
        }
        if matches!(
            origin,
            "foreign-transcript-provider" | "no-archive-fallback"
        ) {
            stored_provider = "antigravity";
        }
        if !matches!(origin, "archive-duplicate" | "archive-single" | "no-record") {
            sqlx::query(
                "INSERT INTO session_transcripts (turn_id, channel_id, agent_id, provider, events_json)
                 VALUES ($1, $2, $5, $3, $4)",
            )
            .bind(&turn_id)
            .bind(stored_channel.to_string())
            .bind(stored_provider)
            .bind(&events)
            .bind(if origin == "foreign-transcript-agent" { "another-agent" } else { "answer-agent" })
            .execute(&pool)
            .await
            .unwrap();
        }
        let archive_ids: &[i64] = match origin {
            "archive-duplicate" => &[8_100_001, 8_100_002],
            "no-archive-fallback" => &[8_100_003],
            "archive-single" => &[8_100_004],
            "live-wins" => &[8_100_005],
            _ => &[],
        };
        for id in archive_ids {
            sqlx::query(
                "INSERT INTO session_transcripts_archive
                 (id, turn_id, channel_id, agent_id, provider, events_json)
                 VALUES ($1, $2, $3, 'answer-agent', $4, $5)",
            )
            .bind(*id)
            .bind(&turn_id)
            .bind(channel.to_string())
            .bind(provider)
            .bind(if origin == "live-wins" {
                json!([result("old archived body")])
            } else {
                events.clone()
            })
            .execute(&pool)
            .await
            .unwrap();
        }
        if origin == "agy-compatibility" {
            write_row(
                provider,
                channel,
                &running_row((index + 20) as u64, &[origin]),
            );
            let (status, body) = local_get(&app, &uri).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body.get("terminal"), Some(&Value::Null), "{body}");
        }
        let parent = channel.to_string();
        commit_receipt(&pool, &turn_id, &parent, provider, origin, outcome).await;
        let (status, body) = local_get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK, "{origin}: {body}");
        let terminal = &body["terminal"];
        assert_eq!(terminal["outcome"], outcome.as_str(), "{origin}: {body}");
        if let Some((text, source, boundary_key, boundary_index)) = expected {
            assert_eq!(terminal["final_answer_text"], text, "{origin}: {body}");
            assert_eq!(terminal["final_answer_source"], source, "{origin}: {body}");
            let boundary = &terminal["final_answer_boundary"];
            assert_eq!(boundary["turn_id"], turn_id, "{origin}: {body}");
            assert_eq!(boundary[boundary_key], boundary_index, "{origin}: {body}");
            if matches!(
                origin,
                "codex-boundary" | "codex-tool-error" | "thread-codex"
            ) {
                assert_eq!(boundary["result_event_index"], 3, "{origin}: {body}");
            }
        } else {
            for field in [
                "final_answer_text",
                "final_answer_source",
                "final_answer_boundary",
            ] {
                assert_eq!(terminal.get(field), Some(&Value::Null), "{origin}: {body}");
            }
        }
        assert_eq!(terminal["status"], terminal_status, "{origin}: {body}");
        let absence = match origin {
            "failed" => Some("terminal_failed"),
            "cancelled" | "cancelled-after-other-input" => Some("terminal_cancelled"),
            "empty" => Some("terminal_empty"),
            "no-reply-body" | "no-reply-status" => Some("no_reply"),
            "failed-event" => Some("error_result_event"),
            "empty-body" => Some("empty_body"),
            "no-record" => Some("transcript_missing"),
            _ if expected.is_none() => Some("malformed_transcript"),
            _ => None,
        };
        assert_eq!(
            terminal.get("answer_absence_reason"),
            Some(&json!(absence)),
            "{origin}: {body}"
        );
        let (summary, artifacts, unresolved, blocked, next) = match origin {
            "worker-declared-partial" | "failed" | "cancelled" => (
                Some("Draft ready"),
                json!(["report.txt"]),
                json!(["pending review"]),
                Some(true),
                Some("Approve the draft"),
            ),
            "worker-partial-alone" => (Some("Not finished"), json!([]), json!([]), None, None),
            "worker-unresolved-alone" => (None, json!([]), json!(["review"]), None, None),
            _ => (
                expected.map(|(text, ..)| text),
                json!([]),
                json!([]),
                None,
                None,
            ),
        };
        for (field, value) in [
            ("summary", json!(summary)),
            ("artifacts", artifacts),
            ("unresolved_items", unresolved),
            ("blocked", json!(blocked)),
            ("next_human_action", json!(next)),
            (
                "attempted_methods",
                if matches!(origin, "worker-declared-partial" | "failed" | "cancelled") {
                    json!(["Checked the draft"])
                } else {
                    json!([])
                },
            ),
        ] {
            assert_eq!(terminal.get(field), Some(&value), "{origin}: {body}");
        }
    }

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

    for key in ["model", "cost_usd", "parent_turn_id", "child_turn_ids"] {
        assert!(transcripts[3].get(key).is_none(), "{key}: {body}");
    }

    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::services::agents::delegation::{handoff_origin, record_target};
    use crate::services::agents::input_result::metadata_receipt_origins;

    sqlx::raw_sql(
        r#"UPDATE agents SET discord_channel_cc = '41' WHERE id = 'usage-agent';
           INSERT INTO agents (id, name, discord_channel_cc) VALUES ('worker', 'Worker', '42');
           UPDATE turns SET agent_id = 'usage-agent', channel_id = '41' WHERE turn_id = 'measured';
           UPDATE turns SET agent_id = 'worker' WHERE turn_id = 'partial';
           UPDATE session_transcripts SET channel_id = '41',
                events_json = '[{"kind":"assistant","model":"claude-sonnet"},
                                {"kind":"tool_use","span_id":"s1","exec_ms":420,"tokens":12,
                                 "queued_ms":0,"waiting_ms":40},
                                {"kind":"assistant","parent_span_id":"s1","model":"child-model"},
                                {"kind":"result","cost_usd":0.0125}]'
           WHERE turn_id = 'measured';
           UPDATE session_transcripts SET agent_id = 'worker', channel_id = '42',
                events_json = '[{"kind":"assistant","model":"first"},
                                {"kind":"result","model":"second","cost_usd":-1,"tokens":-2}]'
           WHERE turn_id = 'partial';
           INSERT INTO session_transcripts (id, turn_id, agent_id) VALUES (5, 'foreign', 'elsewhere')"#,
    )
    .execute(&pool)
    .await
    .unwrap();
    let delegation = handoff_origin(&pool, "usage-agent", "worker", true, None, None)
        .await
        .unwrap();
    let registry = crate::services::discord::health::HealthRegistry::new();
    let parent = async |requested| {
        super::super::agents_turn_target::handoff_parent_turn_id(
            &pool,
            &registry,
            delegation.requester_bindings.as_ref(),
            "usage-agent",
            requested,
        )
        .await
    };
    for invalid in [None, Some(" "), Some("partial"), Some("discord:42:5")] {
        assert!(parent(invalid).await.is_none());
    }
    let parent_id = parent(Some(" measured ")).await;
    let metadata = delegation.metadata.as_ref();
    record_target(&pool, metadata, 42, parent_id.as_deref(), None)
        .await
        .unwrap();
    let origins = metadata_receipt_origins(metadata).collect::<Vec<_>>();
    let receipt = TurnReceipt {
        turn_id: "partial",
        channel_id: "42",
        agent_id: Some("worker"),
        provider: "claude",
        session_key: None,
        started_at: None,
        consumed_origin_ids: &origins,
        outcome: TerminalOutcome::Completed,
        confirmed_at: chrono::Utc::now(),
    };
    record_turn_receipt(&pool, &receipt).await.unwrap();
    let unrelated = TurnReceipt {
        turn_id: "foreign",
        channel_id: "43",
        agent_id: Some("elsewhere"),
        ..receipt
    };
    record_turn_receipt(&pool, &unrelated).await.unwrap();
    let (status, page) = local_get(&app, &format!("{uri}?limit=1")).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let parent = &page["transcripts"][0];
    assert_eq!(parent["turn_id"], "measured");
    assert_eq!(parent["child_turn_ids"], json!(["partial"]));
    assert_eq!(parent["model"], "claude-sonnet");
    assert_eq!(parent["cost_usd"], json!(0.0125));
    assert_eq!(parent["input_tokens"], 1234);
    assert_eq!(
        parent["events"][1],
        json!({
            "kind":"tool_use","span_id":"s1","exec_ms":420,"tokens":12,"queued_ms":0,"waiting_ms":40
        })
    );
    assert!(parent["events"][0].get("model").is_none());
    assert!(parent["events"][3].get("cost_usd").is_none());
    let (status, body) = local_get(&app, "/api/agents/worker/transcripts").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["transcripts"].as_array().unwrap().len(), 1);
    let child = &body["transcripts"][0];
    assert_eq!(child["turn_id"], "partial");
    assert_eq!(child["parent_turn_id"], "measured");
    assert!(child.get("model").is_none());
    assert!(child.get("cost_usd").is_none());
    assert!(child["events"][1].get("tokens").is_none());
    assert!(child.get("child_turn_ids").is_none());

    pool.close().await;
    db.drop().await;
}

pub(in crate::server::routes) async fn assert_intake_routing_audit(
    pool: &sqlx::PgPool,
    app: &Router,
) {
    use crate::services::cluster::intake_router_hook::{
        IntakeRouterDecision, IntakeRoutingMode, RanLocalReason, pg_tests::ctx_for_channel,
        try_route_intake,
    };

    sqlx::raw_sql(
        r#"
        INSERT INTO audit_logs (entity_type, entity_id, action, actor, detail) VALUES
            ('task_dispatch', 'old-route', 'capability_route_selected', 'api:other',
             '{"agent_id":"audit-agent","eligible_candidates":5}'),
            ('task_dispatch', 'old-route', 'capability_route_selected', 'system:dispatch-routing-v1',
             '{"agent_id":"old-agent","eligible_candidates":7}');
        UPDATE agents SET discord_channel_id='audit-label', preferred_intake_node_labels='["unreal"]'
            WHERE id='audit-agent';
        INSERT INTO worker_nodes (instance_id, labels, capabilities, last_heartbeat_at)
            SELECT node, '["unreal"]'::jsonb, '{"intake_worker":{"enabled":true,"providers":["claude"]}}'::jsonb,
                NOW() FROM unnest(ARRAY['audit-runner-a', 'audit-runner-b']) AS nodes(node);
        INSERT INTO sessions (session_key, provider, channel_id, instance_id, status, last_heartbeat)
            VALUES ('audit-owner-session', 'claude', 'audit-owned', 'audit-runner-b', 'turn_active', NOW());
        "#,
    )
    .execute(pool)
    .await
    .unwrap();

    let route = async |mode, channel| {
        let mut ctx = ctx_for_channel(mode, channel);
        ctx.policy_channel_id = "audit-label";
        try_route_intake(pool, &ctx).await
    };
    assert!(matches!(
        route(IntakeRoutingMode::Observe, "audit-observe").await,
        IntakeRouterDecision::Observed { .. }
    ));
    assert!(matches!(
        route(IntakeRoutingMode::Disabled, "audit-disabled").await,
        IntakeRouterDecision::RanLocal { .. }
    ));
    let mut expected = Vec::new();
    for (channel, target, rule, candidates) in [
        (
            "audit-label",
            "audit-runner-a",
            "preferred_label_match",
            json!(2),
        ),
        (
            "audit-owned",
            "audit-runner-b",
            "live_session_owner",
            json!(null),
        ),
    ] {
        let decision = route(IntakeRoutingMode::Enforce, channel).await;
        let IntakeRouterDecision::Forwarded {
            target_instance_id,
            outbox_id,
            ..
        } = decision
        else {
            panic!("unexpected routing result: {decision:?}")
        };
        assert_eq!(target_instance_id, target);
        expected.push((format!("intake:{outbox_id}"), target, rule, candidates));
    }

    let unbound = ctx_for_channel(IntakeRoutingMode::Enforce, "audit-unbound");
    assert!(matches!(
        try_route_intake(pool, &unbound).await,
        IntakeRouterDecision::RanLocal {
            reason: RanLocalReason::NoAgentForChannel
        }
    ));
    sqlx::query("ALTER TABLE audit_logs ADD CHECK (entity_id <> 'intake:audit-error:9999')")
        .execute(pool)
        .await
        .unwrap();
    for channel in ["audit-local", "audit-error"] {
        let mut ctx = ctx_for_channel(IntakeRoutingMode::Enforce, channel);
        ctx.policy_channel_id = "audit-label";
        ctx.node_override_instance_id = Some(ctx.leader_instance_id);
        assert!(matches!(
            try_route_intake(pool, &ctx).await,
            IntakeRouterDecision::RanLocal {
                reason: RanLocalReason::NodeOverrideIsLeader
            }
        ));
    }
    expected.push((
        "intake:audit-local:9999".into(),
        "leader-1",
        "explicit_node_override",
        json!(null),
    ));
    let peer = Some("203.0.113.7:1");
    let read = async |path: &str| {
        let (status, body) = get_from(
            app,
            path,
            peer,
            &[("authorization", "Bearer fixture-token")],
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        body
    };
    let all = read("/api/audit-logs").await;
    assert!(
        all["logs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["actor"] != "system:dispatch-routing-v1")
    );
    let path = "/api/audit-logs?entity=task_dispatch";
    assert_eq!(
        get_from(app, path, peer, &[]).await.0,
        StatusCode::UNAUTHORIZED
    );
    let audit = read(path).await;
    let logs = audit["logs"].as_array().unwrap();
    assert_eq!(logs.len(), expected.len() + 2);
    for row in logs {
        assert!(row.get("detail").is_none());
        if row["entity_id"] == "old-route" {
            assert!(row.get("decision_trace").is_none());
        }
    }
    let local =
        read("/api/audit-logs?entity=task_dispatch&entityId=intake%3Aaudit-local%3A9999").await;
    assert_eq!(local["logs"].as_array().unwrap().len(), 1);
    let routing =
        crate::services::cluster::intake_routing_config::effective_intake_routing_config();
    assert_eq!(
        read("/api/agents/audit-agent/execution-node").await,
        json!({"default_node_id": null, "routing_enforced": routing.mode_is_enforce()})
    );
    let timeline = read("/api/agents/audit-agent/timeline").await;
    let events = timeline["events"].as_array().unwrap();
    assert_eq!(events.len(), expected.len());
    for (id, target, rule, candidates) in expected {
        let log = logs.iter().find(|row| row["entity_id"] == id).unwrap();
        let trace = &log["decision_trace"];
        assert_eq!(trace["policy_name"], "intake_routing");
        assert_eq!(trace["hit_policy"], "first_match");
        assert_eq!(trace["matched_rule_ids"], json!([rule]));
        assert_eq!(trace["inputs"]["target_instance_id"], target);
        assert_eq!(trace["inputs"]["eligible_candidates"], candidates);
        assert_eq!(trace["inputs"]["requirements_checked"], false);
        if rule == "preferred_label_match" {
            assert_eq!(trace["inputs"]["preferred_labels"], json!(["unreal"]));
        }
        let event = events
            .iter()
            .find(|row| row["detail"]["dispatch_id"] == id)
            .unwrap();
        assert_eq!(event["source"], "dispatch");
        assert_eq!(event["type"], "routing");
        assert_eq!(event["title"], target);
        assert_eq!(event["status"], "selected");
        assert_eq!(&event["decision_trace"], trace);
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn thread_worker_live_origin_lookup_and_stop_pg() {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::services::agents::delegation::{VerifiedTarget, handoff_origin, record_target};
    use crate::services::discord::{health::HealthRegistry, make_shared_data_for_tests};
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::turn_orchestrator::v2_queue;
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};
    use std::sync::atomic::Ordering;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (requester, parent, thread) = (7341601_u64, 7341602_u64, 7341603_u64);
    let insert = crate::db::agents::insert_agent_channels_for_tests;
    insert(&pool, "requester", Some(&requester.to_string()), None).await;
    insert(&pool, "worker", Some(&parent.to_string()), None).await;
    insert(&pool, "other", Some("7341604"), None).await;
    let shared = make_shared_data_for_tests();
    shared.settings.write().await.allowed_channel_ids = vec![parent, thread];
    let registry = HealthRegistry::new();
    registry.register("claude".into(), shared.clone()).await;
    let mut state = super::super::api_transport_tests::pg_route_state(pool.clone(), None);
    state.health_registry = Some(Arc::new(registry));
    let app = domains::runtime::router(state.clone()).with_state(state);

    let request_result = |origin: &str| format!("/agents/worker/input-result?origin_id={origin}");
    let stop = async |channel: u64, origin: &str, actor: &str, expected: Option<&str>| {
        let mut body = json!({"delegation_origin_id":origin, "requester_agent_id":actor});
        if let Some(expected) = expected {
            body["expected_execution_id"] = json!(expected);
        }
        let reply = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/turns/{channel}/cancel"))
                    .header("content-type", "application/json")
                    .extension(ConnectInfo(
                        "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
                    ))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = reply.status();
        let bytes = to_bytes(reply.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice::<Value>(&bytes).unwrap())
    };

    let (mailboxes, _) = shared.queue_fixture_parts();
    let thread_id = ChannelId::new(thread);
    let thread_mailbox = mailboxes.handle(thread_id);
    let parent_mailbox = mailboxes.handle(ChannelId::new(parent));
    let parent_token = Arc::new(CancelToken::new());
    assert!(
        parent_mailbox
            .try_start_turn(parent_token.clone(), UserId::new(1), MessageId::new(91))
            .await
    );
    write_row("claude", parent, &running_row(91, &["parent-input"]));

    let pending_id = 8_000_000_000_007_341_601_u64;
    let persistence = shared.queue_persistence_context(&ProviderKind::Claude, thread_id);
    let (path, namespace) = v2_queue(&persistence, thread_id).unwrap();
    thread_mailbox.v2_adopt(path, namespace).await.unwrap();
    let mut handoff = handoff_origin(
        &pool,
        "requester",
        "worker",
        true,
        Some("thread-waiting"),
        None,
    )
    .await
    .unwrap();
    record_target(
        &pool,
        handoff.metadata.as_ref(),
        thread,
        None,
        handoff.route.as_mut(),
    )
    .await
    .unwrap();
    handoff.route.take().unwrap().commit().await.unwrap();
    for (id, metadata) in [
        (pending_id, handoff.metadata.take().unwrap()),
        (
            pending_id + 1,
            json!({"human_input":{"origin_id":"other-waiting"}}),
        ),
    ] {
        let original = serde_json::from_value(json!({"author_id":1,"message_id":id,
            "source_message_ids":[id],"channel_id":thread,"queued_generation":5,"text":"start"}))
        .unwrap();
        thread_mailbox
            .v2_admit_ticket_with_context(
                original,
                format!("t-{id}"),
                json!({"origin":"headless","metadata":metadata}),
            )
            .await
            .unwrap();
    }
    let (status, accepted) = local_get(&app, &request_result("thread-waiting")).await;
    assert_eq!(status, StatusCode::OK, "{accepted}");
    assert_eq!(accepted["channel_id"], thread.to_string(), "{accepted}");
    assert_eq!(accepted["consumption"], "accepted", "{accepted}");
    let (status, denied) = stop(thread, "thread-waiting", "other", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["error"], "delegation_not_owned");
    let (status, cancelled) = stop(thread, "thread-waiting", "requester", None).await;
    assert_eq!(status, StatusCode::OK, "{cancelled}");
    let (_, cancelled) = local_get(&app, &request_result("thread-waiting")).await;
    assert_eq!(cancelled["terminal"]["outcome"], "cancelled", "{cancelled}");
    let pending = thread_mailbox
        .v2_request(|slot| Ok(slot.as_ref().unwrap().cancelable()))
        .await
        .unwrap();
    assert_eq!(
        pending
            .iter()
            .map(|(input, _)| input.message_id)
            .collect::<Vec<_>>(),
        [pending_id + 1]
    );

    let running = handoff_origin(&pool, "requester", "worker", true, None, None)
        .await
        .unwrap();
    record_target(&pool, running.metadata.as_ref(), thread, None, None)
        .await
        .unwrap();
    let origin = running.delegation.as_ref().unwrap().origin.id();
    let proof = VerifiedTarget::load(&pool, &origin)
        .await
        .unwrap()
        .unwrap()
        .proof;
    write_row(
        "claude",
        parent,
        &running_row(91, &["parent-input", &proof]),
    );
    let write_live_thread = |message: u64, token: &CancelToken| {
        write_row("claude", thread, &json!({"version":1,"provider":"claude","channel_id":thread,
            "logical_channel_id":parent,"thread_id":thread,"request_owner_user_id":1,"user_msg_id":message,
            "input_origin_ids":[&proof],"turn_nonce":token.turn_nonce(),"current_msg_id":0,
            "current_msg_len":0,"user_text":"start","last_offset":0,"full_response":"",
            "response_sent_offset":0,"started_at":"2026-12-22T00:00:00Z","updated_at":"2026-12-22T00:00:00Z"}).to_string());
    };
    let earlier_token = Arc::new(CancelToken::new());
    assert!(
        thread_mailbox
            .try_start_turn(earlier_token.clone(), UserId::new(1), MessageId::new(92))
            .await
    );
    write_live_thread(92, &earlier_token);
    let (status, earlier) = local_get(&app, &request_result(&origin)).await;
    assert_eq!(status, StatusCode::OK, "{earlier}");
    let stale = earlier["execution_id"].as_str().unwrap();
    assert_eq!(stale, format!("discord:{thread}:92"));
    let thread_token = Arc::new(CancelToken::new());
    thread_mailbox
        .restore_active_turn(thread_token.clone(), UserId::new(1), MessageId::new(93))
        .await;
    write_live_thread(93, &thread_token);
    let (status, running) = local_get(&app, &request_result(&origin)).await;
    let exact = format!("discord:{thread}:93");
    assert_eq!(status, StatusCode::OK, "{running}");
    assert_eq!(running["execution_id"], exact, "{running}");
    assert!(running["terminal"].is_null(), "{running}");
    for (channel, fence) in [(parent, exact.as_str()), (thread, stale)] {
        let (status, refusal) = stop(channel, &origin, "requester", Some(fence)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
        assert_eq!(refusal["error"], "execution_mismatch");
        assert!(!thread_token.cancelled.load(Ordering::Acquire));
        assert!(!parent_token.cancelled.load(Ordering::Acquire));
    }
    let (status, stopped) = stop(thread, &origin, "requester", Some(&exact)).await;
    assert_eq!(status, StatusCode::OK, "{stopped}");
    assert_eq!(stopped["turn_status"], "stopping");
    assert!(thread_token.cancelled.load(Ordering::Acquire));
    assert!(!parent_token.cancelled.load(Ordering::Acquire));
    let (_, parent_result) = local_get(&app, &request_result("parent-input")).await;
    assert_eq!(
        parent_result["execution_id"],
        format!("discord:{parent}:91")
    );
    assert!(parent_result["terminal"].is_null());

    record_turn_receipt(
        &pool,
        &TurnReceipt {
            turn_id: &exact,
            channel_id: &parent.to_string(),
            agent_id: Some("worker"),
            provider: "claude",
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[proof],
            outcome: TerminalOutcome::Cancelled,
            confirmed_at: chrono::Utc::now(),
        },
    )
    .await
    .unwrap();
    let (status, terminal) = local_get(&app, &request_result(&origin)).await;
    assert_eq!(status, StatusCode::OK, "{terminal}");
    assert_eq!(terminal["terminal"]["outcome"], "cancelled", "{terminal}");
    assert_eq!(terminal["channel_id"], thread.to_string(), "{terminal}");
    pool.close().await;
    db.drop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn parent_agent_stop_and_supersede_stop_gate_pg() {
    use crate::db::turns::{TerminalOutcome, TurnReceipt, record_turn_receipt};
    use crate::services::agents::delegation::{VerifiedTarget, handoff_origin, record_target};
    use crate::services::provider::ProviderKind;
    use crate::services::turn_orchestrator::{
        ChannelMailboxRegistry, QueuePersistenceContext, v2_queue,
    };
    use poise::serenity_prelude::ChannelId;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
    let pool = db.connect_and_migrate().await;
    let (parent, worker) = (7341801_u64, 7341802_u64);
    let insert = crate::db::agents::insert_agent_channels_for_tests;
    insert(&pool, "parent", Some(&parent.to_string()), None).await;
    insert(&pool, "worker", Some(&worker.to_string()), None).await;
    insert(&pool, "foreign", Some("7341803"), None).await;
    let mut issued = handoff_origin(&pool, "parent", "worker", true, Some("previous"), None)
        .await
        .unwrap();
    record_target(
        &pool,
        issued.metadata.as_ref(),
        worker,
        None,
        issued.route.as_mut(),
    )
    .await
    .unwrap();
    issued.route.take().unwrap().commit().await.unwrap();
    let proof = VerifiedTarget::load(&pool, "previous")
        .await
        .unwrap()
        .unwrap()
        .proof;
    let worker_channel = ChannelId::new(worker);
    let persistence = QueuePersistenceContext::new(&ProviderKind::Claude, "", None);
    let (path, namespace) = v2_queue(&persistence, worker_channel).unwrap();
    let mailbox = ChannelMailboxRegistry::default().handle(worker_channel);
    mailbox.v2_adopt(path, namespace).await.unwrap();
    let previous_msg = 8_000_000_000_007_341_802_u64;
    let original = serde_json::from_value(json!({"author_id":1,"message_id":previous_msg,
        "source_message_ids":[previous_msg],"channel_id":worker,"queued_generation":5,"text":"previous"}))
        .unwrap();
    mailbox
        .v2_admit_ticket_with_context(
            original,
            "t-previous".into(),
            json!({"origin":"headless","metadata":issued.metadata}),
        )
        .await
        .unwrap();

    let state = super::super::api_transport_tests::pg_route_state(pool.clone(), None);
    let app = domains::agents::router(state.clone())
        .merge(domains::runtime::router(state.clone()))
        .with_state(state);
    let post = async |uri: &str, body: Value| {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .extension(ConnectInfo(
                        "127.0.0.1:50000".parse::<SocketAddr>().unwrap(),
                    ))
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice::<Value>(&bytes).unwrap())
    };
    let handoff = |requester: &str, policy: &str| {
        json!({"from_agent_id":requester,"prompt":"next",
        "delegation":true,"origin_id":"successor","supersedes_origin_id":"previous","interrupt_policy":policy})
    };
    for (uri, payload) in [
        (
            format!("/turns/{worker}/cancel"),
            json!({"requester_agent_id":"foreign","delegation_origin_id":"previous"}),
        ),
        (
            "/agents/worker/handoff".to_owned(),
            handoff("foreign", "stop_and_replace"),
        ),
    ] {
        let (status, denied) = post(&uri, payload).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        assert_eq!(denied["error"], "delegation_not_owned", "{denied}");
    }
    let (_, waiting) = local_get(&app, "/agents/worker/input-result?origin_id=previous").await;
    assert_eq!(waiting["consumption"], "accepted", "{waiting}");
    for policy in ["queue_next_turn", "stop_and_replace"] {
        let (status, held) = post("/agents/worker/handoff", handoff("parent", policy)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{held}");
        assert_eq!(held["error"], "previous_worker_not_stopped");
    }
    for message in [previous_msg, previous_msg + 1] {
        write_row("claude", worker, &running_row(message, &[&proof]));
        let (_, running) = local_get(&app, "/agents/worker/input-result?origin_id=previous").await;
        assert_eq!(
            running["execution_id"],
            format!("discord:{worker}:{message}"),
            "{running}"
        );
        let (status, held) = post(
            "/agents/worker/handoff",
            handoff("parent", "stop_and_replace"),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{held}");
        assert_eq!(held["error"], "previous_worker_not_stopped");
    }
    let notices: Vec<String> = sqlx::query_scalar(
        "SELECT target FROM message_outbox WHERE reason_code = 'delegation.replace_held'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(notices, [format!("channel:{parent}")]);
    let audits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_logs WHERE entity_type = 'delegation_target'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audits, 1, "the held requests must not admit a successor");

    let turn_id = format!("discord:{worker}:{}", previous_msg + 1);
    record_turn_receipt(
        &pool,
        &TurnReceipt {
            turn_id: &turn_id,
            channel_id: &worker.to_string(),
            agent_id: Some("worker"),
            provider: "claude",
            session_key: None,
            started_at: None,
            consumed_origin_ids: &[proof],
            outcome: TerminalOutcome::Cancelled,
            confirmed_at: chrono::Utc::now(),
        },
    )
    .await
    .unwrap();
    let (status, terminal) =
        local_get(&app, "/agents/worker/input-result?origin_id=previous").await;
    assert_eq!(status, StatusCode::OK, "{terminal}");
    assert_eq!(terminal["terminal"]["outcome"], "cancelled", "{terminal}");
    let (status, successor) = post(
        "/agents/worker/handoff",
        handoff("parent", "stop_and_replace"),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{successor}");
    assert_eq!(
        successor["error"], "Discord not available (standalone mode)",
        "{successor}"
    );
    pool.close().await;
    db.drop().await;
}
