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

    fn counting() -> Self {
        let fixture = Self::new(Some(
            r#"printf x >> "$HOME/calls"; cat "$HOME/calls"; printf '\000\377'; exit 7"#,
        ));
        std::fs::write(
            fixture.home.join("sitecustomize.py"),
            "import os, time\ntime.time = lambda: float(os.environ['STATUSLINE_FIXTURE_NOW'])\n",
        )
        .unwrap();
        fixture
    }

    fn run(&self, raw: &[u8]) -> Output {
        self.run_at(raw, 0)
    }

    fn run_at(&self, raw: &[u8], now: u64) -> Output {
        run(
            &self.home,
            settings(&self.records)["command"].as_str().unwrap(),
            raw,
            now,
        )
    }

    fn tick(&self, input: &Value, now: u64, calls: usize) {
        let output = self.run_at(input.to_string().as_bytes(), now);
        assert_eq!(output.status.code(), Some(7), "{:?}", output.stderr);
        let log = std::fs::read(self.home.join("calls")).unwrap();
        assert_eq!(log, vec![b'x'; calls], "original calls at second {now}");
        assert_eq!(output.stdout, [log.as_slice(), &[0, 255]].concat());
        let path = record_path(&self.records, input["session_id"].as_str().unwrap());
        let record: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(record["written_at"].as_f64(), Some(now as f64));
        for key in ["session_id", "model", "effort", "fast_mode", "rate_limits"] {
            assert_eq!(record[key], input[key], "{key} at second {now}");
        }
    }
}

fn run(home: &Path, command: &str, raw: &[u8], now: u64) -> Output {
    let mut child = Command::new("sh")
        .args(["-c", command])
        .env("HOME", home)
        .env("PYTHONPATH", home)
        .env("STATUSLINE_FIXTURE_NOW", now.to_string())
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
    let expected = run(&fixture.home, original, raw, 0);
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

#[test]
fn idle_ticks_refresh_telemetry_without_rerunning_the_display() {
    let fixture = Fixture::counting();
    assert_eq!(settings(&fixture.records)["refreshInterval"], 5);
    for tick in 0..12 {
        let now = 100 + tick * 5;
        let input = json!({"session_id": "idle", "effort":{"level":"low"}, "fast_mode":false,
                           "written_at":now, "timestamp":now, "cost":{"total_duration_ms":now * 1000, "total_cost_usd":1}});
        fixture.tick(&input, now, 1);
    }
}

#[test]
fn display_changes_rerun_immediately() {
    let fixture = Fixture::counting();
    let mut input = json!({"session_id":"changing"});
    fixture.tick(&input, 100, 1);
    for (i, (key, value)) in [
        ("effort", json!({"level":"max"})),
        ("model", json!({"id":"new"})),
        ("fast_mode", json!(true)),
        ("rate_limits", json!({"five_hour":{"used_percentage":9}})),
        ("usage", json!({"tokens":8})),
        ("context_window", json!({"total_input_tokens":12})),
        ("cost", json!({"total_cost_usd":2})),
    ]
    .into_iter()
    .enumerate()
    {
        input[key] = value;
        fixture.tick(&input, 101 + i as u64, i + 2);
        fixture.tick(&input, 101 + i as u64, i + 2);
    }
}

#[test]
fn display_ttl_is_measured_from_execution_not_the_last_hit() {
    let fixture = Fixture::counting();
    let a = json!({"session_id":"session-a"});
    let b = json!({"session_id":"session-b"});
    fixture.tick(&a, 100, 1);
    fixture.tick(&a, 159, 1);
    fixture.tick(&a, 160, 2);
    fixture.tick(&b, 161, 3);
    let output = fixture.run_at(a.to_string().as_bytes(), 162);
    assert_eq!(output.stdout, b"xx\x00\xff");
    assert_eq!(output.status.code(), Some(7));
    assert_eq!(std::fs::read(fixture.home.join("calls")).unwrap(), b"xxx");
}

#[test]
fn concurrent_ticks_share_one_complete_display() {
    use crate::test_support::wait::{WAIT_CAP, join_within};
    use std::sync::{Arc, Barrier};

    const TICKS: usize = 6;
    let fixture = Arc::new(Fixture::counting());
    let barrier = Arc::new(Barrier::new(TICKS));
    let handles: Vec<_> = (0..TICKS)
        .map(|_| {
            let fixture = Arc::clone(&fixture);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                fixture.run_at(br#"{"session_id":"shared"}"#, 100)
            })
        })
        .collect();
    for handle in handles {
        let output = join_within(handle, WAIT_CAP);
        assert_eq!(output.stdout, b"x\x00\xff");
        assert_eq!(output.status.code(), Some(7));
    }
    assert_eq!(std::fs::read(fixture.home.join("calls")).unwrap(), b"x");
}
