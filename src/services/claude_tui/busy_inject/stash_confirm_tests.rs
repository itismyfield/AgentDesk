//! The receipt check after a sent paste: when one more Enter may finish it, and when it must not.

use super::*;

/// Windows short enough for a test; found evidence returns at once.
const CONFIRM: Timing = Timing {
    lock_retries: FAST.lock_retries,
    settle: Duration::ZERO,
    confirm_window: Duration::from_millis(300),
    confirm_poll: Duration::from_millis(20),
};

const LONG: &str = "첫 줄\n둘째 줄\n셋째 줄";

/// Submits `text`, runs `between`, then confirms; `park` lets a visible draft be parked.
fn submit(tui: &Tui, park: bool, between: impl FnOnce()) -> (Outcome, Option<Receipt>) {
    let session = tui.session();
    let pane = Pane::with_program(
        &session,
        crate::services::platform::tmux::session_identity_tests::managed_fixture_program(
            tui.dir.path().join("tmux"),
        ),
    )
    .expect("managed scripted pane");
    let nonce = tui.next_nonce();
    let request = Request {
        session: &session,
        transcript: &tui.transcript,
        source: "iMessage",
        author: "200",
        name: "ann",
        nonce: &nonce,
        text: LONG,
    };
    let report = super::super::submit::inject_gated(&pane, &request, &CONFIRM, park);
    between();
    (report.outcome, confirm(&pane, &request, &report, &CONFIRM))
}

fn folded(draft: &str) -> Tui {
    let tui = Tui::new(draft);
    tui.put("fold", "");
    tui
}

const MISSING: (Outcome, Option<Receipt>) =
    (Outcome::Injected, Some(Receipt::Missing { resent: false }));

/// Folded or flat, the paste still shown after an ignored Enter takes exactly one more.
#[test]
fn an_ignored_enter_is_finished_once_on_its_own_paste() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for fold in [true, false] {
        let tui = if fold { folded("") } else { Tui::new("") };
        tui.put("drop.Enter", "1");
        let observed = (Outcome::Injected, Some(Receipt::Observed));
        assert_eq!(submit(&tui, false, || {}), observed, "fold={fold}");
        assert_eq!(tui.applied(), ["paste", "Enter", "Enter"], "fold={fold}");
        assert_eq!(tui.records(), [tui.get("buffer").unwrap()], "fold={fold}");
    }
}

/// A record late past the first window, one never written, and one landing just as the still
/// shown paste is read: none of them takes a second Enter.
#[test]
fn a_late_or_lost_record_takes_no_second_enter() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let observed = (Outcome::Injected, Some(Receipt::Observed));
    for (case, fault, expected) in [
        ("late", "late", observed),
        ("lost", "mute", MISSING),
        ("shown", "drop.Enter", observed),
    ] {
        let tui = folded("");
        tui.put(fault, "1");
        // The fake lands `late.rec` at the next capture, the one read before a second Enter.
        let land = || {
            if case == "shown" {
                let record = serde_json::json!({"type": "queue-operation",
                    "operation": "enqueue", "content": tui.get("buffer").unwrap()});
                tui.put("late.rec", &format!("{record}\n"));
            }
        };
        assert_eq!(submit(&tui, false, land), expected, "{case}");
        assert_eq!(tui.applied(), ["paste", "Enter"], "{case}");
    }
}
