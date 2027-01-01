use std::time::{Duration, Instant};

use crate::services::claude::hosted_unanswered_stop;
use crate::services::claude_tui::host_input::{HostedPane, InputRun};
use crate::services::session_host::Osc7501State;
use crate::services::session_host::hosted_run::HostedRun;

const PUT_BACK: Duration = Duration::from_millis(500);
const REST_POLL: Duration = Duration::from_millis(100);
const REST_WAIT: Duration = Duration::from_secs(30);

fn came_to_rest(target: &dyn HostedRun) -> bool {
    let started = Instant::now();
    loop {
        match target.reported() {
            Some(Osc7501State::Working | Osc7501State::Blocked) | None => {}
            Some(_) => return true,
        }
        if started.elapsed() >= REST_WAIT {
            return false;
        }
        std::thread::sleep(REST_POLL);
    }
}

pub fn stamped_at(transcript: &str, row: u64) -> Option<chrono::DateTime<chrono::Utc>> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    let mut file = std::fs::File::open(transcript).ok()?;
    file.seek(SeekFrom::Start(row)).ok()?;
    let mut line = String::new();
    BufReader::new(file).read_line(&mut line).ok()?;
    let record: serde_json::Value = serde_json::from_str(&line).ok()?;
    let stamp = chrono::DateTime::parse_from_rfc3339(record.get("timestamp")?.as_str()?);
    Some(stamp.ok()?.to_utc())
}

fn put_back(transcript: &str, submitted_at: chrono::DateTime<chrono::Utc>) -> bool {
    let read = || {
        let mut file = std::fs::File::open(transcript).ok()?;
        let len = file.metadata().ok()?.len();
        hosted_unanswered_stop::read(&mut file, submitted_at, len)?.prompt
    };
    read().is_some()
}

pub(crate) fn clear_put_back(
    target: &dyn HostedPane,
    logical: &str,
    transcript: &str,
    submitted_at: chrono::DateTime<chrono::Utc>,
) -> Option<InputRun> {
    crate::services::claude_tui::composer_lock::with_composer_mutation_lock(logical, || {
        put_back(transcript, submitted_at).then(|| target.empty_composer())
    })
}

pub fn spawn(
    target: Box<dyn HostedRun>,
    logical: String,
    transcript: String,
    submitted_at: chrono::DateTime<chrono::Utc>,
    release: impl FnOnce() + Send + 'static,
) {
    let cleanup = move || {
        std::thread::sleep(PUT_BACK);
        let rested = came_to_rest(&*target);
        let run = clear_put_back(&*target, &logical, &transcript, submitted_at);
        let released = rested && run == Some(InputRun::Applied);
        if released {
            release();
        }
        tracing::info!(
            event = "hosted_stop_restored_input",
            logical = %logical,
            ?run,
            released,
            "hosted composer emptied after an unanswered stop"
        );
    };
    let spawned = std::thread::Builder::new()
        .name("hosted-stop-restored".into())
        .spawn(cleanup);
    if let Err(error) = spawned {
        tracing::warn!(%error, "hosted stop restored input cleanup not started");
    }
}
