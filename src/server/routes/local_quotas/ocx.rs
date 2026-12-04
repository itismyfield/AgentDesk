use std::{collections::BTreeMap, process::Stdio, time::Duration};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

use super::{QuotaUnit, QuotaWindow};
use crate::services::platform::binary_resolver::{
    async_resolve_binary_with_login_shell, merged_runtime_path,
};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(7);
const MAX_OUTPUT_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct AccountList {
    accounts: Vec<Account>,
}

#[derive(Deserialize)]
pub(in crate::server::routes) struct Account {
    provider: String,
    #[serde(rename = "type")]
    kind: String,
    id: String,
    pub(super) active: Option<bool>,
    pub(super) paused: Option<bool>,
    #[serde(default)]
    quota: Value,
    #[serde(default)]
    credits: Value,
}

impl Account {
    pub(super) fn slot_id(&self) -> String {
        hex::encode(Sha256::digest(self.id.as_bytes()))
    }

    pub(super) fn measured_at(&self) -> Option<DateTime<Utc>> {
        let millis = self.quota["updatedAt"]
            .as_i64()
            .filter(|value| *value > 0)?;
        DateTime::from_timestamp_millis(millis)
    }

    pub(super) fn codex_windows(&self) -> BTreeMap<String, QuotaWindow> {
        let quota = &self.quota;
        let short = quota["shortWindowSeconds"].as_i64() == Some(18_000);
        let window = |percent: &str, reset_at: &str| {
            QuotaWindow::percent(quota[percent].as_f64(), reset(&quota[reset_at]))
        };
        let five_hour =
            if short && quota["fiveHourPercent"].is_null() && quota["fiveHourResetAt"].is_null() {
                window("shortPercent", "shortResetAt")
            } else {
                window("fiveHourPercent", "fiveHourResetAt")
            };
        let credits = if self.credits.is_object() {
            &self.credits
        } else {
            &quota["credits"]
        };
        BTreeMap::from([
            ("5h".into(), five_hour),
            ("7d".into(), window("weeklyPercent", "weeklyResetAt")),
            (
                "credits".into(),
                QuotaWindow {
                    unit: QuotaUnit::Credits,
                    used: credit_amount(&credits["used"]),
                    balance: credit_amount(&credits["balance"]),
                    resets_at_kst: None,
                },
            ),
        ])
    }
}

fn credit_amount(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
}

fn reset(value: &Value) -> Option<DateTime<Utc>> {
    // OCX's renderer accepts both epoch seconds and epoch milliseconds.
    match value.as_i64()? {
        seconds @ 1..=9_999_999_999 => DateTime::from_timestamp(seconds, 0),
        millis @ 10_000_000_000.. => DateTime::from_timestamp_millis(millis),
        _ => None,
    }
}

pub(super) async fn read_accounts() -> (Option<Vec<Account>>, Option<Vec<Account>>) {
    let Some(path) = async_resolve_binary_with_login_shell("ocx").await else {
        return (None, None);
    };
    let Some(probe) = read_json::<Value>(&path, &["resolve", "--json"]).await else {
        return (None, None);
    };
    let liveness = &probe["liveness"];
    if liveness["status"] != "live"
        || liveness["role"] == "client"
        || liveness["hostname"].as_str().is_some_and(|host| {
            !crate::server::routes::is_loopback_host(host)
                && !matches!(host, "0.0.0.0" | "::" | "[::]")
        })
    {
        return (None, None);
    }
    tokio::join!(
        account_list(&path, "openai", "codex", &["--quota"]),
        account_list(&path, "google-antigravity", "oauth", &[]),
    )
}

async fn account_list(
    path: &str,
    provider: &str,
    kind: &str,
    flags: &[&str],
) -> Option<Vec<Account>> {
    let mut args = vec!["account", "list", provider, "--json"];
    args.extend_from_slice(flags);
    let list = read_json::<AccountList>(path, &args).await?;
    Some(
        list.accounts
            .into_iter()
            .filter(|account| {
                account.provider == provider && account.kind == kind && !account.id.is_empty()
            })
            .collect(),
    )
}

async fn read_json<T: serde::de::DeserializeOwned>(path: &str, args: &[&str]) -> Option<T> {
    let mut command = Command::new(path);
    command
        .args(args)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if let Some(path) = merged_runtime_path() {
        command.env("PATH", path);
    }
    timeout(COMMAND_TIMEOUT, async {
        let mut child = command.spawn().ok()?;
        let mut data = Vec::new();
        child
            .stdout
            .take()?
            .take(MAX_OUTPUT_BYTES + 1)
            .read_to_end(&mut data)
            .await
            .ok()?;
        if data.len() as u64 > MAX_OUTPUT_BYTES || !child.wait().await.ok()?.success() {
            return None;
        }
        serde_json::from_slice(&data).ok()
    })
    .await
    .ok()
    .flatten()
}
