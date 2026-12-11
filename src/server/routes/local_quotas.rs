mod ocx;
pub(super) mod overview;

use std::collections::BTreeMap;

use axum::{Json, extract::State, response::IntoResponse};
use chrono::{DateTime, Datelike, FixedOffset, Utc};
use serde::{Deserialize, Serialize};

use super::{AppState, claude_accounts_api};
use crate::server::measured_quota_percent;
use crate::services::cswap::{ClaudeAccount, ClaudeAccountsResponse, CswapError, CswapService};

#[derive(Serialize)]
pub(super) struct LocalQuotas {
    hostname: String,
    instance_id: Option<String>,
    providers: Providers,
}

type Providers = [ProviderQuotas; 4];

#[derive(Deserialize, Serialize)]
struct ProviderQuotas {
    provider: QuotaProvider,
    status: QuotaStatus,
    accounts: Vec<AccountQuota>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum QuotaProvider {
    Claude,
    Codex,
    AntigravityClaude,
    AntigravityGemini,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum QuotaStatus {
    Ok,
    Stale,
    Unavailable,
}

#[derive(Deserialize, Serialize)]
struct AccountQuota {
    slot_id: Option<String>,
    #[serde(skip_deserializing)]
    label: String,
    active: Option<bool>,
    paused: Option<bool>,
    measured_at: Option<DateTime<Utc>>,
    windows: BTreeMap<String, QuotaWindow>,
}

#[derive(Deserialize, Serialize)]
struct QuotaWindow {
    unit: QuotaUnit,
    used: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    balance: Option<f64>,
    resets_at_kst: Option<DateTime<FixedOffset>>,
}

#[derive(Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum QuotaUnit {
    Percent,
    Credits,
}

impl QuotaWindow {
    fn percent(used: Option<f64>, reset: Option<DateTime<Utc>>) -> Self {
        Self {
            unit: QuotaUnit::Percent,
            used: measured_quota_percent(used),
            balance: None,
            resets_at_kst: reset.and_then(|reset| {
                let offset = FixedOffset::east_opt(9 * 3600)?;
                reset.naive_utc().checked_add_offset(offset)?;
                let local = reset.with_timezone(&offset);
                (1..=9999).contains(&local.year()).then_some(local)
            }),
        }
    }
}

pub(super) async fn get_local_quotas(State(state): State<AppState>) -> impl IntoResponse {
    (
        [("cache-control", "no-store")],
        Json(collect_local_quotas(state.cluster_instance_id).await),
    )
}

async fn collect_local_quotas(instance_id: Option<String>) -> LocalQuotas {
    let hostname = crate::services::platform::hostname_short();
    let (claude, (codex, antigravity)) = tokio::join!(
        CswapService::global().list_accounts(hostname.clone(), instance_id.clone()),
        ocx::read_accounts(),
    );
    local_response(hostname, instance_id, claude, codex, antigravity)
}

pub(super) fn local_response(
    hostname: String,
    instance_id: Option<String>,
    claude: Result<ClaudeAccountsResponse, CswapError>,
    codex: Option<Vec<ocx::Account>>,
    antigravity: Option<Vec<ocx::Account>>,
) -> LocalQuotas {
    let (status, accounts) = match claude {
        Ok(response) => (
            if response.usage_data_stale {
                QuotaStatus::Stale
            } else {
                QuotaStatus::Ok
            },
            response.accounts.iter().map(claude_account).collect(),
        ),
        Err(_) => (QuotaStatus::Unavailable, Vec::new()),
    };
    LocalQuotas {
        hostname,
        instance_id,
        providers: [
            ProviderQuotas {
                provider: QuotaProvider::Claude,
                status,
                accounts,
            },
            ocx_provider(QuotaProvider::Codex, codex.as_deref()),
            ocx_provider(QuotaProvider::AntigravityClaude, antigravity.as_deref()),
            ocx_provider(QuotaProvider::AntigravityGemini, antigravity.as_deref()),
        ],
    }
}

fn claude_account(account: &ClaudeAccount) -> AccountQuota {
    let usage = account
        .usage
        .as_ref()
        .map(claude_accounts_api::UsageView::from);
    let windows = [
        (
            "5h",
            usage.as_ref().and_then(|usage| usage.five_hour.as_ref()),
        ),
        (
            "7d",
            usage.as_ref().and_then(|usage| usage.seven_day.as_ref()),
        ),
        (
            "fable_7d",
            usage.as_ref().and_then(|usage| usage.fable.as_ref()),
        ),
    ];
    AccountQuota {
        slot_id: account.number.map(|number| number.to_string()),
        label: claude_label(account.number),
        active: Some(account.active),
        paused: account
            .extra
            .get("paused")
            .and_then(serde_json::Value::as_bool),
        measured_at: account
            .usage_fetched_at
            .as_deref()
            .and_then(|value| value.parse().ok()),
        windows: windows
            .into_iter()
            .map(|(name, window)| {
                let (used, reset) = window.map_or((None, None), |window| {
                    (window.pct, window.resets_at.map(|time| time.to_utc()))
                });
                (name.into(), QuotaWindow::percent(used, reset))
            })
            .collect(),
    }
}

fn claude_label(number: Option<u64>) -> String {
    number.map_or_else(|| "Claude account".into(), |number| format!("#{number}"))
}

fn ocx_provider(provider: QuotaProvider, accounts: Option<&[ocx::Account]>) -> ProviderQuotas {
    ProviderQuotas {
        provider,
        status: if accounts.is_some() {
            QuotaStatus::Ok
        } else {
            QuotaStatus::Unavailable
        },
        accounts: accounts
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(index, account)| {
                let windows = if matches!(provider, QuotaProvider::Codex) {
                    account.codex_windows()
                } else {
                    // Antigravity's listing does not establish a quota observation.
                    BTreeMap::from([("usage".into(), QuotaWindow::percent(None, None))])
                };
                let measured = windows
                    .values()
                    .any(|window| window.used.is_some() || window.balance.is_some());
                AccountQuota {
                    slot_id: Some(account.slot_id()),
                    label: format!("#{}", index + 1),
                    active: account.active,
                    paused: account.paused,
                    measured_at: measured.then(|| account.measured_at()).flatten(),
                    windows,
                }
            })
            .collect(),
    }
}
