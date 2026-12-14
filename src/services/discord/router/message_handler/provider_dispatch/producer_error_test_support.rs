//! The bridge tests' handle on intake's own conversion of a provider `Err` into the turn's frame.

use std::path::Path;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use serde_json::Value;
use sqlx::PgPool;

use crate::db::dispatched_sessions::hosted_execution::HostedRecord;
use crate::services::agent_protocol::StreamMessage;
use crate::services::provider::CancelToken;
use crate::services::tui_o::exact_episode::{EpisodeEvidence, EpisodeMetadata, ExactEpisodePin};

const PROVIDER_LIMIT: Duration = Duration::from_secs(30);

/// The frame intake sends the bridge for an executor `Err` outside a managed submission.
pub(in crate::services::discord) fn producer_error_frame(
    channel_id: u64,
    error: String,
) -> Option<StreamMessage> {
    super::producer_error(None, channel_id, error)
}

pub(super) fn fixture_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

pub(super) async fn load_hosted_record(pool: &PgPool, channel: u64) -> HostedRecord {
    let raw: Option<Value> =
        sqlx::query_scalar("SELECT hosted_execution FROM sessions WHERE channel_id = $1")
            .bind(channel.to_string())
            .fetch_one(pool)
            .await
            .unwrap();
    HostedRecord::decode(raw.as_ref())
}

pub(super) fn fixture_pin(
    rt: &tokio::runtime::Runtime,
    pool: &PgPool,
    strict: bool,
    owner: &str,
) -> Option<ExactEpisodePin> {
    if !strict && !owner.contains("strict-") {
        return None;
    }
    let EpisodeEvidence::Pin(mut pin) = crate::services::tui_o::exact_episode::tests::fixture()
        .remove(0)
        .evidence
    else {
        panic!("pin fixture");
    };
    pin.episode = uuid::Uuid::new_v4();
    pin.owner = owner.to_owned();
    pin.source = None;
    let evidence = EpisodeMetadata::new(
        pin.episode,
        uuid::Uuid::new_v4(),
        EpisodeEvidence::Pin(pin.clone()),
    );
    rt.block_on(crate::services::tui_o::exact_pg::record_episode_evidence(
        true, pool, &evidence,
    ))
    .unwrap();
    Some(pin)
}

pub(super) fn record_fixture_attempt(
    rt: &tokio::runtime::Runtime,
    pool: &PgPool,
    pin: &ExactEpisodePin,
    attempts: &Mutex<Vec<i64>>,
) {
    use crate::services::tui_o::{exact_episode::Authority, exact_pg};
    rt.block_on(async {
        let mut connection = pool.acquire().await.unwrap();
        let resolution = exact_pg::resolve_in_tx(&mut connection, pin.episode).await.unwrap();
        let attempted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM public.delivery_journal_events WHERE canonical_payload->>'episode'=$1 AND canonical_payload->'evidence'->>'type'='InputAttemptBegun'",
        ).bind(pin.episode.to_string()).fetch_one(&mut *connection).await.unwrap();
        attempts.lock().unwrap().push(attempted);
        let expected = if attempted == 0 { Authority::Policy } else { Authority::Pending };
        assert_eq!(resolution.authority(), expected);
    });
}

pub(super) fn finish_provider(
    finished: &AtomicBool,
    cancel: &CancelToken,
    play: impl FnOnce(),
    join: impl FnOnce() -> (Result<(), String>, Vec<StreamMessage>),
) -> (Result<(), String>, Vec<StreamMessage>) {
    let played = std::panic::catch_unwind(std::panic::AssertUnwindSafe(play));
    let deadline = Instant::now() + PROVIDER_LIMIT;
    while played.is_ok() && !finished.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let outlived = played.is_ok() && !finished.load(Ordering::SeqCst);
    if played.is_err() || outlived {
        cancel.cancelled.store(true, Ordering::SeqCst);
    }
    let (result, messages) = join();
    if let Err(panic) = played {
        std::panic::resume_unwind(panic);
    }
    if outlived {
        (
            Err(format!("the turn outlived its provider: {result:?}")),
            messages,
        )
    } else {
        (result, messages)
    }
}

pub(super) fn wait_for(finished: &AtomicBool, what: &str, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + PROVIDER_LIMIT;
    while !done() {
        if finished.load(Ordering::SeqCst) {
            return false;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

pub(super) fn append(path: &Path, lines: &[Value]) {
    use std::io::Write;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for line in lines {
        writeln!(file, "{line}").unwrap();
    }
}
