use std::time::Duration;

use crate::services::claude::herdr_unanswered_stop;
use crate::services::claude_tui::host_input::{InputRun, empty_composer};
use crate::services::session_host::HerdrTarget;

const PUT_BACK: Duration = Duration::from_millis(500);

fn put_back(transcript: &str, submitted_at: chrono::DateTime<chrono::Utc>) -> bool {
    let read = || {
        let mut file = std::fs::File::open(transcript).ok()?;
        let len = file.metadata().ok()?.len();
        herdr_unanswered_stop::read(&mut file, submitted_at, len)?.prompt
    };
    read().is_some()
}

pub(crate) fn clear_put_back(
    target: &HerdrTarget,
    logical: &str,
    transcript: &str,
    submitted_at: chrono::DateTime<chrono::Utc>,
) -> Option<InputRun> {
    crate::services::claude_tui::composer_lock::with_composer_mutation_lock(logical, || {
        put_back(transcript, submitted_at).then(|| empty_composer(target))
    })
}

/// The best-effort cleanup after a delivered stop, off the stop's own thread.
pub fn spawn(
    target: HerdrTarget,
    logical: String,
    transcript: String,
    submitted_at: chrono::DateTime<chrono::Utc>,
) {
    let cleanup = move || {
        std::thread::sleep(PUT_BACK);
        let run = clear_put_back(&target, &logical, &transcript, submitted_at);
        tracing::info!(
            event = "herdr_stop_restored_input",
            logical = %logical,
            ?run,
            "herdr composer emptied after an unanswered stop"
        );
    };
    let spawned = std::thread::Builder::new()
        .name("herdr-stop-restored".into())
        .spawn(cleanup);
    if let Err(error) = spawned {
        tracing::warn!(%error, "herdr stop restored input cleanup not started");
    }
}
