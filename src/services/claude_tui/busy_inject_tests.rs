use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::busy_inject::*;

const NONCE: &str = "abcd1234";
const BORDER: &str = "────────────────────────────────────────────────────────────";
const FOOTER: &str = "  ⏵⏵ bypass permissions on (shift+tab to cycle)";
const SPINNER: &str = "✻ Thinking… (12s · esc to interrupt)";

const FAST: Timing = Timing {
    lock_retries: &[
        Duration::ZERO,
        Duration::from_millis(5),
        Duration::from_millis(10),
    ],
    settle: Duration::ZERO,
    confirm_window: Duration::ZERO,
    confirm_poll: Duration::from_millis(20),
};

fn busy_empty() -> String {
    format!("⏺ Working on it.\n\n{SPINNER}\n\n{BORDER}\n❯\u{00a0}\n{BORDER}\n{FOOTER}")
}

/// One transcript line with the envelope fields Claude writes on every record.
fn real(mut record: serde_json::Value) -> String {
    record["sessionId"] = "6245-session".into();
    record["timestamp"] = "2026-10-06T00:00:00.000Z".into();
    record.to_string()
}

fn enqueue_record(content: &str) -> String {
    real(serde_json::json!({"type": "queue-operation", "operation": "enqueue", "content": content}))
        + "\n"
}

/// A scripted `tmux`. `keyattach` is the attach count when the server applies a key;
/// `if-shell -F` applies its command only while that count is 0, as the real server does.
const FAKE_TMUX: &str = r#"#!/bin/sh
d='@D@'
next() { n=$(cat "$d/$1.n" 2>/dev/null || echo 0); n=$((n+1)); echo $n > "$d/$1.n"; f="$d/$1.$n"; [ -f "$f" ] || f="$d/$1"; cat "$f"; }
effects() {
  [ "$1" = send-keys ] || return 0
  if [ ! -f "$d/on_enter" ]; then :
  elif [ -f "$d/reply_gap" ]; then
    # A slow after-send-keys hook: the key is applied, the record lands, then the reply follows.
    sleep "$(cat "$d/on_enter_delay")"; cat "$d/on_enter" >> '@T@'; sleep "$(cat "$d/reply_gap")"
  elif [ -f "$d/on_enter_delay" ]; then
    (sleep "$(cat "$d/on_enter_delay")"; cat "$d/on_enter" >> '@T@') </dev/null >/dev/null 2>&1 &
  else
    cat "$d/on_enter" >> '@T@'
  fi
  return 0
}
echo "$*" >> "$d/log"
[ -f "$d/fail.$2" ] && exit 1
case "$2" in
display-message)
  for last do :; done; [ "$last" = '#{pane_dead}' ] && { printf ' 0 \n'; exit 0; }
  # A bare count gets a never-attached generation and a roomy pane.
  a=$(next attach); case "$a" in *,*) echo "$a" ;; *) echo "$a,,200,50" ;; esac ;;
capture-pane) next cap ;;
load-buffer) for last do :; done; cp "$last" "$d/buffer" ;;
send-keys|paste-buffer)
  [ "$(next keyattach)" = 0 ] || echo "$*" >> "$d/keys_while_attached"
  effects "$2" ;;
if-shell)
  k=$(next keyattach)
  if [ "$k" = 0 ]; then
    echo "-u $7" >> "$d/log"
    [ -f "$d/fail.${7%% *}" ] && exit 1
    effects "${7%% *}"
  elif [ "$k" = gone ]; then
    echo "agentdesk-busy-inject-vetoed"
  else
    echo "agentdesk-busy-inject-vetoed $k"
  fi ;;
esac
exit 0
"#;

/// Per-subcommand answer sequences, failures and a call log for the scripted `tmux`.
struct Fake {
    dir: tempfile::TempDir,
    transcript: PathBuf,
}

impl Fake {
    fn new() -> Self {
        let root = Path::new(crate::runtime_layout::REPO_ROOT).join("target/busy-inject-tmp");
        fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(root).unwrap();
        let transcript = dir.path().join("transcript.jsonl");
        let busy_turn = "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"go\"}}\n\
            {\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"working\"}]}}\n";
        fs::write(&transcript, busy_turn).unwrap();
        let script = FAKE_TMUX
            .replace("@D@", &dir.path().display().to_string())
            .replace("@T@", &transcript.display().to_string());
        let program = dir.path().join("tmux");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let fake = Self { dir, transcript };
        fake.answers("attach", &["0"]);
        fake.answers("keyattach", &["0"]);
        fake
    }

    /// Answers in call order; the last one repeats.
    fn answers(&self, name: &str, values: &[&str]) {
        for (i, value) in values.iter().enumerate() {
            fs::write(self.dir.path().join(format!("{name}.{}", i + 1)), value).unwrap();
        }
        fs::write(self.dir.path().join(name), values.last().unwrap()).unwrap();
    }

    fn caps(&self, values: &[String]) {
        let refs: Vec<&str> = values.iter().map(String::as_str).collect();
        self.answers("cap", &refs);
    }

    fn fail(&self, subcommand: &str) {
        fs::write(self.dir.path().join(format!("fail.{subcommand}")), "").unwrap();
    }

    fn session(&self) -> String {
        let name = self.dir.path().file_name().unwrap().to_string_lossy();
        let name: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("busy-{name}")
    }

    fn run(&self, timing: &Timing) -> Outcome {
        self.run_text("are you there?", timing)
    }

    fn run_text(&self, text: &str, timing: &Timing) -> Outcome {
        let session = self.session();
        let pane = BusyTarget::with_program(
            &session,
            crate::services::platform::tmux::session_identity_tests::managed_fixture_program(
                self.dir.path().join("tmux"),
            ),
        )
        .expect("managed scripted pane");
        let request = Request {
            session: &session,
            transcript: &self.transcript,
            source: "iMessage",
            author: "200",
            name: "ann",
            nonce: NONCE,
            text,
        };
        inject_report(&pane, &request, None, timing).outcome
    }

    fn calls(&self, subcommand: &str) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.split_whitespace().nth(1) == Some(subcommand))
            .map(str::to_string)
            .collect()
    }

    /// (pastes, Enter keys, any other key) — the only keys busy_inject may send are one Enter.
    fn keys(&self) -> (usize, usize, usize) {
        let sends = self.calls("send-keys");
        let enters = sends.iter().filter(|line| line.ends_with(" Enter")).count();
        (
            self.calls("paste-buffer").len(),
            enters,
            sends.len() - enters,
        )
    }
}

#[test]
fn scanner_ignores_nonprompt_evidence_and_incomplete_or_prior_records() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let expected = frame("iMessage", "200", "ann", NONCE, "첫 줄\n둘째 줄");
    let fake = Fake::new();
    let path = &fake.transcript;
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(enqueue_record(&expected).as_bytes())
        .unwrap();
    let offset = fs::metadata(path).unwrap().len();
    let session = format!("scanner-{}", uuid::Uuid::new_v4());
    crate::services::tui_input::human_frame::history::register(
        ("claude", &session, NONCE, "200"),
        path,
        offset,
        &expected,
    )
    .unwrap();
    for record in [
        serde_json::json!({"type": "assistant", "message": {"content": expected}}),
        serde_json::json!({"type": "user", "isMeta": true, "message": {"content": expected}}),
        serde_json::json!({"type": "user", "isSidechain": true, "message": {"content": expected}}),
        serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": expected}]}}),
        serde_json::json!({"type": "queue-operation", "operation": "remove", "content": expected}),
        serde_json::json!({"type": "attachment", "attachment": {"type": "queued_command", "commandMode": "bash", "prompt": expected}}),
        serde_json::json!({"type": "queue-operation", "operation": "enqueue", "content": frame("iMessage", "200", "ann", "ffff0000", "are you there?")}),
    ] {
        writeln!(file, "{}", real(record.clone())).unwrap();
        assert_eq!(
            transcript_submission(path, offset, NONCE, &expected),
            None,
            "this record cannot acknowledge or contaminate a prompt: {record}"
        );
    }
    write!(file, "{}", enqueue_record(&expected).trim_end_matches('\n')).unwrap();
    assert_eq!(transcript_submission(path, offset, NONCE, &expected), None);
    writeln!(file).unwrap();
    assert_eq!(
        transcript_submission(path, offset, NONCE, &expected),
        Some(true)
    );
    assert_eq!(
        transcript_submission(
            path,
            fs::metadata(path).unwrap().len() + 1,
            NONCE,
            &expected
        ),
        None
    );
    let split_offset = fs::metadata(path).unwrap().len();
    let blocks: Vec<_> = expected
        .lines()
        .map(|text| serde_json::json!({"type": "text", "text": text}))
        .collect();
    assert!(blocks.len() > 1);
    writeln!(
        file,
        "{}",
        real(serde_json::json!({"type": "user", "message": {"content": blocks}}))
    )
    .unwrap();
    assert_eq!(
        transcript_submission(path, split_offset, NONCE, &expected),
        Some(true),
        "a complete frame split across text blocks is an exact receipt"
    );
    assert_eq!(
        transcript_submission(&fake.dir.path().join("missing"), 0, NONCE, &expected),
        None
    );
    let old = fake.dir.path().join("old.jsonl");
    fs::rename(path, &old).unwrap();
    fs::copy(old, path).unwrap();
    assert_eq!(transcript_submission(path, offset, NONCE, &expected), None);
}

/// The current frame recorded with an extra non-text block is still this attempt's submission.
#[test]
fn the_current_frame_beside_an_image_is_its_own_mixed_receipt() {
    use crate::services::tui_input::human_frame::history;
    use serde_json::json;
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.jsonl");
    std::fs::write(&path, "").unwrap();
    let session = format!("receipt-image-{}", uuid::Uuid::new_v4());
    let text = frame("discord", "720205", "ann", "ca720281", "그림과 함께");
    history::register(("claude", &session, "ca720281", "720205"), &path, 0, &text).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let content = json!([{"type": "text", "text": text},
        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": ""}}]);
    let record = json!({"type": "user", "message": {"content": content}});
    writeln!(file, "{record}").unwrap();
    assert_eq!(
        transcript_submission(&path, 0, "ca720281", &text),
        Some(false)
    );
}

#[test]
fn actual_write_failures_stop_without_retrying_enter() {
    let _runtime = crate::config::TestRuntimeRootGuard::new();
    for (command, error, keys) in [
        ("paste-buffer", WriteFailure::Paste, (1, 0, 0)),
        ("send-keys", WriteFailure::Enter, (1, 1, 0)),
    ] {
        let fake = Fake::new();
        fake.caps(&[busy_empty()]);
        fake.fail(command);
        assert_eq!(fake.run(&FAST), Outcome::Failed(error));
        assert_eq!(fake.keys(), keys);
    }
}
