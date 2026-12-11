//! Resumes of one provider session whose provider exited before its SessionStart, counted until
//! the pane next logs a start; two in a row make the session stale and the next launch fresh.
use super::{Handle, HerdrTurn, HerdrTurnPorts, HostedLookup, HostedRecord, latest_logged, load};

const LIMIT: u32 = 2;

#[derive(serde::Serialize, serde::Deserialize, PartialEq)]
struct Deaths {
    session: String,
    count: u32,
    since: Option<chrono::DateTime<chrono::Utc>>,
}

fn path(logical: &str) -> String {
    crate::services::session_host::session_temp_path(logical, "dead_resume")
}

fn since(channel: u64, logical: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    latest_logged(channel, logical).map(|event| event.committed_at)
}

fn current(channel: u64, logical: &str) -> Option<Deaths> {
    let read = std::fs::read(path(logical)).ok();
    let deaths = read.and_then(|bytes| serde_json::from_slice::<Deaths>(&bytes).ok());
    deaths.filter(|deaths| deaths.since == since(channel, logical))
}

fn count(channel: u64, logical: &str, session: &str) -> u32 {
    current(channel, logical)
        .filter(|deaths| deaths.session == session)
        .map_or(0, |deaths| deaths.count)
}

pub(super) fn stale(channel: u64, logical: &str) -> Option<String> {
    current(channel, logical)
        .filter(|deaths| deaths.count >= LIMIT)
        .map(|deaths| deaths.session)
}

fn record(channel: u64, logical: &str, session: &str) {
    let deaths = Deaths {
        session: session.to_owned(),
        count: count(channel, logical, session) + 1,
        since: since(channel, logical),
    };
    let written = serde_json::to_vec(&deaths)
        .map_err(|error| error.to_string())
        .and_then(|bytes| std::fs::write(path(logical), bytes).map_err(|error| error.to_string()));
    tracing::warn!(
        channel_id = channel,
        session_id = session,
        deaths = deaths.count,
        written = ?written,
        "herdr resume: provider exited before SessionStart"
    );
}

/// Whether execution `nonce`'s provider is gone; a resume of `resumed` that died is counted once.
pub(super) fn watch<'a>(
    turn: &'a HerdrTurn<'_>,
    runtime: &'a Handle,
    ports: &'a dyn HerdrTurnPorts,
    nonce: &'a str,
    resumed: Option<&'a str>,
) -> impl FnMut() -> bool + 'a {
    let record_of = move || match runtime.block_on(load(turn.pool, &turn.owner)) {
        HostedLookup::Found(found) => match found.record {
            HostedRecord::Known(record) if record.execution_nonce == nonce => Some(record),
            _ => None,
        },
        _ => None,
    };
    let mut execution = None;
    move || {
        if execution.is_none() {
            execution = record_of();
        }
        let exited = execution
            .as_ref()
            .is_some_and(|record| ports.provider_exited(record));
        if let Some(session) = resumed.filter(|_| exited) {
            record(turn.channel_id, &turn.owner.logical_key, session);
        }
        exited
    }
}
