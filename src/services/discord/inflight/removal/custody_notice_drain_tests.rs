//! Custody notices drained by the real outbox worker.

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use crate::services::discord::inflight::removal::boot_custody::preserve_before_boot_reap;
use crate::services::discord::inflight::removal::custody_notice::{
    BEFORE_BOOT_CUSTODY_RETRY, BootCustodyRetryPause, enqueue_custody_notices, notices, retention,
    spawn_boot_custody_notice,
};
use crate::services::discord::inflight::removal::custody_notice_test_support::{
    NativeOutcome, custody, episode_dirs, finish, harness, native_attempt, rows,
    seed_legacy_notice, snapshot, tui_direct,
};
use crate::services::discord::inflight::stale_read_test_support::{CLAUDE, row};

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
    preserve_before_boot_reap(&env.dir(), &CLAUDE);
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
    preserve_before_boot_reap(&env.dir(), &CLAUDE);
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
    preserve_before_boot_reap(&env.dir(), &CLAUDE);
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

    let lock = retention::lock(&custody, true).unwrap();
    let waiting_for_lock = Arc::new(Notify::new());
    let subscriber = tracing_subscriber::registry().with(ObserveLockWait(waiting_for_lock.clone()));
    crate::logging::test_capture::pin_callsite_interest();
    let exited_under_contention = {
        let _dispatch = tracing::subscriber::set_default(subscriber);
        let mut task = spawn_boot_custody_notice(&CLAUDE, Some(pool.clone()))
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
            let second_lock = retention::lock(&custody, false)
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
    preserve_before_boot_reap(&env.dir(), &CLAUDE);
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
