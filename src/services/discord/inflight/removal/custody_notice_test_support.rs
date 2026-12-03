//! Custody notice fixtures: the boot custody env, its message_outbox rows and native attempts.

#[cfg(unix)]
use super::custody_notice::Notice;
use super::*;
use crate::dispatch::test_support::DispatchPostgresTestDb;
use crate::services::discord::inflight::stale_read_test_support::{Env, row};
use sqlx::PgPool;
use std::path::PathBuf;

/// target, bot, source, reason code, session key, content and status of one outbox row.
pub type Row = (String, String, String, String, String, String, String);

/// The custody env first, then the database, in the harness's lock order.
pub async fn harness(label: &str) -> Option<(Env, DispatchPostgresTestDb, PgPool)> {
    let env = Env::new();
    let db = DispatchPostgresTestDb::try_create("agentdesk_boot_custody_notice", label).await?;
    let pool = db.connect_and_migrate().await;
    Some((env, db, pool))
}

pub async fn finish(db: DispatchPostgresTestDb, pool: PgPool) {
    pool.close().await;
    db.drop().await;
}

pub async fn rows(pool: &PgPool) -> Vec<Row> {
    sqlx::query_as(
        "SELECT target, bot, source, reason_code, session_key, content, status
         FROM message_outbox WHERE source = 'boot_custody_notice' ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

pub fn custody(env: &Env) -> PathBuf {
    env.dir().with_file_name("discord_custody").join("claude")
}

pub fn episode_dirs(env: &Env) -> Vec<PathBuf> {
    let dirs = fs::read_dir(custody(env)).into_iter().flatten().flatten();
    let mut dirs: Vec<PathBuf> = dirs.map(|dir| dir.path()).collect();
    dirs.sort();
    dirs
}

/// Every file under `dir` with its bytes.
pub fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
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
pub fn tui_direct(env: &Env, channel_id: u64, transcript: bool) -> InflightTurnState {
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

#[cfg(unix)]
pub async fn seed_legacy_notice(pool: &PgPool, notice: &Notice, content: &str) -> i64 {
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
pub enum NativeOutcome {
    Unsettled,
    NotSent,
    Executed,
    Withdrawn,
}

#[cfg(unix)]
pub fn native_attempt(runtime: &Path, channel: u64, attempt: &str, outcome: NativeOutcome) {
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
    persist_native_boot_record(runtime, &record).unwrap();
}

/// A retained turn with one Posted piece and one unresolved Prepared piece at boot.
#[cfg(all(test, unix))]
pub fn replay_pending(env: &Env, channel: u64) -> crate::services::tui_o::store::ChannelStore {
    use crate::services::tui_o::shadow::{
        CaptureBatch, CapturedRecord, ShadowProvider, SourceId, capture,
    };
    use crate::services::tui_o::store::{
        InitSource, Initialized, OStore, StoreConfig, ledger::LedgerEntry,
    };
    use crate::services::tui_o::writer::pieces::{Derived, UnitDeriver};

    let row = tui_direct(env, channel, false);
    let path = PathBuf::from(row.output_path.unwrap());
    let mut bytes = Vec::new();
    let mut pieces = Vec::new();
    let mut records = Vec::new();
    let mut deriver = UnitDeriver::new(channel, ShadowProvider::Claude);
    for id in ["first", "second"] {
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
        let Some(Derived::Piece(piece)) = deriver.derive(&record).pop() else {
            panic!("expected a TUI O body piece");
        };
        pieces.push(piece);
        records.push(record);
    }
    fs::write(&path, &bytes).unwrap();
    let (dev, ino) = capture::file_identity(&fs::metadata(&path).unwrap());
    let source = SourceId {
        session_id: "fixture".into(),
        path,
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
                source,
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
                    confirmation: None,
                })
                .unwrap();
        }
    }
    writer
}

#[cfg(test)]
pub(super) fn age_tree(path: &Path, timestamp: i64) {
    if path.is_dir() {
        for entry in fs::read_dir(path).unwrap().flatten() {
            age_tree(&entry.path(), timestamp);
        }
    }
    filetime::set_file_mtime(path, filetime::FileTime::from_unix_time(timestamp, 0)).unwrap();
}

// Exact retention boundary and a fresh descendant both decide whether the directory is retired.
#[cfg(all(test, unix))]
#[test]
fn custody_retention_boundary_and_symlinks_never_follow_external_paths() {
    use super::custody_notice::{notices, retention::remove_expired};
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

#[cfg(all(test, unix))]
#[tokio::test(flavor = "current_thread")]
async fn custody_notice_finishes_after_writer_exits_abnormally_pg() {
    use super::custody_notice::spawn_boot_custody_notice;
    use crate::services::discord::inflight::stale_read_test_support::CLAUDE;
    use crate::services::tui_o::writer::{host, progress};
    use crate::test_support::wait::await_within;
    use std::time::Duration;

    let (env, db, pool) = harness("custody notice after writer abort").await.unwrap();
    let channel = 841;
    let _writer = replay_pending(&env, channel);
    super::boot_custody::preserve_before_boot_reap(&env.dir(), &CLAUDE);
    host::after_actor_abort_for_test(channel, async {
        assert!(host::process_readiness().is_hosted(channel));
        assert!(progress::read(channel).is_none());
        let task = spawn_boot_custody_notice(&CLAUDE, Some(pool.clone())).unwrap();
        await_within(task, Duration::from_secs(5)).await.unwrap();
    })
    .await;
    let notices = rows(&pool).await;
    finish(db, pool).await;
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, format!("channel:{channel}"));
}
