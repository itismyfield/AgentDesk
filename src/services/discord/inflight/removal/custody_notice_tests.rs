//! Custody notice contracts: episodes come from the real boot custody pass, and each notice is a
//! row in a real PostgreSQL message_outbox.

use super::boot_reaper::{BootReapOnce, reap_inflight_rows_at_boot_with_guard};
use super::custody_notice::retention::OWNER_HANDOFF;
use super::custody_notice::{enqueue_custody_notices, notices};
#[cfg(unix)]
use super::custody_notice_test_support::{NativeOutcome, native_attempt, seed_legacy_notice};
use super::custody_notice_test_support::{
    custody, episode_dirs, finish, harness, rows, snapshot, tui_direct,
};
use super::nondestructive_loader_tests::{CLAUDE, Env, G, row};
use super::*;
use crate::services::message_outbox::delivery_bot_for_target_session;
use serde_json::json;
use sqlx::PgPool;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// One boot: the real custody pass, then the notice pass over what it left.
async fn boot(env: &Env, pool: Option<&PgPool>) -> usize {
    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await;
    enqueue_custody_notices(&custody(env), &CLAUDE, pool).await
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

fn name(dir: &Path) -> String {
    dir.file_name().unwrap().to_string_lossy().into_owned()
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
#[tokio::test(flavor = "current_thread")]
async fn restart_notifies_an_original_once_across_custody_paths_pg() {
    use crate::services::discord::queue_io::input_owner::notice::drain;
    use crate::services::discord::queue_io::input_owner::{effect, recovery};
    use crate::services::tui_input::human_frame::history::v2::Registry;
    use crate::services::tui_input::human_frame::history::v2::native_support::Fixture;
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, PendingQueueItem};
    use poise::serenity_prelude::ChannelId;

    let (env, db, pool) = harness("restart custody notice for the same original")
        .await
        .expect("mandatory PostgreSQL fixture");
    let runtime = env.dir().with_file_name("");
    let token = "boot-notice-test";
    let namespace = format!("claude/{token}");
    let queue = |channel| {
        runtime
            .join("discord_pending_queue")
            .join(&namespace)
            .join(format!("{channel}.json"))
    };
    let item = |channel, original, text: &str| -> PendingQueueItem {
        serde_json::from_value(json!({
            "author_id":7, "channel_id":channel, "message_id":original,
            "queued_generation":1, "text":text
        }))
        .unwrap()
    };
    const ORIGINAL_BASE: u64 = 1_490_000_000_000_008_000;
    for (channel, queued_notice) in [(851_u64, Some(true)), (861, None), (871, Some(false))] {
        let original = ORIGINAL_BASE + channel;
        // The same original has two independently retained attempts.
        for incarnation in [1, 2] {
            let fixture = Fixture::at_namespace(
                runtime.join(format!("history-{original}-{incarnation}.json")),
                channel,
                original,
                true,
                json!({"host":"herdr","owner":"fixture-pane","root":"/test","execution_nonce":incarnation.to_string()}),
                &namespace,
            );
            fixture
                .history
                .native_not_sent_blocking(&namespace, &fixture.ticket)
                .unwrap();
            let record = fixture
                .history
                .native_boot_record(&namespace, &fixture.ticket)
                .unwrap();
            persist_native_boot_record(&runtime, &record).unwrap();

            if let Some(already_announced) = queued_notice
                && incarnation == 1
            {
                let registry = ChannelMailboxRegistry::default();
                let handle = registry.handle(ChannelId::new(channel));
                handle
                    .v2_adopt(queue(channel), namespace.clone())
                    .await
                    .unwrap();
                handle
                    .v2_admit_ticket(
                        item(channel, original, "retained original"),
                        "retained-original".into(),
                    )
                    .await
                    .unwrap();
                let attempt =
                    serde_json::from_value(fixture.ticket.key["attempt"].clone()).unwrap();
                handle
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().ok_or("no input owner")?;
                        let key = owner.reserve_unit(attempt, |item| {
                            Some((String::new(), item.text.clone()))
                        })?;
                        drop(owner.arm(&key, 1)?);
                        owner.tick(40_000)
                    })
                    .await
                    .unwrap();
                if already_announced {
                    assert_eq!(drain(&pool, &handle, "claude", channel).await.unwrap(), 1);
                    assert_eq!(
                        sqlx::query("UPDATE message_outbox SET status='sent', sent_at=NOW() WHERE source='retained_input_notice'")
                            .execute(&pool).await.unwrap().rows_affected(),
                        1
                    );
                }
            }
        }
    }

    assert_eq!(episode_dirs(&env).len(), 3);
    boot(&env, Some(&pool)).await;
    boot(&env, Some(&pool)).await;

    // The V1 bootstrap leaves this read-only file to the V2 owner, including its owed notice.
    use crate::services::turn_orchestrator::{load_pending_queues, v2_channels};
    assert!(load_pending_queues(&CLAUDE, token).0.is_empty());
    let channel = ChannelId::new(871);
    assert!(v2_channels(&CLAUDE, token).contains(&channel));
    let restarted = ChannelMailboxRegistry::default();
    let handle = restarted.handle(channel);
    let recover = || {
        recovery::recover(
            &handle,
            (queue(channel.get()), namespace.clone()),
            Registry::at(runtime.join("restarted-history.json")),
            Some(&pool),
            ("claude", channel.get(), 50_000),
        )
    };
    assert_eq!(recover().await, Ok(1));
    assert_eq!(recover().await, Ok(0));
    let new_id = ORIGINAL_BASE + channel.get() + 1;
    handle
        .v2_admit_ticket(
            item(channel.get(), new_id, "new human input"),
            "new-original".into(),
        )
        .await
        .unwrap();
    handle.v2_request(|slot| {
        let owner = slot.as_mut().ok_or("no input owner")?;
        let attempt = serde_json::from_value(json!({"nonce":"fresh","provider":"claude",
            "target":{"host":"herdr","owner":"fixture-pane","root":"/test","execution_nonce":"fresh"},
            "source":{"kind":"pre_source"}})).map_err(|error| error.to_string())?;
        owner.reserve_unit(attempt, |item| Some((String::new(), item.text.clone()))).map(drop)
    }).await.unwrap();
    let leaf: effect::Leaf = Box::new(|frame| {
        assert_eq!(frame, "new human input");
        Ok(effect::Completion::Submitted)
    });
    assert_eq!(
        effect::run(&handle, Arc::new(|| 50_001), leaf).await,
        Ok(effect::Completion::Submitted)
    );

    let notices = rows(&pool).await;
    finish(db, pool).await;
    let pending: Vec<_> = notices.iter().filter(|row| row.6 == "pending").collect();
    assert_eq!(
        pending.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
        ["channel:861"],
        "only the previously unannounced original can still post: {notices:?}"
    );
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

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn sent_input_notice_is_not_reposted_across_reboots_and_attempts_pg() {
    let (env, db, pool) = harness("input notice once across reboots")
        .await
        .expect("mandatory PostgreSQL fixture");
    let (runtime, channel) = (env.dir().with_file_name(""), 791);
    native_attempt(&runtime, channel, "first-boot", NativeOutcome::NotSent);
    assert_eq!(boot(&env, Some(&pool)).await, 1);
    boot(&env, Some(&pool)).await;
    assert_eq!(rows(&pool).await.len(), 1);
    settle(&pool, "sent").await;
    native_attempt(&runtime, channel, "second-boot", NativeOutcome::NotSent);
    let [episode] = episode_dirs(&env).try_into().unwrap();
    let revisions = fs::read_dir(&episode).unwrap().flatten();
    assert!(revisions.filter(|rev| rev.path().is_dir()).count() >= 2);
    let reboots = [boot(&env, Some(&pool)).await, boot(&env, Some(&pool)).await];
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert_eq!(reboots, [0, 0]);
    let statuses: Vec<_> = notices.iter().map(|row| row.6.as_str()).collect();
    assert_eq!(statuses, ["sent"], "{notices:?}");
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_input_notice_follows_the_channel_bound_session_pg() {
    use crate::db::turns::TerminalOutcome;
    use crate::services::discord::receipt_settle;
    use crate::services::tui_prompt_dedupe::binding_events as p5;

    let (env, db, pool) = harness("not-sent input of an old or the bound session")
        .await
        .expect("mandatory PostgreSQL fixture");
    let runtime = env.dir().with_file_name("");
    p5::set_test_root(Some(&runtime));
    let bind = |channel, session, path: &std::path::Path| {
        let proposal = p5::Proposal {
            channel_id: channel,
            provider: "claude",
            tmux_session: "bound",
            session_id: Some(session),
            path: path.to_str().unwrap(),
            replaced: None,
            cause: p5::CauseSource::Hook(p5::BindingCause::Startup),
            hook: None,
        };
        assert_eq!(
            p5::record_source(&proposal).unwrap(),
            p5::Committed::Appended
        );
    };
    // Old session: the channel was rebound to another transcript before the restart.
    let (old, bound) = (791, 795);
    native_attempt(&runtime, old, "stale", NativeOutcome::NotSent);
    let fresh = runtime.join("fresh-session.jsonl");
    fs::write(&fresh, "fresh\n").unwrap();
    bind(old, "fresh", &fresh);
    // Bound session: a real loss stays announced after an unrelated later turn completed.
    native_attempt(&runtime, bound, "lost", NativeOutcome::NotSent);
    bind(bound, "native", &runtime.join("history-lost.jsonl"));
    let mut later = row(bound, None);
    later.user_msg_id = bound + 2;
    let completed = TerminalOutcome::Completed;
    assert!(receipt_settle::record(Some(&pool), &later, completed, chrono::Utc::now()).await);
    let enqueued = enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    p5::set_test_root(None);
    finish(db, pool).await;
    let targets: Vec<_> = notices.iter().map(|row| row.0.as_str()).collect();
    assert_eq!((enqueued, targets), (1, vec!["channel:795"]));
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
    use crate::services::discord::outbound::notification_policy::{
        HEADLESS_DELIVERY_REASON, SCHEDULED_ROUTINE_DELIVERY_REASON,
    };
    for (state, status, nonce, reason) in [
        (
            &sent,
            "sent",
            sent.turn_nonce.as_deref(),
            SCHEDULED_ROUTINE_DELIVERY_REASON,
        ),
        (
            &boot,
            "sent",
            sent.turn_nonce.as_deref(),
            HEADLESS_DELIVERY_REASON,
        ),
        (
            &pending,
            "pending",
            pending.turn_nonce.as_deref(),
            HEADLESS_DELIVERY_REASON,
        ),
    ] {
        let message = OutboxMessage {
            target: &format!("channel:{}", state.channel_id),
            content: "fixture body",
            bot: "claude",
            source: "headless_turn",
            reason_code: Some(reason),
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
fn replay_pending(env: &Env, channel: u64) -> crate::services::tui_o::store::ChannelStore {
    let path = PathBuf::from(tui_direct(env, channel, false).output_path.unwrap());
    seed_replay_store(env, channel, &path, &["first", "second"]).0
}

#[cfg(unix)]
fn seed_replay_store(
    env: &Env,
    channel: u64,
    path: &Path,
    ids: &[&str],
) -> (
    crate::services::tui_o::store::ChannelStore,
    crate::services::tui_o::shadow::SourceId,
    u64,
) {
    use crate::services::tui_o::shadow::{
        CaptureBatch, CapturedRecord, ShadowProvider, SourceId, capture,
    };
    use crate::services::tui_o::store::{
        InitSource, Initialized, OStore, StoreConfig, ledger::LedgerEntry,
    };
    use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};

    let mut bytes = Vec::new();
    let mut pieces = Vec::new();
    let mut records = Vec::new();
    let mut deriver = UnitDeriver::new(channel, ShadowProvider::Claude);
    let mut turn_offset = 0;
    for &id in ids {
        let line = serde_json::to_vec(&serde_json::json!({
            "type": "assistant", "apiBlockIndex": 0,
            "message": {"id": id, "content": [{"type": "text", "text": id}]}
        }))
        .unwrap();
        let start = bytes.len() as u64;
        bytes.extend_from_slice(&line);
        bytes.push(b'\n');
        let record = CapturedRecord {
            start,
            end: bytes.len() as u64,
            line,
        };
        if id == "prior" {
            turn_offset = record.end;
        } else {
            let Some(Derived::Piece(piece)) = deriver.derive(&record).pop() else {
                panic!("expected a TUI O body piece");
            };
            pieces.push(piece);
        }
        records.push(record);
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, &bytes).unwrap();
    let (dev, ino) = capture::file_identity(&fs::metadata(path).unwrap());
    let source = SourceId {
        session_id: "fixture".into(),
        path: path.to_path_buf(),
        dev,
        ino,
    };
    let runtime = env.dir().parent().unwrap().to_path_buf();
    let store = OStore::open_if_enabled(&StoreConfig { enabled: true }, &runtime)
        .unwrap()
        .unwrap();
    let at = chrono::Utc::now();
    store
        .init_fixture_channel(&Initialized {
            initial_binding_seq: None,
            channel,
            sources: vec![InitSource {
                source_id: source.clone(),
                delivery_start: 0,
                prefix_hash: super::boot_custody::sha(b""),
            }],
            initial_anchor: 100,
            build_digest: "fixture".into(),
            at,
            policy_parent: None,
        })
        .unwrap();
    let era = store
        .begin_fixture_era(&[], at, |_| unreachable!())
        .unwrap();
    let mut writer = store.open_channel(&era, channel).unwrap().unwrap();
    writer
        .append_spool(
            &CaptureBatch {
                source: source.clone(),
                records,
                captured_through: bytes.len() as u64,
            },
            &super::boot_custody::sha(&bytes),
        )
        .unwrap();
    for (serial, piece) in pieces.into_iter().enumerate() {
        let serial = serial as u64;
        writer
            .append_ledger(LedgerEntry::Prepared {
                tool_card_members: Vec::new(),
                serial,
                unit_key: piece.unit_key,
                piece_index: piece.index,
                payload: piece.payload,
                anchor_id: 100 + serial,
                epoch: 1,
                local_retry: None,
                notice_origin: None,
                reply_to: None,
            })
            .unwrap();
        if serial == 0 {
            writer
                .append_ledger(LedgerEntry::Posted {
                    serial,
                    msg_id: 101,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                })
                .unwrap();
        }
    }
    (writer, source, turn_offset)
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn managed_turn_boot_output_notice_reconciles_herdr_turn_start_pg() {
    use crate::services::discord::inflight::herdr_turn_evidence::PersistedHerdrTurnStart;
    use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
    use crate::services::tui_o::shadow::{CaptureBatch, CapturedRecord};
    use crate::services::tui_o::store::ledger::LedgerEntry;
    use std::io::Write;

    let (env, db, pool) = harness("managed turn herdr turn start replay")
        .await
        .unwrap();
    let runtime = env.dir().parent().unwrap().to_path_buf();
    let (posted, partial, no_slice) = (871, 881, 891);
    let mut posted_tail = None;
    for channel in [posted, partial, no_slice] {
        let exec = format!("exec-{channel}");
        native_attempt(&runtime, channel, &exec, NativeOutcome::Executed);
        let mut state = row(channel, None);
        (state.output_path, state.turn_start_offset) = (None, None);
        state.hosted_execution_nonce = Some(exec.clone());
        if channel != no_slice {
            let path = runtime.join(format!("{channel}.jsonl"));
            let (mut writer, source, offset) =
                seed_replay_store(&env, channel, &path, &["prior", "first", "second"]);
            assert!(offset > 0);
            let file = (source.dev, source.ino);
            if channel == posted {
                let posted = LedgerEntry::Posted {
                    serial: 1,
                    msg_id: 102,
                    tool_card_members: Vec::new(),
                    confirmation: None,
                };
                writer.append_ledger(posted).unwrap();
                posted_tail = Some((writer, source));
            }
            let start = HerdrTurnStart {
                execution_nonce: exec,
                source: path,
                file: Some(file),
                offset,
                submitted_at: None,
            };
            state.herdr_turn_start = Some(PersistedHerdrTurnStart {
                turn_nonce: state.turn_nonce.clone().unwrap(),
                start,
            });
        }
        env.seed(&state, 0);
    }

    reap_inflight_rows_at_boot_with_guard(&BootReapOnce::default(), &CLAUDE, None).await;
    let (mut writer, source) = posted_tail.unwrap();
    let mut all_bytes = fs::read(&source.path).unwrap();
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&source.path)
        .unwrap();
    let mut next_records = Vec::new();
    for entry in [
        json!({"type": "user", "message": {"role": "user", "content": "next turn"}}),
        json!({"type": "assistant", "apiBlockIndex": 0, "message": {"id": "turn-b", "content": [{"type": "text", "text": "turn-b"}]}}),
    ] {
        let line = serde_json::to_vec(&entry).unwrap();
        let start = all_bytes.len() as u64;
        file.write_all(&line).unwrap();
        file.write_all(b"\n").unwrap();
        all_bytes.extend_from_slice(&line);
        all_bytes.push(b'\n');
        next_records.push(CapturedRecord {
            start,
            end: all_bytes.len() as u64,
            line,
        });
    }
    writer
        .append_spool(
            &CaptureBatch {
                source,
                records: next_records,
                captured_through: all_bytes.len() as u64,
            },
            &super::boot_custody::sha(&all_bytes),
        )
        .unwrap();
    age_tree(&custody(&env), chrono::Utc::now().timestamp() - 61);
    let enqueued = enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    finish(db, pool).await;

    let mut targets: Vec<_> = notices.iter().map(|row| row.0.as_str()).collect();
    targets.sort_unstable();
    assert_eq!((enqueued, targets), (2, vec!["channel:881", "channel:891"]));
    assert!(notices.iter().all(|row| {
        row.5.lines().next() == Some("⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.")
    }));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_output_notice_waits_for_tui_o_replay_pg() {
    use crate::services::tui_o::store::ledger::LedgerEntry;

    let (env, db, pool) = harness("boot output replay").await.unwrap();
    let (posted, missed) = (821, 831);
    let mut delivered = replay_pending(&env, posted);
    let mut rejected = replay_pending(&env, missed);

    let while_pending = boot(&env, Some(&pool)).await;
    delivered
        .append_ledger(LedgerEntry::Posted {
            serial: 1,
            msg_id: 102,
            tool_card_members: Vec::new(),
            confirmation: None,
        })
        .unwrap();
    rejected
        .append_ledger(LedgerEntry::Rejected {
            serial: 1,
            status: 403,
        })
        .unwrap();
    enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    finish(db, pool).await;

    assert_eq!(while_pending, 0, "replay can still settle both turns");
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, format!("channel:{missed}"));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn boot_output_notice_waits_for_the_live_turn_to_end_pg() {
    use crate::services::provider::CancelToken;
    use crate::services::tui_o::store::ledger::LedgerEntry;
    use crate::services::tui_o::writer::progress::{ChannelProgress, Publisher};
    use crate::services::turn_orchestrator::{ChannelMailboxRegistry, QueuePersistenceContext};
    use poise::serenity_prelude::{ChannelId, MessageId, UserId};

    let (env, db, pool) = harness("boot output beside a live turn").await.unwrap();
    let (posted, missed) = (851, 861);
    let mut delivered = replay_pending(&env, posted);
    let mut rejected = replay_pending(&env, missed);
    rejected
        .append_ledger(LedgerEntry::Rejected {
            serial: 1,
            status: 403,
        })
        .unwrap();
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    let registry = ChannelMailboxRegistry::default();
    let mut writers = Vec::new();
    for channel in [posted, missed] {
        let row = load_inflight_state_read_only(&CLAUDE, channel).unwrap();
        let token = Arc::new(CancelToken::from_persisted_turn_nonce(row.turn_nonce));
        assert!(
            registry
                .handle(ChannelId::new(channel))
                .try_start_turn(
                    token,
                    UserId::new(row.request_owner_user_id),
                    MessageId::new(row.user_msg_id),
                )
                .await
        );
        let writer = Publisher::new(channel);
        writer.publish(ChannelProgress::default());
        writers.push(writer);
    }

    enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
    let while_live = rows(&pool).await;
    delivered
        .append_ledger(LedgerEntry::Posted {
            serial: 1,
            msg_id: 102,
            tool_card_members: Vec::new(),
            confirmation: None,
        })
        .unwrap();
    for channel in [posted, missed] {
        registry
            .handle(ChannelId::new(channel))
            .finish_turn(QueuePersistenceContext::new(&CLAUDE, "test", None))
            .await;
    }
    enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await;
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert!(
        while_live.is_empty(),
        "custody warned while replay could still advance"
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, format!("channel:{missed}"));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn custody_notice_waits_for_writer_start_and_finishes_after_abort_pg() {
    use super::custody_notice::spawn_boot_custody_notice;
    use crate::services::discord::inflight::stale_read_test_support::CLAUDE;
    use crate::services::tui_o::writer::{host, progress};
    use crate::test_support::wait::await_within;
    use std::time::Duration;

    let (env, db, pool) = harness("custody notice after writer abort").await.unwrap();
    let channel = 841;
    let _writer = replay_pending(&env, channel);
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    let (starting, ()) = host::after_actor_abort_for_test(
        channel,
        async {
            assert!(host::process_readiness().is_hosted(channel));
            assert!(host::process_readiness().undelivered(channel).is_none());
            assert!(progress::read(channel).is_none());
            enqueue_custody_notices(&custody(&env), &CLAUDE, Some(&pool)).await
        },
        async {
            assert!(host::process_readiness().is_hosted(channel));
            assert!(progress::read(channel).is_none());
            age_tree(&custody(&env), chrono::Utc::now().timestamp() - 61);
            let task = spawn_boot_custody_notice(&CLAUDE, Some(pool.clone())).unwrap();
            await_within(task, Duration::from_secs(5)).await.unwrap();
        },
    )
    .await;
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert_eq!(
        starting, 0,
        "a claimed writer still starting can replay the turn"
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, format!("channel:{channel}"));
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

fn age_tree(path: &Path, timestamp: i64) {
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap().flatten() {
            age_tree(&entry.path(), timestamp);
        }
    }
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(timestamp, 0)).unwrap();
}

#[tokio::test]
async fn archive_expiry_moves_old_tui_direct_custody_without_delivery_proof() {
    let env = Env::new();
    let root = custody(&env);
    old_notice(&root, 7_264_010, "old-direct", false);
    old_notice(&root, 7_264_011, "recent-direct", false);
    let old = root.join("old-direct");
    age_tree(&old, chrono::Utc::now().timestamp() - 8 * 24 * 60 * 60);
    let before = snapshot(&old);
    assert_eq!(notices(&root, &CLAUDE).len(), 2);

    for _ in 0..2 {
        assert_eq!(enqueue_custody_notices(&root, &CLAUDE, None).await, 0);
        assert!(
            !old.exists(),
            "old TUI-direct custody must leave the active tree"
        );
        assert!(root.join("recent-direct/episode.json").is_file());
        assert_eq!(notices(&root, &CLAUDE).len(), 1);
        let archive = root.with_file_name("archive").join("claude");
        let archived: Vec<_> = fs::read_dir(archive)
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(archived.len(), 1);
        let copy = archived[0].path().join("old-direct");
        let expected: Vec<_> = before
            .iter()
            .map(|(path, bytes)| (copy.join(path.strip_prefix(&old).unwrap()), bytes.clone()))
            .collect();
        assert_eq!(snapshot(&copy), expected);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn custody_retention_archives_all_old_delivery_states_pg() {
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
    let mut expected: Vec<_> = cases
        .iter()
        .map(|(name, ..)| *name)
        .chain(["no-outbox-proof"])
        .flat_map(|name| snapshot(&root.join(name)))
        .map(|(path, bytes)| (path.strip_prefix(&root).unwrap().to_owned(), bytes))
        .collect();
    expected.sort();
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
    assert_eq!(
        enqueue_custody_notices(&root, &CLAUDE, Some(&pool)).await,
        0
    );
    drop(guard);
    assert_eq!(episode_dirs(&env), vec![malformed.clone()]);
    assert_eq!(snapshot(&malformed), unknown);
    let archive = root.with_file_name("archive").join("claude");
    let mut archived: Vec<_> = snapshot(&archive)
        .into_iter()
        .map(|(path, bytes)| {
            let relative: PathBuf = path
                .strip_prefix(&archive)
                .unwrap()
                .components()
                .skip(1)
                .collect();
            (relative, bytes)
        })
        .collect();
    archived.sort();
    assert_eq!(archived, expected);
    let text = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let audits: Vec<_> = text
        .lines()
        .filter(|line| line.contains("expired runtime record archived"))
        .collect();
    assert_eq!(audits.len(), cases.len() + 1, "{text}");
    assert!(audits.iter().all(|line| {
        line.contains("reason=\"custody_expired\"")
            && line.contains("age_seconds=")
            && line.contains("path=")
            && line.contains("archive=")
    }));
    assert_eq!(rows(&pool).await.len(), cases.len());
    finish(db, pool).await;
}

// Exact retention boundary and a fresh descendant both decide whether the directory is retired.
#[cfg(unix)]
#[test]
fn custody_retention_boundary_and_symlinks_never_follow_external_paths() {
    use super::custody_notice::{notices, retention::archive_expired};
    use crate::services::discord::inflight::stale_read_test_support::CLAUDE;
    use serde_json::json;
    use std::os::unix::fs::symlink;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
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
    assert!(!archive_expired(&dir, now, || true).unwrap());
    filetime::set_file_mtime(
        dir.join("copy"),
        filetime::FileTime::from_unix_time(seconds as i64, 1),
    )
    .unwrap();
    assert!(!archive_expired(&dir, now + Duration::from_nanos(1), || true).unwrap());
    age_tree(&dir, seconds as i64);
    symlink(&outside, dir.join("linked-revision")).unwrap();
    filetime::set_symlink_file_times(
        dir.join("linked-revision"),
        filetime::FileTime::from_unix_time(seconds as i64, 0),
        filetime::FileTime::from_unix_time(seconds as i64, 0),
    )
    .unwrap();
    filetime::set_file_mtime(&dir, filetime::FileTime::from_unix_time(seconds as i64, 0)).unwrap();
    assert!(!archive_expired(&dir, now, || true).unwrap());
    assert!(archive_expired(&dir, now + Duration::from_nanos(1), || true).unwrap());
    assert!(!dir.exists());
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
        archive_expired(&dir, now, || true).is_err(),
        "linked episode roots are never retired"
    );
    assert!(fs::symlink_metadata(&dir).unwrap().is_symlink());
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

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn restart_cut_hands_off_exact_custody_aliases_without_reposting_pg() {
    use crate::services::tui_o::shadow::ShadowProvider;
    use crate::services::tui_o::store::restart_notice::{self, Intent};

    let (env, db, pool) = harness("restart notice aliases").await.unwrap();
    let policy = crate::services::tui_o::cutover::test_override::force_channels(&[
        (
            5_998_191,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        ),
        (
            5_998_192,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        ),
        (
            5_998_193,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        ),
        (
            5_998_194,
            crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
        ),
    ]);
    for (channel, status) in [
        (5_998_191, "pending"),
        (5_998_192, "processing"),
        (5_998_193, "sent"),
    ] {
        let mut row = tui_direct(&env, channel, true);
        row.born_generation = G - 1;
        env.seed(&row, 0);
        super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
        let mut notice = notices(&custody(&env), &CLAUDE)
            .into_iter()
            .find(|notice| notice.target == format!("channel:{channel}"))
            .unwrap();
        let warning = "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.";
        let anchor_alias = notice.session.clone();
        let anchored = seed_legacy_notice(&pool, &notice, warning).await;
        let intent = Intent::exact(
            channel,
            ShadowProvider::Claude,
            row.turn_nonce.as_deref(),
            row.born_generation,
        )
        .unwrap();
        notice.session = format!("boot_custody/claude/{}", intent.turn_nonce);
        let nonce = seed_legacy_notice(&pool, &notice, warning).await;
        assert_ne!(anchored, nonce);
        if status == "pending" {
            let claimed: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
                "UPDATE message_outbox SET status = 'processing', claim_owner = 'foreign',
                        claimed_at = NOW(), custody_notice_validated = TRUE WHERE id = $1
                  RETURNING claimed_at",
            )
            .bind(anchored)
            .fetch_one(&pool)
            .await
            .unwrap();
            let foreign = crate::services::tui_o::cutover::test_override::force_foreign(
                &[(
                    channel,
                    crate::services::agent_protocol::RuntimeHandoffKind::ClaudeTui,
                )],
                "original-home",
            );
            let remote = tempfile::tempdir().unwrap();
            let fence = env
                .with_root(remote.path(), async {
                    super::custody_notice::fence_custody_notice(
                        &pool,
                        anchored,
                        &notice.target,
                        &anchor_alias,
                        ("foreign", claimed),
                    )
                    .await
                    .unwrap()
                })
                .await;
            assert_eq!(
                fence,
                crate::services::message_outbox_circuit_authority::DeliveryFenceOutcome::Fenced
            );
            let held: String =
                sqlx::query_scalar("SELECT status FROM message_outbox WHERE id = $1")
                    .bind(anchored)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(held, "held");
            drop(foreign);
        }
        let exposed = status != "pending";
        if exposed {
            sqlx::query(
                "UPDATE message_outbox SET status = $2, claimed_at = NOW(),
                        delivery_fence_checked_at = NOW() WHERE id = $1",
            )
            .bind(nonce)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
        }
        for _ in 0..2 {
            super::custody_notice::record_restart_cut(&pool, &CLAUDE, &row, &intent)
                .await
                .unwrap();
        }
        let pending = restart_notice::pending(&crate::config::runtime_root().unwrap(), channel);
        assert_eq!(pending, if exposed { vec![] } else { vec![intent] });
        let statuses: Vec<String> = sqlx::query_scalar(
            "SELECT status FROM message_outbox WHERE id IN ($1, $2) ORDER BY id",
        )
        .bind(anchored)
        .bind(nonce)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            statuses,
            ["cancelled", if exposed { status } else { "cancelled" }]
        );
    }

    let channel = 5_998_194;
    let mut row = tui_direct(&env, channel, true);
    row.born_generation = G - 1;
    row.user_msg_id = 0;
    row.turn_start_offset = Some(0);
    let root = custody(&env);
    earlier_build_episode(&root, &row, "legacy-anchorless-cut");
    let dir = root.join("legacy-anchorless-cut");
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("episode.json")).unwrap()).unwrap();
    let hash = super::boot_custody::sha(marker["episode"].to_string().as_bytes());
    let mut notice = notices(&root, &CLAUDE)
        .into_iter()
        .find(|notice| notice.dir == dir)
        .unwrap();
    notice.session = format!("boot_custody/claude/{hash}");
    let id = seed_legacy_notice(
        &pool,
        &notice,
        "⚠️ 재시작으로 이 턴 출력 일부가 전달되지 않았을 수 있음.",
    )
    .await;
    sqlx::query("UPDATE message_outbox SET status='sent' WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let intent = Intent::exact(
        channel,
        ShadowProvider::Claude,
        row.turn_nonce.as_deref(),
        row.born_generation,
    )
    .unwrap();
    let runtime = crate::config::runtime_root().unwrap();
    assert!(
        super::custody_notice::record_restart_cut(&pool, &CLAUDE, &row, &intent)
            .await
            .is_err()
    );
    assert!(restart_notice::pending(&runtime, channel).is_empty());
    let revision = dir.join("rev-0000");
    let copy = fs::read(revision.join("0-row.json")).unwrap();
    fs::write(revision.join("manifest.json"), json!({
        "complete": true,
        "entries": [{"kind": "row", "copy": "0-row.json", "sha256": super::boot_custody::sha(&copy)}]
    }).to_string()).unwrap();
    super::custody_notice::record_restart_cut(&pool, &CLAUDE, &row, &intent)
        .await
        .unwrap();
    assert!(restart_notice::pending(&runtime, channel).is_empty());
    drop(policy);
    finish(db, pool).await;
}
