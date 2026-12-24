use std::path::Path;
use std::time::Duration;

use crate::services::claude::herdr_unanswered_stop;
use crate::services::claude_tui::host_input::{InputRun, run_herdr};
use crate::services::claude_tui::input::TuiInputAction;
use crate::services::session_host::HerdrTarget;

const PUT_BACK: Duration = Duration::from_millis(500);

pub(crate) fn empty_composer(target: &HerdrTarget) -> InputRun {
    run_herdr(target, &[TuiInputAction::EmptyComposer], None)
}

pub(crate) fn clear_settled(transcript: &Path, target: &HerdrTarget) {
    let Some(settled) = herdr_unanswered_stop::settled(transcript) else {
        return;
    };
    if settled.prompt.is_none() {
        return;
    }
    let run = empty_composer(target);
    if run == InputRun::Applied {
        herdr_unanswered_stop::record_settled(transcript, settled.file, settled.end, None);
    }
    tracing::info!(
        event = "herdr_stop_restored_input",
        phase = "next_input",
        ?run,
        "herdr composer emptied before the next input"
    );
}

fn unanswered(transcript: &str, submitted_at: chrono::DateTime<chrono::Utc>) -> bool {
    let read = || {
        let mut file = std::fs::File::open(transcript).ok()?;
        let len = file.metadata().ok()?.len();
        herdr_unanswered_stop::read(&mut file, submitted_at, len)?.prompt
    };
    read().is_some()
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
        let run = crate::services::claude_tui::composer_lock::with_composer_mutation_lock(
            &logical,
            || unanswered(&transcript, submitted_at).then(|| empty_composer(&target)),
        );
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
