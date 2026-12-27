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
