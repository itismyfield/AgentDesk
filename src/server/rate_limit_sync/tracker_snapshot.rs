use std::collections::{BTreeMap, BTreeSet};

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

#[derive(Deserialize)]
struct Preferences {
    #[serde(rename = "menubar.lastKnownSnapshot")]
    snapshot: Option<plist::Data>,
    #[serde(rename = "menuBarUsageHistoryV1")]
    history: Option<plist::Data>,
}

fn valid_reading(key: &str, remaining: Option<f64>, reset: Option<i64>) -> bool {
    !key.trim().is_empty()
        && remaining.is_none_or(|pct| (0.0..=100.0).contains(&pct))
        && reset.is_none_or(|ms| ms >= 0)
}

impl Account {
    fn valid(&self) -> bool {
        let mut keys = BTreeSet::new();
        self.captured_at_millis >= 0
            && self.windows.iter().all(|w| {
                valid_reading(&w.key, w.remaining_pct, w.resets_at_millis)
                    && keys.insert(w.key.as_str())
            })
    }
}

fn parse_accounts(bytes: &[u8]) -> Result<BTreeMap<String, Account>, Error> {
    let json: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| Error::InvalidSnapshot)?;
    match json
        .get("schemaVersion")
        .and_then(serde_json::Value::as_u64)
    {
        Some(1) => {}
        Some(_) => return Err(Error::UnsupportedVersion),
        None => return Err(Error::InvalidSnapshot),
    }
    let providers = json
        .get("providers")
        .and_then(serde_json::Value::as_object)
        .ok_or(Error::InvalidSnapshot)?;
    let mut accounts = BTreeMap::new();
    for (id, value) in providers {
        match value.get("providerId").and_then(serde_json::Value::as_str) {
            Some("claude_code" | "codex") => {}
            Some(_) => continue,
            None => return Err(Error::InvalidSnapshot),
        }
        let account = Account::deserialize(value).map_err(|_| Error::InvalidSnapshot)?;
        if id.trim().is_empty() || !account.valid() {
            return Err(Error::InvalidSnapshot);
        }
        accounts.insert(id.clone(), account);
    }
    Ok(accounts)
}

fn parse_history(
    bytes: &[u8],
    accounts: &BTreeMap<String, Account>,
) -> Result<Vec<HistoryEntry>, Error> {
    let values: Vec<serde_json::Value> =
        serde_json::from_slice(bytes).map_err(|_| Error::InvalidHistory)?;
    let mut history = Vec::new();
    for value in values {
        let id = value
            .get("accountId")
            .and_then(serde_json::Value::as_str)
            .ok_or(Error::InvalidHistory)?;
        if !accounts.contains_key(id) {
            continue;
        }
        let entry: HistoryEntry =
            serde_json::from_value(value).map_err(|_| Error::InvalidHistory)?;
        if entry.captured_at_millis < 0
            || !valid_reading(
                &entry.window_key,
                Some(entry.remaining_pct),
                entry.resets_at_millis,
            )
        {
            return Err(Error::InvalidHistory);
        }
        history.push(entry);
    }
    Ok(history)
}

pub(super) fn parse(bytes: &[u8]) -> Result<Snapshot, Error> {
    let prefs: Preferences = plist::from_bytes(bytes).map_err(|_| Error::InvalidPlist)?;
    let accounts = parse_accounts(prefs.snapshot.ok_or(Error::MissingSnapshot)?.as_ref())?;
    let history = match prefs.history {
        Some(data) => parse_history(data.as_ref(), &accounts)?,
        None => Vec::new(),
    };
    Ok(Snapshot { accounts, history })
}

#[cfg(test)]
pub(super) mod fixtures {
    use super::{Error, parse};

    pub(crate) fn verify_contract() {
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
                values.insert(
                    "menubar.lastKnownSnapshot".into(),
                    Value::Data(bytes.to_vec()),
                );
            }
            if let Some(bytes) = observations {
                values.insert("menuBarUsageHistoryV1".into(), Value::Data(bytes.to_vec()));
            }
            let mut bytes = Vec::new();
            if binary {
                Value::Dictionary(values)
                    .to_writer_binary(&mut bytes)
                    .unwrap();
            } else {
                Value::Dictionary(values).to_writer_xml(&mut bytes).unwrap();
            }
            bytes
        };
        for binary in [true, false] {
            let parsed = parse(&preferences(Some(sample), Some(history), binary)).unwrap();
            assert_eq!(parsed.accounts.len(), 4);
            let windows: Vec<_> = parsed
                .accounts
                .iter()
                .flat_map(|(id, a)| {
                    a.windows.iter().map(move |w| {
                        json!([
                            id,
                            a.provider_id,
                            a.captured_at_millis,
                            w.key,
                            w.remaining_pct,
                            w.resets_at_millis
                        ])
                    })
                })
                .collect();
            assert_eq!(
                json!(windows),
                json!([
                    [
                        "fixture-a",
                        "claude_code",
                        1700000000001_i64,
                        "session",
                        99.75,
                        1700000009876_i64
                    ],
                    [
                        "fixture-a",
                        "claude_code",
                        1700000000001_i64,
                        "weekly_opus",
                        83.0,
                        null
                    ],
                    [
                        "fixture-b",
                        "claude_code",
                        1700000000002_i64,
                        "weekly",
                        0.0,
                        null
                    ],
                    [
                        "fixture-c",
                        "claude_code",
                        1700000000003_i64,
                        "weekly_opus",
                        null,
                        null
                    ],
                    [
                        "fixture-d",
                        "codex",
                        1700000000004_i64,
                        "weekly",
                        100.0,
                        null
                    ],
                ])
            );
            let past: Vec<_> = parsed
                .history
                .iter()
                .map(|h| {
                    json!([
                        h.account_id,
                        h.window_key,
                        h.captured_at_millis,
                        h.remaining_pct,
                        h.resets_at_millis
                    ])
                })
                .collect();
            assert_eq!(
                json!(past),
                json!([
                    [
                        "fixture-a",
                        "session",
                        1699999999997_i64,
                        70.25,
                        1700000005555_i64
                    ],
                    ["fixture-d", "weekly", 1699999999998_i64, 87.5, null]
                ])
            );
        }
        let absent_history = parse(&preferences(Some(sample), None, true)).unwrap();
        assert!(absent_history.history.is_empty());
        let error = |snapshot: Option<&[u8]>, history: Option<&[u8]>| {
            parse(&preferences(snapshot, history, true)).err()
        };
        let future = br#"{"schemaVersion":2}"#;
        assert_eq!(parse(b"not a plist").err(), Some(Error::InvalidPlist));
        assert_eq!(error(None, Some(history)), Some(Error::MissingSnapshot));
        assert_eq!(error(Some(b"!"), None), Some(Error::InvalidSnapshot));
        assert_eq!(error(Some(sample), Some(b"!")), Some(Error::InvalidHistory));
        assert_eq!(error(Some(future), None), Some(Error::UnsupportedVersion));
        let mut invalid: serde_json::Value = serde_json::from_slice(sample).unwrap();
        invalid["providers"]["fixture-a"]["windows"][0]["remainingPct"] = json!(100.01);
        let invalid = serde_json::to_vec(&invalid).unwrap();
        assert_eq!(error(Some(&invalid), None), Some(Error::InvalidSnapshot));
    }
}
