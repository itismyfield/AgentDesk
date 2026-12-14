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
    let writer = crate::services::tui_o::cutover::test_override::force_candidates(&[]);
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
    drop(writer);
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
    let writer = crate::services::tui_o::cutover::test_override::force_candidates(&[]);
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
    drop(writer);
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

/// A start under a key of its own leaves what the thread's host was judged to be, refused or run.
#[tokio::test]
async fn a_start_under_its_own_key_keeps_the_threads_recorded_host_pg() {
    use crate::config::session_hosts::force_for_test as force_hosts;
    use crate::services::session_host::surface_policy::{Relation, force_relation_for_test};
    use crate::services::session_host::thread_host;
    if !api_child(&format!(
        "{TEST}thread_tests::a_start_under_its_own_key_keeps_the_threads_recorded_host_pg"
    )) {
        return;
    }
    let fixture = fixture().await;
    let parent = PRIMARY.get();
    let _hosts = force_hosts(Some("mac-mini"), &[(parent, "mac-mini")]);
    let _child = force_relation_for_test(THREAD.get(), Relation::Child { parent });
    let herdr = || {
        let thread = THREAD.get();
        let current = thread_host::current_execution_cached(thread);
        let current = matches!(current, thread_host::Execution::Herdr(_));
        let next = thread_host::next_is_herdr(thread);
        [current, next, thread_host::runs_herdr(thread)]
    };
    thread_host::record_judged(THREAD.get(), Some(true));
    assert_eq!(herdr(), [true; 3], "the person's turn on this thread");

    // The run's own key carries a row nobody can read, so the start is refused.
    let provider = &ProviderKind::Claude;
    let key = channel_key(&fixture.shared, &provider.build_tmux_session_name(LABEL));
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, status, identity_kind, discord_token_hash,
                               channel_id, hosted_execution)
         VALUES ($1, 'claude', 'idle', 'scheduled_snapshot', $2, $3, '{\"schema\": 99}')",
    )
    .bind(&key)
    .bind(&fixture.shared.token_hash)
    .bind(THREAD.get().to_string())
    .execute(&fixture.pool)
    .await
    .unwrap();
    let run = || start(&fixture, THREAD, "thread-agent", routine(None), Some(LABEL));
    assert!(
        run()
            .await
            .is_err_and(|error| error.contains("InvalidTarget"))
    );
    assert!(nothing_ran(&fixture, &[THREAD]));
    assert_eq!(herdr(), [true; 3], "after a refused start");

    sqlx::query("DELETE FROM sessions WHERE session_key = $1")
        .bind(&key)
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(run().await, Ok(()));
    assert!(turn_active(&fixture, THREAD).await);
    assert_eq!(herdr(), [true; 3], "while the run holds the thread");
    turn_ended(&fixture, THREAD).await;
    assert_eq!(herdr(), [true; 3], "after the run");
    fixture.db.drop().await;
}

mod routine_result_process_tests {
    use super::*;
    use crate::domain::bot_role::UtilityBotRole;
    use crate::server::outbox_worker::drain_message_outbox_once;
    use crate::services::agent_protocol::RuntimeHandoffKind::{
        self, ClaudeTui, CodexTui, ProcessBackend,
    };
    use crate::services::discord::health::routine_ports::build_routine_discord_logger;
    use crate::services::provider::ProviderKind::{Claude, Codex};
    use crate::services::routines::RoutineLifecycleEvent;
    use crate::services::tui_o::{
        channel_policy::{Adoption, Candidate},
        cutover,
    };
    use poise::serenity_prelude::{Channel, MessageId};

    const ANSWER: &str = "routine result delivered to its selected thread";
    const PROCESS_SESSION: &str = "81170000-0000-4000-8000-000000000001";

    #[derive(Clone, Copy)]
    enum ThreadOrder {
        MessageBeforeRun,
        RunBeforeMessage,
        CreateAtRun,
    }

    fn test_child(name: &str) -> bool {
        api_child(&format!(
            "{TEST}thread_tests::routine_result_process_tests::{name}"
        ))
    }

    fn thread_lookup(fixture: &Fixture) -> cutover::test_override::LookupsGuard {
        let guard = cutover::test_override::force_channel_lookups();
        let http = fixture
            .shared
            .http
            .cached_serenity_ctx
            .get()
            .unwrap()
            .http
            .clone();
        cutover::install_channel_lookup(
            fixture.shared.provider.as_str(),
            Arc::new(move |channel| {
                let http = http.clone();
                Box::pin(async move {
                    let channel = ChannelId::new(channel)
                        .to_channel(&http)
                        .await
                        .map_err(|error| error.to_string())?;
                    Ok(match channel {
                        Channel::Guild(channel) => Some(channel),
                        _ => None,
                    })
                })
            }),
        );
        guard
    }

    async fn thread_creation(fixture: &Fixture) -> (Recorder, Arc<HealthRegistry>) {
        let mock = Recorder::start_with_status(Arc::new(|method, uri| {
            let created = method == axum::http::Method::POST
                && uri.path() == format!("/api/v10/channels/{}/threads", PRIMARY.get());
            created.then(|| {
                let thread = json!({
                    "id": THREAD.get().to_string(), "parent_id": PRIMARY.get().to_string(),
                    "type": 11, "name": "routine", "guild_id": "940487400000009"
                });
                (axum::http::StatusCode::CREATED, thread)
            })
        }))
        .await;
        let registry = Arc::new(HealthRegistry::new());
        let provider = fixture.shared.provider.as_str();
        registry
            .register(provider.to_owned(), fixture.shared.clone())
            .await;
        registry
            .register_http(provider.to_owned(), mock.http.clone())
            .await;
        (mock, registry)
    }

    /// What O made of the result thread before the run starts, or while it runs.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Taken {
        Undecided,
        Committed,
        Fenced,
        Parked,
        WhileRunning,
    }

    fn result_thread() -> Candidate {
        let boot = cutover::boot_snapshot().unwrap();
        boot.child(THREAD.get()).unwrap().unwrap().candidate
    }

    /// Brings the thread there and returns the adoption the run must leave it at.
    fn take_thread(fixture: &Fixture, taken: Taken) -> Adoption {
        use crate::services::tui_o::channel_policy::LegacyRun;
        use crate::services::tui_o::shadow::{ShadowProvider, binding_reader::source_id_for};
        use crate::services::tui_o::writer::binding::{BindingEvent, BindingRecord};
        let source = fixture._root.path().join("person.jsonl");
        std::fs::write(&source, "{}\n").unwrap();
        let source = source_id_for("person", &source).unwrap();
        match taken {
            Taken::Undecided => {}
            Taken::Committed | Taken::WhileRunning => {
                assert!(result_thread().confirm_store_for_test());
            }
            Taken::Fenced => {
                let dir = fixture._root.path().join("runtime/claude_thread_resumes");
                std::fs::create_dir_all(&dir).unwrap();
                let resumes = json!([{"parent": PRIMARY.get(), "tmux": "person", "offset": 0,
                    "sha256": "", "source": source}]);
                let file = dir.join(format!("{}.json", THREAD.get()));
                std::fs::write(file, resumes.to_string()).unwrap();
            }
            Taken::Parked => {
                let binding = BindingEvent {
                    seq: 2,
                    channel_id: THREAD.get(),
                    provider: ShadowProvider::Claude,
                    tmux_session: "person".into(),
                    execution_nonce: "person".into(),
                    record: BindingRecord::Resolved {
                        resolves_seq: 1,
                        source,
                    },
                    committed_at: chrono::Utc::now(),
                };
                let run = LegacyRun {
                    binding,
                    turn: None,
                    observed_end: 0,
                    delivery: None,
                };
                assert!(result_thread().release_child_run_for_test(THREAD.get(), run));
            }
        }
        result_thread().peek()
    }

    fn assert_deferred(kind: RuntimeHandoffKind) {
        let boot = cutover::boot_snapshot().expect("writer selection");
        let child = boot
            .child(THREAD.get())
            .expect("recorded child")
            .expect("verified child");
        assert_eq!(boot.writer_policy_channel(THREAD.get()), PRIMARY.get());
        assert_eq!(boot.kind(THREAD.get()), Some(kind));
        assert!(child.candidate.late_adopt_origin());
        assert_eq!(child.candidate.peek(), Adoption::Deferred);
    }

    async fn publish_process(fixture: &Fixture, kind: RuntimeHandoffKind, order: ThreadOrder) {
        publish_process_on(fixture, Some(kind), order, Taken::Undecided, None).await;
    }

    /// Runs the routine to its delivered answer and returns the row it ran under.
    async fn publish_process_on(
        fixture: &Fixture,
        kind: Option<RuntimeHandoffKind>,
        order: ThreadOrder,
        taken: Taken,
        pending: Option<&serenity::Message>,
    ) -> crate::services::discord::inflight::InflightTurnState {
        let api = real_api(fixture).await;
        let http = fixture
            .shared
            .http
            .cached_serenity_ctx
            .get()
            .unwrap()
            .http
            .clone();
        fixture
            .registry
            .set_utility_bot_http_for_tests(UtilityBotRole::Notify, http)
            .await;
        fixture.discord.unname_channel(THREAD.get());
        fixture.discord.add_thread(THREAD.get(), PRIMARY.get());
        let _lookups = thread_lookup(fixture);
        let (creator, creation_registry) = thread_creation(fixture).await;
        let pool = Arc::new(fixture.pool.clone());
        let (store, routine) = attach_routine(fixture, false, None, (0, None)).await;

        if !matches!(order, ThreadOrder::CreateAtRun) {
            let logger =
                build_routine_discord_logger(pool.clone(), Some(creation_registry.clone()));
            let attached = logger
                .log_routine_event_by_id(&store, &routine.id, RoutineLifecycleEvent::Attached)
                .await;
            assert_eq!(attached.status, "ok", "{attached:?}");
        }
        if let Some(kind) = kind.filter(|_| matches!(order, ThreadOrder::MessageBeforeRun)) {
            // The message event uses this checked child recorder before filtering bot messages.
            assert!(
                cutover::record_thread_child_by_id(THREAD.get(), PRIMARY.get())
                    .await
                    .unwrap()
            );
            assert_deferred(kind);
        }
        let mut adoption = Adoption::Deferred;
        if !matches!(taken, Taken::Undecided | Taken::WhileRunning) {
            adoption = take_thread(fixture, taken);
        }
        let claimed = store
            .claim_run_now(&routine.id)
            .await
            .unwrap()
            .expect("run-now claim");
        let run = claimed.run_id.clone();
        let registry = if matches!(order, ThreadOrder::CreateAtRun) {
            creation_registry
        } else {
            fixture.registry.clone()
        };
        let executor = build_routine_agent_executor(pool.clone(), Some(registry), 60)
            .with_headless_fresh_agents(true);
        let launched = executor
            .start_agent_run(
                &store,
                claimed,
                "nightly report".to_string(),
                None,
                None,
                None,
                None,
                false,
            )
            .await
            .unwrap();
        assert_eq!(launched.status, "running", "{launched:?}");
        let result = launched.result_json.unwrap();
        let provider = &fixture.shared.provider;
        assert_eq!(result["provider"], provider.as_str(), "{result}");
        assert_eq!(result["execution_mode"], "process", "{result}");
        assert_eq!(
            result["discord_thread_id"],
            THREAD.get().to_string(),
            "{result}"
        );
        let creates = creator.take();
        assert_eq!(
            creates
                .iter()
                .filter(|call| call.starts_with("POST ") && call.contains("/threads "))
                .count(),
            1
        );
        match (kind, taken) {
            (Some(kind), Taken::Undecided) => assert_deferred(kind),
            (Some(_), Taken::WhileRunning) => adoption = take_thread(fixture, taken),
            _ => {}
        }
        let before = load_inflight_state_read_only(provider, THREAD.get())
            .expect("routine producer held open");
        assert_eq!(
            before.born_generation,
            fixture.shared.restart.current_generation
        );
        assert!(before.tmux_session_name.is_none() && before.input_fifo_path.is_none());
        assert!(
            fixture
                .discord
                .delivered_texts()
                .iter()
                .all(|text| !text.contains(ANSWER))
        );

        if let Some(message) = pending {
            fixture
                .shared
                .restart
                .restart_pending
                .store(true, Ordering::Relaxed);
            send_live(fixture, message.clone()).await;
            let (queued, _) =
                crate::services::turn_orchestrator::load_channel_pending_queue_for_tests(
                    &Claude,
                    &fixture.shared.token_hash,
                    THREAD,
                );
            assert_eq!(
                queued
                    .iter()
                    .map(|item| item.message_id)
                    .collect::<Vec<_>>(),
                [message.id]
            );
            assert_eq!(
                load_inflight_state_read_only(provider, THREAD.get())
                    .unwrap()
                    .turn_nonce,
                before.turn_nonce,
            );
        }
        std::fs::write(fixture.stubs.join("answer"), ANSWER).unwrap();
        std::fs::write(fixture.stubs.join("release"), "").unwrap();
        let outbox = async {
            loop {
                let row: Option<(i64, String)> = sqlx::query_as(
                "SELECT id, target FROM message_outbox WHERE source='headless_turn' AND content LIKE $1",
            )
            .bind(format!("%{ANSWER}%"))
            .fetch_optional(pool.as_ref()).await.unwrap();
                if row.is_some() {
                    break row;
                }
                if !turn_active(fixture, THREAD).await
                    && fixture
                        .shared
                        .restart
                        .finalizing_turns
                        .load(std::sync::atomic::Ordering::Relaxed)
                        == 0
                {
                    break None;
                }
                tokio::task::yield_now().await;
            }
        };
        let (id, target) = await_within(outbox, WAIT_CAP)
            .await
            .expect("terminal process answer reached the delivery outbox");
        assert_eq!(target, format!("channel:{}", THREAD.get()));
        assert!(
            drain_message_outbox_once(&pool, &fixture.registry, "routine-result-worker").await > 0
        );
        turn_ended(fixture, THREAD).await;
        let sent: bool = sqlx::query_scalar(
            "SELECT status='sent' AND sent_at IS NOT NULL FROM message_outbox WHERE id=$1",
        )
        .bind(id)
        .fetch_one(pool.as_ref())
        .await
        .unwrap();
        assert!(sent, "wire delivery must acknowledge the outbox");
        let texts = fixture.discord.delivered_texts();
        assert_eq!(
            texts.iter().filter(|text| text.contains(ANSWER)).count(),
            1,
            "{texts:?}"
        );
        if kind.is_some() {
            assert_eq!(before.runtime_kind, Some(ProcessBackend));
        }
        assert!(before.headless_process_start);
        assert!(load_inflight_state_read_only(provider, THREAD.get()).is_none());
        assert_eq!(
            std::fs::read_to_string(fixture.stubs.join("spawned"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        let ended = executor.poll_agent_runs(&store, 10, false).await.unwrap();
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(
            (ended[0].run_id.as_str(), ended[0].status.as_str()),
            (run.as_str(), "succeeded")
        );
        if kind.is_some() {
            assert_eq!(result_thread().peek(), adoption, "{taken:?}");
        }
        api.abort();
        before
    }

    /// Whatever O decided about the thread, a run's answer reaches it once and O's decision stays.
    #[tokio::test]
    async fn routine_process_on_an_adopted_thread_posts_pg() {
        if !test_child("routine_process_on_an_adopted_thread_posts_pg") {
            return;
        }
        for taken in [
            Taken::Committed,
            Taken::Fenced,
            Taken::Parked,
            Taken::WhileRunning,
        ] {
            let _boot = cutover::test_override::force_candidates(&[(PRIMARY.get(), ClaudeTui)]);
            let fixture = fixture_for(Claude, true).await;
            publish_process_on(
                &fixture,
                Some(ClaudeTui),
                ThreadOrder::MessageBeforeRun,
                taken,
                None,
            )
            .await;
            fixture.db.drop().await;
        }
    }

    /// A person's session on the result thread is, after a run, what it was before; the answer is
    /// part of their conversation. The session has a folder of its own, or takes the workspace.
    #[tokio::test]
    async fn routine_process_leaves_the_human_session_pg() {
        if !test_child("routine_process_leaves_the_human_session_pg") {
            return;
        }
        use crate::db::session_transcripts::fetch_recent_channel_prompt_context;
        let thread = THREAD.get().to_string();
        let retry = format!("session_retry_context:{thread}");
        for (selected, own_folder) in [(true, true), (true, false), (false, true)] {
            let parents = [(PRIMARY.get(), ClaudeTui)];
            let writer =
                cutover::test_override::force_candidates(if selected { &parents } else { &[] });
            let fixture = fixture_for(Claude, true).await;
            let folder = tempfile::tempdir().unwrap();
            {
                let mut core = fixture.shared.core.lock().await;
                let session = core.sessions.get_mut(&THREAD).unwrap();
                session.current_path = own_folder.then(|| folder.path().display().to_string());
                session.pending_uploads.push("a person's upload".into());
            }
            sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, 'a person retries')")
                .bind(&retry)
                .execute(&fixture.pool)
                .await
                .unwrap();
            let actor = fixture.shared.mailbox(THREAD);
            let before = channel_state(&fixture, THREAD).await;
            let rows = session_rows(&fixture, THREAD).await;

            let (order, taken) = (ThreadOrder::MessageBeforeRun, Taken::Undecided);
            let row =
                publish_process_on(&fixture, selected.then_some(ClaudeTui), order, taken, None)
                    .await;
            // It ran under a key of its own, pinned to the thread, in the person's folder.
            let (pin, key) = (&row.routine_presentation, row.session_key.as_deref());
            assert!(pin.isolated_run() && !pin.out_of_conversation());
            assert_eq!(pin.process_thread.is_some(), selected);
            let tmux = Claude.build_tmux_session_name("thread-agent");
            assert_ne!(key, Some(channel_key(&fixture.shared, &tmux).as_str()));
            assert_eq!(row.session_id, None);
            let starts = STARTS_RESOLVED.lock().unwrap().clone();
            let start = starts.iter().rev().find(|(at, _)| *at == THREAD.get());
            let start = &start.unwrap().1;
            let used = match own_folder {
                true => folder.path(),
                false => fixture._workdir.path(),
            };
            let used = used.canonicalize().unwrap().display().to_string();
            assert!(start.contains(&used), "{used}: {start}");

            assert_eq!(channel_state(&fixture, THREAD).await, before);
            assert_eq!(session_rows(&fixture, THREAD).await, rows);
            let kept: Option<String> =
                sqlx::query_scalar("SELECT value FROM kv_meta WHERE key = $1")
                    .bind(&retry)
                    .fetch_optional(&fixture.pool)
                    .await
                    .unwrap();
            assert_eq!(kept.as_deref(), Some("a person retries"));
            let talk = fetch_recent_channel_prompt_context(&fixture.pool, &thread, 10).await;
            let (talk, _) = talk.unwrap();
            assert_eq!(talk.len(), 1, "{talk:?}");
            assert!(talk[0].assistant_message.contains(ANSWER), "{talk:?}");
            // The thread's mailbox retires with its run, as before; only a silent run keeps one.
            let retired = async {
                let current = || fixture.shared.mailbox_peek(THREAD);
                while current().is_some_and(|now| now.same_actor(&actor)) {
                    tokio::task::yield_now().await;
                }
            };
            await_within(retired, WAIT_CAP).await;
            drop(writer);
            fixture.db.drop().await;
        }
    }

    #[tokio::test]
    async fn mismatched_result_thread_cannot_start_process_pg() {
        use crate::services::discord::router::HeadlessTurnStartError;
        if !test_child("mismatched_result_thread_cannot_start_process_pg") {
            return;
        }
        let writer = cutover::test_override::force_candidates(&[]);
        let fixture = fixture_for(Claude, true).await;
        fixture.discord.unname_channel(THREAD.get());
        fixture.discord.add_thread(THREAD.get(), PRIMARY.get());
        let (store, _, claimed, routine_id) = routine_claim(&fixture, false, Some(THREAD), 0).await;
        let reservation = reserve_headless_agent_turn(THREAD);
        let result = json!({
            "provider": "claude", "execution_mode": "process", "channel_id": THREAD.to_string(),
            "discord_thread_id": THREAD.to_string(), "parent_channel_id": PRIMARY.to_string()
        });
        let mut metadata = routine(None);
        metadata["routine_id"] = json!(routine_id);
        metadata["routine_run_id"] = json!(claimed.run_id);
        metadata["discord_thread_id"] = json!(THREAD.to_string());
        metadata["parent_channel_id"] = json!(PRIMARY.to_string());
        let before = channel_state(&fixture, THREAD).await;
        let rows = session_rows(&fixture, THREAD).await;
        let start = |metadata: Value| {
            start_reserved_headless_agent_turn_with_owner_channel(
                &fixture.registry,
                PRIMARY,
                THREAD,
                Claude,
                "nightly report".into(),
                Some("routine".into()),
                Some(metadata),
                Some("thread-agent".into()),
                Some(LABEL.into()),
                reservation.clone(),
            )
        };
        for fault in [
            "child", "parent", "run", "turn", "provider", "discord", "read",
        ] {
            let mut wire = metadata.clone();
            let mut recorded = result.clone();
            match fault {
                "child" => wire["discord_thread_id"] = json!(PRIMARY.to_string()),
                "parent" => wire["parent_channel_id"] = json!((PRIMARY.get() + 50).to_string()),
                "run" => wire["routine_run_id"] = json!("missing"),
                "provider" => recorded["provider"] = json!("codex"),
                "discord" => fixture.discord.fail_channel(THREAD.get()),
                _ => {}
            }
            let turn = if fault == "turn" {
                "prior-attempt"
            } else {
                reservation.turn_id()
            };
            assert!(
                store
                    .mark_agent_turn_started(
                        &claimed.run_id,
                        turn,
                        Some(recorded),
                        "agent8117",
                        "initial"
                    )
                    .await
                    .unwrap()
            );
            if fault == "read" {
                sqlx::query("ALTER TABLE routine_runs RENAME TO unavailable_routine_runs")
                    .execute(&fixture.pool)
                    .await
                    .unwrap();
            }
            let refused = start(wire).await;
            if fault == "read" {
                sqlx::query("ALTER TABLE unavailable_routine_runs RENAME TO routine_runs")
                    .execute(&fixture.pool)
                    .await
                    .unwrap();
                assert!(
                    matches!(&refused, Err(HeadlessTurnStartError::Internal(detail)) if detail.contains("routine_runs")),
                    "{fault}: {refused:?}"
                );
            } else {
                assert!(
                    matches!(&refused, Err(HeadlessTurnStartError::Conflict(detail)) if detail == "routine result thread output is held"),
                    "{fault}: {refused:?}"
                );
            }
            fixture.discord.heal_channel(THREAD.get());
            assert!(nothing_ran(&fixture, &[PRIMARY, THREAD]));
            assert_eq!(channel_state(&fixture, THREAD).await, before, "{fault}");
            assert_eq!(session_rows(&fixture, THREAD).await, rows, "{fault}");
            assert!(fixture.discord.delivered_texts().is_empty(), "{fault}");
        }
        drop(writer);
        fixture.db.drop().await;
    }

    #[inline(never)]
    fn live_event<'a>(
        ctx: &'a serenity::Context,
        event: &'a serenity::FullEvent,
        data: &'a crate::services::discord::Data,
    ) -> impl std::future::Future<Output = Result<(), crate::services::discord::Error>> + 'a {
        Box::pin(crate::services::discord::router::handle_event(
            ctx, event, data,
        ))
    }

    async fn send_live(fixture: &Fixture, new_message: serenity::Message) {
        let (ctx, data, event) = (
            fixture
                .shared
                .http
                .cached_serenity_ctx
                .get()
                .unwrap()
                .clone(),
            crate::services::discord::Data {
                shared: fixture.shared.clone(),
                token: "test-token".into(),
                provider: Claude,
            },
            serenity::FullEvent::Message { new_message },
        );
        let task = tokio::spawn(async move { live_event(&ctx, &event, &data).await });
        await_within(task, WAIT_CAP).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn unselected_result_thread_preserves_and_answers_original_pg() {
        use crate::services::discord::router::message_handler::{
            hold_input_effect_for_tests,
            provider_dispatch::{COUNTED_DISPATCHES, INPUT_PROMPT_PROBE, input_result},
        };
        use crate::services::discord::tui_prompt_relay::relay_e2e::discord_mock::{
            USER_ID, user_message,
        };
        if !test_child("unselected_result_thread_preserves_and_answers_original_pg") {
            return;
        }
        const HUMAN_SESSION: &str = "81170000-0000-4000-8000-000000000003";
        const QUESTION: &str = "What needs follow-up in this routine?";
        const REPLY: &str = "Follow-up from the human turn";
        let writer = cutover::test_override::force_candidates(&[]);
        for resume in [None, Some(HUMAN_SESSION)] {
            let fixture = fixture_for(Claude, true).await;
            let ready = &fixture.shared.restart;
            ready.reconcile_done.store(true, Ordering::Relaxed);
            {
                let mut settings = fixture.shared.settings.write().await;
                settings.owner_user_id = Some(USER_ID);
                settings.allow_all_users = true;
                settings.allowed_channel_ids = vec![PRIMARY.get(), THREAD.get()];
            }
            fixture
                .discord
                .park_first_placeholder
                .store(false, Ordering::Relaxed);
            {
                let mut core = fixture.shared.core.lock().await;
                let session = core.sessions.get_mut(&THREAD).unwrap();
                session.session_id = resume.map(str::to_owned);
                session.cleared = false;
            }
            sqlx::query("UPDATE sessions SET claude_session_id = $1 WHERE channel_id = $2")
                .bind(resume)
                .bind(THREAD.to_string())
                .execute(&fixture.pool)
                .await
                .unwrap();

            let id = u64::try_from(chrono::Utc::now().timestamp_millis() - 1_420_070_400_000)
                .unwrap()
                << 22;
            let mut message = user_message(id, QUESTION);
            message.channel_id = THREAD;
            message.guild_id = Some(serenity::GuildId::new(940487400000009));
            let row = publish_process_on(
                &fixture,
                None,
                ThreadOrder::RunBeforeMessage,
                Taken::Undecided,
                resume.map(|_| &message),
            )
            .await;
            assert!(row.routine_presentation.isolated_run());
            assert!(row.routine_presentation.process_thread.is_none());
            let api = real_api(&fixture).await;
            let ctx = fixture.shared.http.cached_serenity_ctx.get().unwrap();
            if resume.is_none() {
                let replied_to = MessageId::new(id - (1 << 22));
                fixture.discord.seed_message(replied_to.get(), ANSWER);
                message.kind = serenity::model::channel::MessageType::InlineReply;
                message.message_reference =
                    Some(serenity::MessageReference::from((THREAD, replied_to)));
                message.referenced_message = Some(Box::new(
                    THREAD.message(&ctx.http, replied_to).await.unwrap(),
                ));
            }
            let answer = input_result::set_result(THREAD.get(), REPLY.into());
            let (capture, submitted) = tokio::sync::oneshot::channel();
            *INPUT_PROMPT_PROBE.lock().unwrap() = Some((THREAD.get(), capture));
            *COUNTED_DISPATCHES.lock().unwrap() = Some((THREAD.get(), 0));
            let (entered, release) = hold_input_effect_for_tests(THREAD.get());
            if resume.is_some() {
                ready.restart_pending.store(false, Ordering::Relaxed);
                let deps = crate::services::discord::router::IntakeDeps {
                    http: &ctx.http,
                    cache: Some(&ctx.cache),
                    ctx_for_chained_dispatch: Some(ctx),
                    shared: &fixture.shared,
                    token: "test-token",
                };
                let kickoff =
                    crate::services::discord::queue_dispatch::kickoff::kickoff_idle_queue_channel;
                await_within(kickoff(&deps, &Claude, THREAD), WAIT_CAP).await;
            } else {
                send_live(&fixture, message.clone()).await;
            }
            await_within(entered, WAIT_CAP).await.unwrap();
            let prompt = await_within(submitted, WAIT_CAP).await.unwrap();
            assert_eq!(prompt.session_id.as_deref(), resume);
            assert_ne!(prompt.session_id.as_deref(), Some(PROCESS_SESSION));
            assert!(prompt.prompt.contains(QUESTION), "{}", prompt.prompt);
            if resume.is_none() {
                assert!(
                    prompt.prompt.contains(&format!("어시스턴트:\n{ANSWER}")),
                    "{}",
                    prompt.prompt
                );
                assert!(
                    prompt.prompt.contains("[Reply context"),
                    "{}",
                    prompt.prompt
                );
            }
            let active = load_inflight_state_read_only(&Claude, THREAD.get()).unwrap();
            assert_eq!(active.user_msg_id, message.id.get());
            release.send(()).unwrap();
            turn_ended(&fixture, THREAD).await;
            send_live(&fixture, message).await;
            assert_eq!(
                COUNTED_DISPATCHES.lock().unwrap().take(),
                Some((THREAD.get(), 1))
            );
            let texts = fixture.discord.delivered_texts();
            assert_eq!(
                texts.iter().filter(|text| text.contains(REPLY)).count(),
                1,
                "{texts:?}"
            );
            assert_eq!(
                texts.iter().filter(|text| text.contains(ANSWER)).count(),
                1,
                "{texts:?}"
            );
            let notices: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM message_outbox WHERE source = 'retained_input_notice'",
            )
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
            assert_eq!(notices, 0);
            let mailbox = crate::services::discord::mailbox_snapshot(&fixture.shared, THREAD).await;
            assert!(mailbox.intervention_queue.is_empty());
            drop(answer);
            api.abort();
            fixture.db.drop().await;
        }
        drop(writer);
    }

    #[tokio::test]
    async fn routine_process_claude_publishes_selected_thread_pg() {
        if !test_child("routine_process_claude_publishes_selected_thread_pg") {
            return;
        }
        let _boot = cutover::test_override::force_candidates(&[(PRIMARY.get(), ClaudeTui)]);
        let fixture = fixture_for(Claude, true).await;
        publish_process(&fixture, ClaudeTui, ThreadOrder::MessageBeforeRun).await;
        fixture.db.drop().await;
    }

    #[tokio::test]
    async fn routine_process_codex_publishes_selected_thread_pg() {
        if !test_child("routine_process_codex_publishes_selected_thread_pg") {
            return;
        }
        let _boot = cutover::test_override::force_candidates(&[(PRIMARY.get(), CodexTui)]);
        let fixture = fixture_for(Codex, true).await;
        publish_process(&fixture, CodexTui, ThreadOrder::MessageBeforeRun).await;
        fixture.db.drop().await;
    }

    #[tokio::test]
    async fn routine_process_records_thread_before_message_event_pg() {
        if !test_child("routine_process_records_thread_before_message_event_pg") {
            return;
        }
        for order in [ThreadOrder::RunBeforeMessage, ThreadOrder::CreateAtRun] {
            let _boot = cutover::test_override::force_candidates(&[(PRIMARY.get(), ClaudeTui)]);
            let fixture = fixture_for(Claude, true).await;
            publish_process(&fixture, ClaudeTui, order).await;
            assert!(
                !cutover::record_thread_child_by_id(THREAD.get(), PRIMARY.get())
                    .await
                    .unwrap()
            );
            assert_deferred(ClaudeTui);
            fixture.db.drop().await;
        }
    }

    async fn reply_selection(
        fixture: &Fixture,
        native: &str,
        tmux: &str,
    ) -> (Option<String>, &'static str) {
        use crate::services::discord::router::message_handler::intake_turn::session_preparation::{
            Restore, restore,
        };
        use crate::services::platform::tmux::PaneLiveness;
        let _gone = crate::services::tmux_diagnostics::PaneLivenessOverrideGuard::set(
            tmux,
            PaneLiveness::DeadOrAbsent,
        );
        let (mut session_id, mut memory, mut reason) = (Some(native.to_owned()), true, "cached");
        restore(
            &fixture.shared,
            &Claude,
            THREAD,
            Restore {
                session_id: &mut session_id,
                memento_context_loaded: &mut memory,
                reason: &mut reason,
                force_fresh: false,
                cleared: false,
                reset: false,
                recreate: false,
                session_key: None,
                tmux: Some(tmux),
            },
        )
        .await;
        (session_id, reason)
    }

    #[tokio::test]
    async fn routine_process_reply_cold_fresh_then_verified_resume_pg() {
        if !test_child("routine_process_reply_cold_fresh_then_verified_resume_pg") {
            return;
        }
        use crate::services::tui_o::shadow::binding_reader::source_id_for;
        use crate::services::tui_prompt_dedupe::binding_events as bindings;
        const VERIFIED: &str = "81170000-0000-4000-8000-000000000002";
        let _boot = cutover::test_override::force_candidates(&[(PRIMARY.get(), ClaudeTui)]);
        let fixture = fixture_for(Claude, true).await;
        publish_process(&fixture, ClaudeTui, ThreadOrder::MessageBeforeRun).await;
        bindings::set_test_root(Some(fixture._root.path()));
        let tmux = Claude.build_tmux_session_name("thread-agent");
        let outcome = reply_selection(&fixture, PROCESS_SESSION, &tmux).await;
        assert_eq!(outcome, (None, "thread_unverified_provider_session"));

        // The next human reply sees the session verified by the TUI hook.
        let transcript = fixture._root.path().join("verified-thread.jsonl");
        std::fs::write(&transcript, "{}\n").unwrap();
        let source = source_id_for(VERIFIED, &transcript).unwrap();
        let event = json!({
            "seq": 1, "channel_id": THREAD.get(), "provider": "claude", "tmux_session": tmux,
            "execution_nonce": "fixture", "old": null, "new": {"source": source},
            "cause": "same_session_verified", "parent_hint": null,
            "evidence": {"hook_event": "UserPromptSubmit", "received_at": chrono::Utc::now()},
            "committed_at": chrono::Utc::now(), "verified": true
        });
        let log = fixture._root.path().join(bindings::BINDING_EVENTS_DIR);
        std::fs::create_dir_all(&log).unwrap();
        std::fs::write(
            log.join(format!("{}.log", THREAD.get())),
            format!("{event}\n"),
        )
        .unwrap();
        let outcome = reply_selection(&fixture, VERIFIED, &tmux).await;
        assert_eq!(outcome, (Some(VERIFIED.to_owned()), "cached"));
        let notices: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM message_outbox WHERE target=$1 AND session_key LIKE 'claude_resume_unverified:%'",
    )
    .bind(format!("channel:{}", THREAD.get()))
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
        assert_eq!(notices, 1);
        fixture.db.drop().await;
    }
}
