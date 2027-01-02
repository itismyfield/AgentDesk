use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use super::entry::{ModelCatalogEntry, is_safe_model_selector};
use crate::domain::provider::{
    CuratedModelAlias, ModelCatalogSource, curated_model_aliases_for_source,
};
use crate::services::chat::runtime_store;

const GATEWAY_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const CLOCK_SKEW_ALLOWANCE: Duration = Duration::from_secs(5 * 60);
const MAX_CACHE_BODY_BYTES: usize = 256 * 1024;
const MAX_MODELS_PER_SOURCE: usize = 100;
const MAX_CATALOG_TEXT_CHARS: usize = 100;

static GATEWAY_ENTRIES: OnceLock<RwLock<Vec<ModelCatalogEntry>>> = OnceLock::new();
static OBSERVATION_WRITE: Mutex<()> = Mutex::new(());

type Observations = BTreeMap<String, String>;

fn default_curated_aliases() -> &'static [CuratedModelAlias] {
    curated_model_aliases_for_source(ModelCatalogSource::CuratedAndGatewayCache)
}

#[derive(Debug, Deserialize)]
struct GatewayCache {
    #[serde(rename = "fetchedAt")]
    fetched_at_ms: u64,
    #[serde(default)]
    models: Vec<GatewayModel>,
}

#[derive(Debug, Deserialize)]
struct GatewayModel {
    #[serde(alias = "value")]
    id: String,
    #[serde(default, alias = "displayName")]
    display_name: String,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn is_fresh(fetched_at_ms: u64, current_ms: u64) -> bool {
    let ttl_ms: u64 = GATEWAY_CACHE_TTL.as_millis().try_into().unwrap_or(u64::MAX);
    let skew_ms: u64 = CLOCK_SKEW_ALLOWANCE
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX);
    fetched_at_ms <= current_ms.saturating_add(skew_ms)
        && current_ms.saturating_sub(fetched_at_ms) <= ttl_ms
}

fn truncate_catalog_text(raw: &str, fallback: &str) -> String {
    let mut text = raw
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_CATALOG_TEXT_CHARS)
        .collect::<String>();
    if text.is_empty() {
        text = fallback
            .chars()
            .take(MAX_CATALOG_TEXT_CHARS)
            .collect::<String>();
    }
    text
}

fn read_cache_file(path: &Path) -> Option<Vec<u8>> {
    super::bounded_cache_file::read_regular_file_bounded(path, MAX_CACHE_BODY_BYTES)
}

fn gateway_cache_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| {
        home.join(".claude")
            .join("cache")
            .join("gateway-models.json")
    })
}

fn observations_path() -> Option<PathBuf> {
    runtime_store::runtime_root().map(|root| root.join("claude_model_observations.json"))
}

fn observable_pair(curated: &[CuratedModelAlias], selector: &str, model: &str) -> bool {
    selector != "opusplan"
        && curated.iter().any(|alias| alias.selector == selector)
        && is_safe_model_selector(model)
}

fn observations_from_raw(curated: &[CuratedModelAlias], raw: &[u8]) -> Observations {
    serde_json::from_slice::<Observations>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|(selector, model)| observable_pair(curated, selector, model))
        .collect()
}

fn read_observations(curated: &[CuratedModelAlias], path: Option<&Path>) -> Observations {
    path.and_then(read_cache_file)
        .map(|raw| observations_from_raw(curated, &raw))
        .unwrap_or_default()
}

fn record_observation(
    path: &Path,
    selector: &str,
    response: &serde_json::Value,
) -> Result<(), String> {
    let Some(model) = response["message"]["model"].as_str() else {
        return Ok(());
    };
    let curated = default_curated_aliases();
    if response["type"] != "assistant"
        || response["isApiErrorMessage"] == true
        || !observable_pair(curated, selector, model)
    {
        return Ok(());
    }
    let guard = OBSERVATION_WRITE
        .lock()
        .map_err(|error| error.to_string())?;
    let mut observations = read_observations(curated, Some(path));
    if observations.get(selector).is_some_and(|seen| seen == model) {
        return Ok(());
    }
    observations.insert(selector.to_string(), model.to_string());
    let serialized = serde_json::to_string(&observations).map_err(|error| error.to_string())?;
    let result = runtime_store::atomic_write(path, &serialized);
    drop(guard);
    result
}

pub(in crate::services::chat) fn record_claude_model_observation(
    selector: &str,
    response: &serde_json::Value,
) {
    if let Some(path) = observations_path()
        && let Err(error) = record_observation(&path, selector, response)
    {
        tracing::warn!(%error, "Claude model observation could not be saved");
    }
}

fn model_entry(id: String, label: String, source: &'static str) -> ModelCatalogEntry {
    ModelCatalogEntry::owned(
        id,
        truncate_catalog_text(&label, "Claude model"),
        format!("{source} | Local bounded cache"),
    )
}

fn curated_entries(
    curated: &[CuratedModelAlias],
    observations: &Observations,
) -> Vec<ModelCatalogEntry> {
    curated
        .iter()
        .map(|alias| {
            let label = observations.get(alias.selector).map_or_else(
                || alias.label.to_string(),
                |model| format!("{} · {model}", alias.label),
            );
            ModelCatalogEntry::owned(
                alias.selector.to_string(),
                truncate_catalog_text(&label, alias.label),
                "Evergreen Claude Code selector | Claude Code alias".to_string(),
            )
        })
        .collect()
}

fn gateway_entries_from_raw(raw: &[u8], current_ms: u64) -> Vec<ModelCatalogEntry> {
    if raw.len() > MAX_CACHE_BODY_BYTES {
        return Vec::new();
    }
    let Ok(cache) = serde_json::from_slice::<GatewayCache>(raw) else {
        return Vec::new();
    };
    if !is_fresh(cache.fetched_at_ms, current_ms) {
        return Vec::new();
    }
    cache
        .models
        .into_iter()
        .take(MAX_MODELS_PER_SOURCE)
        .filter_map(|model| {
            let id = model.id.trim().to_string();
            if !is_safe_model_selector(&id) {
                return None;
            }
            let label = truncate_catalog_text(&model.display_name, &id);
            Some(model_entry(id, label, "Claude gateway selector"))
        })
        .collect()
}

fn merge_entries(
    curated: &[CuratedModelAlias],
    gateway_entries: Vec<ModelCatalogEntry>,
    observations: Observations,
) -> Vec<ModelCatalogEntry> {
    let observed_ids = observations
        .values()
        .map(|id| id.to_ascii_lowercase())
        .collect::<HashSet<_>>();
    let mut seen = HashSet::new();
    let mut entries = curated_entries(curated, &observations)
        .into_iter()
        .chain(gateway_entries)
        .chain(
            observations
                .into_values()
                .map(|id| model_entry(id.clone(), id, "Observed Claude response")),
        )
        .filter(|entry| seen.insert(entry.value.to_ascii_lowercase()))
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| {
        if curated.iter().any(|alias| alias.selector == entry.value) {
            0
        } else if observed_ids.contains(&entry.value.to_ascii_lowercase()) {
            1
        } else {
            2
        }
    });
    entries
}

fn resolve_models(
    curated: &[CuratedModelAlias],
    cache: &RwLock<Vec<ModelCatalogEntry>>,
    gateway_path: Option<&Path>,
    observed_path: Option<&Path>,
    current_ms: u64,
) -> Vec<ModelCatalogEntry> {
    let gateway = gateway_path
        .and_then(read_cache_file)
        .map(|raw| gateway_entries_from_raw(&raw, current_ms))
        .unwrap_or_default();
    if !gateway.is_empty()
        && let Ok(mut entries) = cache.write()
    {
        *entries = gateway;
    }
    let gateway = cache
        .read()
        .map(|entries| entries.clone())
        .unwrap_or_default();
    merge_entries(curated, gateway, read_observations(curated, observed_path))
}

pub(super) fn resolved_models(curated: &[CuratedModelAlias]) -> Vec<ModelCatalogEntry> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(entries) = tests::resolve_test_sources(curated) {
        return entries;
    }
    resolve_models(
        curated,
        GATEWAY_ENTRIES.get_or_init(|| RwLock::new(Vec::new())),
        gateway_cache_path().as_deref(),
        observations_path().as_deref(),
        now_ms(),
    )
}

#[cfg(any(test, feature = "test-support"))]
pub use tests::with_test_claude_catalog_sources;

#[cfg(any(test, feature = "test-support"))]
#[path = "claude_tests.rs"]
mod tests;
