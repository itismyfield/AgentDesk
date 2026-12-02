use super::*;
use std::io::Write;
use std::process::{Command, Output, Stdio};

struct Fixture {
    root: tempfile::TempDir,
    home: PathBuf,
    records: PathBuf,
}

impl Fixture {
    fn new(original: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home with 'quotes'");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        let value = original.map_or(
            json!({}),
            |command| json!({"statusLine":{"type":"command","command":command}}),
        );
        std::fs::write(home.join(".claude/settings.json"), value.to_string()).unwrap();
        let records = root.path().join("records with 'quotes'");
        Self {
            root,
            home,
            records,
        }
    }

    fn run(&self, raw: &[u8]) -> Output {
        run(
            &self.home,
            settings(&self.records)["command"].as_str().unwrap(),
            raw,
        )
    }
}

fn run(home: &Path, command: &str, raw: &[u8]) -> Output {
    let mut child = Command::new("sh")
        .args(["-c", command])
        .env("HOME", home)
        .env_remove("CLAUDE_CONFIG_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(raw).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn passthrough_preserves_original_stdin_and_stdout_byte_for_byte() {
    let original = r"printf '\033[32m사용량\033[0m\n'; cat; printf '\n끝  '";
    let fixture = Fixture::new(Some(original));
    let raw = b" {\"session_id\":\"session-a\", \"rate_limits\":{\"five_hour\":{\"used_percentage\":24,\"resets_at\":1792722600}},\"secret\":\"not cached\"} \r\n\n";
    let expected = run(&fixture.home, original, raw);
    let actual = fixture.run(raw);
    assert!(actual.status.success(), "{:?}", actual.stderr);
    assert_eq!(
        actual.stdout, expected.stdout,
        "passthrough must preserve exact display bytes"
    );
    assert_eq!(actual.stderr, expected.stderr);
    let recorded: Value =
        serde_json::from_slice(&std::fs::read(record_path(&fixture.records, "session-a")).unwrap())
            .unwrap();
    let mut keys: Vec<_> = recorded.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    let kept = [
        "effort",
        "fast_mode",
        "model",
        "rate_limits",
        "session_id",
        "written_at",
    ];
    assert_eq!(
        keys, kept,
        "only the named fields are cached, never the rest of stdin"
    );
    assert_eq!(recorded["session_id"], "session-a");
    assert_eq!(
        recorded["rate_limits"],
        serde_json::from_slice::<Value>(raw).unwrap()["rate_limits"]
    );
}

#[test]
fn absent_statusline_is_empty_and_config_dir_override_selects_the_user_command() {
    let fixture = Fixture::new(None);
    let raw = br#"{"session_id":"session-a","rate_limits":null}"#;
    let output = fixture.run(raw);
    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(record_path(&fixture.records, "session-a").exists());
    std::fs::write(
        fixture.home.join(".claude/settings.json"),
        json!({"statusLine": {"type": "command", "command": "printf home"}}).to_string(),
    )
    .unwrap();
    let alternate = fixture.root.path().join("alternate config");
    std::fs::create_dir_all(&alternate).unwrap();
    std::fs::write(
        alternate.join("settings.json"),
        json!({"statusLine":{
        "type":"command", "command":"printf alternate; exit 7"}})
        .to_string(),
    )
    .unwrap();
    let command = settings(&fixture.records)["command"]
        .as_str()
        .unwrap()
        .to_string();
    let mut child = Command::new("sh")
        .args(["-c", &command])
        .env("HOME", &fixture.home)
        .env("CLAUDE_CONFIG_DIR", alternate)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(raw).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.stdout, b"alternate");
    assert_eq!(output.status.code(), Some(7));
}
