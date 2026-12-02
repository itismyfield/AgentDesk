use std::cell::Cell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;

#[path = "expanded_contract_tests.rs"]
mod expanded_contract_tests;

/// The model turn the captured `model_turn.jsonl` keeps open until its line 19.
const T: &str = "01a11d88-ef31-7860-9d48-88926c4b1809";
/// The request whose frame `busy_frame_plain.ansi`, the captured `busy_frame.ansi` with the current
/// header in place of the older one, shows in the composer.
const SOURCE: &str = "discord";
const AUTHOR: &str = "200";
const NAME: &str = "fixture";
const NONCE: &str = "c0ffee01";
const BODY: &str = "fixture body line one\nsecond line of the injected text";

const FAST: Timing = Timing {
    lock_retries: &[Duration::ZERO, Duration::from_millis(5)],
    settle: Duration::ZERO,
    confirm_window: Duration::from_millis(300),
    confirm_poll: Duration::from_millis(20),
};

fn fixture(name: &str) -> String {
    let dir = Path::new(crate::runtime_layout::REPO_ROOT).join("tests/fixtures/codex_busy_inject");
    fs::read_to_string(dir.join(name)).unwrap()
}

/// The first `count` records of a captured rollout slice.
fn records(name: &str, count: usize) -> String {
    let text = fixture(name);
    text.lines()
        .take(count)
        .map(|line| format!("{line}\n"))
        .collect()
}

fn started(turn: &str, root: &str) -> String {
    let record = serde_json::json!({"type": "event_msg",
        "payload": {"type": "task_started", "turn_id": turn, "root_turn_id": root}});
    format!("{record}\n")
}

fn context(turn: &str, sandbox: &str) -> String {
    let record = serde_json::json!({"type": "turn_context", "payload": {"turn_id": turn,
        "root_turn_id": turn, "approval_policy": "never", "sandbox_policy": {"type": sandbox}}});
    format!("{record}\n")
}

fn item(turn: &str, kind: &str, text: &str) -> String {
    let record = serde_json::json!({"type": "event_msg", "payload": {"type": "item_completed",
        "turn_id": turn, "item": {"type": kind, "id": "i1",
        "content": [{"type": "text", "text": text, "text_elements": []}]}}});
    format!("{record}\n")
}

fn ended(kind: &str, turn: Option<&str>) -> String {
    let record =
        serde_json::json!({"type": "event_msg", "payload": {"type": kind, "turn_id": turn}});
    format!("{record}\n")
}

/// A model turn that Enter steers: started, its context, its first user message.
fn model(turn: &str) -> String {
    started(turn, turn) + &context(turn, "danger-full-access") + &item(turn, "UserMessage", "go")
}

fn verdict(rollout: &str) -> TurnVerdict {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    fs::write(&path, rollout).unwrap();
    read_turn(&path).unwrap()
}

fn steerable(turn: &str) -> TurnVerdict {
    TurnVerdict::KnownModelTurn(turn.to_string())
}

#[test]
fn a_model_turn_with_in_progress_compaction_still_injects() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let compaction = serde_json::json!({"type": "event_msg", "payload": {
        "type": "item_started", "turn_id": T,
        "item": {"type": "ContextCompaction", "id": "compacting"}}});
    let rollout = model(T) + &format!("{compaction}\n");
    assert_eq!(verdict(&rollout), steerable(T));
    let fake = Fake::new();
    fs::write(&fake.rollout, rollout).unwrap();
    let shown = format!("• Compacting context\n{}", fixture("busy_empty.ansi"));
    fake.answers("cap", &[&shown]);
    assert_eq!(fake.run(&FakeLedger::default()), Outcome::Injected);
    assert_eq!((fake.calls("paste-buffer"), fake.enters()), (1, 1));
}

fn frame_text() -> String {
    frame(SOURCE, AUTHOR, NAME, NONCE, BODY)
}

/// Scripted tmux records actual writes and can lose the pane or fail each command.
const FAKE_TMUX: &str = r#"#!/bin/sh
d='@D@'
next() { n=$(cat "$d/$1.n" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$d/$1.n"; f="$d/$1.$n"; [ -f "$f" ] || f="$d/$1"; cat "$f"; }
echo "$*" >> "$d/log"
[ -f "$d/fail.$2" ] && exit 1
case "$2" in
display-message)
  [ -f "$d/gone" ] && exit 1
  case "$*" in *pane_width*) python3 "$d/screen.py" meta ;;
  *) if [ -f "$d/loaded" ] && [ -f "$d/replace_pane" ]; then echo pane-other; else echo pane-7504; fi ;; esac ;;
capture-pane)
  [ -f "$d/pasted" ] && [ -f "$d/fail_post_capture" ] && exit 1
  next cap > "$d/last-cap"
  [ -f "$d/loaded" ] && [ -f "$d/cap.after" ] && cp "$d/cap.after" "$d/last-cap"
  case "$*" in *' -S '*) cat "$d/last-cap" ;; *) python3 "$d/screen.py" view ;; esac ;;
load-buffer)
  for last do :; done; cp "$last" "$d/buffer"
  touch "$d/loaded"
  [ -f "$d/composer.after.json" ] && cp "$d/composer.after.json" "$d/composer.json"
  [ -f "$d/on_load" ] && cat "$d/on_load" >> '@T@'
  [ -f "$d/gone_after_load" ] && touch "$d/gone" ;;
paste-buffer)
  [ -f "$d/gone" ] && exit 1
  touch "$d/pasted"
  [ -f "$d/gone_after_paste" ] && touch "$d/gone" ;;
send-keys)
  [ -f "$d/gone" ] && exit 1
  [ -f "$d/on_enter" ] && cat "$d/on_enter" >> '@T@'
  [ -f "$d/remove_rollout" ] && rm '@T@' ;;
esac
[ -f "$d/fail_after.$2" ] && exit 1
exit 0
"#;

const FAKE_SCREEN: &str = r#"import json, pathlib, re, sys
p = pathlib.Path(__file__).parent
m = {'id': 'pane-7504', 'pid': 7504, 'width': 80, 'height': 24, 'x': 2, 'mode': 0}
f = p / ('meta.after.json' if (p / 'loaded').exists() and (p / 'meta.after.json').exists() else 'meta.json')
if f.exists(): m.update(json.loads(f.read_text()))
f = p / ('cap.after' if (p / 'loaded').exists() and (p / 'cap.after').exists() else 'last-cap')
if not f.exists(): f = p / 'cap.1'
rows = f.read_text().splitlines()[-m['height']:]
rows = [''] * (m['height'] - len(rows)) + rows
plain = [re.sub(r'\x1b\[[0-?]*[ -/]*[@-~]', '', row) for row in rows]
m.setdefault('y', next((i for i in range(len(rows)-1, -1, -1) if plain[i].startswith('›')), 0))
if (p / 'loaded').exists() and (p / 'replace_pane').exists(): m['id'] = 'pane-other'
if sys.argv[1] == 'meta':
    print('|'.join(str(m[k]) for k in ['id', 'pid', 'width', 'height', 'x', 'y', 'mode']))
else:
    print('\n'.join(rows))
"#;

#[derive(Default)]
struct FakeLedger {
    refuse: bool,
    registered: Cell<usize>,
    withdrawn: Cell<usize>,
}

impl Ledger for FakeLedger {
    fn register(&self) -> bool {
        self.registered.set(self.registered.get() + 1);
        !self.refuse
    }

    fn withdraw(&self) {
        self.withdrawn.set(self.withdrawn.get() + 1);
    }
}

struct Fake {
    dir: tempfile::TempDir,
    rollout: PathBuf,
}

impl Fake {
    /// An unattended 80x24 viewport over an open turn with two empty pre-paste snapshots.
    fn new() -> Self {
        let root = Path::new(crate::runtime_layout::REPO_ROOT).join("target/codex-busy-inject-tmp");
        fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(root).unwrap();
        let rollout = dir.path().join("rollout.jsonl");
        fs::write(&rollout, records("model_turn.jsonl", 11)).unwrap();
        let script = FAKE_TMUX
            .replace("@D@", &dir.path().display().to_string())
            .replace("@T@", &rollout.display().to_string());
        let program = dir.path().join("tmux");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.path().join("screen.py"), FAKE_SCREEN).unwrap();
        let fake = Self { dir, rollout };
        fake.answers("attach", &["0,,80,24"]);
        fake.caps(&[
            "busy_empty.ansi",
            "busy_empty.ansi",
            "busy_frame_plain.ansi",
        ]);
        fake
    }

    /// Answers in call order; the last one repeats.
    fn answers(&self, name: &str, values: &[&str]) {
        for entry in fs::read_dir(self.dir.path()).unwrap() {
            let path = entry.unwrap().path();
            let file = path.file_name().unwrap().to_string_lossy();
            if file
                .strip_prefix(&format!("{name}."))
                .is_some_and(|suffix| suffix.parse::<usize>().is_ok())
            {
                fs::remove_file(&path).unwrap();
            }
        }
        fs::write(self.dir.path().join(format!("{name}.n")), "0").unwrap();
        for (i, value) in values.iter().enumerate() {
            fs::write(self.dir.path().join(format!("{name}.{}", i + 1)), value).unwrap();
        }
        fs::write(self.dir.path().join(name), values.last().unwrap()).unwrap();
    }

    fn caps(&self, names: &[&str]) {
        let shown: Vec<String> = names.iter().map(|name| fixture(name)).collect();
        let refs: Vec<&str> = shown.iter().map(String::as_str).collect();
        self.answers("cap", &refs);
    }

    fn flag(&self, name: &str) {
        fs::write(self.dir.path().join(name), "").unwrap();
    }

    /// Enter makes Codex record the frame as user input of `turn`.
    fn accept_into(&self, turn: &str) {
        fs::write(
            self.dir.path().join("on_enter"),
            format!("{}\n{}\n",
                serde_json::json!({"type":"response_item", "payload": {
                    "type":"message", "role":"user", "content":[{"type":"input_text", "text": frame_text()}],
                    "internal_chat_message_metadata_passthrough":{"turn_id":turn}}}),
                serde_json::json!({"type":"event_msg", "payload": {
                    "type":"item_completed", "turn_id":turn, "item": {
                        "type":"UserMessage", "id":"current-frame", "content":[{"type":"text", "text":frame_text()}]}}})),
        )
        .unwrap();
    }

    fn session(&self) -> String {
        let name = self.dir.path().file_name().unwrap().to_string_lossy();
        let name: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("codex-busy-{name}")
    }

    fn run(&self, ledger: &FakeLedger) -> Outcome {
        self.run_with(ledger, BODY)
    }

    fn run_with(&self, ledger: &FakeLedger, text: &str) -> Outcome {
        self.run_with_nonce(ledger, text, NONCE)
    }

    fn run_with_nonce(&self, ledger: &FakeLedger, text: &str, nonce: &str) -> Outcome {
        let session = self.session();
        let pane = Pane::with_program(
            &session,
            crate::services::platform::tmux::session_identity_tests::managed_fixture_program(
                self.dir.path().join("tmux"),
            ),
        )
        .expect("managed scripted pane");
        let request = Request {
            session: &session,
            rollout: &self.rollout,
            source: SOURCE,
            author: AUTHOR,
            name: NAME,
            nonce,
            text,
            target_turn: T,
        };
        inject(&pane, &request, ledger, &FAST)
    }

    /// Subcommands the server ran, guarded ones included.
    fn calls(&self, subcommand: &str) -> usize {
        let log = fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
        log.lines()
            .filter(|line| line.split_whitespace().nth(1) == Some(subcommand))
            .count()
    }

    fn enters(&self) -> usize {
        let log = fs::read_to_string(self.dir.path().join("log")).unwrap_or_default();
        log.lines()
            .filter(|line| line.starts_with("-u send-keys") && line.ends_with("Enter"))
            .count()
    }
}

/// Missing receipt evidence cannot fail local submission; a failed Enter is never repeated.
#[test]
fn missing_receipt_succeeds_and_enter_is_never_repeated() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let fake = Fake::new();
    let ledger = FakeLedger::default();
    assert_eq!(fake.run(&ledger), Outcome::Injected);
    assert_eq!((fake.enters(), ledger.withdrawn.get()), (1, 0));
    let fake = Fake::new();
    fake.accept_into(T);
    fake.flag("fail_after.send-keys");
    assert_eq!(
        fake.run(&FakeLedger::default()),
        Outcome::Unconfirmed(Unconfirmed::EnterFailed)
    );
    assert_eq!(fake.enters(), 1);
}

/// Screens a paste would land wrong on are refused before any buffer, paste or Enter, and the
/// ledger never hears of them.
#[test]
fn draft_queue_and_hidden_composer_are_refused_before_the_paste() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let cases = [
        ("busy_draft.ansi", Veto::DraftNavigationUnproven),
        ("overlay.ansi", Veto::Modal),
        ("review_picker.ansi", Veto::Modal),
    ];
    for (shown, veto) in cases {
        let fake = Fake::new();
        fake.caps(&[shown]);
        let ledger = FakeLedger::default();
        assert_eq!(fake.run(&ledger), Outcome::NotSent(veto), "{shown}");
        let writes = fake.calls("load-buffer") + fake.calls("paste-buffer") + fake.enters();
        assert_eq!((writes, ledger.registered.get()), (0, 0), "{shown}");
    }
}

/// The rollout verdict is read under the lock, after the screen: a turn that ended, cannot steer
/// or is not the caller's target refuses the paste.
#[test]
fn the_turn_is_rechecked_before_the_paste() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let cases = [
        (records("model_turn.jsonl", 20), Veto::NotBusy),
        (records("shell_turn.jsonl", 2), Veto::NotSteerable),
        (model("t-other"), Veto::TurnChanged),
        (
            started(T, T) + &context(T, "danger-full-access"),
            Veto::TurnUnknown,
        ),
    ];
    for (rollout, veto) in cases {
        let fake = Fake::new();
        fs::write(&fake.rollout, rollout).unwrap();
        let ledger = FakeLedger::default();
        assert_eq!(fake.run(&ledger), Outcome::NotSent(veto), "{veto:?}");
        assert_eq!(
            (fake.calls("paste-buffer"), ledger.registered.get()),
            (0, 0)
        );
    }
}

/// A lost pane withdraws an unwritten reservation; an attempted paste retains its evidence.
#[test]
fn the_ledger_brackets_the_paste() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let fake = Fake::new();
    let full = FakeLedger {
        refuse: true,
        ..FakeLedger::default()
    };
    assert_eq!(fake.run(&full), Outcome::NotSent(Veto::LedgerFull));
    assert_eq!(
        (fake.calls("paste-buffer"), fake.calls("delete-buffer")),
        (0, 1)
    );
    let fake = Fake::new();
    fake.flag("gone_after_load");
    let ledger = FakeLedger::default();
    assert_eq!(fake.run(&ledger), Outcome::NotSent(Veto::PaneUnavailable));
    assert_eq!((ledger.registered.get(), ledger.withdrawn.get()), (1, 1));
    let fake = Fake::new();
    fake.flag("fail.paste-buffer");
    let ledger = FakeLedger::default();
    assert_eq!(
        fake.run(&ledger),
        Outcome::Unconfirmed(Unconfirmed::PasteFailed)
    );
    assert_eq!((ledger.withdrawn.get(), fake.enters()), (0, 0));
}

/// The capture with a remote image row drawn above its textarea, as Codex shows a restored draft.
fn with_image(capture: &str) -> String {
    let mut rows: Vec<&str> = capture.lines().collect();
    let plain = crate::services::codex_tui::input::strip_ansi_escape_sequences;
    let prompt = rows.iter().rposition(|row| plain(row).starts_with('›'));
    rows.splice(prompt.unwrap()..prompt.unwrap(), ["  [Image #1]", ""]);
    rows.join("\n")
}

#[test]
fn plain_receipts_do_not_use_a_late_completed_alias_for_the_second_attempt() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.jsonl");
    fs::write(&path, "").unwrap();
    let framed = frame("discord", "720103", "ann", "ca720106", "same words");
    let session = format!("canon-{}", uuid::Uuid::new_v4());
    let register = crate::services::tui_input::human_frame::history::register;
    register(("codex", &session, "ca720106", "720103"), &path, 0, &framed).unwrap();
    let response = |id: &str| serde_json::json!({"type":"response_item", "payload":{"type":"message", "role":"user", "id":id, "content":[{"type":"input_text", "text":framed}], "internal_chat_message_metadata_passthrough":{"turn_id":"target"}}});
    let completed = |id: &str| serde_json::json!({"type":"event_msg", "payload":{"type":"item_completed", "turn_id":"target", "item":{"type":"UserMessage", "id":id, "content":[{"type":"text", "text":framed}]}}});
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    let mut opening = response("unused-response-id");
    opening["payload"].as_object_mut().unwrap().remove("id");
    writeln!(file, "{opening}").unwrap();
    assert_eq!(rollout::submitted(&path, 0, "ca720106"), None);
    writeln!(file, "{}", completed("row-a")).unwrap();
    drop(file);
    assert_eq!(
        rollout::submitted(&path, 0, "ca720106"),
        Some(Some("target".into()))
    );
    let second = fs::metadata(&path).unwrap().len();
    register(
        ("codex", &session, "ca720107", "720103"),
        &path,
        second,
        &framed,
    )
    .unwrap();
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(file, "{}", completed("row-a")).unwrap();
    assert_eq!(
        rollout::submitted(&path, second, "ca720107"),
        None,
        "a late completion keeps the first attempt's native identity"
    );
    for has_id in [false, true] {
        let mut alias = response("response-alias");
        if !has_id {
            alias["payload"].as_object_mut().unwrap().remove("id");
        }
        writeln!(file, "{alias}").unwrap();
        assert_eq!(rollout::submitted(&path, second, "ca720107"), None);
    }
    let mut anonymous = completed("row-anonymous");
    anonymous["payload"]["item"]
        .as_object_mut()
        .unwrap()
        .remove("id");
    writeln!(file, "{anonymous}").unwrap();
    assert_eq!(rollout::submitted(&path, second, "ca720107"), None);
    for extra in [
        serde_json::json!({"type":"input_image", "image_url":"unexpected.png"}),
        serde_json::json!({"type":"tool_result", "text":""}),
        serde_json::json!({"type":"input_text", "text":null}),
    ] {
        let mut mixed = completed("row-mixed");
        mixed["payload"]["item"]["content"]
            .as_array_mut()
            .unwrap()
            .push(extra);
        writeln!(file, "{mixed}").unwrap();
        assert_eq!(rollout::submitted(&path, second, "ca720107"), None);
    }
    writeln!(file, "{opening}").unwrap();
    writeln!(file, "{}", completed("row-b")).unwrap();
    assert_eq!(
        rollout::submitted(&path, second, "ca720107"),
        Some(Some("target".into()))
    );
}

/// Transport failures, including lost acknowledgements, never become local success.
#[test]
fn pane_loss_and_write_failures_are_never_success() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for (fault, expected, pasted, entered) in [
        (
            "fail.display-message",
            Outcome::NotSent(Veto::PaneUnavailable),
            0,
            0,
        ),
        ("fail.load-buffer", Outcome::NotSent(Veto::LoadFailed), 0, 0),
        (
            "gone_after_load",
            Outcome::NotSent(Veto::PaneUnavailable),
            0,
            0,
        ),
        (
            "fail.paste-buffer",
            Outcome::Unconfirmed(Unconfirmed::PasteFailed),
            1,
            0,
        ),
        (
            "fail_after.paste-buffer",
            Outcome::Unconfirmed(Unconfirmed::PasteFailed),
            1,
            0,
        ),
        (
            "gone_after_paste",
            Outcome::Unconfirmed(Unconfirmed::EnterFailed),
            1,
            1,
        ),
        (
            "fail.send-keys",
            Outcome::Unconfirmed(Unconfirmed::EnterFailed),
            1,
            1,
        ),
        (
            "fail_after.send-keys",
            Outcome::Unconfirmed(Unconfirmed::EnterFailed),
            1,
            1,
        ),
    ] {
        let fake = Fake::new();
        fake.flag(fault);
        assert_eq!(fake.run(&FakeLedger::default()), expected, "{fault}");
        assert_eq!(
            (fake.calls("paste-buffer"), fake.enters()),
            (pasted, entered),
            "{fault}"
        );
    }
}
