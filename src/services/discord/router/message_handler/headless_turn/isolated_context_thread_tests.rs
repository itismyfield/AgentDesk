//! Routine thread creation against a Discord that answers creates as told: a create nobody
//! confirmed is repeated neither by the run nor by the log of its failure.
use super::*;
use crate::services::discord::health::routine_ports::{
    build_routine_agent_executor, build_routine_discord_logger,
};
use poise::serenity_prelude as serenity;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How the stand-in Discord treats `POST /channels/{id}/threads`.
#[derive(Clone, Copy)]
enum Create {
    /// Takes the request, then drops the connection without an answer.
    Unanswered,
    /// Answers 403.
    Refused,
    /// Answers with `THREAD` as the new thread.
    Made,
    /// Nothing listens: the connection is refused.
    Offline,
}

struct ThreadApi {
    creates: Arc<AtomicUsize>,
    http: Arc<serenity::Http>,
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> String {
    let (mut seen, mut chunk) = (Vec::new(), [0u8; 4096]);
    loop {
        let text = String::from_utf8_lossy(&seen).to_string();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok());
            if body.len() >= length.unwrap_or(0) {
                return text;
            }
        }
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return text,
            Ok(read) => seen.extend_from_slice(&chunk[..read]),
        }
    }
}

/// A Discord REST stand-in for thread calls, and a client that talks to it.
async fn thread_api(create: Create) -> ThreadApi {
    thread_api_reading(create, "404 Not Found").await
}

/// The same stand-in, answering every read of a thread with `read`.
async fn thread_api_reading(create: Create, read: &'static str) -> ThreadApi {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let creates = Arc::new(AtomicUsize::new(0));
    let counted = creates.clone();
    let serve = async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let request = read_request(&mut socket).await;
            let mut line = request.split_whitespace();
            let creating =
                line.next() == Some("POST") && line.next().is_some_and(|p| p.ends_with("/threads"));
            if creating {
                counted.fetch_add(1, Ordering::SeqCst);
            }
            let (status, body) = match (creating, create) {
                (true, Create::Unanswered) => continue,
                (true, Create::Made) => (
                    "201 Created",
                    json!({"id": THREAD.get().to_string(), "type": 11, "name": "nightly",
                        "guild_id": "940487400000009", "parent_id": PRIMARY.get().to_string()}),
                ),
                (true, _) => (
                    "403 Forbidden",
                    json!({"message": "Missing Permissions", "code": 50013}),
                ),
                (false, _) => (read, json!({"message": "Unknown Channel", "code": 10003})),
            };
            let body = body.to_string();
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(format!("{head}{body}").as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    };
    match create {
        Create::Offline => drop(serve),
        _ => drop(tokio::spawn(serve)),
    }
    let http = serenity::HttpBuilder::new("test-token")
        .proxy(format!("http://{address}"))
        .ratelimiter_disabled(true)
        .build();
    ThreadApi {
        creates,
        http: Arc::new(http),
    }
}

/// `(thread failure, next retry, the routine's saved thread)` of a run.
type ThreadOutcome = (
    Option<String>,
    Option<chrono::DateTime<chrono::Utc>>,
    Option<String>,
);

async fn thread_outcome(fixture: &Fixture, run: &str) -> ThreadOutcome {
    sqlx::query_as(
        "SELECT rr.result_json ->> 'thread_failure', rr.next_retry_at, r.discord_thread_id
         FROM routine_runs rr JOIN routines r ON r.id = rr.routine_id WHERE rr.id = $1",
    )
    .bind(run)
    .fetch_one(&fixture.pool)
    .await
    .unwrap()
}

/// Where every outbox message of the routine is addressed.
async fn notices(fixture: &Fixture, routine: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT target FROM message_outbox WHERE session_key LIKE 'routine:' || $1 || ':%'",
    )
    .bind(routine)
    .fetch_all(&fixture.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_thread_create_nobody_confirmed_is_repeated_by_neither_the_run_nor_its_log_pg() {
    if !api_child(&format!(
        "{TEST}thread_tests::a_thread_create_nobody_confirmed_is_repeated_by_neither_the_run_nor_its_log_pg"
    )) {
        return;
    }
    let fixture = fixture().await;
    let before = channel_state(&fixture, PRIMARY).await;
    let prompt = || "nightly report".to_string();
    let unavailable = || Some("thread_unavailable".to_string());
    let primary = || format!("channel:{}", PRIMARY.get());
    // The executor and the outcome logger of a runtime whose thread calls reach `api`.
    let pool = Arc::new(fixture.pool.clone());
    let serve = |api: &ThreadApi| {
        let (http, shared, pool) = (api.http.clone(), fixture.shared.clone(), pool.clone());
        async move {
            let registry = Arc::new(HealthRegistry::new());
            registry.register("claude".to_string(), shared).await;
            registry.register_http("claude".to_string(), http).await;
            let executor = build_routine_agent_executor(pool.clone(), Some(registry.clone()), 60);
            let logger = build_routine_discord_logger(pool, Some(registry));
            (executor.with_headless_fresh_agents(true), logger)
        }
    };

    // The routine has no thread yet; Discord takes the create and never answers. With or without
    // a retry budget and a fallback agent, the run ends there.
    for policy in [(0, None), (2, Some("fallback8117"))] {
        let api = thread_api(Create::Unanswered).await;
        let (executor, logger) = serve(&api).await;
        let (store, _, claimed, routine_id) =
            routine_claim_with(&fixture, false, None, policy).await;
        let run = claimed.run_id.clone();
        let start =
            executor.start_agent_run(&store, claimed, prompt(), None, None, None, None, false);
        let failed = start.await.unwrap();
        assert_eq!(failed.status, "failed", "{policy:?} {failed:?}");
        // The runtime logs the outcome it got and raises the failure-streak alert the run
        // completes; later polls find the run closed.
        let logged = logger.log_run_outcome(&store, &failed).await;
        let alerted = logger.alert_consecutive_failures(&store, &failed, 1).await;
        let polled = executor.poll_agent_runs(&store, 10, false).await.unwrap();
        assert!(polled.is_empty(), "{policy:?} {polled:?}");
        assert_eq!(api.creates.load(Ordering::SeqCst), 1, "{policy:?}");
        let ended = ("failed".to_string(), 0, unavailable());
        assert_eq!(run_state(&fixture, &run).await, ended, "{policy:?}");
        let unconfirmed = (Some("create_unconfirmed".to_string()), None, None);
        assert_eq!(thread_outcome(&fixture, &run).await, unconfirmed);
        // The failure notice and the streak alert go to the agent's primary channel, not to a
        // new thread.
        assert_eq!(logged.status, "ok", "{policy:?} {logged:?}");
        assert_eq!(alerted.status, "ok", "{policy:?} {alerted:?}");
        assert_eq!(notices(&fixture, &routine_id).await, [primary(), primary()]);
        assert!(nothing_ran(&fixture, &[PRIMARY, THREAD]));
        assert_eq!(channel_state(&fixture, PRIMARY).await, before);
    }

    // The saved thread is gone (404) and Discord refuses a replacement (403): the run ends at
    // once; its failure notice and streak alert reach the primary channel, not the gone thread.
    let gone = ChannelId::new(1_479_671_302_387_081_173);
    let api = thread_api(Create::Refused).await;
    let (executor, logger) = serve(&api).await;
    let spare = (2, Some("fallback8117"));
    let (store, _, claimed, routine_id) =
        routine_claim_with(&fixture, false, Some(gone), spare).await;
    let run = claimed.run_id.clone();
    let start = executor.start_agent_run(&store, claimed, prompt(), None, None, None, None, false);
    let failed = start.await.unwrap();
    assert_eq!(failed.status, "failed", "{failed:?}");
    let logged = logger.log_run_outcome(&store, &failed).await;
    let alerted = logger.alert_consecutive_failures(&store, &failed, 1).await;
    assert_eq!(logged.status, "ok", "{logged:?}");
    assert_eq!(alerted.status, "ok", "{alerted:?}");
    assert_eq!(notices(&fixture, &routine_id).await, [primary(), primary()]);
    let ended = ("failed".to_string(), 0, unavailable());
    assert_eq!(run_state(&fixture, &run).await, ended);
    let refused = (
        Some("refused".to_string()),
        None,
        Some(gone.get().to_string()),
    );
    assert_eq!(thread_outcome(&fixture, &run).await, refused);
    assert_eq!(api.creates.load(Ordering::SeqCst), 1);

    // Control: a create Discord answers starts the run on that thread and saves it.
    fixture.discord.unname_channel(THREAD.get());
    fixture.discord.add_thread(THREAD.get(), PRIMARY.get());
    let api = thread_api(Create::Made).await;
    let (executor, _) = serve(&api).await;
    let (store, _, claimed, _) = routine_claim(&fixture, false, None, 0).await;
    let run = claimed.run_id.clone();
    let start = executor.start_agent_run(&store, claimed, prompt(), None, None, None, None, false);
    let started = start.await.unwrap();
    assert_eq!(started.status, "running", "{started:?}");
    let saved = Some(THREAD.get().to_string());
    assert_eq!(thread_outcome(&fixture, &run).await, (None, None, saved));
    assert_eq!(api.creates.load(Ordering::SeqCst), 1);
    assert!(turn_active(&fixture, THREAD).await && !turn_active(&fixture, PRIMARY).await);
    std::fs::write(fixture.stubs.join("answer"), "thread-answer-8117").unwrap();
    std::fs::write(fixture.stubs.join("release"), "").unwrap();
    turn_ended(&fixture, THREAD).await;
    assert_eq!(channel_state(&fixture, PRIMARY).await, before);
    end_run(&fixture, &run).await;

    // Control: a create that never reached Discord made nothing, so the run waits to try again.
    let api = thread_api(Create::Offline).await;
    let (executor, _) = serve(&api).await;
    let (store, _, claimed, _) = routine_claim(&fixture, false, None, 0).await;
    let start = executor.start_agent_run(&store, claimed, prompt(), None, None, None, None, false);
    let deferred = start.await.unwrap();
    assert_eq!(deferred.status, "deferred", "{deferred:?}");
    assert_eq!(
        deferred.result_json.unwrap()["deferred_reason"],
        "thread_unavailable"
    );
    fixture.db.drop().await;
}

/// A saved thread that is gone or shut moves to a new one, pinned before the provider starts; one
/// only unreachable now stays. A move that is not saved ends the run with no provider started.
#[tokio::test]
async fn unusable_result_thread_moves_its_pin_pg() {
    if !api_child(&format!(
        "{TEST}thread_tests::unusable_result_thread_moves_its_pin_pg"
    )) {
        return;
    }
    let fixture = fixture().await;
    fixture.discord.unname_channel(THREAD.get());
    fixture.discord.add_thread(THREAD.get(), PRIMARY.get());
    let old = ChannelId::new(1_479_671_302_387_081_174);
    let start = |api: &ThreadApi| {
        let (http, shared, pool) = (
            api.http.clone(),
            fixture.shared.clone(),
            Arc::new(fixture.pool.clone()),
        );
        let fixture = &fixture;
        async move {
            let registry = Arc::new(HealthRegistry::new());
            registry.register("claude".to_string(), shared).await;
            registry.register_http("claude".to_string(), http).await;
            let executor = build_routine_agent_executor(pool, Some(registry), 60)
                .with_headless_fresh_agents(true);
            let spare = (2, Some("fallback8117"));
            let (store, _, claimed, _) = routine_claim_with(fixture, false, Some(old), spare).await;
            let run = claimed.run_id.clone();
            let prompt = "nightly report".to_string();
            let start =
                executor.start_agent_run(&store, claimed, prompt, None, None, None, None, false);
            let started = start.await.unwrap();
            let polled = executor.poll_agent_runs(&store, 10, false).await.unwrap();
            assert!(polled.is_empty(), "{polled:?}");
            (run, started)
        }
    };
    let pin = |thread: ChannelId| Some(thread.get().to_string());

    for read in ["429 Too Many Requests", "503 Service Unavailable"] {
        let api = thread_api_reading(Create::Made, read).await;
        let (run, waiting) = start(&api).await;
        assert_eq!(waiting.status, "deferred", "{read} {waiting:?}");
        assert_eq!(api.creates.load(Ordering::SeqCst), 0, "{read}");
        let (failure, _, saved) = thread_outcome(&fixture, &run).await;
        assert_eq!((failure, saved), (None, pin(old)), "{read}");
        assert!(nothing_ran(&fixture, &[PRIMARY, THREAD]), "{read}");
        end_run(&fixture, &run).await;
    }

    for read in ["404 Not Found", "403 Forbidden"] {
        let api = thread_api_reading(Create::Made, read).await;
        let (run, started) = start(&api).await;
        assert_eq!(started.status, "running", "{read} {started:?}");
        assert_eq!(api.creates.load(Ordering::SeqCst), 1, "{read}");
        let moved = (None, None, pin(THREAD));
        assert_eq!(thread_outcome(&fixture, &run).await, moved, "{read}");
        let log: Option<String> =
            sqlx::query_scalar("SELECT discord_log_status FROM routine_runs WHERE id = $1")
                .bind(&run)
                .fetch_one(&fixture.pool)
                .await
                .unwrap();
        assert_ne!(log.as_deref(), Some("failed"), "{read}");
        assert!(turn_active(&fixture, THREAD).await && !turn_active(&fixture, PRIMARY).await);
        turn_ended(&fixture, THREAD).await;
        end_run(&fixture, &run).await;
        std::fs::remove_file(fixture.stubs.join("spawned")).unwrap();
        let clear = crate::services::discord::inflight::clear_inflight_state;
        assert!(clear(&ProviderKind::Claude, THREAD.get()));
    }

    // The store fails the save, or saves nothing; the claim's own pin is not refused.
    for refuse in ["RAISE EXCEPTION 'pin store down';", "RETURN NULL;"] {
        let trigger = format!(
            "CREATE OR REPLACE FUNCTION refuse_pin() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                 IF OLD.run_spec ->> 'discord_thread_id' <> NEW.run_spec ->> 'discord_thread_id'
                 THEN {refuse} END IF;
                 RETURN NEW;
             END $$;
             CREATE OR REPLACE TRIGGER refuse_pin BEFORE UPDATE ON routine_runs
             FOR EACH ROW EXECUTE FUNCTION refuse_pin()"
        );
        sqlx::raw_sql(sqlx::AssertSqlSafe(trigger))
            .execute(&fixture.pool)
            .await
            .unwrap();
        let api = thread_api_reading(Create::Made, "404 Not Found").await;
        let (run, failed) = start(&api).await;
        assert_eq!(failed.status, "failed", "{refuse} {failed:?}");
        let error = failed.error.unwrap();
        assert!(error.contains(&THREAD.get().to_string()), "{error}");
        assert_eq!(api.creates.load(Ordering::SeqCst), 1, "{refuse}");
        let unsaved = (Some("create_unconfirmed".to_string()), None, pin(old));
        assert_eq!(thread_outcome(&fixture, &run).await, unsaved, "{refuse}");
        assert!(nothing_ran(&fixture, &[PRIMARY, THREAD]), "{refuse}");
    }
    fixture.db.drop().await;
}

/// Ends a run the case is done with, so the next claim is its own.
async fn end_run(fixture: &Fixture, run: &str) {
    sqlx::query("UPDATE routine_runs SET status = 'failed' WHERE id = $1")
        .bind(run)
        .execute(&fixture.pool)
        .await
        .unwrap();
}
