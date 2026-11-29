//! Custody notice contracts: episodes come from the real boot custody pass, and each notice is a
//! row in a real PostgreSQL message_outbox.

use super::custody_notice::{enqueue_custody_notices, notices};
use super::nondestructive_loader_tests::{CLAUDE, Env, G, row};
use super::*;
use crate::dispatch::test_support::DispatchPostgresTestDb;
use crate::services::message_outbox::delivery_bot_for_target_session;
use serde_json::json;
use sqlx::PgPool;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// target, bot, source, reason code, session key, content and status of one outbox row.
pub(super) type Row = (String, String, String, String, String, String, String);

/// The custody env first, then the database, in the harness's lock order.
pub(super) async fn harness(label: &str) -> Option<(Env, DispatchPostgresTestDb, PgPool)> {
    let env = Env::new();
    let db = DispatchPostgresTestDb::try_create("agentdesk_boot_custody_notice", label).await?;
    let pool = db.connect_and_migrate().await;
    Some((env, db, pool))
}

pub(super) async fn finish(db: DispatchPostgresTestDb, pool: PgPool) {
    pool.close().await;
    db.drop().await;
}

/// One boot: the real custody pass, then the notice pass over what it left.
async fn boot(env: &Env, pool: Option<&PgPool>) -> usize {
    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await;
    enqueue_custody_notices(&custody(env), &CLAUDE, pool).await
}

pub(super) async fn rows(pool: &PgPool) -> Vec<Row> {
    sqlx::query_as(
        "SELECT target, bot, source, reason_code, session_key, content, status
         FROM message_outbox WHERE source = 'boot_custody_notice' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Marks every notice row `status`, created ten minutes ago, past any rolling dedupe window.
async fn settle(pool: &PgPool, status: &str) {
    sqlx::query(
        "UPDATE message_outbox SET status = $1,
         created_at = created_at - INTERVAL '10 minutes',
         dedupe_expires_at = dedupe_expires_at - INTERVAL '10 minutes'",
    )
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) fn custody(env: &Env) -> PathBuf {
    env.dir().with_file_name("discord_custody").join("claude")
}

fn episode_dirs(env: &Env) -> Vec<PathBuf> {
    let dirs = fs::read_dir(custody(env)).into_iter().flatten().flatten();
    let mut dirs: Vec<PathBuf> = dirs.map(|dir| dir.path()).collect();
    dirs.sort();
    dirs
}

fn name(dir: &Path) -> String {
    dir.file_name().unwrap().to_string_lossy().into_owned()
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let (mut files, mut stack) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(path) = stack.pop() {
        if path.is_dir() {
            stack.extend(fs::read_dir(&path).unwrap().flatten().map(|e| e.path()));
        } else {
            files.push((path.clone(), fs::read(&path).unwrap()));
        }
    }
    files.sort();
    files
}

/// Seeds an owner-1 ExternalInput row whose transcript turn exists or is missing.
pub(super) fn tui_direct(env: &Env, channel_id: u64, transcript: bool) -> InflightTurnState {
    let mut state = row(channel_id, Some("AgentDesk-claude-notice"));
    (state.request_owner_user_id, state.turn_source) = (1, TurnSource::ExternalInput);
    let out = env.dir().with_file_name(format!("{channel_id}.jsonl"));
    fs::create_dir_all(env.dir()).unwrap();
    if transcript {
        fs::write(&out, "turn\n").unwrap();
    }
    (state.output_path, state.turn_start_offset) = (Some(out.display().to_string()), Some(0));
    env.seed(&state, 0);
    state
}

/// Writes into `root` an earlier build's episode of `turn`, keyed by its start time and offset 0.
fn earlier_build_episode(root: &Path, turn: &InflightTurnState, episode: &str) {
    let (dir, row) = (root.join(episode), serde_json::to_vec(turn).unwrap());
    let marker = json!({ "episode": { "provider": "claude", "channel_id": turn.channel_id,
        "anchor_id": 0, "anchorless": [turn.started_at, 0] }, "tui_direct": true });
    fs::create_dir_all(dir.join("rev-0000")).unwrap();
    fs::write(dir.join("episode.json"), marker.to_string()).unwrap();
    fs::write(dir.join("rev-0000/0-row.json"), row).unwrap();
    fs::write(dir.join("rev-0000/manifest.json"), r#"{"complete":true}"#).unwrap();
}

/// Another node's custody root holding only this root's episode markers.
fn markers_only(env: &Env) -> PathBuf {
    let other = env.dir().with_file_name("other_node");
    for dir in episode_dirs(env) {
        fs::create_dir_all(other.join(name(&dir))).unwrap();
        let marker = other.join(name(&dir)).join("episode.json");
        fs::copy(dir.join("episode.json"), marker).unwrap();
    }
    other
}

/// Seeds a pending-start record for `tmux`, as the writer persists one before any inflight row.
fn pending_start(channel_id: u64, tmux: &str) {
    let root = crate::services::discord::runtime_store::tui_direct_pending_start_root().unwrap();
    let record = json!({ "provider": "claude", "channel_id": channel_id, "tmux_session_name": tmux,
        "prompt_text": "queued", "anchor_message_id": channel_id + 1,
        "lease_relay_owner": "watcher", "generation": G, "created_at_ms": 1, "observed_at_ms": 1 });
    let name = format!("claude_{channel_id}_{}.json", channel_id + 1);
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(name), record.to_string()).unwrap();
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs `run` with this thread's warnings captured as text.
fn warnings<T>(run: impl FnOnce() -> T) -> (T, String) {
    let (logs, fmt) = (Logs::default(), tracing_subscriber::fmt().with_ansi(false));
    let writer = logs.clone();
    let subscriber = fmt.with_max_level(tracing::Level::WARN);
    let subscriber = subscriber.with_writer(move || writer.clone()).finish();
    crate::logging::test_capture::pin_callsite_interest();
    let out = tracing::subscriber::with_default(subscriber, run);
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    (out, text)
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn completed_turn_with_only_native_input_custody_enqueues_nothing_pg() {
    use crate::db::turns::TerminalOutcome;
    use crate::services::discord::receipt_settle;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;

    let (env, db, pool) = harness("completed turn with native input custody")
        .await
        .expect("mandatory PostgreSQL fixture");
    let runtime = env.dir().with_file_name("runtime-fixture");
    let state = row(701, None);
    let fixture = Fixture::at(runtime.join("fixture-history.json"), state.channel_id, true);
    let record = fixture
        .history
        .native_boot_record("native-fixture", &fixture.ticket)
        .unwrap();
    assert!(record.settlement.outcome.is_none());
    assert!(!record.settlement.cleanup_complete);
    super::boot_custody::persist_native_boot_record(&runtime, &record).unwrap();
    assert!(
        receipt_settle::record(
            Some(&pool),
            &state,
            TerminalOutcome::Completed,
            chrono::Utc::now()
        )
        .await
    );

    let custody = runtime.join("discord_custody").join("claude");
    let before = snapshot(&custody);
    let filename = "0-native_input.json";
    assert!(before.iter().any(|(path, _)| path.ends_with(filename)));
    let enqueued = enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert_eq!(enqueued, 0);
    assert!(notices.is_empty());
    assert_eq!(snapshot(&custody), before);
}

#[cfg(unix)]
async fn seed_legacy_notice(
    pool: &PgPool,
    notice: &super::custody_notice::Notice,
    content: &str,
) -> i64 {
    use crate::services::message_outbox::{
        OutboxMessage, enqueue_outbox_pg_returning_id_with_persistent_dedupe,
    };

    let id = enqueue_outbox_pg_returning_id_with_persistent_dedupe(
        pool,
        OutboxMessage {
            target: &notice.target,
            content,
            bot: "notify",
            source: "boot_custody_notice",
            reason_code: Some("boot_custody.notice"),
            session_key: Some(&notice.session),
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE message_outbox SET session_notice = NULL WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    id
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn legacy_pending_native_only_notice_is_not_delivered_pg() {
    use crate::db::turns::TerminalOutcome;
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::discord::receipt_settle;

    let (env, db, pool) = harness("legacy native-only notice")
        .await
        .expect("mandatory PostgreSQL fixture");
    let (mock, channel) = (Discord::new().await, 72_280_700);
    let runtime = env.dir().with_file_name("");
    let custody = custody(&env);
    let mut output = tui_direct(&env, channel, true);
    output.user_msg_id += 1;
    env.seed(&output, 0);
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    let [good] = notices(&custody, &CLAUDE).try_into().unwrap();
    let control = runtime.join("output-fixture");
    fs::rename(&good.dir, &control).unwrap();
    native_attempt(&runtime, channel, "original", NativeOutcome::Unsettled);
    assert!(
        receipt_settle::record(
            Some(&pool),
            &row(channel, None),
            TerminalOutcome::Completed,
            chrono::Utc::now(),
        )
        .await
    );
    let [bad] = notices(&custody, &CLAUDE).try_into().unwrap();
    let legacy = "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.\nfixture stale";
    let mut ids = vec![
        seed_legacy_notice(&pool, &bad, legacy).await,
        seed_legacy_notice(&pool, &good, &good.text).await,
    ];
    let before = snapshot(&custody);
    assert_eq!(
        enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await,
        0
    );
    let statuses_before_drain: Vec<String> =
        sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = ANY($1) ORDER BY id")
            .bind(&ids)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(snapshot(&custody), before);
    fs::rename(&control, &good.dir).unwrap();
    // A worker can claim a stale row before another boot sweep sees it.
    ids.push(seed_legacy_notice(&pool, &bad, legacy).await);
    drain_message_outbox_once(
        &Arc::new(pool.clone()),
        &mock.registry().await,
        "custody-fixture",
    )
    .await;
    let posts = mock.posts();
    let statuses_after_drain: Vec<String> =
        sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = ANY($1) ORDER BY id")
            .bind(&ids)
            .fetch_all(&pool)
            .await
            .unwrap();
    finish(db, pool).await;

    assert_eq!(
        posts.len(),
        1,
        "only the real output notice may POST: {posts:?}"
    );
    assert!(posts[0].1["content"].as_str().unwrap().contains(&good.text));
    assert_eq!(statuses_before_drain, ["cancelled", "pending"]);
    assert_eq!(statuses_after_drain, ["cancelled", "sent", "cancelled"]);
    assert_eq!(snapshot(&bad.dir), before);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn legacy_custody_notice_remote_leader_cannot_bypass_validation_pg() {
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};

    let (env, db, pool) = harness("remote custody outbox leader")
        .await
        .expect("mandatory PostgreSQL fixture");
    let (mock, channel) = (Discord::new().await, 72_280_700);
    let registry = mock.registry().await;
    let runtime = env.dir().with_file_name("");
    let custody = custody(&env);
    native_attempt(&runtime, channel, "native-only", NativeOutcome::Unsettled);
    let [native_only] = notices(&custody, &CLAUDE).try_into().unwrap();
    let mut output = tui_direct(&env, channel, true);
    output.user_msg_id += 1;
    env.seed(&output, 0);
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    let actual_output = notices(&custody, &CLAUDE)
        .into_iter()
        .find(|notice| notice.session != native_only.session)
        .unwrap();
    let legacy = "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.\nfixture stale";
    let wrong = seed_legacy_notice(&pool, &native_only, legacy).await;
    let right = seed_legacy_notice(&pool, &actual_output, &actual_output.text).await;
    let leader = tempfile::tempdir().unwrap();
    let before = snapshot(&custody);
    let shared = Arc::new(pool.clone());
    env.with_root(leader.path(), async {
        assert!(!leader.path().join("runtime/discord_custody").exists());
        drain_message_outbox_once(&shared, &registry, "remote-before-validation").await;
    })
    .await;
    let premature = mock.posts();
    enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await;
    env.with_root(leader.path(), async {
        drain_message_outbox_once(&shared, &registry, "remote-after-validation").await;
    })
    .await;
    let posts = mock.posts();
    let states: Vec<String> =
        sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = ANY($1) ORDER BY id")
            .bind(vec![wrong, right])
            .fetch_all(&pool)
            .await
            .unwrap();
    finish(db, pool).await;

    assert!(premature.is_empty(), "legacy rows need shared validation");
    assert_eq!(posts.len(), 1);
    assert_eq!(
        posts[0].1["content"].as_str(),
        Some(actual_output.text.as_str())
    );
    assert_eq!(states, ["cancelled", "sent"]);
    assert_eq!(snapshot(&custody), before);
}

#[cfg(unix)]
thread_local! {
    static BEFORE_BOOT_CUSTODY_RETRY: std::cell::Cell<Option<BootCustodyRetryPause>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(unix)]
struct BootCustodyRetryPause {
    reached: tokio::sync::oneshot::Sender<()>,
    resume: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(unix)]
pub(super) async fn pause_before_boot_custody_retry() {
    if let Some(pause) = BEFORE_BOOT_CUSTODY_RETRY.take() {
        let _ = pause.reached.send(());
        let _ = pause.resume.await;
    }
}

#[cfg(unix)]
async fn assert_remote_held_output_notice_recovers_after_boot_lock_contention(reacquire: bool) {
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::message_outbox::dedupe_key_for_message;
    use crate::test_support::wait::await_within;
    use tokio::sync::{Notify, oneshot};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

    struct ObserveLockWait(Arc<Notify>);

    impl<S: tracing::Subscriber> Layer<S> for ObserveLockWait {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if event.metadata().name() == "boot_custody_lock_contended" {
                self.0.notify_one();
            }
        }
    }

    let (env, db, pool) = harness("remote held output notice after boot contention")
        .await
        .expect("mandatory PostgreSQL fixture");
    let (mock, channel) = (Discord::new().await, 72_280_700);
    let registry = mock.registry().await;
    let custody = custody(&env);
    tui_direct(&env, channel, true);
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    let [output] = notices(&custody, &CLAUDE).try_into().unwrap();
    let before = snapshot(&custody);
    let key = dedupe_key_for_message(
        &output.target,
        &output.text,
        Some("boot_custody.notice"),
        Some(&output.session),
    )
    .unwrap();
    let id = seed_legacy_notice(&pool, &output, &output.text).await;
    let leader = tempfile::tempdir().unwrap();
    let shared = Arc::new(pool.clone());
    env.with_root(leader.path(), async {
        assert!(!leader.path().join("runtime/discord_custody").exists());
        assert_eq!(
            drain_message_outbox_once(&shared, &registry, "remote-hold-output").await,
            1
        );
    })
    .await;
    assert!(
        mock.posts().is_empty(),
        "legacy rows need shared validation"
    );
    let held: (String, bool) =
        sqlx::query_as("SELECT status, custody_notice_validated FROM message_outbox WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(held, ("held".into(), false));

    let lock = super::custody_notice::retention::lock(&custody, true).unwrap();
    let waiting_for_lock = Arc::new(Notify::new());
    let subscriber = tracing_subscriber::registry().with(ObserveLockWait(waiting_for_lock.clone()));
    crate::logging::test_capture::pin_callsite_interest();
    let exited_under_contention = {
        let _dispatch = tracing::subscriber::set_default(subscriber);
        let mut task =
            super::custody_notice::spawn_boot_custody_notice(&CLAUDE, Some(pool.clone()))
                .expect("the custody boot task starts");
        let cap = Duration::from_secs(20);
        await_within(waiting_for_lock.notified(), cap).await;

        let exited_under_contention = if reacquire {
            let (reached, at_retry) = oneshot::channel();
            let (resume, paused) = oneshot::channel();
            BEFORE_BOOT_CUSTODY_RETRY.set(Some(BootCustodyRetryPause {
                reached,
                resume: paused,
            }));
            drop(lock);
            await_within(at_retry, cap).await.unwrap();
            let second_lock = super::custody_notice::retention::lock(&custody, false)
                .expect("the blocking worker released the custody lock before retrying");
            resume.send(()).unwrap();
            let exited = await_within(
                async {
                    tokio::select! {
                        result = &mut task => {
                            result.unwrap();
                            true
                        }
                        _ = waiting_for_lock.notified() => false,
                    }
                },
                cap,
            )
            .await;
            drop(second_lock);
            exited
        } else {
            drop(lock);
            false
        };
        if !exited_under_contention {
            await_within(task, cap).await.unwrap();
        }
        exited_under_contention
    };
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM message_outbox
           WHERE target=$1 AND dedupe_key=$2 AND status='pending')",
    )
    .bind(&output.target)
    .bind(&key)
    .fetch_one(&pool)
    .await
    .unwrap();
    env.with_root(
        leader.path(),
        drain_message_outbox_once(&shared, &registry, "remote-send-recovered-output"),
    )
    .await;
    let posts = mock.posts();
    let sent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM message_outbox WHERE target=$1 AND dedupe_key=$2 AND status='sent'",
    )
    .bind(&output.target)
    .bind(&key)
    .fetch_one(&pool)
    .await
    .unwrap();
    finish(db, pool).await;

    assert_eq!(
        posts.len(),
        1,
        "the boot task must recover held output: pending before drain = {pending}, exited during second contention = {exited_under_contention}"
    );
    assert!(pending, "the exact held notice must become pending");
    assert_eq!(posts[0].1["content"].as_str(), Some(output.text.as_str()));
    assert_eq!(sent, 1);
    assert_eq!(snapshot(&custody), before);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn remote_held_output_notice_recovers_after_boot_lock_contention_pg() {
    assert_remote_held_output_notice_recovers_after_boot_lock_contention(false).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn remote_held_output_notice_recovers_after_repeated_boot_lock_contention_pg() {
    assert_remote_held_output_notice_recovers_after_boot_lock_contention(true).await;
}

#[cfg(unix)]
pub(super) enum NativeOutcome {
    Unsettled,
    NotSent,
    Executed,
    Withdrawn,
}

#[cfg(unix)]
pub(super) fn native_attempt(runtime: &Path, channel: u64, attempt: &str, outcome: NativeOutcome) {
    use crate::services::tui_input::human_frame::history::v2::native::Disposition;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;

    let fixture = Fixture::at_execution(
        runtime.join(format!("history-{attempt}.json")),
        channel,
        true,
        attempt,
    );
    match outcome {
        NativeOutcome::Unsettled => {}
        NativeOutcome::NotSent => fixture
            .history
            .native_not_sent_blocking("native-fixture", &fixture.ticket)
            .unwrap(),
        NativeOutcome::Executed | NativeOutcome::Withdrawn => assert!(
            fixture
                .history
                .record_native_outcome(
                    "native-fixture",
                    &fixture.ticket,
                    &Fixture::outcome(match outcome {
                        NativeOutcome::Executed => Disposition::Executed,
                        _ => Disposition::WithdrawnNotExecuted,
                    }),
                )
                .unwrap()
        ),
    }
    let record = fixture
        .history
        .native_boot_record("native-fixture", &fixture.ticket)
        .unwrap();
    super::boot_custody::persist_native_boot_record(runtime, &record).unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn unexecuted_native_copies_do_not_suppress_input_notice_pg() {
    let (env, db, pool) = harness("native copies without execution")
        .await
        .expect("mandatory PostgreSQL fixture");
    let runtime = env.dir().with_file_name("");
    let custody = custody(&env);
    let cases = [
        (811, NativeOutcome::Unsettled),
        (821, NativeOutcome::Withdrawn),
    ];
    for (channel, _) in &cases {
        native_attempt(
            &runtime,
            *channel,
            &format!("rejected-{channel}"),
            NativeOutcome::NotSent,
        );
    }
    native_attempt(&runtime, 831, "rejected-831", NativeOutcome::NotSent);
    let pending = notices(&custody, &CLAUDE)
        .into_iter()
        .find(|notice| notice.target == "channel:831")
        .unwrap();
    let pending_id = seed_legacy_notice(&pool, &pending, &pending.text).await;
    for (channel, outcome) in cases {
        native_attempt(&runtime, channel, &format!("retry-{channel}"), outcome);
    }
    native_attempt(&runtime, 831, "retry-831", NativeOutcome::Unsettled);
    let before = snapshot(&custody);
    let enqueued = enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await;
    let entries = rows(&pool).await;
    let retained: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(pending_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    finish(db, pool).await;

    assert_eq!(retained, "pending");
    assert_eq!(enqueued, 3);
    let mut targets: Vec<_> = entries.iter().map(|entry| entry.0.as_str()).collect();
    targets.sort_unstable();
    assert_eq!(targets, ["channel:811", "channel:821", "channel:831"]);
    assert!(entries.iter().all(|entry| {
        entry.6 == "pending"
            && entry.5.lines().next() == Some("⚠️ 이 턴의 입력이 전달되지 않았습니다.")
    }));
    assert_eq!(snapshot(&custody), before);
}

#[cfg(unix)]
async fn assert_input_notice_replaced_by_output(at_boot: bool) {
    use crate::domain::bot_role::UtilityBotRole;
    use crate::server::outbox_worker::{drain_message_outbox_once, origin_fixture::Discord};
    use crate::services::discord::session_notice_delivery::register_test_provider;

    let (env, db, pool) = harness("replace input custody notice with output")
        .await
        .expect("mandatory PostgreSQL fixture");
    let (mock, channel) = (Discord::new().await, 72_280_700);
    let registry = mock.registry().await;
    let http = registry
        .utility_bot_http_clone(UtilityBotRole::Notify)
        .await
        .unwrap();
    let _provider =
        register_test_provider(&registry, CLAUDE.as_str(), channel, http, pool.clone()).await;
    let runtime = env.dir().with_file_name("");
    let custody = custody(&env);
    native_attempt(&runtime, channel, "refused", NativeOutcome::NotSent);
    assert_eq!(
        enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await,
        1
    );
    let old_id: i64 = sqlx::query_scalar(
        "SELECT id FROM message_outbox WHERE source='boot_custody_notice' AND status='pending'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    native_attempt(&runtime, channel, "executed", NativeOutcome::Executed);
    tui_direct(&env, channel, true);
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    assert_eq!(episode_dirs(&env).len(), 1, "retry keeps the turn identity");
    let before = snapshot(&custody);
    let shared = Arc::new(pool.clone());
    if at_boot {
        assert_eq!(
            enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await,
            1
        );
    } else {
        assert_eq!(
            drain_message_outbox_once(&shared, &registry, "replace-before-send").await,
            1
        );
        assert!(
            mock.posts().is_empty(),
            "the claimed input notice must not POST"
        );
    }
    assert_eq!(
        drain_message_outbox_once(&shared, &registry, "send-output").await,
        1
    );
    let posts = mock.posts();
    let entries = rows(&pool).await;
    let old_state: String = sqlx::query_scalar("SELECT status FROM message_outbox WHERE id=$1")
        .bind(old_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    finish(db, pool).await;

    let output = "재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.";
    assert_eq!(posts.len(), 1);
    assert!(posts[0].1["content"].as_str().unwrap().contains(output));
    assert_eq!(old_state, "cancelled");
    let [old, sent] = entries.try_into().unwrap();
    assert_eq!(old.4, sent.4);
    assert_eq!(sent.6, "sent");
    assert!(sent.5.lines().next().unwrap().contains(output));
    assert_eq!(snapshot(&custody), before);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn pending_input_notice_is_replaced_by_real_output_notice_pg() {
    assert_input_notice_replaced_by_output(true).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn claimed_input_notice_is_replaced_by_real_output_notice_pg() {
    assert_input_notice_replaced_by_output(false).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn native_not_sent_with_completed_receipt_enqueues_nothing_pg() {
    use crate::db::turns::TerminalOutcome;
    use crate::services::discord::receipt_settle;

    let (env, db, pool) = harness("native unsent with completed receipt")
        .await
        .expect("mandatory PostgreSQL fixture");
    let state = row(771, None);
    native_attempt(
        &env.dir().with_file_name(""),
        state.channel_id,
        "rejected",
        NativeOutcome::NotSent,
    );
    assert!(
        receipt_settle::record(
            Some(&pool),
            &state,
            TerminalOutcome::Completed,
            chrono::Utc::now(),
        )
        .await
    );
    let enqueued = enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert_eq!(enqueued, 0);
    assert!(notices.is_empty());
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn native_not_sent_with_executed_copy_enqueues_nothing_pg() {
    let (env, db, pool) = harness("native unsent with executed copy")
        .await
        .expect("mandatory PostgreSQL fixture");
    let (runtime, channel) = (env.dir().with_file_name(""), 781);
    native_attempt(&runtime, channel, "rejected", NativeOutcome::NotSent);
    native_attempt(&runtime, channel, "executed", NativeOutcome::Executed);
    assert_eq!(
        snapshot(&custody(&env))
            .iter()
            .filter(|(path, _)| path.ends_with("0-native_input.json"))
            .count(),
        2
    );
    let enqueued = enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert_eq!(enqueued, 0);
    assert!(notices.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn output_custody_respects_preservation_origin_and_delivery_pg() {
    use crate::db::turns::TerminalOutcome;
    use crate::services::discord::receipt_settle::record;
    use crate::services::message_outbox::{
        OutboxEnqueueOutcome, OutboxMessage, enqueue_outbox_pg_with_exact_origin,
    };

    let (env, db, pool) = harness("output custody origin and delivery").await.unwrap();
    let boot = tui_direct(&env, 711, true);
    let live = tui_direct(&env, 721, true);
    let mut committed = tui_direct(&env, 731, true);
    committed.terminal_delivery_committed = true;
    env.seed(&committed, 0);
    let sent = tui_direct(&env, 741, true);
    let pending = tui_direct(&env, 791, true);
    let mut invalid = tui_direct(&env, 801, true);
    invalid.terminal_delivery_committed = true;
    env.seed(&invalid, 0);

    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    for dir in episode_dirs(&env) {
        let marker: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("episode.json")).unwrap()).unwrap();
        let channel = &marker["episode"]["channel_id"];
        if *channel == live.channel_id || *channel == invalid.channel_id {
            let path = dir.join("rev-0000/manifest.json");
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            if *channel == live.channel_id {
                manifest["preservation"] = json!("in_process");
            } else {
                let row = manifest["entries"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|item| item["kind"] == "row")
                    .unwrap();
                row["sha256"] = json!("wrong-digest");
            }
            fs::write(path, manifest.to_string()).unwrap();
        }
    }
    let now = chrono::Utc::now();
    assert!(record(Some(&pool), &boot, TerminalOutcome::Completed, now).await);
    for (state, status, nonce) in [
        (&sent, "sent", sent.turn_nonce.as_deref()),
        (&boot, "sent", sent.turn_nonce.as_deref()),
        (&pending, "pending", pending.turn_nonce.as_deref()),
    ] {
        let message = OutboxMessage {
            target: &format!("channel:{}", state.channel_id),
            content: "fixture body",
            bot: "claude",
            source: "headless_turn",
            reason_code: Some("headless.delivery"),
            session_key: None,
        };
        let OutboxEnqueueOutcome::Enqueued { id } = enqueue_outbox_pg_with_exact_origin(
            &pool,
            message,
            &format!("headless-fixture-{}", state.channel_id),
            None,
            None,
            None,
            nonce,
        )
        .await
        .unwrap() else {
            panic!("fixture outbox enqueue was cancelled");
        };
        sqlx::query("UPDATE message_outbox SET status = $1 WHERE id = $2")
            .bind(status)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    let other = env.dir().with_file_name("reader-fixture");
    fs::rename(custody(&env), &other).unwrap();
    let before = snapshot(&other);
    let enqueued = enqueue_custody_notices(&other, &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert_eq!(enqueued, 4);
    for (state, first_line) in [
        (
            boot,
            "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.",
        ),
        (live, "⚠️ 이 턴 출력 일부가 전달되지 않았을 수 있음."),
        (
            pending,
            "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.",
        ),
        (
            invalid,
            "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.",
        ),
    ] {
        let target = format!("channel:{}", state.channel_id);
        let notice = notices.iter().find(|row| row.0 == target).unwrap();
        assert_eq!(notice.5.lines().next(), Some(first_line));
    }
    assert_eq!(notices.len(), 4);
    assert_eq!(snapshot(&other), before);
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn native_input_only_needs_not_sent_for_an_input_notice_pg() {
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;

    let (env, db, pool) = harness("native custody input notice")
        .await
        .expect("mandatory PostgreSQL fixture");
    let runtime = env.dir().with_file_name("runtime-fixture");
    for (channel, not_sent) in [(751, false), (761, true)] {
        let fixture = Fixture::at(
            runtime.join(format!("history-{channel}.json")),
            channel,
            true,
        );
        if not_sent {
            fixture
                .history
                .native_not_sent_blocking("native-fixture", &fixture.ticket)
                .unwrap();
        }
        let record = fixture
            .history
            .native_boot_record("native-fixture", &fixture.ticket)
            .unwrap();
        super::boot_custody::persist_native_boot_record(&runtime, &record).unwrap();
    }
    let custody = runtime.join("discord_custody").join("claude");
    for (path, bytes) in snapshot(&custody) {
        if path.ends_with("manifest.json") {
            let mut manifest: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            manifest.as_object_mut().unwrap().remove("preservation");
            fs::write(path, manifest.to_string()).unwrap();
        }
    }
    let before = snapshot(&custody);
    let input = notices(&custody, &CLAUDE)
        .into_iter()
        .find(|notice| notice.target == "channel:761")
        .unwrap();
    seed_legacy_notice(
        &pool,
        &input,
        "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.",
    )
    .await;
    let enqueued = enqueue_custody_notices(&custody, &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert_eq!(enqueued, 1);
    let [obsolete, notice] = notices.try_into().unwrap();
    assert_eq!(obsolete.6, "cancelled");
    assert_eq!(notice.0, "channel:761");
    assert_eq!(notice.6, "pending");
    assert_eq!(
        notice.5.lines().next(),
        Some("⚠️ 이 턴의 입력이 전달되지 않았습니다.")
    );
    assert_eq!(snapshot(&custody), before);
}

// Contract: a TUI-direct turn in custody is one notify-bot row for its channel naming the episode,
// and boots after that row was sent, past any rolling window, add none.
#[tokio::test(flavor = "current_thread")]
async fn a_tui_direct_turn_is_one_outbox_row_across_boots_pg() {
    let Some((env, db, pool)) = harness("boot custody notice across boots").await else {
        return;
    };
    tui_direct(&env, 5_998_001, true);
    assert_eq!(boot(&env, Some(&pool)).await, 1);
    let display = sqlx::query_scalar::<_, Option<serde_json::Value>>(
        "SELECT session_notice FROM message_outbox WHERE source = 'boot_custody_notice'",
    )
    .fetch_one(&pool)
    .await
    .unwrap()
    .expect("the real custody notice producer must freeze provider display metadata at enqueue");
    assert_eq!(display["provider_hint"], "claude");
    let preview = display["content"].as_str().unwrap();
    assert!(
        preview.starts_with("-# "),
        "custody display must use provider subtext"
    );
    assert!(
        !preview.contains(['\r', '\n']) && preview.lines().count() == 1,
        "custody display must stay on one line"
    );
    settle(&pool, "sent").await;
    assert_eq!(
        boot(&env, Some(&pool)).await,
        0,
        "terminal episodes must not enqueue"
    );
    assert_eq!(
        boot(&env, Some(&pool)).await,
        0,
        "terminal episodes must not enqueue"
    );

    let [dir] = episode_dirs(&env).try_into().unwrap();
    let [(target, bot, source, reason, session, text, status)] =
        rows(&pool).await.try_into().unwrap();
    let fields = [&target, &bot, &source, &reason, &status].map(String::as_str);
    let (source_label, reason_code) = ("boot_custody_notice", "boot_custody.notice");
    assert_eq!(
        fields,
        [
            "channel:5998001",
            "notify",
            source_label,
            reason_code,
            "sent"
        ]
    );
    assert_eq!(
        delivery_bot_for_target_session(&target, &bot, Some(&session)),
        "notify"
    );
    assert!(
        text.contains(&name(&dir)) && !text.contains("보존 실패"),
        "{text}"
    );
    finish(db, pool).await;
}

// Contract: a notice row that failed for good releases its key, and the next boot enqueues it
// again.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_notice_row_is_enqueued_again_by_the_next_boot_pg() {
    let Some((env, db, pool)) = harness("boot custody notice after a failed row").await else {
        return;
    };
    tui_direct(&env, 5_998_011, true);
    boot(&env, Some(&pool)).await;
    settle(&pool, "failed").await;
    boot(&env, Some(&pool)).await;

    let statuses: Vec<String> = rows(&pool).await.into_iter().map(|row| row.6).collect();
    assert_eq!(statuses, ["failed", "pending"]);
    finish(db, pool).await;
}

// Contract: two anchorless turns the real constructor starts in one second with the same start
// inputs are two rows.
#[tokio::test(flavor = "current_thread")]
async fn anchorless_turns_started_in_the_same_second_are_two_rows_pg() {
    let Some((env, db, pool)) = harness("boot custody notice same second").await else {
        return;
    };
    let seeded = tui_direct(&env, 5_998_021, true);
    let (tmux, out) = (seeded.tmux_session_name, seeded.output_path);
    let start = || {
        let (text, tmux, out) = (String::new(), tmux.clone(), out.clone());
        let mut turn = InflightTurnState::new(
            CLAUDE, 5_998_021, None, 1, 0, 0, text, None, tmux, out, None, 0,
        );
        turn.turn_source = TurnSource::ExternalInput;
        turn
    };
    let (first, second) = loop {
        let pair = (start(), start());
        if pair.0.started_at == pair.1.started_at {
            break pair;
        }
    };
    assert_eq!(first.finalizer_turn_id, second.finalizer_turn_id);
    for turn in [&first, &second] {
        env.seed(turn, 0);
        boot(&env, Some(&pool)).await;
    }
    assert_eq!(rows(&pool).await.len(), 2);
    finish(db, pool).await;
}

// Contract: an earlier build's episode of an anchorless turn, keyed by start time, shares the
// turn's row through its copy's nonce, and the turn stays one row after an offset rewrite.
#[tokio::test(flavor = "current_thread")]
async fn an_earlier_builds_episode_of_a_turn_shares_its_row_pg() {
    let Some((env, db, pool)) = harness("boot custody notice earlier build").await else {
        return;
    };
    let mut turn = tui_direct(&env, 5_998_031, true);
    turn.user_msg_id = 0;
    earlier_build_episode(&custody(&env), &turn, &"0".repeat(64));
    for offset in [0, 1] {
        turn.turn_start_offset = Some(offset);
        env.seed(&turn, 0);
        boot(&env, Some(&pool)).await;
    }
    assert_eq!((episode_dirs(&env).len(), rows(&pool).await.len()), (2, 1));
    finish(db, pool).await;
}

// Contract: two turns an earlier build keyed by one start time and offset are two rows when their
// copies name different turn nonces.
#[tokio::test(flavor = "current_thread")]
async fn earlier_build_turns_sharing_a_start_time_are_two_rows_pg() {
    let Some((env, db, pool)) = harness("boot custody notice legacy key").await else {
        return;
    };
    let mut turn = row(5_998_131, None);
    turn.user_msg_id = 0;
    for node in ["node_a", "node_b"] {
        let root = env.dir().with_file_name(node);
        turn.turn_nonce = Some(node.to_string());
        earlier_build_episode(&root, &turn, &"0".repeat(64));
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await;
    }
    assert_eq!(rows(&pool).await.len(), 2);
    finish(db, pool).await;
}

// Contract: a row written without a finalizer turn id or turn nonce, as older builds wrote it,
// is one row across boots and after the id is written back.
#[tokio::test(flavor = "current_thread")]
async fn a_row_without_persisted_turn_ids_is_one_row_across_boots_and_backfill_pg() {
    let Some((env, db, pool)) = harness("boot custody notice raw row").await else {
        return;
    };
    let mut turn = tui_direct(&env, 5_998_041, true);
    turn.user_msg_id = 0;
    let path = env.seed(&turn, 0);
    let mut raw = serde_json::to_value(&turn).unwrap();
    for field in ["finalizer_turn_id", "turn_nonce"] {
        raw.as_object_mut().unwrap().remove(field);
    }
    for backfill in [false, false, true] {
        fs::write(&path, raw.to_string()).unwrap();
        if backfill {
            backfill_finalizer_turn_id_under_lock(&env.dir(), &path, &CLAUDE).unwrap();
        }
        boot(&env, Some(&pool)).await;
    }
    assert_eq!((episode_dirs(&env).len(), rows(&pool).await.len()), (1, 1));
    finish(db, pool).await;
}

// Contract: no custody, or custody that holds no TUI-direct turn, enqueues nothing.
#[tokio::test(flavor = "current_thread")]
async fn custody_without_a_tui_direct_turn_enqueues_nothing_pg() {
    let Some((env, db, pool)) = harness("boot custody notice without a turn").await else {
        return;
    };
    assert_eq!(boot(&env, Some(&pool)).await, 0);
    env.seed(&row(5_998_051, None), 0);
    assert_eq!(boot(&env, Some(&pool)).await, 0);
    assert_eq!((episode_dirs(&env).len(), rows(&pool).await.len()), (1, 0));
    finish(db, pool).await;
}

// Contract: without PostgreSQL, or with one that refuses connections, the pass returns, enqueues
// nothing and leaves custody unchanged; the next boot with PostgreSQL enqueues the notice.
#[tokio::test(flavor = "current_thread")]
async fn without_postgres_the_notice_waits_for_the_next_boot_pg() {
    let Some((env, db, pool)) = harness("boot custody notice fail-open").await else {
        return;
    };
    tui_direct(&env, 5_998_061, true);
    assert_eq!(boot(&env, None).await, 0);
    let (dir, dead_url) = (custody(&env), "postgres://postgres@127.0.0.1:1/none");
    let before = snapshot(&dir);
    let dead = sqlx::postgres::PgPoolOptions::new().acquire_timeout(Duration::from_secs(2));
    let dead = dead.connect_lazy(dead_url).unwrap();
    let pass = enqueue_custody_notices(&dir, &CLAUDE, Some(&dead));
    let passed = tokio::time::timeout(Duration::from_secs(30), pass).await;
    assert_eq!((passed, snapshot(&dir) == before), (Ok(0), true));
    assert!(rows(&pool).await.is_empty());
    assert_eq!(boot(&env, Some(&pool)).await, 1);
    assert_eq!(rows(&pool).await.len(), 1);
    finish(db, pool).await;
}

// Contract: the boot reaper's first caller starts the notice pass with the pool it is given.
#[tokio::test(flavor = "current_thread")]
async fn the_boot_reaper_starts_the_notice_pass_pg() {
    let Some((env, db, pool)) = harness("boot custody notice from the reaper").await else {
        return;
    };
    tui_direct(&env, 5_998_071, true);
    let guard = BootReapOnce::default();
    reap_inflight_rows_at_boot_with_guard(&guard, &CLAUDE, Some(pool.clone())).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while rows(&pool).await.is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(rows(&pool).await.len(), 1);
    finish(db, pool).await;
}

// Contract: the notice says output may be missing, names the episode, reports a failed copy,
// and promises no retry or later action.
#[tokio::test]
async fn the_notice_reports_a_failed_copy_and_promises_nothing_more() {
    let env = Env::new();
    tui_direct(&env, 5_998_081, false);
    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await;
    let [notice] = notices(&custody(&env), &CLAUDE).try_into().unwrap();
    let ([dir], text) = (episode_dirs(&env).try_into().unwrap(), notice.text);
    let lines = [
        "재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음",
        &name(&dir),
        "보존 실패",
    ];
    assert!(lines.iter().all(|line| text.contains(line)), "{text}");
    for promise in ["재시도", "다시 보", "나중에", "확인하겠", "상태"] {
        assert!(!text.contains(promise), "{text}");
    }
}

// Contract: a DM session's notice is sent by the provider bot that owns the DM.
#[tokio::test]
async fn a_dm_sessions_notice_is_delivered_by_the_provider_bot() {
    let env = Env::new();
    let mut turn = tui_direct(&env, 5_998_091, true);
    turn.tmux_session_name = Some("AgentDesk-claude-dm-343742347".to_string());
    env.seed(&turn, 0);
    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await;
    let [notice] = notices(&custody(&env), &CLAUDE).try_into().unwrap();
    assert_eq!(notice.target, "channel:5998091");
    let bot = delivery_bot_for_target_session(&notice.target, &notice.bot, Some(&notice.session));
    assert_eq!(bot, "claude");
}

// Contract: a DM turn that custody holds only as its pending-start record is enqueued for the
// provider bot that owns the DM.
#[tokio::test(flavor = "current_thread")]
async fn a_dm_turn_held_only_as_a_pending_start_is_sent_by_the_provider_bot_pg() {
    let Some((env, db, pool)) = harness("boot custody notice pending-start dm").await else {
        return;
    };
    pending_start(5_998_111, "AgentDesk-claude-dm-343742347");
    assert_eq!(boot(&env, Some(&pool)).await, 1);
    let [(target, bot, _, _, session, ..)] = rows(&pool).await.try_into().unwrap();
    let bot = delivery_bot_for_target_session(&target, &bot, Some(&session));
    assert_eq!(bot, "claude");
    finish(db, pool).await;
}

// Contract: an episode is one row whatever copies a custody root holds: another node's root with
// only the same markers, and this root with its copies gone, add none.
#[tokio::test(flavor = "current_thread")]
async fn an_episode_is_one_row_whatever_copies_its_root_holds_pg() {
    let Some((env, db, pool)) = harness("boot custody notice copy availability").await else {
        return;
    };
    tui_direct(&env, 5_998_101, true);
    let mut anchorless = tui_direct(&env, 5_998_102, true);
    anchorless.user_msg_id = 0;
    env.seed(&anchorless, 0);
    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await;
    let dirs = episode_dirs(&env);
    enqueue_custody_notices(&markers_only(&env), &CLAUDE, Some(&pool)).await;
    settle(&pool, "sent").await;
    boot(&env, Some(&pool)).await;
    for (n, dir) in dirs.iter().enumerate() {
        fs::rename(
            dir.join("rev-0000"),
            env.dir().with_file_name(format!("moved-{n}")),
        )
        .unwrap();
        assert_eq!(
            fs::read_dir(dir).unwrap().count(),
            1,
            "only the marker is left"
        );
    }
    enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
    assert_eq!((dirs.len(), rows(&pool).await.len()), (2, 2));
    finish(db, pool).await;
}

// Contract: an episode whose marker cannot be read or parsed is a warning naming its path and
// the failed step; the other episodes still get their notice and custody is left as it was.
#[tokio::test]
async fn an_unreadable_or_garbled_marker_is_warned_and_skipped() {
    let env = Env::new();
    tui_direct(&env, 5_998_121, true);
    let (unreadable, garbled) = (
        custody(&env).join("a".repeat(64)),
        custody(&env).join("b".repeat(64)),
    );
    fs::create_dir_all(unreadable.join("episode.json")).unwrap();
    fs::create_dir_all(&garbled).unwrap();
    fs::write(garbled.join("episode.json"), "{not json").unwrap();
    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await;
    let before = snapshot(&custody(&env));
    let (found, logs) = warnings(|| notices(&custody(&env), &CLAUDE));
    assert_eq!((found.len(), snapshot(&custody(&env)) == before), (1, true));
    for (dir, step) in [
        (&unreadable, "read episode.json"),
        (&garbled, "parse episode.json"),
    ] {
        let line = logs
            .lines()
            .find(|line| line.contains(&dir.display().to_string()));
        assert!(line.is_some_and(|line| line.contains(step)), "{logs}");
    }
}

// Contract: a DM notice staged by a root with no copies is re-addressed to the provider bot by a
// root that reads the DM session while the row is unclaimed, and left alone once claimed.
#[tokio::test(flavor = "current_thread")]
async fn a_root_reading_the_dm_session_readdresses_an_unclaimed_notice_pg() {
    let Some((env, db, pool)) = harness("boot custody notice readdress").await else {
        return;
    };
    pending_start(5_998_141, "AgentDesk-claude-dm-343742347");
    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await;
    enqueue_custody_notices(&markers_only(&env), &CLAUDE, Some(&pool)).await;
    let mut bots = Vec::new();
    for status in ["processing", "pending"] {
        settle(&pool, status).await;
        enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
        bots.extend(rows(&pool).await.into_iter().map(|row| row.1));
    }
    assert_eq!(bots, ["notify", "claude"]);
    finish(db, pool).await;
}

fn old_notice(root: &Path, channel: u64, name: &str, copies: bool) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let mut turn = row(channel, Some("AgentDesk-claude-dm-343742347"));
    turn.user_msg_id = 0;
    if copies {
        earlier_build_episode(root, &turn, name);
    } else {
        fs::write(
            dir.join("episode.json"),
            json!({"episode": {"channel_id": channel, "anchorless": name}, "tui_direct": true})
                .to_string(),
        )
        .unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn pending_notify_readdresses_when_custody_copy_identifies_provider_bot_pg() {
    let (env, db, pool) = harness("pending custody bot")
        .await
        .expect("mandatory PostgreSQL fixture");
    let root = custody(&env);
    for (channel, name) in [(6_325_870_020, "a-first"), (6_325_870_021, "b-second")] {
        old_notice(&root, channel, name, false);
    }
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        2
    );
    assert!(rows(&pool).await.iter().all(|row| row.1 == "notify"));
    for (channel, name) in [(6_325_870_020, "a-first"), (6_325_870_021, "b-second")] {
        let dir = root.join(name).join("rev-0000");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("0-row.json"),
            serde_json::to_vec(&row(channel, Some("AgentDesk-claude-dm-343742347"))).unwrap(),
        )
        .unwrap();
    }
    let before = snapshot(&root);
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        2
    );
    assert_eq!(snapshot(&root), before);
    let actual = rows(&pool).await;
    assert_eq!(actual.len(), 2);
    assert_eq!((&*actual[0].1, &*actual[1].1), ("claude", "claude"));
    finish(db, pool).await;
}

#[tokio::test(flavor = "current_thread")]
async fn old_custody_episode_shapes_preserve_bytes_and_persistent_dedupe_pg() {
    let (env, db, pool) = harness("custody protection zero")
        .await
        .expect("mandatory PostgreSQL fixture");
    let root = custody(&env);
    old_notice(&root, 6_325_870_023, "marker-only", false);
    old_notice(&root, 6_325_870_024, "anchorless-array", true);
    let before = snapshot(&root);
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        2
    );
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        2
    );
    assert_eq!(rows(&pool).await.len(), 2, "persistent dedupe unchanged");
    settle(&pool, "sent").await;
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        0,
        "legacy terminal episodes must not enqueue"
    );
    assert_eq!(
        rows(&pool)
            .await
            .iter()
            .map(|row| row.1.as_str())
            .collect::<Vec<_>>(),
        ["claude", "notify"]
    );
    assert_eq!(snapshot(&root), before);
    assert!(
        fs::read_dir(env.dir().join("claude"))
            .into_iter()
            .flatten()
            .flatten()
            .all(|entry| entry.path().extension().is_none_or(|ext| ext != "json")),
        "custody notices must not create inflight rows"
    );
    finish(db, pool).await;
}

// Delivered custody expires after seven days; unknown and undelivered episodes keep their bytes.
#[tokio::test(flavor = "current_thread")]
async fn custody_retention_requires_old_delivery_and_keeps_unknown_episodes_pg() {
    let (env, db, pool) = harness("custody retention states")
        .await
        .expect("mandatory PostgreSQL fixture");
    let root = custody(&env);
    let cases = [
        ("old-sent", "sent", true),
        ("recent-sent", "sent", false),
        ("missing-time", "sent", true),
        ("pending", "pending", true),
        ("processing", "processing", true),
        ("failed", "failed", true),
        ("cancelled", "cancelled", true),
    ];
    for (i, (name, _, _)) in cases.iter().enumerate() {
        old_notice(&root, 7_264_000 + i as u64, name, false);
    }
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        cases.len()
    );
    let old = chrono::Utc::now() - chrono::Duration::days(8);
    for (i, (name, status, aged)) in cases.iter().enumerate() {
        let sent_at =
            (*name != "missing-time").then_some(if *aged { old } else { chrono::Utc::now() });
        sqlx::query("UPDATE message_outbox SET status=$1, sent_at=$2, cancelled_at=CASE WHEN $1='cancelled' THEN NOW() END WHERE target=$3")
            .bind(status).bind(sent_at).bind(format!("channel:{}", 7_264_000 + i as u64))
            .execute(&pool).await.unwrap();
    }
    old_notice(&root, 7_264_008, "no-outbox-proof", false);
    let malformed = root.join("malformed");
    fs::create_dir_all(&malformed).unwrap();
    fs::write(malformed.join("episode.json"), "{bad").unwrap();
    age_tree(&root, old.timestamp());
    let removed_bytes: u64 = snapshot(&root.join("old-sent"))
        .iter()
        .map(|(_, bytes)| bytes.len() as u64)
        .sum();
    let kept: Vec<_> = cases
        .iter()
        .skip(1)
        .map(|(name, ..)| (root.join(name), snapshot(&root.join(name))))
        .collect();
    let unknown = snapshot(&malformed);
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let guard = tracing::subscriber::set_default(subscriber);
    enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await;
    drop(guard);
    assert!(
        !root.join("old-sent").exists(),
        "old terminal custody must be removed"
    );
    assert!(
        root.join("no-outbox-proof/episode.json").is_file(),
        "unproven custody must remain"
    );
    for (dir, before) in kept {
        assert!(
            dir.exists(),
            "undelivered or recent custody must remain: {}",
            dir.display()
        );
        assert_eq!(
            snapshot(&dir),
            before,
            "undelivered or recent custody must remain: {}",
            dir.display()
        );
    }
    assert_eq!(
        snapshot(&malformed),
        unknown,
        "unparseable custody must remain"
    );
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(
        text.lines()
            .any(|line| line.contains("custody retention removed")
                && line.contains("removed=1")
                && line.contains(&format!("bytes={removed_bytes}"))),
        "removal totals must be logged together: {text}"
    );
    let statuses: Vec<String> = rows(&pool).await.into_iter().map(|row| row.6).collect();
    assert_eq!(
        statuses
            .iter()
            .filter(|status| *status == "pending")
            .count(),
        4,
        "failed, cancelled and unknown notices still recover"
    );
    finish(db, pool).await;
}

#[tokio::test]
async fn runtime_hygiene_custody_expires_inactive_non_direct_episodes() {
    let env = Env::new();
    let root = custody(&env);
    let live = row(41, None);
    let retired = row(42, None);
    env.seed(&live, 0);
    for (state, name, direct) in [
        (&live, "live", Some(false)),
        (&retired, "retired", Some(false)),
        (&retired, "older-marker", None),
        (&retired, "recent", Some(false)),
    ] {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        let mut marker = json!({
            "episode": {
                "provider": CLAUDE.as_str(),
                "channel_id": state.channel_id,
                "anchor_id": state.user_msg_id,
                "anchorless": null,
            },
        });
        if let Some(direct) = direct {
            marker["tui_direct"] = json!(direct);
        }
        fs::write(dir.join("episode.json"), marker.to_string()).unwrap();
        if name != "recent" {
            age_tree(&dir, chrono::Utc::now().timestamp() - 8 * 24 * 60 * 60);
        }
    }

    assert_eq!(enqueue_custody_notices(&root, &CLAUDE, None).await, 0);
    assert!(root.join("live/episode.json").is_file());
    assert!(root.join("recent/episode.json").is_file());
    assert!(!root.join("retired").exists());
    assert!(!root.join("older-marker").exists());
}

thread_local! {
    static OWNER_HANDOFF: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(super) fn between_owner_probes() {
    if let Some(handoff) = OWNER_HANDOFF.with(|slot| slot.take()) {
        handoff();
    }
}

fn old_retention_episode(root: &Path, channel: u64) -> PathBuf {
    let dir = root.join(format!("episode-{channel}"));
    fs::create_dir_all(&dir).unwrap();
    let episode = json!({
        "episode": {
            "provider": CLAUDE.as_str(), "channel_id": channel,
            "anchor_id": channel + 1, "anchorless": null,
        },
        "tui_direct": false,
    });
    fs::write(dir.join("episode.json"), episode.to_string()).unwrap();
    age_tree(&dir, chrono::Utc::now().timestamp() - 8 * 24 * 60 * 60);
    dir
}

#[tokio::test]
async fn runtime_hygiene_owner_custody_keeps_unreadable_pending_start() {
    let env = Env::new();
    let root = custody(&env);
    let live = old_retention_episode(&root, 61);
    let unreadable = old_retention_episode(&root, 63);
    let expired = old_retention_episode(&root, 65);
    pending_start(61, "test-pending-session");
    let pending = crate::services::discord::runtime_store::tui_direct_pending_start_root().unwrap();
    fs::create_dir(pending.join("claude_63_64.json")).unwrap();

    assert_eq!(enqueue_custody_notices(&root, &CLAUDE, None).await, 0);
    assert!(!expired.exists());
    assert!(live.join("episode.json").is_file());
    assert!(unreadable.join("episode.json").is_file());
}

#[tokio::test]
async fn runtime_hygiene_owner_custody_keeps_episode_during_pending_to_inflight_handoff() {
    let env = Env::new();
    let root = custody(&env);
    let channel = 67;
    let episode = old_retention_episode(&root, channel);
    pending_start(channel, "test-pending-session");
    let pending = crate::services::discord::runtime_store::tui_direct_pending_start_root()
        .unwrap()
        .join("claude_67_68.json");
    let handoff_path = pending.clone();
    OWNER_HANDOFF.with(|slot| {
        assert!(
            slot.replace(Some(Box::new(move || {
                crate::services::discord::inflight::save_inflight_state(&row(channel, None))
                    .unwrap();
                fs::remove_file(handoff_path).unwrap();
            })))
            .is_none()
        );
    });

    assert_eq!(enqueue_custody_notices(&root, &CLAUDE, None).await, 0);
    assert!(!pending.exists(), "handoff ran between the owner probes");
    assert!(
        crate::services::discord::inflight::load_inflight_state_read_only(&CLAUDE, channel)
            .is_some()
    );
    assert!(episode.join("episode.json").is_file());
}

fn age_tree(path: &Path, timestamp: i64) {
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap().flatten() {
            age_tree(&entry.path(), timestamp);
        }
    }
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(timestamp, 0)).unwrap();
}

// Exact retention boundary and a fresh descendant both decide whether the directory is retired.
#[cfg(unix)]
#[test]
fn custody_retention_boundary_and_symlinks_never_follow_external_paths() {
    use super::custody_notice::retention::remove_expired;
    use std::os::unix::fs::symlink;
    use std::time::{SystemTime, UNIX_EPOCH};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("custody");
    let dir = root.join("episode");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&dir).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(dir.join("copy"), "held").unwrap();
    fs::write(outside.join("sentinel"), "external bytes").unwrap();
    fs::write(
        outside.join("episode.json"),
        json!({"episode": {"channel_id": 7_264_123, "anchorless": "external"}, "tui_direct": true})
            .to_string(),
    )
    .unwrap();
    let seconds = 1_700_000_000;
    let cutoff = UNIX_EPOCH + Duration::from_secs(seconds);
    let now: SystemTime = cutoff + Duration::from_secs(7 * 24 * 60 * 60);
    age_tree(&dir, seconds as i64);
    assert_eq!(
        remove_expired(&dir, cutoff + Duration::from_nanos(1), now).unwrap(),
        None,
        "recent delivery must stay"
    );
    filetime::set_file_mtime(
        dir.join("copy"),
        filetime::FileTime::from_unix_time(seconds as i64, 1),
    )
    .unwrap();
    assert_eq!(
        remove_expired(&dir, cutoff, now).unwrap(),
        None,
        "recent custody copy must stay"
    );
    age_tree(&dir, seconds as i64);
    symlink(&outside, dir.join("linked-revision")).unwrap();
    filetime::set_symlink_file_times(
        dir.join("linked-revision"),
        filetime::FileTime::from_unix_time(seconds as i64, 0),
        filetime::FileTime::from_unix_time(seconds as i64, 0),
    )
    .unwrap();
    filetime::set_file_mtime(&dir, filetime::FileTime::from_unix_time(seconds as i64, 0)).unwrap();
    let bytes = 4 + fs::symlink_metadata(dir.join("linked-revision"))
        .unwrap()
        .len();
    assert_eq!(
        remove_expired(&dir, cutoff, now).unwrap(),
        Some(bytes),
        "exactly seven days expires without traversing links"
    );
    assert!(!dir.exists(), "retirement removes the entire episode");
    assert_eq!(
        fs::read(outside.join("sentinel")).unwrap(),
        b"external bytes"
    );
    symlink(&outside, &dir).unwrap();
    assert!(
        notices(&root, &CLAUDE).is_empty(),
        "linked episode roots are never scanned"
    );
    assert!(
        remove_expired(&dir, cutoff, now).is_err(),
        "linked episode roots are never retired"
    );
    assert!(fs::symlink_metadata(&dir).unwrap().is_symlink());
}

// Both boot writers and retirement take the same stable provider sidecar lock.
#[tokio::test(flavor = "current_thread")]
async fn custody_lock_contention_preserves_pending_recovery_pg() {
    let (env, db, pool) = harness("custody lock contention")
        .await
        .expect("mandatory PostgreSQL fixture");
    tui_direct(&env, 7_264_101, true);
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    let root = custody(&env);
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        1
    );
    let before = snapshot(&root);
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.with_extension("lock"))
        .unwrap();
    lock.lock().unwrap();
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        0,
        "contended retirement must leave custody alone"
    );
    assert_eq!(snapshot(&root), before);
    assert_eq!(rows(&pool).await.len(), 1);
    drop(lock);
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        1,
        "pending recovery resumes after contention"
    );
    finish(db, pool).await;
}
