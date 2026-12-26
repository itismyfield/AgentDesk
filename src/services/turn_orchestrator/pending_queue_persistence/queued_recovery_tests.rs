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

fn seed(dir: &std::path::Path, channel: u64) -> (std::path::PathBuf, Vec<u8>) {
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
        let loaded = read_catalog(&retired, TOKEN);
        assert!(loaded.scan_errors.is_empty());
        assert_eq!(loaded.quarantined[0].0, ChannelId::new(channel));
        assert!(loaded.snapshots.is_empty());
        let other = read_catalog(&ProviderKind::Claude, TOKEN);
        assert!(other.snapshots.is_empty() && other.scan_errors.is_empty());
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
        let loaded = read_catalog(&provider, TOKEN);
        assert_eq!(!loaded.snapshots[&channel].holds_input(), idle);
        assert!(loaded.quarantined.is_empty() && loaded.scan_errors.is_empty());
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
            report_queue_recovery(&provider, TOKEN);
        });
        let captured =
            String::from_utf8(logs.lock().unwrap_or_else(|p| p.into_inner()).clone()).unwrap();
        assert!(
            !captured.contains("pending queue recovery quarantined channel"),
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
        report_queue_recovery(&provider, token);
        read_catalog(&provider, token)
    });
    let captured = String::from_utf8(std::mem::take(&mut *logs.lock().unwrap())).unwrap();
    assert_eq!(
        (loaded.quarantined.len(), captured.lines().count()),
        (0, 0),
        "{captured}"
    );
    assert!(
        !loaded.snapshots[&settled].holds_input(),
        "settled-only V2 reported idle"
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&settled_path).unwrap(), settled_bytes);
}

#[test]
fn readonly_v2_quarantine_logs_once_per_state() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let provider = ProviderKind::Claude;
    let dir = namespace(&provider);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("1.json");
    let bytes = serde_json::to_vec(&cleared_unconfirmed_snapshot()).unwrap();
    fs::write(&path, &bytes).unwrap();
    fs::write(dir.join("2.json"), b"[]").unwrap();
    fs::write(dir.join("3.dispatch"), b"old marker").unwrap();
    let loaded = read_catalog(&provider, TOKEN);
    assert_eq!(loaded.quarantined.len(), 2);
    assert!(loaded.snapshots.contains_key(&ChannelId::new(1)));
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(dir.join("2.json")).unwrap(), b"[]");
    assert_eq!(fs::read(dir.join("3.dispatch")).unwrap(), b"old marker");
    let (queues, owners) = boot_queue_channels(&provider, TOKEN);
    assert!(queues.contains(&ChannelId::new(2)) && queues.contains(&ChannelId::new(3)));
    assert!(!owners.contains(&ChannelId::new(2)) && !owners.contains(&ChannelId::new(3)));
}
