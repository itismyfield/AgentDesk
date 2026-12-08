//! A stop that met its turn before any reply: Claude Code puts the sent input back in the
//! composer. Only that exact text is cleared; another text or an unread screen is left as is.

use std::time::Duration;

use crate::services::claude::herdr_unanswered_stop::{self, normalized};
use crate::services::claude_tui::busy_inject::{HeldRead, held_read};
use crate::services::session_host::HerdrTarget;

const ATTEMPTS: u32 = 10;
const PAUSE: Duration = Duration::from_millis(500);

/// The composer a cleanup reads and clears.
pub trait Composer {
    fn capture(&self) -> Option<String>;
    /// Backspaces over the shown text; true only when every key was applied.
    fn clear(&self, count: usize) -> bool;
}

/// What one look at the composer did. Nothing here holds or refuses any input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restored {
    Cleared,
    /// The composer was empty: nothing came back yet, or nothing will.
    Empty,
    /// No lossless read of the composer: busy, unknown layout, wrapped rows or no capture.
    Unread,
    /// Text that is not the stopped turn's input; it is never touched.
    Draft,
    /// The keys or the read after them did not show an empty composer.
    Uncleared,
}

/// Clears the composer only while it shows exactly `sent`, the stopped turn's own input.
pub fn clear_if_sent(sent: &str, composer: &dyn Composer) -> Restored {
    let Some(capture) = composer.capture() else {
        return Restored::Unread;
    };
    match held_read(&capture) {
        HeldRead::Empty => Restored::Empty,
        HeldRead::Text(Some(body)) if normalized(&body) == normalized(sent) => {
            let empty = || composer.capture().map(|c| held_read(&c)) == Some(HeldRead::Empty);
            match composer.clear(body.chars().count()) && empty() {
                true => Restored::Cleared,
                false => Restored::Uncleared,
            }
        }
        HeldRead::Text(Some(_)) => Restored::Draft,
        HeldRead::Busy | HeldRead::Unread | HeldRead::Text(None) => Restored::Unread,
    }
}

struct Pane<'a>(&'a HerdrTarget);

impl Composer for Pane<'_> {
    fn capture(&self) -> Option<String> {
        self.0.capture_ansi(-80)
    }

    fn clear(&self, count: usize) -> bool {
        use crate::services::claude_tui::host_input::{InputRun, run_herdr};
        let plan = [crate::services::claude_tui::input::TuiInputAction::Backspace(count)];
        matches!(run_herdr(self.0, &plan, None), InputRun::Applied)
    }
}

/// The stopped turn's input while its transcript shows nothing answered it.
fn sent_input(transcript: &str, submitted_at: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let mut file = std::fs::File::open(transcript).ok()?;
    let len = file.metadata().ok()?.len();
    herdr_unanswered_stop::read(&mut file, submitted_at, len)?.prompt
}

/// Looks a few times as Claude settles, under the composer lock; an empty or unread composer is
/// looked at again, anything else ends the cleanup.
pub fn run(
    logical: &str,
    transcript: &str,
    submitted_at: chrono::DateTime<chrono::Utc>,
    composer: &dyn Composer,
    pause: Duration,
) -> Option<Restored> {
    let mut last = None;
    for _ in 0..ATTEMPTS {
        std::thread::sleep(pause);
        let sent = sent_input(transcript, submitted_at)?;
        let look = crate::services::claude_tui::composer_lock::with_composer_mutation_lock(
            logical,
            || clear_if_sent(&sent, composer),
        );
        last = Some(look);
        if !matches!(look, Restored::Empty | Restored::Unread) {
            break;
        }
    }
    last
}

/// The best-effort cleanup after a delivered stop, off the stop's own thread.
pub(super) fn spawn(
    target: HerdrTarget,
    logical: String,
    transcript: String,
    submitted_at: chrono::DateTime<chrono::Utc>,
) {
    let cleanup = move || {
        let outcome = run(&logical, &transcript, submitted_at, &Pane(&target), PAUSE);
        tracing::info!(
            event = "herdr_stop_restored_input",
            logical = %logical,
            ?outcome,
            "herdr stop restored input looked at"
        );
    };
    let spawned = std::thread::Builder::new()
        .name("herdr-stop-restored".into())
        .spawn(cleanup);
    if let Err(error) = spawned {
        tracing::warn!(%error, "herdr stop restored input cleanup not started");
    }
}

#[cfg(test)]
#[path = "claude_stop_restored_tests.rs"]
mod tests;
