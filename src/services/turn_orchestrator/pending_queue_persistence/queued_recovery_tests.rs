use super::*;
use std::io::Write;
use std::sync::{Arc, Mutex};

const TOKEN: &str = "s2b-scan-errors";

fn namespace(provider: &ProviderKind) -> std::path::PathBuf {
    pending_queue_root()
        .unwrap()
        .join(provider.as_str())
        .join(TOKEN)
}

fn seed(dir: &super::super::Path, channel: u64) -> (std::path::PathBuf, Vec<u8>) {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(format!("{channel}.json"));
    let bytes = serde_json::to_vec(&serde_json::json!([{
        "author_id": 7,
        "message_id": channel + 100,
        "queued_generation": 7,
        "text": "queued input",
        "channel_id": channel
    }]))
    .unwrap();
    fs::write(&path, &bytes).unwrap();
    (path, bytes)
}

#[derive(Clone)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A removed provider's saved queue stays readable and stays its own.
#[test]
fn retired_provider_queue_reads_as_unsupported_and_leaves_other_queues_alone() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    for (index, id) in ["gemini", "opencode"].into_iter().enumerate() {
        let retired = ProviderKind::from_str_or_unsupported(id);
        assert!(!retired.is_supported(), "{id}");
        let channel = 6_846_601 + index as u64;
        let (path, bytes) = seed(&namespace(&retired), channel);
        super::super::cleanup_stale_pending_queue_tmp_files_all_tokens();
        let loaded = load_pending_queues_checked(&retired, TOKEN);
        assert!(loaded.scan_errors.is_empty() && loaded.quarantined.is_empty());
        assert_eq!(loaded.queues[&ChannelId::new(channel)].len(), 1);
        let other = load_pending_queues_checked(&ProviderKind::Claude, TOKEN);
        assert!(other.queues.is_empty() && other.scan_errors.is_empty());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

fn cleared_unconfirmed_snapshot() -> serde_json::Value {
    let cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../scripts/e2e/tui_relay/tests/fixtures/queue_v2_cleared_unconfirmed_cases.json"
    ))
    .unwrap();
    cases["base"].clone()
}

#[cfg(unix)]
#[test]
fn settled_history_leaves_cleared_unconfirmed_recovery_idle_without_hiding_inputs() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let dir = namespace(&provider);
    fs::create_dir_all(&dir).unwrap();
    let channel = ChannelId::new(7_962_201);
    let path = dir.join(format!("{}.json", channel.get()));
    let mut base = cleared_unconfirmed_snapshot();
    let source = base["admission_binds"][0]["at"]["attempt"]["source"].clone();
    for index in 0..26 {
        let receipt = format!("tk:settled-{index}");
        let settled_at_ms = 1_794_105_480_000_u64 + index * 60_000;
        base["admission_receipts"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!(receipt));
        base["admission_binds"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "receipt": receipt, "at": {"kind": "settled", "attempt": format!("settled-{index}"),
                    "source": source, "settled_at_ms": settled_at_ms}
            }));
        base["terminal_identities"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "identity": {"primary": 200 + index, "queued_generation": 7,
                    "sources": [{"message_id": 200 + index, "queued_generation": 7}]},
                "settled_at_ms": settled_at_ms
            }));
    }
    base["admission_sequence"] = serde_json::json!(27);
    for extra in ["none", "item", "head", "attempt", "opaque", "owed"] {
        let mut snapshot = base.clone();
        match extra {
            "item" => snapshot["items"]
                .as_array_mut()
                .unwrap()
                .push(base["retained_inputs"][0]["input"]["original"].clone()),
            "head" => snapshot["head_injection"] = base["retained_inputs"][0]["input"].clone(),
            "attempt" => {
                let mut bind = base["admission_binds"][0].clone();
                bind["at"]["attempt"]["nonce"] = serde_json::json!("open-attempt");
                snapshot["admission_binds"]
                    .as_array_mut()
                    .unwrap()
                    .push(bind);
            }
            "opaque" => snapshot["admission_binds"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"receipt": "tk:opaque", "at": {"kind": "opaque"}})),
            "owed" => {
                let mut retained = base["retained_inputs"][0].clone();
                retained["notice"]["enqueued"] = serde_json::json!(false);
                snapshot["retained_inputs"]
                    .as_array_mut()
                    .unwrap()
                    .push(retained);
            }
            _ => {}
        }
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        fs::write(&path, &bytes).unwrap();
        let idle = extra == "none";
        let loaded = load_pending_queues_checked(&provider, TOKEN);
        assert_eq!(
            loaded.v2_idle.contains(&channel),
            idle,
            "idle report: {extra}"
        );
        assert_eq!(
            loaded.quarantined.len(),
            usize::from(!idle),
            "quarantine: {extra}"
        );
        assert!(loaded.queues.is_empty() && loaded.scan_errors.is_empty());
        assert_eq!(
            v2_channels(&provider, TOKEN).contains(&channel),
            !idle,
            "boot adoption: {extra}"
        );
        assert!(
            v2_held_sources(&provider, TOKEN, channel)
                .delivered
                .contains(&225)
        );

        let logs = Arc::new(Mutex::new(Vec::new()));
        let writer = CapturedLogs(logs.clone());
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .without_time()
            .with_writer(move || writer.clone())
            .finish();
        crate::logging::test_capture::pin_callsite_interest();
        tracing::subscriber::with_default(subscriber, || {
            let (queues, overrides) = super::super::load_pending_queues(&provider, TOKEN);
            assert!(queues.is_empty() && overrides.is_empty());
        });
        let captured =
            String::from_utf8(logs.lock().unwrap_or_else(|p| p.into_inner()).clone()).unwrap();
        assert_eq!(
            captured
                .lines()
                .filter(|line| line.contains("INFO")
                    && line.contains("left a V2 file holding no input"))
                .count(),
            usize::from(idle),
            "{extra}: {captured}"
        );
        assert_eq!(
            captured
                .lines()
                .filter(|line| line.contains("pending queue recovery quarantined channel"))
                .count(),
            usize::from(!idle),
            "{extra}: {captured}"
        );
        assert_eq!(fs::read(&path).unwrap(), bytes, "file preserved: {extra}");
    }
}

#[test]
fn empty_v2_recovery_is_silent() {
    use super::super::super::queued_head::v2::Owner;

    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let token = "empty-v2-recovery";
    let path = super::super::pending_queue_file_path(&provider, token, ChannelId::new(1)).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    Owner::adopt(path.clone(), token.to_owned()).unwrap();
    let bytes = fs::read(&path).unwrap();
    let settled = ChannelId::new(2);
    let settled_path = path.with_file_name(format!("{}.json", settled.get()));
    let mut snapshot = cleared_unconfirmed_snapshot();
    let source = snapshot["admission_binds"][0]["at"]["attempt"]["source"].clone();
    snapshot["retained_inputs"] = serde_json::json!([]);
    snapshot["admission_binds"] = serde_json::json!([{"receipt": "tk:discord-r1", "at": {
        "kind": "settled", "attempt": "e64c0508", "source": source, "settled_at_ms": 1_794_105_480_000_u64}}]);
    let settled_bytes = serde_json::to_vec(&snapshot).unwrap();
    fs::write(&settled_path, &settled_bytes).unwrap();

    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer = CapturedLogs(logs.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let loaded = tracing::subscriber::with_default(subscriber, || {
        let loaded = load_pending_queues_checked(&provider, token);
        report_recovery(&provider, token, &loaded);
        loaded
    });
    let captured = String::from_utf8(std::mem::take(&mut *logs.lock().unwrap())).unwrap();
    assert_eq!(
        (loaded.quarantined.len(), captured.lines().count()),
        (0, 0),
        "{captured}"
    );
    assert!(
        loaded.v2_idle.contains(&settled),
        "settled-only V2 reported idle"
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&settled_path).unwrap(), settled_bytes);
}

#[test]
fn readonly_v2_quarantine_logs_once_per_state() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let token = "readonly-v2-quarantine-logs";
    let path = super::super::pending_queue_file_path(&provider, token, ChannelId::new(1)).unwrap();
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let malformed = dir.join("2.json");
    let unreadable = dir.join("3.json");

    let idle = cleared_unconfirmed_snapshot();
    let mut one_retained = idle.clone();
    one_retained["retained_inputs"][0]["notice"]["enqueued"] = serde_json::json!(false);
    // The fixture's attempt bind remains open when its retained input is removed.
    let mut no_retained = one_retained.clone();
    no_retained["retained_inputs"] = serde_json::json!([]);

    let mut queued = no_retained.clone();
    queued["admission_binds"] = serde_json::json!([]);
    queued["items"] = serde_json::json!([idle["retained_inputs"][0]["input"]["original"].clone()]);

    let logs = Arc::new(Mutex::new(Vec::new()));
    let writer = CapturedLogs(logs.clone());
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .without_time()
        .with_writer(move || writer.clone())
        .finish();
    crate::logging::test_capture::pin_callsite_interest();
    let dispatch = tracing::Dispatch::new(subscriber);
    for (case, snapshot, mixed, summary, detail) in [
        ("first", &no_retained, false, Some("WARN"), Some("WARN")),
        ("repeat", &no_retained, false, Some("DEBUG"), Some("DEBUG")),
        ("queued only", &queued, false, Some("WARN"), Some("WARN")),
        ("changed", &one_retained, false, Some("WARN"), Some("WARN")),
        ("mixed", &one_retained, true, Some("WARN"), Some("DEBUG")),
        ("cleared", &idle, false, None, None),
        ("reopened", &one_retained, false, Some("WARN"), Some("WARN")),
    ] {
        let bytes = serde_json::to_vec(snapshot).unwrap();
        fs::write(&path, &bytes).unwrap();
        if mixed {
            fs::write(&malformed, b"{").unwrap();
            fs::create_dir(&unreadable).unwrap();
        }
        tracing::dispatcher::with_default(&dispatch, || {
            let (queues, overrides) = super::super::load_pending_queues(&provider, token);
            assert!(queues.is_empty() && overrides.is_empty(), "{case}");
        });
        assert_eq!(fs::read(&path).unwrap(), bytes, "{case}");
        let captured = String::from_utf8(std::mem::take(&mut *logs.lock().unwrap())).unwrap();
        for (message, expected) in [
            ("pending queue recovery kept quarantined channels", summary),
            ("queue V2 is read-only:", detail),
        ] {
            let levels = captured
                .lines()
                .filter(|line| line.contains(message))
                .map(|line| line.split_whitespace().next().unwrap());
            assert!(levels.eq(expected), "{case}: {captured}");
        }
        if detail.is_some() {
            let evidence = match case {
                "first" | "repeat" => {
                    "queued=0 head_attempt=false open_bind=true unsent_notices=0 retained=0 retained_owed=0"
                }
                "queued only" => {
                    "queued=1 head_attempt=false open_bind=false unsent_notices=0 retained=0 retained_owed=0"
                }
                _ => {
                    "queued=0 head_attempt=false open_bind=true unsent_notices=1 retained=1 retained_owed=1"
                }
            };
            let line = captured
                .lines()
                .find(|line| line.contains("queue V2 is read-only:"))
                .unwrap();
            assert!(line.contains(evidence), "{case}: {line}");
            for private in ["synthetic probe input", "tk:discord-r1", "fixture-session"] {
                assert!(!line.contains(private), "{case}: {line}");
            }
        }
        if mixed {
            for channel in [2, 3] {
                let field = format!("channel_id={channel} ");
                assert!(
                    captured
                        .lines()
                        .any(|line| line.split_whitespace().next() == Some("WARN")
                            && line.contains("pending queue recovery quarantined channel")
                            && line.contains(&field)),
                    "{captured}"
                );
            }
            assert_eq!(fs::read(&malformed).unwrap(), b"{");
            fs::remove_file(&malformed).unwrap();
            fs::remove_dir(&unreadable).unwrap();
        }
    }
}
