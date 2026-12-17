//! A stop that met its turn before any reply: Claude Code puts the sent input back in the
//! composer. Only that exact text is cleared; another text or an unread screen is left as is.

use std::time::Duration;

use crate::services::claude::herdr_unanswered_stop::{self, normalized};
use crate::services::claude_tui::busy_inject::{ModalScan, empty_without_stash, typed_body};
use crate::services::session_host::HerdrTarget;

const ATTEMPTS: u32 = 10;
const PAUSE: Duration = Duration::from_millis(500);
const SETTLE_LOOKS: u32 = 3;
const SETTLE: Duration = Duration::from_millis(100);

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
    let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences(&capture);
    // A running turn or a modal leaves the composer unread for clearing.
    if crate::services::tmux_common::tmux_capture_indicates_claude_tui_busy(&plain)
        || ModalScan::Clear.blocked(&capture)
    {
        return Restored::Unread;
    }
    if empty_without_stash(&capture) {
        return Restored::Empty;
    }
    match typed_body(&capture) {
        Some(body) if normalized(&body) == normalized(sent) => {
            // The pane may show the keys a moment late; a few short looks settle it.
            let empty = || {
                (0..SETTLE_LOOKS).any(|look| {
                    if look > 0 {
                        std::thread::sleep(SETTLE);
                    }
                    composer.capture().is_some_and(|c| empty_without_stash(&c))
                })
            };
            match composer.clear(body.chars().count()) && empty() {
                true => Restored::Cleared,
                false => Restored::Uncleared,
            }
        }
        Some(_) => Restored::Draft,
        None => Restored::Unread,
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

/// The composer of `target`, for a caller that already holds the composer lock.
pub(crate) fn pane(target: &HerdrTarget) -> impl Composer + '_ {
    Pane(target)
}

/// The input a settled stop left in the composer, as when its cleanup could not read the pane:
/// cleared only while the composer shows exactly that turn's prompt. The caller holds the lock.
pub fn clear_settled(transcript: &std::path::Path, composer: &dyn Composer) -> Option<Restored> {
    let prompt = herdr_unanswered_stop::settled(transcript)?.prompt?;
    let outcome = clear_if_sent(&prompt, composer);
    if outcome != Restored::Empty {
        tracing::info!(
            event = "herdr_stop_restored_input",
            phase = "next_input",
            ?outcome,
            "herdr stop restored input looked at before the next input"
        );
    }
    Some(outcome)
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
pub fn spawn(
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
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const SENT: &str = "[User: a] 멈춰";

    fn shown(input: &str) -> String {
        let border = "─".repeat(52);
        format!(
            "✻ Baked\n\n{border}\n❯ {input}\n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
        )
    }

    #[derive(Default)]
    struct Fake {
        screen: RefCell<Option<String>>,
        keys: Cell<usize>,
        /// Reads after the keys that still show the old screen.
        late: Cell<usize>,
    }

    impl Fake {
        fn on(screen: Option<String>) -> Self {
            Self {
                screen: RefCell::new(screen),
                ..Self::default()
            }
        }
    }

    impl Composer for Fake {
        fn capture(&self) -> Option<String> {
            if self.keys.get() > 0 {
                match self.late.get() {
                    0 => *self.screen.borrow_mut() = Some(shown("")),
                    late => self.late.set(late - 1),
                }
            }
            self.screen.borrow().clone()
        }
        fn clear(&self, count: usize) -> bool {
            self.keys.set(self.keys.get() + count);
            true
        }
    }

    /// A transcript holding this turn's prompt `sent`, then `after`, stamped after the input.
    fn transcript(dir: &std::path::Path, sent: &str, after: &[serde_json::Value]) -> String {
        let at = chrono::Utc::now();
        let prompt =
            serde_json::json!({"type": "user", "message": {"role": "user", "content": sent}});
        let mut body = String::new();
        for mut record in std::iter::once(prompt).chain(after.iter().cloned()) {
            record["timestamp"] = (at + chrono::Duration::seconds(1)).to_rfc3339().into();
            body += &format!("{record}\n");
        }
        let path = dir.join(format!("{}.jsonl", uuid::Uuid::new_v4()));
        std::fs::write(&path, body).unwrap();
        path.display().to_string()
    }

    fn input_at() -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() - chrono::Duration::seconds(5)
    }

    fn request() -> serde_json::Value {
        serde_json::json!({"type": "system", "subtype": "api_request"})
    }

    /// The stopped turn's own input put back in the composer is cleared, so the next input meets an
    /// empty composer; before the cleanup the same composer is not one an input may type into.
    #[test]
    fn a_stopped_turns_own_input_put_back_in_the_composer_is_cleared() {
        use crate::services::claude_tui::busy_inject::{ComposerOwner, composer_owner};
        use crate::services::claude_tui::readiness::empty_draft;
        let dir = tempfile::tempdir().unwrap();
        let path = transcript(dir.path(), SENT, &[request()]);
        let restored = shown(SENT);
        assert!(!empty_draft(&restored));
        let pane = Fake::on(Some(restored));
        let outcome = run(
            "stop-restored-own",
            &path,
            input_at(),
            &pane,
            Duration::ZERO,
        );
        assert_eq!(outcome, Some(Restored::Cleared));
        assert_eq!(pane.keys.get(), SENT.chars().count());
        let after = pane.capture().unwrap();
        assert!(empty_draft(&after));
        assert_eq!(composer_owner(&after), ComposerOwner::Empty);
        // Line endings and trailing blanks of the recorded input never decide the match.
        let pane = Fake::on(Some(shown(SENT)));
        assert_eq!(
            clear_if_sent(&format!("{SENT} \r\n"), &pane),
            Restored::Cleared
        );
    }

    /// A person's draft is never touched; an unread composer is left as is and the cleanup returns,
    /// so no input is held on it; a turn that was answered is not cleaned up at all.
    #[test]
    fn a_person_draft_or_an_unread_composer_is_never_cleared_or_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = transcript(dir.path(), SENT, &[request()]);
        let draft = shown("[User: a] 멈춰 그리고");
        let pane = Fake::on(Some(draft.clone()));
        let outcome = run(
            "stop-restored-draft",
            &path,
            input_at(),
            &pane,
            Duration::ZERO,
        );
        assert_eq!(outcome, Some(Restored::Draft));
        assert_eq!(pane.keys.get(), 0);
        assert_eq!(pane.capture(), Some(draft));

        for screen in [None, Some("garbled".to_owned())] {
            let pane = Fake::on(screen.clone());
            let outcome = run(
                "stop-restored-unread",
                &path,
                input_at(),
                &pane,
                Duration::ZERO,
            );
            assert_eq!(outcome, Some(Restored::Unread), "{screen:?}");
            assert_eq!((pane.keys.get(), pane.capture()), (0, screen));
        }

        let reply = serde_json::json!({"type": "assistant", "message": {"role": "assistant",
            "content": [{"type": "text", "text": "partial"}]}});
        let answered = transcript(dir.path(), SENT, &[request(), reply]);
        let pane = Fake::on(Some(shown(SENT)));
        assert_eq!(
            run(
                "stop-restored-answered",
                &answered,
                input_at(),
                &pane,
                Duration::ZERO
            ),
            None
        );
        assert_eq!(pane.keys.get(), 0);
    }

    /// Keys the pane shows a moment late still clear the input; a pane that never shows them
    /// reads as not cleared, with no second round of keys.
    #[test]
    fn keys_the_pane_shows_late_still_clear_the_stopped_input() {
        let pane = Fake::on(Some(shown(SENT)));
        pane.late.set(SETTLE_LOOKS as usize - 1);
        assert_eq!(clear_if_sent(SENT, &pane), Restored::Cleared);
        assert_eq!(pane.keys.get(), SENT.chars().count());

        let pane = Fake::on(Some(shown(SENT)));
        pane.late.set(usize::MAX);
        assert_eq!(clear_if_sent(SENT, &pane), Restored::Uncleared);
        assert_eq!(pane.keys.get(), SENT.chars().count());
    }
}
