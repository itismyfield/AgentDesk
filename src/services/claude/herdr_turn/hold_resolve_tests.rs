use super::*;
use crate::services::claude::herdr_turn::hold_record::{CleanupPhase, UnsentProof, read, write};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

const FRAME: &str = "[User: a] hold me";

#[derive(Default)]
struct Fake {
    unconfirmed: bool,
    notices: RefCell<Vec<String>>,
    fail: Cell<bool>,
    /// Captures in order; an exhausted script reads nothing.
    screens: RefCell<VecDeque<Option<String>>>,
    cleared: RefCell<Vec<usize>>,
    /// Batch results in order; an exhausted script applies every batch.
    keys: RefCell<VecDeque<Keys>>,
    crash_before_keys: bool,
    crash_after_keys: bool,
}

impl Ports for Fake {
    fn confirmed(&self) -> bool {
        !self.unconfirmed
    }

    fn capture(&self) -> Option<String> {
        assert!(
            !self.crash_after_keys || self.cleared.borrow().is_empty(),
            "interrupted after applying keys"
        );
        self.screens.borrow_mut().pop_front().flatten()
    }

    fn clear(&self, count: usize) -> Keys {
        assert!(!self.crash_before_keys, "interrupted before sending keys");
        self.cleared.borrow_mut().push(count);
        self.keys.borrow_mut().pop_front().unwrap_or(Keys::Applied)
    }

    fn notice(&self, hold: &str) -> Result<i64, String> {
        if self.fail.get() {
            return Err("outbox down".into());
        }
        self.notices.borrow_mut().push(hold.into());
        Ok(1)
    }
}

/// A hold whose write recorded `outcome` an hour ago, so every window has passed.
fn hold(nonce: &str, outcome: SendOutcome, transcript: &std::path::Path) -> HoldRecord {
    let ago = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
    let proof = match outcome {
        SendOutcome::InFlight | SendOutcome::EnterSendFailed => UnsentProof::None,
        _ => UnsentProof::SendOutcome,
    };
    HoldRecord {
        schema: 2,
        recorded_at: ago.clone(),
        provider: "claude".into(),
        logical_key: "hold-session".into(),
        execution_nonce: nonce.into(),
        hold_id: format!("{nonce}-hold"),
        frame_sha256: hold_record::sha256_hex(FRAME.as_bytes()),
        screen_exact: true,
        transcript: transcript.display().to_string(),
        file: None,
        offset_before: 0,
        started_at: ago.clone(),
        send_outcome: outcome,
        outcome_at: (outcome != SendOutcome::InFlight).then_some(ago),
        unsent_proof: proof,
        cleanup_phase: CleanupPhase::None,
        cleanup_at: None,
        reservation: None,
        unclear_passes: 0,
        notice_intent_at: None,
        notice_enqueued_at: None,
        residue: Vec::new(),
    }
}

fn user_record(text: &str) -> String {
    serde_json::json!({"type":"user","message":{"role":"user","content":text}}).to_string() + "\n"
}

#[test]
fn claude_hold_settles_only_on_current_transcript_receipt() {
    use crate::services::claude_tui::source_verify::boot_time_for_tests;
    use std::os::unix::fs::MetadataExt;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let boot = chrono::Utc::now() - chrono::Duration::minutes(30);
    let _boot = boot_time_for_tests(Some(boot));
    for (nonce, frame, delivery) in [
        ("digest", FRAME, true),
        ("previous-offset", "", false),
        ("different-frame", "[User: b] another frame", false),
        ("reboot", FRAME, true),
        ("same-boot", FRAME, false),
        ("other-inode", FRAME, false),
    ] {
        let path = root.path().join(format!("{nonce}.jsonl"));
        let previous = user_record(FRAME);
        let transcript = if frame.is_empty() {
            previous.clone()
        } else {
            format!("{previous}{}", user_record(frame))
        };
        std::fs::write(&path, transcript).unwrap();
        let mut record = hold(nonce, SendOutcome::InFlight, &path);
        let meta = std::fs::metadata(&path).unwrap();
        record.offset_before = previous.len() as u64;
        record.file = Some(match nonce {
            "reboot" | "same-boot" => (meta.dev() ^ 1, meta.ino()),
            "other-inode" => (meta.dev() ^ 1, meta.ino() ^ 1),
            _ => (meta.dev(), meta.ino()),
        });
        if nonce == "same-boot" {
            record.recorded_at = (boot + chrono::Duration::seconds(1)).to_rfc3339();
        }
        write(&record).unwrap();
        let fake = Fake::default();
        let expected = if delivery {
            Disposition::Delivered
        } else {
            Disposition::Undelivered
        };
        assert_eq!(
            resolve("hold-session", nonce, &fake),
            Ok(Verdict::Clear(Some(expected))),
            "{nonce}"
        );
        assert_eq!(read(nonce), Ok(None), "{nonce}");
        assert_eq!(
            fake.notices.borrow().len(),
            usize::from(!delivery),
            "{nonce}"
        );
    }
}

#[test]
fn claude_hold_receipt_expiry_requires_one_retention_notice() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(Mutex::new(log.reopen().unwrap()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let path = root.path().join("transcript.jsonl");
    std::fs::write(&path, "").unwrap();
    let fresh = HoldRecord {
        recorded_at: now(),
        ..hold("fresh", SendOutcome::InFlight, &path)
    };
    write(&fresh).unwrap();
    let fake = Fake::default();
    let mut seen = None;
    assert_eq!(
        judge("hold-session", "fresh", &fake, &mut seen),
        Ok(Verdict::Kept)
    );
    assert!(fake.notices.borrow().is_empty());
    let mut wake = watch("fresh".into(), seen);
    assert_eq!(wake(), Screen::Unknown);
    std::fs::write(&path, user_record(FRAME)).unwrap();
    assert_eq!(wake(), Screen::Ready);
    assert_eq!(
        resolve("hold-session", "fresh", &fake),
        Ok(Verdict::Clear(Some(Disposition::Delivered)))
    );

    let mut expired = hold("expired", SendOutcome::InFlight, &path);
    expired.offset_before = std::fs::metadata(&path).unwrap().len();
    write(&expired).unwrap();
    fake.fail.set(true);
    assert_eq!(resolve("hold-session", "expired", &fake), Ok(Verdict::Kept));
    let Some(Held::V2(pending)) = read("expired").unwrap() else {
        panic!("hold lost before notice")
    };
    assert!(pending.notice_intent_at.is_some() && pending.notice_enqueued_at.is_none());
    fake.fail.set(false);
    assert_eq!(
        resolve("hold-session", "expired", &fake),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    assert_eq!(read("expired"), Ok(None));
    assert_eq!(
        resolve("hold-session", "expired", &fake),
        Ok(Verdict::Clear(None))
    );
    assert_eq!(*fake.notices.borrow(), [expired.hold_id]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), user_record(FRAME));
    assert_eq!(
        std::fs::read_to_string(log.path())
            .unwrap()
            .matches("input hold still in flight")
            .count(),
        1
    );
}

#[test]
fn busy_inject_applied_then_resolve_releases_on_digest_receipt() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("busy.jsonl");
    std::fs::write(&path, user_record(FRAME)).unwrap();
    write(&hold("busy", SendOutcome::EnterSendFailed, &path)).unwrap();
    after_busy("hold-session", "busy", &Fake::default());
    assert_eq!(read("busy"), Ok(None));
}

#[test]
fn busy_inject_judges_only_its_own_execution_hold() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    write(&hold("orphan", SendOutcome::EnterRefused, root.path())).unwrap();
    let before = read("orphan").unwrap();
    after_busy("hold-session", "successor", &Fake::default());
    assert_eq!(read("orphan").unwrap(), before);
}

/// The bottom of a Claude pane whose composer shows `composer` on one row, under a status line.
fn screen(composer: &str) -> Option<String> {
    let border = "─".repeat(52.max(unicode_width::UnicodeWidthStr::width(composer) + 8));
    Some(format!(
        "✻ Baked for 2s\n\n{border}\n❯ {composer}\n{border}\n  🤖 Opus(H) │ 7% │ MCP: 2\n  ⏵⏵ bypass permissions on (shift+tab to cycle)"
    ))
}

#[test]
fn hold_resolve_current_work_in_input_and_history_clears_at_expiry() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let frame = "[User: a] current work";
    let nonce = "idle-current-work";
    let mut record = hold(nonce, SendOutcome::EnterRefused, root.path());
    record.frame_sha256 = hold_record::sha256_hex(frame.as_bytes());
    write(&record).unwrap();
    let shown = format!("A note about current work\n{}", screen(frame).unwrap());
    let ports = Fake {
        screens: RefCell::new([Some(shown), screen("")].into()),
        ..Fake::default()
    };

    assert_eq!(
        resolve("hold-session", nonce, &ports),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    assert_eq!(*ports.cleared.borrow(), [frame.chars().count()]);
    assert_eq!(read(nonce), Ok(None));
}

#[test]
fn hold_resolve_crash_before_clear_preserves_a_new_bracket_draft() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let frame = format!("[User: a] {}", "x".repeat(23));
    assert_eq!(frame.chars().count(), 33);
    let nonce = "interrupted-clear";
    let mut record = hold(nonce, SendOutcome::EnterRefused, root.path());
    record.frame_sha256 = hold_record::sha256_hex(frame.as_bytes());
    write(&record).unwrap();
    let interrupted = Fake {
        screens: RefCell::new([screen(&frame)].into()),
        crash_before_keys: true,
        ..Fake::default()
    };
    let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        resolve("hold-session", nonce, &interrupted)
    }));
    assert!(crash.is_err());
    assert!(interrupted.cleared.borrow().is_empty());

    let restarted = Fake {
        screens: RefCell::new([screen("[")].into()),
        ..Fake::default()
    };
    assert_eq!(
        resolve("hold-session", nonce, &restarted),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    assert!(restarted.cleared.borrow().is_empty());
    assert_eq!(read(nonce), Ok(None));
}

/// Expiry clears only our own frame by batches, resuming only from a part applied keys left;
/// an unread or foreign read ends it without more keys, and a refused clear keeps the hold.
#[test]
fn claude_hold_expiry_clears_only_its_own_frame_batch_by_batch() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("transcript.jsonl");
    std::fs::write(&path, "").unwrap();
    const LONG: &str = "[User: a] this frame is long enough to split";
    let unread = Some("✻ Baked for 2s\n\nloading".to_owned());
    let prefix = &LONG[..LONG.len() - CLEAR_BATCH];
    let undelivered = Ok(Verdict::Clear(Some(Disposition::Undelivered)));
    let (applied, refused, unknown) = (Keys::Applied, Keys::Refused, Keys::Unknown);
    let start = |nonce: &str, frame: &str, screens: Vec<Option<String>>, keys: Vec<Keys>| {
        let mut record = hold(nonce, SendOutcome::EnterRefused, &path);
        record.frame_sha256 = hold_record::sha256_hex(frame.as_bytes());
        write(&record).unwrap();
        Fake {
            screens: RefCell::new(screens.into()),
            keys: RefCell::new(keys.into()),
            ..Fake::default()
        }
    };

    let fake = start(
        "whole",
        LONG,
        vec![screen(LONG), screen(prefix), screen("")],
        vec![],
    );
    assert_eq!(resolve("hold-session", "whole", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32, 12]);

    let fake = start(
        "partial",
        LONG,
        vec![screen(LONG), screen(prefix)],
        vec![applied, refused],
    );
    assert_eq!(resolve("hold-session", "partial", &fake), Ok(Verdict::Kept));
    assert!(matches!(read("partial"), Ok(Some(Held::V2(_)))));
    fake.screens
        .borrow_mut()
        .extend([screen(prefix), screen("")]);
    assert_eq!(resolve("hold-session", "partial", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32, 12, 12]);

    // The first batch leaves a prefix ending in a blank.
    let blank = format!("[User: a] keep {}", "x".repeat(32));
    let kept = "[User: a] keep ";
    let fake = start(
        "blank",
        &blank,
        vec![screen(&blank), screen(kept), screen("")],
        vec![],
    );
    assert_eq!(resolve("hold-session", "blank", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32, kept.chars().count()]);

    // A refused first batch leaves no ownership evidence for its planned prefix.
    let fake = start("refused", LONG, vec![screen(LONG)], vec![refused]);
    assert_eq!(resolve("hold-session", "refused", &fake), Ok(Verdict::Kept));
    fake.screens.borrow_mut().push_back(screen(prefix));
    assert_eq!(resolve("hold-session", "refused", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32]);

    let fake = start("unread", FRAME, vec![screen(FRAME), unread], vec![]);
    assert_eq!(resolve("hold-session", "unread", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [FRAME.chars().count()]);

    let appended = format!("{prefix}x");
    let fake = start(
        "appended",
        LONG,
        vec![screen(LONG), screen(&appended)],
        vec![],
    );
    assert_eq!(resolve("hold-session", "appended", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32]);

    // A refused clear keeps the hold over its frame however old, until keys land.
    let fake = start("stuck", LONG, vec![screen(LONG)], vec![refused]);
    let Ok(Some(Held::V2(mut stuck))) = read("stuck") else {
        panic!("no stuck hold")
    };
    let ago = chrono::Utc::now() - chrono::Duration::hours(1);
    stuck.notice_enqueued_at = Some(ago.to_rfc3339());
    write(&stuck).unwrap();
    assert_eq!(resolve("hold-session", "stuck", &fake), Ok(Verdict::Kept));
    assert!(matches!(read("stuck"), Ok(Some(Held::V2(_)))));
    (fake.screens.borrow_mut()).extend([screen(LONG), screen(prefix), screen("")]);
    assert_eq!(resolve("hold-session", "stuck", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32, 32, 12]);

    // Keys sent with no answer may have landed; the part they would leave is still ours.
    let long = format!("[User: a] {}", "z".repeat(55));
    let left: String = long.chars().take(33).collect();
    let fake = start("lost", &long, vec![screen(&long)], vec![unknown]);
    assert_eq!(resolve("hold-session", "lost", &fake), Ok(Verdict::Kept));
    (fake.screens.borrow_mut()).extend([screen(&left), screen("[User: a]"), screen("")]);
    assert_eq!(resolve("hold-session", "lost", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32, 24, 9]);

    let frame =
        crate::services::tui_input::human_frame::idle("0hbujang", "900000000004865321", "확인해줘");
    let header = frame.split_once(']').unwrap().0;
    let header = format!("{header}]");
    let tail = frame.chars().count() - header.chars().count();
    for (nonce, keys, seen) in [
        (
            "discord-late",
            applied,
            vec![screen(&frame), screen(&frame)],
        ),
        ("discord-unknown", unknown, vec![screen(&frame)]),
    ] {
        let fake = start(nonce, &frame, seen, vec![keys]);
        assert_eq!(resolve("hold-session", nonce, &fake), Ok(Verdict::Kept));
        assert_eq!(*fake.cleared.borrow(), [tail]);
        fake.screens
            .borrow_mut()
            .extend([screen(&header), screen("")]);
        assert_eq!(resolve("hold-session", nonce, &fake), undelivered);
        assert_eq!(*fake.cleared.borrow(), [tail, header.chars().count()]);
    }

    let folded = screen(FRAME).unwrap().replace(
        "  ⏵⏵ bypass permissions on (shift+tab to cycle)",
        "  paste again to expand",
    );
    let fake = start("folded", FRAME, vec![Some(folded)], vec![]);
    assert_eq!(resolve("hold-session", "folded", &fake), undelivered);
    assert!(fake.cleared.borrow().is_empty());

    // A later batch not applied, or applied but not yet drawn, leaves an earlier part shown.
    let wide = format!("[User: a] {}", "w".repeat(80));
    let part = |chars: usize| screen(&wide.chars().take(chars).collect::<String>());
    let fake = start(
        "unapplied",
        &wide,
        vec![screen(&wide), part(58)],
        vec![applied, unknown],
    );
    assert_eq!(
        resolve("hold-session", "unapplied", &fake),
        Ok(Verdict::Kept)
    );
    (fake.screens.borrow_mut()).extend([part(58), part(26), screen("")]);
    assert_eq!(resolve("hold-session", "unapplied", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32, 32, 32, 26]);
    let late = vec![screen(&wide), part(58), part(58)];
    let fake = start("drawn-late", &wide, late, vec![]);
    assert_eq!(
        resolve("hold-session", "drawn-late", &fake),
        Ok(Verdict::Kept)
    );
    (fake.screens.borrow_mut()).extend([part(26), screen("")]);
    assert_eq!(resolve("hold-session", "drawn-late", &fake), undelivered);
    assert_eq!(*fake.cleared.borrow(), [32, 32, 26]);

    // A restart right after keys landed finds the part they leave already recorded.
    let mut interrupted = start("restarted", &wide, vec![screen(&wide)], vec![]);
    interrupted.crash_after_keys = true;
    let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        resolve("hold-session", "restarted", &interrupted)
    }));
    assert!(crash.is_err());
    assert_eq!(*interrupted.cleared.borrow(), [32]);
    let restarted = Fake {
        screens: RefCell::new([part(58), part(26), screen("")].into()),
        ..Fake::default()
    };
    assert_eq!(
        resolve("hold-session", "restarted", &restarted),
        undelivered
    );
    assert_eq!(*restarted.cleared.borrow(), [32, 26]);
    assert_eq!(read("restarted"), Ok(None));

    // A modal or a running turn takes no cleanup keys; the expired hold releases.
    let shown = screen(FRAME).unwrap();
    let blocked = [
        format!("Do you want to proceed?\n  Enter to confirm · Esc to cancel\n{shown}"),
        shown.replace(
            "(shift+tab to cycle)",
            "(shift+tab to cycle) · esc to interrupt",
        ),
    ];
    for (nonce, capture) in ["modal", "running"].into_iter().zip(blocked) {
        let fake = start(nonce, FRAME, vec![Some(capture)], vec![]);
        assert_eq!(
            resolve("hold-session", nonce, &fake),
            undelivered,
            "{nonce}"
        );
        assert!(fake.cleared.borrow().is_empty(), "{nonce}");
        assert_eq!(read(nonce), Ok(None), "{nonce}");
    }
}

/// A scan that read a long in-flight hold before a pass warned and released it logs nothing more.
#[test]
fn claude_hold_scan_after_a_releasing_pass_warns_once() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let log = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(Mutex::new(log.reopen().unwrap()))
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let path = root.path().join("transcript.jsonl");
    std::fs::write(&path, "").unwrap();
    write(&hold("raced", SendOutcome::InFlight, &path)).unwrap();
    let Ok(Some(Held::V2(scanned))) = read("raced") else {
        panic!("no hold to scan")
    };
    assert_eq!(
        resolve("hold-session", "raced", &Fake::default()),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    warn_scanned(&scanned);
    let warned = std::fs::read_to_string(log.path()).unwrap();
    assert_eq!(
        warned.matches("input hold still in flight").count(),
        1,
        "{warned}"
    );
}

#[test]
fn hold_resolve_enter_refused_from_real_reserve_clears_paste_settles_reservation_next_input_submits_once()
 {
    use crate::services::claude::herdr_turn::composer::when_idle;
    use crate::services::claude_tui::host_input::InputRun;
    use crate::services::claude_tui::readiness;
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("turn.jsonl");
    let other_path = root.path().join("other.jsonl");
    readiness::test_support::pre_source("hold-session", &path);
    readiness::test_support::pre_source("other-session", &other_path);
    let reserve = |session, path: &std::path::Path| {
        readiness::observe(session, Some(path)).and_then(readiness::reserve)
    };
    let other = reserve("other-session", &other_path).unwrap();
    let record = hold("reserved", SendOutcome::EnterRefused, &path);
    write(&record).unwrap();
    entrust(&record.hold_id, reserve("hold-session", &path).unwrap());
    assert!(reserve("hold-session", &path).is_none());
    let ports = Fake {
        screens: RefCell::new([screen(FRAME), screen("")].into()),
        ..Fake::default()
    };
    assert_eq!(
        resolve("hold-session", "reserved", &ports),
        Ok(Verdict::Clear(Some(Disposition::Undelivered)))
    );
    assert!(other.current());
    let sends = Cell::new(0);
    assert_eq!(
        when_idle(
            "hold-session",
            &path,
            || screen(""),
            None,
            || {
                sends.set(sends.get() + 1);
                InputRun::Applied
            }
        ),
        InputRun::Applied
    );
    assert_eq!(sends.get(), 1);
    assert_eq!(*ports.cleared.borrow(), [FRAME.chars().count()]);
}

// `herdr status` keeps showing the phase an earlier resolve left in a hold.
#[test]
fn status_reports_the_cleanup_phase_an_earlier_resolve_recorded() {
    let root = tempfile::tempdir().unwrap();
    let _root = crate::config::set_agentdesk_root_for_test(root.path());
    let path = root.path().join("phase.jsonl");
    for (nonce, phase, shown) in [
        ("phase-clearing", CleanupPhase::Clearing, "clearing"),
        ("phase-cleared", CleanupPhase::Cleared, "cleared"),
    ] {
        let mut record = hold(nonce, SendOutcome::InFlight, &path);
        record.cleanup_phase = phase;
        write(&record).unwrap();
        let summary = hold_record::summary(nonce).unwrap();
        assert_eq!(summary["cleanup_phase"], shown, "{nonce}");
    }
}
