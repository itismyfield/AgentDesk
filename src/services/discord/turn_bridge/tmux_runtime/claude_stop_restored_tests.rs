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
}

impl Fake {
    fn on(screen: Option<String>) -> Self {
        Self {
            screen: RefCell::new(screen),
            keys: Cell::new(0),
        }
    }
}

impl Composer for Fake {
    fn capture(&self) -> Option<String> {
        self.screen.borrow().clone()
    }
    fn clear(&self, count: usize) -> bool {
        self.keys.set(self.keys.get() + count);
        *self.screen.borrow_mut() = Some(shown(""));
        true
    }
}

/// A transcript holding this turn's prompt `sent`, then `after`, stamped after the input.
fn transcript(dir: &std::path::Path, sent: &str, after: &[serde_json::Value]) -> String {
    let at = chrono::Utc::now();
    let prompt = serde_json::json!({"type": "user", "message": {"role": "user", "content": sent}});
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
