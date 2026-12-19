use std::collections::BTreeMap;

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Window {
    pub(super) key: String,
    pub(super) remaining_pct: Option<f64>,
    pub(super) resets_at_millis: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Account {
    pub(super) provider_id: String,
    pub(super) captured_at_millis: i64,
    pub(super) windows: Vec<Window>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct HistoryEntry {
    pub(super) account_id: String,
    pub(super) window_key: String,
    pub(super) captured_at_millis: i64,
    pub(super) remaining_pct: f64,
    pub(super) resets_at_millis: Option<i64>,
}

pub(super) struct Snapshot {
    pub(super) accounts: BTreeMap<String, Account>,
    pub(super) history: Vec<HistoryEntry>,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Error {
    InvalidPlist,
    MissingSnapshot,
    InvalidSnapshot,
    UnsupportedVersion,
    InvalidHistory,
}

pub(super) fn parse(bytes: &[u8]) -> Result<Snapshot, Error> {
    plist::Value::from_reader(std::io::Cursor::new(bytes)).map_err(|_| Error::InvalidPlist)?;
    Err(Error::MissingSnapshot)
}

#[cfg(test)]
pub(super) fn verify_contract() {
    use plist::{Dictionary, Value};
    use serde_json::json;

    let sample = br#"{"schemaVersion":1,"providers":{
        "fixture-a":{"providerId":"claude_code","capturedAtMillis":1700000000001,"windows":[{"key":"session","remainingPct":99.75,"resetsAtMillis":1700000009876},{"key":"weekly_opus","remainingPct":83}]},
        "fixture-b":{"providerId":"claude_code","capturedAtMillis":1700000000002,"windows":[{"key":"weekly","remainingPct":0}]},
        "fixture-c":{"providerId":"claude_code","capturedAtMillis":1700000000003,"windows":[{"key":"weekly_opus","remainingPct":null}]},
        "fixture-d":{"providerId":"codex","capturedAtMillis":1700000000004,"windows":[{"key":"weekly","remainingPct":100}]},
        "other":{"providerId":"antigravity","windows":"not a Tracker input"}
    }}"#;
    let history = br#"[{"accountId":"fixture-a","windowKey":"session","capturedAtMillis":1699999999997,"remainingPct":70.25,"resetsAtMillis":1700000005555},
        {"accountId":"fixture-d","windowKey":"weekly","capturedAtMillis":1699999999998,"remainingPct":87.5},
        {"accountId":"other","windowKey":"daily","remainingPct":0},
        {"accountId":"not-in-snapshot","windowKey":"weekly","remainingPct":100}]"#;
    let preferences = |snapshot: Option<&[u8]>, observations: Option<&[u8]>, binary| {
        let mut values = Dictionary::new();
        if let Some(bytes) = snapshot {
            values.insert("menubar.lastKnownSnapshot".into(), Value::Data(bytes.to_vec()));
        }
        if let Some(bytes) = observations {
            values.insert("menuBarUsageHistoryV1".into(), Value::Data(bytes.to_vec()));
        }
        let mut bytes = Vec::new();
        if binary {
            Value::Dictionary(values).to_writer_binary(&mut bytes).unwrap();
        } else {
            Value::Dictionary(values).to_writer_xml(&mut bytes).unwrap();
        }
        bytes
    };
    for binary in [true, false] {
        let parsed = parse(&preferences(Some(sample), Some(history), binary)).unwrap();
        assert_eq!(parsed.accounts.len(), 4);
        let windows: Vec<_> = parsed.accounts.iter().flat_map(|(id, a)| a.windows.iter().map(move |w|
            (id.as_str(), a.provider_id.as_str(), a.captured_at_millis, w.key.as_str(), w.remaining_pct, w.resets_at_millis)
        )).collect();
        assert_eq!(windows, [
            ("fixture-a", "claude_code", 1700000000001, "session", Some(99.75), Some(1700000009876)),
            ("fixture-a", "claude_code", 1700000000001, "weekly_opus", Some(83.0), None),
            ("fixture-b", "claude_code", 1700000000002, "weekly", Some(0.0), None),
            ("fixture-c", "claude_code", 1700000000003, "weekly_opus", None, None),
            ("fixture-d", "codex", 1700000000004, "weekly", Some(100.0), None),
        ]);
        let past: Vec<_> = parsed.history.iter().map(|h| (h.account_id.as_str(), h.window_key.as_str(),
            h.captured_at_millis, h.remaining_pct, h.resets_at_millis)).collect();
        assert_eq!(past, [
            ("fixture-a", "session", 1699999999997, 70.25, Some(1700000005555)),
            ("fixture-d", "weekly", 1699999999998, 87.5, None),
        ]);
    }
    assert!(parse(&preferences(Some(sample), None, true)).unwrap().history.is_empty());
    assert_eq!(parse(b"not a plist").err(), Some(Error::InvalidPlist));
    assert_eq!(parse(&preferences(None, Some(history), true)).err(), Some(Error::MissingSnapshot));
    assert_eq!(parse(&preferences(Some(b"!"), None, true)).err(), Some(Error::InvalidSnapshot));
    assert_eq!(parse(&preferences(Some(sample), Some(b"!"), true)).err(), Some(Error::InvalidHistory));
    assert_eq!(parse(&preferences(Some(br#"{"schemaVersion":2,"providers":{}}"#), None, true)).err(), Some(Error::UnsupportedVersion));
    let mut invalid: serde_json::Value = serde_json::from_slice(sample).unwrap();
    invalid["providers"]["fixture-a"]["windows"][0]["remainingPct"] = json!(100.01);
    let invalid = serde_json::to_vec(&invalid).unwrap();
    assert_eq!(parse(&preferences(Some(&invalid), None, true)).err(), Some(Error::InvalidSnapshot));
}
