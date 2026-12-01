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
