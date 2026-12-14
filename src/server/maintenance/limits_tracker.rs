use crate::services::provider_usage::quota_sources::{
    TrackerBucket, TrackerProvider, TrackerSample, TrackerWindow, record_display_observation,
    sync_display_binding,
};
use plist::{Dictionary, Value};
use serde::Deserialize;
use sqlx::PgPool;
use std::collections::BTreeSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const BUNDLE: &str = "com.jocoding.aiLimitsTracker";
const FORMAT: &str = "agentdesk.tracker.snapshot.v1";
const MAX_ACCOUNTS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Problem {
    Config,
    Missing,
    Unreadable,
    Unsupported,
    Malformed,
    NoMeasurements,
    Storage,
}

impl Problem {
    fn code(&self) -> &'static str {
        match self {
            Self::Config => "limits_tracker_invalid_config",
            Self::Missing => "limits_tracker_snapshot_missing",
            Self::Unreadable => "limits_tracker_snapshot_unreadable",
            Self::Unsupported => "limits_tracker_snapshot_unsupported",
            Self::Malformed => "limits_tracker_snapshot_invalid",
            Self::NoMeasurements => "limits_tracker_no_measurements",
            Self::Storage => "limits_tracker_storage_unavailable",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Alias {
    provider: TrackerProvider,
    slot: String,
    account_number: u16,
    binding_version: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    instance_id: String,
    installation: Uuid,
    app_version: String,
    source_file: PathBuf,
    aliases: Vec<Alias>,
}

impl Config {
    fn validate(&self) -> Result<(), Problem> {
        if self.instance_id.is_empty()
            || self.instance_id == "single-node"
            || self.installation.is_nil()
            || self.app_version.is_empty()
            || self.app_version.len() > 64
            || !self.source_file.is_absolute()
            || !(1..=MAX_ACCOUNTS).contains(&self.aliases.len())
        {
            return Err(Problem::Config);
        }
        let mut slots = BTreeSet::new();
        let mut labels = BTreeSet::new();
        for alias in &self.aliases {
            if alias.slot.is_empty()
                || alias.slot.len() > 128
                || !(1..=9999).contains(&alias.account_number)
                || alias.binding_version <= 0
                || !slots.insert((alias.provider, &alias.slot))
                || !labels.insert((alias.provider, alias.account_number))
            {
                return Err(Problem::Config);
            }
        }
        Ok(())
    }
}

struct Observed {
    captured_ms: i64,
    quota: TrackerSample,
}

struct Checked {
    config: Config,
    status: Result<Vec<Option<Observed>>, Problem>,
}

fn checked(
    path: Option<&Path>,
    local_instance: Option<&str>,
    now_ms: i64,
    read: impl Fn(&Path) -> Result<Vec<u8>, Problem>,
) -> Result<Option<Checked>, Problem> {
    let Some((path, local_instance)) = path.zip(local_instance) else {
        return Ok(None);
    };
    if local_instance.is_empty() || local_instance == "single-node" {
        return Ok(None);
    }
    let config: Config = serde_json::from_slice(&read(path).map_err(|_| Problem::Config)?)
        .map_err(|_| Problem::Config)?;
    config.validate()?;
    if config.instance_id != local_instance {
        return Ok(None);
    }
    let status =
        read(&config.source_file).and_then(|bytes| parse_snapshot(&bytes, &config, now_ms));
    Ok(Some(Checked { config, status }))
}

fn parse_snapshot(
    bytes: &[u8],
    config: &Config,
    now_ms: i64,
) -> Result<Vec<Option<Observed>>, Problem> {
    let val = Value::from_reader(Cursor::new(bytes)).map_err(|_| Problem::Malformed)?;
    let root = val.as_dictionary().ok_or(Problem::Malformed)?;
    let version_matches =
        root.get("appVersion").and_then(Value::as_string) == Some(config.app_version.as_str());
    let installation_matches = root
        .get("installationId")
        .and_then(Value::as_string)
        .and_then(|id| Uuid::parse_str(id).ok())
        == Some(config.installation);
    if root.get("bundleId").and_then(Value::as_string) != Some(BUNDLE)
        || root.get("snapshotFormat").and_then(Value::as_string) != Some(FORMAT)
        || !version_matches
        || !installation_matches
    {
        return Err(Problem::Unsupported);
    }
    let accounts = root
        .get("menubar.lastKnownSnapshot")
        .and_then(Value::as_array)
        .filter(|entries| entries.len() <= MAX_ACCOUNTS)
        .ok_or(Problem::Malformed)?;
    Ok(config
        .aliases
        .iter()
        .map(|alias| observation(accounts, alias, now_ms))
        .collect())
}

fn observation(accounts: &[Value], alias: &Alias, now_ms: i64) -> Option<Observed> {
    let mut exact = accounts
        .iter()
        .filter_map(Value::as_dictionary)
        .filter(|entry| {
            entry.get("provider").and_then(Value::as_string) == Some(alias.provider.as_str())
                && entry.get("accountId").and_then(Value::as_string) == Some(alias.slot.as_str())
        });
    let entry = exact.next()?;
    if exact.next().is_some() {
        return None;
    }
    let captured_ms = entry
        .get("capturedAtMillis")
        .and_then(Value::as_signed_integer)?;
    if captured_ms <= 0 || captured_ms > now_ms {
        return None;
    }
    let records = entry.get("windows").and_then(Value::as_array)?;
    let buckets = [
        ("five_hour", TrackerWindow::FiveHours),
        ("weekly", TrackerWindow::Weekly),
        ("weekly_opus", TrackerWindow::WeeklyOpus),
    ]
    .into_iter()
    .filter(|(_, window)| {
        *window != TrackerWindow::WeeklyOpus || alias.provider == TrackerProvider::Claude
    })
    .filter_map(|(key, window)| parse_window(records, key, window))
    .collect::<Vec<_>>();
    if buckets.is_empty() {
        return None;
    }
    Some(Observed {
        captured_ms,
        quota: TrackerSample {
            provider: alias.provider,
            account_number: alias.account_number,
            buckets,
        },
    })
}

fn parse_window(records: &[Value], key: &str, window: TrackerWindow) -> Option<TrackerBucket> {
    let mut matching = records
        .iter()
        .filter_map(Value::as_dictionary)
        .filter(|entry| entry.get("windowKey").and_then(Value::as_string) == Some(key));
    let record = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let remaining = percent(record)?;
    let resets = match record.get("resetsAtMillis") {
        Some(value) => {
            let at = value.as_signed_integer()?;
            chrono::DateTime::from_timestamp_millis(at)?;
            Some(at)
        }
        None => None,
    };
    TrackerBucket::from_remaining(window, remaining, resets)
}

fn percent(record: &Dictionary) -> Option<Option<f64>> {
    match record.get("remainingPct") {
        Some(value) => value
            .as_real()
            .or_else(|| value.as_signed_integer().map(|number| number as f64))
            .map(Some),
        None => Some(None),
    }
}

#[cfg(unix)]
fn read_private(path: &Path) -> Result<Vec<u8>, Problem> {
    use crate::utils::secret_file::private_directory::PrivateDirectory;

    let parent = path.parent().ok_or(Problem::Unreadable)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(Problem::Unreadable)?;
    let directory = PrivateDirectory::open(parent).map_err(|_| Problem::Unreadable)?;
    directory
        .read(name)
        .map_err(|_| Problem::Unreadable)?
        .ok_or(Problem::Missing)
}

async fn persist(pool: &PgPool, checked: Checked, checked_ms: i64) -> Result<(), Problem> {
    let config = checked.config;
    let mut observations = checked.status.as_ref().ok().map(|entries| entries.iter());
    let mut any = false;
    for alias in config.aliases {
        let item = observations
            .as_mut()
            .and_then(|rows| rows.next())
            .and_then(Option::as_ref);
        let evidence = item.map(|sample| (sample.captured_ms, &sample.quota));
        sync_display_binding(
            pool,
            config.installation,
            alias.provider,
            alias.account_number,
            alias.binding_version,
        )
        .await
        .map_err(|_| Problem::Storage)?;
        record_display_observation(
            pool,
            config.installation,
            alias.provider,
            alias.account_number,
            alias.binding_version,
            checked_ms,
            evidence,
        )
        .await
        .map_err(|_| Problem::Storage)?;
        any |= evidence.is_some();
    }
    checked.status.map(|_| ())?;
    if !any {
        return Err(Problem::NoMeasurements);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) struct LimitsTrackerJob {
    path: PathBuf,
}

#[cfg(target_os = "macos")]
impl LimitsTrackerJob {
    pub(super) fn configured() -> Option<Self> {
        let path = std::env::var_os("AGENTDESK_LIMITS_TRACKER_CONFIG_FILE")?;
        (!path.is_empty()).then(|| Self {
            path: PathBuf::from(path),
        })
    }
}

#[cfg(target_os = "macos")]
impl super::MaintenanceJob for LimitsTrackerJob {
    fn name(&self) -> &'static str {
        "rate_limit.ai_limits_tracker"
    }

    fn schedule(&self) -> super::MaintenanceSchedule {
        super::MaintenanceSchedule::every(
            std::time::Duration::from_secs(120),
            std::time::Duration::ZERO,
        )
    }

    fn scope(&self) -> super::WorkerExecutionScope {
        super::WorkerExecutionScope::WorkerLocal
    }

    fn run<'a>(&'a self, pool: &'a PgPool) -> super::MaintenanceFuture<'a> {
        Box::pin(async move {
            let node = crate::services::cluster::node_registry::SELF_INSTANCE_ID
                .get()
                .map(String::as_str);
            let now_ms = chrono::Utc::now().timestamp_millis();
            let path = self.path.clone();
            let snapshot = tokio::task::spawn_blocking(move || {
                checked(Some(&path), node, now_ms, read_private)
            })
            .await
            .map_err(|_| anyhow::anyhow!(Problem::Unreadable.code()))?
            .map_err(|error| anyhow::anyhow!(error.code()))?;
            if let Some(snapshot) = snapshot {
                persist(pool, snapshot, now_ms)
                    .await
                    .map_err(|error| anyhow::anyhow!(error.code()))?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
