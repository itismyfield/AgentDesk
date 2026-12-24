//! Token usage receipt: JSONL log parsing, cost calculation, and HTML rendering.

use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Row};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::SystemTime;
use std::{cmp, fs};
use tokio::runtime::Handle;

// ── Public types ───────────────────────────────────────────────

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct ReceiptData {
    pub period_label: String,
    pub period_start: String,
    pub period_end: String,
    /// When the logs were scanned (RFC 3339, local offset).
    pub generated_at: String,
    pub models: Vec<ModelLineItem>,
    pub subtotal: f64,
    pub cache_discount: f64,
    pub total: f64,
    pub stats: ReceiptStats,
    pub providers: Vec<ProviderShare>,
    pub agents: Vec<AgentShare>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct ModelLineItem {
    pub model: String,
    pub display_name: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub total_tokens: u64,
    pub cost: Option<f64>,
    pub cost_without_cache: Option<f64>,
    pub provider: String,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct ReceiptStats {
    pub total_messages: u64,
    pub total_sessions: u64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct ProviderShare {
    pub provider: String,
    pub tokens: u64,
    pub percentage: f64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct AgentShare {
    pub agent: String,
    pub tokens: u64,
    pub cost: Option<f64>,
    pub cost_without_cache: Option<f64>,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub percentage: f64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct TokenAnalyticsData {
    pub period: String,
    pub period_label: String,
    pub days: u32,
    pub generated_at: String,
    pub summary: TokenAnalyticsSummary,
    pub receipt: ReceiptData,
    pub daily: Vec<DailyTokenUsage>,
    pub heatmap: Vec<TokenHeatmapCell>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct TokenAnalyticsSummary {
    pub total_tokens: u64,
    pub total_cost: f64,
    pub cache_discount: f64,
    pub total_messages: u64,
    pub total_sessions: u64,
    pub active_days: u32,
    pub average_daily_tokens: u64,
    pub peak_day: Option<TokenPeakDay>,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct TokenPeakDay {
    pub date: String,
    pub total_tokens: u64,
    pub cost: f64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct DailyTokenUsage {
    pub date: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub total_tokens: u64,
    pub cost: f64,
}

#[cfg_attr(feature = "dashboard-ts", derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct TokenHeatmapCell {
    pub date: String,
    pub week_index: usize,
    pub weekday: u32,
    pub total_tokens: u64,
    pub cost: f64,
    pub level: u8,
    pub future: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct TokenAnalyticsPeriodSpec<'a> {
    pub period: &'a str,
    pub period_label: &'a str,
    pub start: DateTime<Utc>,
}

// ── Internal types ─────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    modified: SystemTime,
    len: u64,
}

#[derive(Clone)]
struct CachedClaudeRecord {
    timestamp: DateTime<Utc>,
    model: Arc<str>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cache_creation_1h_tokens: u64,
    cwd_count: usize,
    has_session_id: bool,
}

#[derive(Clone)]
struct CachedClaudeFile {
    session_id: Option<String>,
    cwds: Vec<String>,
    records: Vec<CachedClaudeRecord>,
}

#[derive(Clone)]
struct CachedCodexTurn {
    model: Arc<str>,
    snapshots: Vec<(DateTime<Utc>, CodexTokenUsage)>,
}

#[derive(Clone)]
struct CachedCodexFile {
    session_id: Option<String>,
    cwds: Vec<String>,
    turns: Vec<CachedCodexTurn>,
}

enum CachedParsedFile {
    Claude(CachedClaudeFile),
    Codex(CachedCodexFile),
}

struct CachedUsageFile {
    stamp: FileStamp,
    parsed: Arc<CachedParsedFile>,
}

static USAGE_FILE_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedUsageFile>>> =
    LazyLock::new(Default::default);

#[cfg(any(test, feature = "test-support"))]
static FILE_PARSE_COUNTS: LazyLock<Mutex<HashMap<PathBuf, u64>>> = LazyLock::new(Default::default);

fn record_file_parse(_path: &Path) {
    #[cfg(any(test, feature = "test-support"))]
    {
        let mut counts = FILE_PARSE_COUNTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *counts.entry(_path.to_path_buf()).or_insert(0) += 1;
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn file_parse_count_under(root: &Path) -> u64 {
    let counts = FILE_PARSE_COUNTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    counts
        .iter()
        .filter(|(path, _)| path.starts_with(root))
        .map(|(_, count)| *count)
        .sum()
}

#[cfg(any(test, feature = "test-support"))]
pub fn file_parse_count_for(path: &Path) -> u64 {
    let counts = FILE_PARSE_COUNTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    counts.get(path).copied().unwrap_or(0)
}

#[cfg(any(test, feature = "test-support"))]
pub fn cached_file_count_under(root: &Path) -> usize {
    let cache = USAGE_FILE_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    cache.keys().filter(|path| path.starts_with(root)).count()
}

#[derive(Clone)]
struct UsageRecord {
    timestamp: DateTime<Utc>,
    model: String,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cache_creation_1h_tokens: u64,
    provider: String,
    agent: String,
    session_id: Option<String>,
}

#[derive(Default)]
struct ModelAccum {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cache_creation_1h_tokens: u64,
    provider: String,
}

#[derive(Default)]
struct DailyAccum {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    cost: f64,
}

#[derive(Default)]
struct AgentAccum {
    tokens: u64,
    cost: Option<f64>,
    cost_without_cache: Option<f64>,
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
}

struct Pricing {
    input_per_m: f64,
    output_per_m: f64,
    cache_read_factor: f64,
    cache_create_factor: f64,
    cache_create_1h_factor: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CodexTokenUsage {
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation: Option<ClaudeCacheCreation>,
}

impl ClaudeUsage {
    fn cache_creation_1h_tokens(&self) -> u64 {
        self.cache_creation
            .as_ref()
            .and_then(|creation| creation.ephemeral_1h_input_tokens)
            .unwrap_or(0)
            .min(self.cache_creation_input_tokens.unwrap_or(0))
    }
}

#[derive(Deserialize)]
struct ClaudeCacheCreation {
    #[serde(default)]
    ephemeral_1h_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct ClaudeMessage<'a> {
    #[serde(default, borrow)]
    model: Option<Cow<'a, str>>,
    #[serde(default)]
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
struct ClaudeUsageLine<'a> {
    #[serde(rename = "type", default, borrow)]
    record_type: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(rename = "sessionId", default, borrow)]
    session_id: Option<Cow<'a, str>>,
    #[serde(rename = "requestId", default, borrow)]
    request_id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    message: Option<ClaudeMessage<'a>>,
}

#[derive(Deserialize)]
struct ClaudeMetaLine<'a> {
    #[serde(default, borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(rename = "sessionId", default, borrow)]
    session_id: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
struct CodexTokenUsageRaw {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    cached_input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
}

impl CodexTokenUsageRaw {
    fn into_usage(self) -> Option<CodexTokenUsage> {
        Some(CodexTokenUsage {
            input_tokens: self.input_tokens?,
            cached_input_tokens: self.cached_input_tokens.unwrap_or(0),
            output_tokens: self.output_tokens?,
        })
    }
}

#[derive(Deserialize)]
struct CodexInfo {
    #[serde(default)]
    total_token_usage: Option<CodexTokenUsageRaw>,
}

#[derive(Deserialize)]
struct CodexPayload<'a> {
    #[serde(default, borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    cwd: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    model: Option<Cow<'a, str>>,
    #[serde(rename = "type", default, borrow)]
    payload_type: Option<Cow<'a, str>>,
    #[serde(default)]
    info: Option<CodexInfo>,
}

#[derive(Deserialize)]
struct CodexLine<'a> {
    #[serde(rename = "type", default, borrow)]
    record_type: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    timestamp: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    id: Option<Cow<'a, str>>,
    #[serde(default, borrow)]
    payload: Option<CodexPayload<'a>>,
}

// ── Pricing table ──────────────────────────────────────────────

type PricingTable = [(&'static [&'static str], f64, f64, f64)];

const GPT_PRICING: &PricingTable = &[
    (&["gpt-6.3-astra", "gpt-6.2-astra"], 8.0, 40.0, 0.05),
    (&["gpt-6-astra"], 10.0, 50.0, 0.1),
    (&["gpt-6.2-sol", "gpt-6.1-sol"], 2.0, 10.0, 0.05),
    (&["gpt-6-sol"], 2.0, 10.0, 0.1),
    (&["gpt-6.1-terra"], 1.0, 5.0, 0.05),
    (&["gpt-6-luna"], 0.1, 0.5, 0.1),
];

const GEMINI_PRICING: &PricingTable = &[
    (
        &["gemini-3.1-pro-preview", "gemini-2.5-pro"],
        2.0,
        12.0,
        0.1,
    ),
    (&["gemini-2.5-flash-lite"], 0.1, 0.4, 0.1),
    (&["gemini-2.5-flash"], 0.3, 2.5, 0.1),
];

const CLAUDE_PRICING: &PricingTable = &[
    (&["fable-5-2", "fable-5.2"], 8.0, 40.0, 0.025),
    (&["fable-5-1", "fable-5.1"], 10.0, 50.0, 0.025),
    (&["opus-5-6", "opus-5.6"], 4.0, 20.0, 0.05),
    (&["opus-5-5", "opus-5.5"], 4.0, 20.0, 0.05),
    (&["opus-4-8", "opus-4.8"], 5.0, 25.0, 0.1),
    (&["opus-4-7", "opus-4.7"], 5.0, 25.0, 0.1),
    (&["opus-4-6", "opus-4.6"], 5.0, 25.0, 0.1),
    (&["opus-4-5", "opus-4.5"], 5.0, 25.0, 0.1),
    (&["sonnet-5-6", "sonnet-5.6"], 2.0, 10.0, 0.05),
    (&["sonnet-5-5", "sonnet-5.5"], 2.0, 10.0, 0.05),
    (&["haiku-5-5", "haiku-5.5"], 0.1, 0.5, 0.1),
    (&["haiku-4-5", "haiku-4.5"], 1.0, 5.0, 0.1),
    (&["fable-5"], 10.0, 50.0, 0.1),
    (&["opus-5"], 5.0, 25.0, 0.1),
    (&["opus-4-1", "opus-4.1", "opus-4"], 15.0, 75.0, 0.1),
    (&["sonnet-5"], 2.0, 10.0, 0.1),
    (&["sonnet-4-6", "sonnet-4.6"], 3.0, 15.0, 0.1),
    (&["sonnet-4-5", "sonnet-4.5"], 3.0, 15.0, 0.1),
    (&["sonnet-4"], 3.0, 15.0, 0.1),
    (&["haiku-4"], 0.80, 4.0, 0.1),
];

fn names_model(model: &str, listed: &str) -> bool {
    model.split_once(listed).is_some_and(|(_, suffix)| {
        suffix.is_empty()
            || suffix.starts_with(['[', '@', ':'])
            || suffix.strip_prefix('-').is_some_and(|tag| {
                tag == "latest" || tag.bytes().take_while(u8::is_ascii_digit).count() >= 4
            })
    })
}

fn pricing_for(model: &str) -> Option<Pricing> {
    [
        (CLAUDE_PRICING, 1.25, 2.0),
        (GPT_PRICING, 1.25, 1.25),
        (GEMINI_PRICING, 0.0, 0.0),
    ]
    .into_iter()
    .find_map(|(table, cache_create_factor, cache_create_1h_factor)| {
        let &(_, input_per_m, output_per_m, cache_read_factor) = table
            .iter()
            .find(|(names, ..)| names.iter().any(|name| names_model(model, name)))?;
        Some(Pricing {
            input_per_m,
            output_per_m,
            cache_read_factor,
            cache_create_factor,
            cache_create_1h_factor,
        })
    })
}

fn actual_cost(acc: &ModelAccum, p: &Pricing) -> f64 {
    let inp = acc.input_tokens as f64 * p.input_per_m / 1e6;
    let cr = acc.cache_read_tokens as f64 * p.input_per_m * p.cache_read_factor / 1e6;
    let short_lived = acc.cache_creation_tokens - acc.cache_creation_1h_tokens;
    let cc = (short_lived as f64 * p.cache_create_factor
        + acc.cache_creation_1h_tokens as f64 * p.cache_create_1h_factor)
        * p.input_per_m
        / 1e6;
    let out = acc.output_tokens as f64 * p.output_per_m / 1e6;
    inp + cr + cc + out
}

fn no_cache_cost(acc: &ModelAccum, p: &Pricing) -> f64 {
    let all_input = acc.input_tokens + acc.cache_read_tokens + acc.cache_creation_tokens;
    all_input as f64 * p.input_per_m / 1e6 + acc.output_tokens as f64 * p.output_per_m / 1e6
}

fn record_total_tokens(record: &UsageRecord) -> u64 {
    record.input_tokens
        + record.output_tokens
        + record.cache_read_tokens
        + record.cache_creation_tokens
}

fn record_costs(record: &UsageRecord) -> Option<(f64, f64)> {
    let pricing = pricing_for(&record.model)?;
    let acc = ModelAccum {
        input_tokens: record.input_tokens,
        output_tokens: record.output_tokens,
        cache_read_tokens: record.cache_read_tokens,
        cache_creation_tokens: record.cache_creation_tokens,
        cache_creation_1h_tokens: record.cache_creation_1h_tokens,
        provider: record.provider.clone(),
    };
    Some((actual_cost(&acc, &pricing), no_cache_cost(&acc, &pricing)))
}

fn codex_usage_delta(
    current: CodexTokenUsage,
    previous: Option<CodexTokenUsage>,
) -> CodexTokenUsage {
    let Some(previous) = previous else {
        return current;
    };

    CodexTokenUsage {
        input_tokens: current.input_tokens.saturating_sub(previous.input_tokens),
        cached_input_tokens: current
            .cached_input_tokens
            .saturating_sub(previous.cached_input_tokens),
        output_tokens: current.output_tokens.saturating_sub(previous.output_tokens),
    }
}

fn codex_usage_record(
    model: String,
    agent: String,
    session_id: Option<String>,
    timestamp: DateTime<Utc>,
    usage: CodexTokenUsage,
) -> UsageRecord {
    UsageRecord {
        timestamp,
        model,
        input_tokens: usage.input_tokens.saturating_sub(usage.cached_input_tokens),
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cached_input_tokens,
        cache_creation_tokens: 0,
        cache_creation_1h_tokens: 0,
        provider: "Codex".into(),
        agent,
        session_id,
    }
}

fn shorten_model(model: &str) -> String {
    let model = model.strip_prefix("ocx-claude-native--").unwrap_or(model);
    match model {
        m if m.contains("gemini-3.1-pro-preview") || m.contains("gemini-2.5-pro") => {
            "Gemini 2.5 Pro".into()
        }
        m if m.contains("gemini-2.5-flash-lite") || m.contains("flash-lite") => {
            "Gemini 2.5 Flash Lite".into()
        }
        m if m.contains("gemini-2.5-flash") || (m.contains("gemini") && m.contains("flash")) => {
            "Gemini 2.5 Flash".into()
        }
        m if m.contains("gemini") => "Gemini".into(),
        m if m.contains("opus-4-8") => "Opus 4.8".into(),
        m if m.contains("opus-4-6") => "Opus 4.6".into(),
        m if m.contains("opus-4-5") => "Opus 4.5".into(),
        m if m.contains("sonnet-4-6") => "Sonnet 4.6".into(),
        m if m.contains("sonnet-4-5") => "Sonnet 4.5".into(),
        m if m.contains("haiku-4-5") => "Haiku 4.5".into(),
        m if m.contains("haiku-4") => "Haiku 4".into(),
        m if m.contains("gpt-5.4") => "GPT-5.4".into(),
        m if m.contains("gpt-5.3-codex") => "GPT-5.3 Codex".into(),
        m if m.contains("gpt-5.3") => "GPT-5.3".into(),
        m if m.contains("gpt-5") => "GPT-5".into(),
        _ => {
            let s = model.to_string();
            if s.len() > 20 {
                format!("{}...", s.chars().take(18).collect::<String>())
            } else {
                s
            }
        }
    }
}

// ── Agent name extraction ──────────────────────────────────────

/// Build a map from paths → agent names by scanning:
/// 1. `~/.adk/*/workspaces/` — canonical workspace directories
/// 2. `~/.adk/*/worktrees/`  — git worktrees, resolved to parent workspace via `.git` file
fn build_workspace_map(home: &Path) -> HashMap<PathBuf, String> {
    let mut map = HashMap::new();
    let adk = home.join(".adk");
    let Ok(entries) = fs::read_dir(&adk) else {
        return map;
    };
    for entry in entries.flatten() {
        let env_dir = entry.path();

        // 1. Workspace directories
        let ws_dir = env_dir.join("workspaces");
        if ws_dir.is_dir() {
            if let Ok(ws_entries) = fs::read_dir(&ws_dir) {
                for ws in ws_entries.flatten() {
                    let ws_path = ws.path();
                    if ws_path.is_dir() {
                        if let Some(name) = ws_path.file_name().and_then(|n| n.to_str()) {
                            let name = name.to_string();
                            let canonical =
                                ws_path.canonicalize().unwrap_or_else(|_| ws_path.clone());
                            map.insert(canonical, name.clone());
                            map.insert(ws_path, name);
                        }
                    }
                }
            }
        }

        // 2. Worktree directories — resolve to parent workspace via .git file
        //    .git file contains: gitdir: /.../.adk/.../workspaces/{agent}/.git/worktrees/{name}
        let wt_dir = env_dir.join("worktrees");
        if wt_dir.is_dir() {
            if let Ok(wt_entries) = fs::read_dir(&wt_dir) {
                for wt in wt_entries.flatten() {
                    let wt_path = wt.path();
                    if !wt_path.is_dir() {
                        continue;
                    }
                    let git_file = wt_path.join(".git");
                    if let Ok(content) = fs::read_to_string(&git_file) {
                        // Parse: "gitdir: .../workspaces/{agent}/.git/worktrees/..."
                        if let Some(gitdir) = content.trim().strip_prefix("gitdir: ") {
                            let gp = Path::new(gitdir);
                            for (i, comp) in gp.components().enumerate() {
                                let s = comp.as_os_str().to_string_lossy();
                                if s == "workspaces" {
                                    if let Some(next) = gp.components().nth(i + 1) {
                                        let agent = next.as_os_str().to_string_lossy().to_string();
                                        let canonical = wt_path
                                            .canonicalize()
                                            .unwrap_or_else(|_| wt_path.clone());
                                        map.insert(canonical, agent.clone());
                                        map.insert(wt_path.clone(), agent);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    map
}

/// Extract agent name from a JSONL file path (Claude) or cwd (any provider).
///
/// Resolution order:
/// 1. Claude file path: encoded workspace dir always contains `workspaces-{name}`
/// 2. cwd path: match against known workspace/worktree paths from filesystem
///    (build_workspace_map resolves worktrees → parent workspace via .git file)
/// 3. cwd path: check `workspaces/` path marker (worktrees excluded — their
///    directory names are ephemeral and don't correspond to agent names)
/// 4. cwd path: find git repo root and use its directory name as project label
/// 5. Fallback to provider name
fn resolve_agent_from_cwd(cwd: &str, ws_map: &HashMap<PathBuf, String>) -> Option<String> {
    let cwd_path = Path::new(cwd);

    for (ws_path, agent_name) in ws_map {
        if cwd_path.starts_with(ws_path) {
            return Some(agent_name.clone());
        }
    }

    let mut found_marker = false;
    for component in cwd_path.components() {
        if found_marker {
            let name = component.as_os_str().to_string_lossy();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
        let s = component.as_os_str().to_string_lossy();
        if s == "workspaces" {
            found_marker = true;
        }
    }

    for ancestor in cwd_path.ancestors() {
        if ancestor.join(".git").exists() {
            if let Some(name) = ancestor.file_name().and_then(|n| n.to_str()) {
                return Some(name.to_string());
            }
            break;
        }
    }

    None
}

fn resolve_agent_from_cwd_cached(
    cwd: &str,
    ws_map: &HashMap<PathBuf, String>,
    cwd_cache: &mut HashMap<String, Option<String>>,
) -> Option<String> {
    if let Some(cached) = cwd_cache.get(cwd) {
        return cached.clone();
    }
    let resolved = resolve_agent_from_cwd(cwd, ws_map);
    cwd_cache.insert(cwd.to_string(), resolved.clone());
    resolved
}

fn resolve_agent(
    file_path: &Path,
    cwd: Option<&str>,
    ws_map: &HashMap<PathBuf, String>,
    cwd_cache: &mut HashMap<String, Option<String>>,
    default: &str,
) -> String {
    // 1. Claude JSONL file path: encoded workspace dir always contains `workspaces-{name}`
    for ancestor in file_path.ancestors() {
        if let Some(name) = ancestor.file_name().and_then(|n| n.to_str()) {
            if name.starts_with('-') && name.contains("workspaces-") {
                if let Some(ws) = name.rsplit("workspaces-").next() {
                    if !ws.is_empty() {
                        return ws.to_string();
                    }
                }
            }
        }
        if ancestor.ends_with("projects") || ancestor.ends_with("sessions") {
            break;
        }
    }

    if let Some(cwd) = cwd
        && let Some(agent) = resolve_agent_from_cwd_cached(cwd, ws_map, cwd_cache)
    {
        return agent;
    }

    default.into()
}

// ── File discovery ─────────────────────────────────────────────

fn find_jsonl(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            out.push(path);
        }
    }
}

fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
                .map(|ndt| ndt.and_utc())
                .ok()
        })
}

fn parse_ratelimit_window_start_data(data: &str) -> Option<DateTime<Utc>> {
    let parsed: Value = serde_json::from_str(data).ok()?;
    let buckets = parsed.get("buckets")?.as_array()?;
    for b in buckets {
        let name = b.get("name")?.as_str()?;
        if name.contains("7d") || name.contains("week") {
            let reset = b.get("reset")?.as_i64()?;
            return DateTime::from_timestamp(reset, 0).map(|dt| dt - Duration::days(7));
        }
    }
    None
}

pub async fn ratelimit_window_start_pg(pool: &PgPool) -> Option<DateTime<Utc>> {
    let row = sqlx::query("SELECT data FROM rate_limit_cache WHERE provider = 'claude' AND profile_id = 'default' LIMIT 1")
        .fetch_optional(pool)
        .await
        .ok()??;
    let data: String = row.get("data");
    parse_ratelimit_window_start_data(&data)
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    Some(FileStamp {
        modified,
        len: meta.len(),
    })
}

fn push_unique_cwd(cwds: &mut Vec<String>, cwd: &str) {
    if !cwds.iter().any(|existing| existing == cwd) {
        cwds.push(cwd.to_string());
    }
}

fn first_resolved_cwd_agent(
    path: &Path,
    cwds: &[String],
    ws_map: &HashMap<PathBuf, String>,
    cwd_cache: &mut HashMap<String, Option<String>>,
    default: &str,
) -> (Option<String>, Option<usize>) {
    let path_agent = resolve_agent(path, None, ws_map, cwd_cache, default);
    if path_agent != default {
        return (Some(path_agent), Some(0));
    }
    for (idx, cwd) in cwds.iter().enumerate() {
        let name = resolve_agent(path, Some(cwd), ws_map, cwd_cache, default);
        if name != default {
            return (Some(name), Some(idx + 1));
        }
    }
    (None, None)
}

fn intern_model(models: &mut HashSet<Arc<str>>, name: &str) -> Arc<str> {
    if let Some(model) = models.get(name) {
        return Arc::clone(model);
    }
    let model: Arc<str> = name.into();
    models.insert(Arc::clone(&model));
    model
}

fn parse_claude_file(path: &Path) -> CachedClaudeFile {
    record_file_parse(path);
    let mut cwds: Vec<String> = Vec::new();
    let mut models = HashSet::new();
    let mut sid: Option<String> = None;
    let mut by_request: HashMap<String, CachedClaudeRecord> = HashMap::new();
    let mut no_reqid_records: Vec<CachedClaudeRecord> = Vec::new();

    let Ok(file) = fs::File::open(path) else {
        return CachedClaudeFile {
            session_id: None,
            cwds,
            records: Vec::new(),
        };
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }

        let has_usage = trimmed.contains("\"usage\"");
        if !has_usage {
            let need_cwd = trimmed.contains("\"cwd\"");
            let need_sid = sid.is_none() && trimmed.contains("\"sessionId\"");
            if !need_cwd && !need_sid {
                continue;
            }
            let Ok(meta) = serde_json::from_str::<ClaudeMetaLine<'_>>(trimmed) else {
                continue;
            };
            if let Some(cwd) = meta.cwd.as_deref() {
                push_unique_cwd(&mut cwds, cwd);
            }
            if sid.is_none() && meta.timestamp.as_deref().and_then(parse_ts).is_some() {
                sid = meta.session_id.map(Cow::into_owned);
            }
            continue;
        }

        let parsed = match serde_json::from_str::<ClaudeUsageLine<'_>>(trimmed) {
            Ok(v) => v,
            Err(_) => {
                if let Ok(meta) = serde_json::from_str::<ClaudeMetaLine<'_>>(trimmed) {
                    if let Some(cwd) = meta.cwd.as_deref() {
                        push_unique_cwd(&mut cwds, cwd);
                    }
                    if sid.is_none() && meta.timestamp.as_deref().and_then(parse_ts).is_some() {
                        sid = meta.session_id.map(Cow::into_owned);
                    }
                }
                continue;
            }
        };

        if let Some(cwd) = parsed.cwd.as_deref() {
            push_unique_cwd(&mut cwds, cwd);
        }

        let Some(ts_str) = parsed.timestamp.as_deref() else {
            continue;
        };
        let Some(ts) = parse_ts(ts_str) else { continue };

        if sid.is_none() {
            sid = parsed.session_id.map(Cow::into_owned);
        }

        if parsed.record_type.as_deref() != Some("assistant") {
            continue;
        }
        let Some(message) = parsed.message else {
            continue;
        };
        let Some(usage) = message.usage else {
            continue;
        };
        let model = message.model.as_deref().unwrap_or("unknown");
        if model == "<synthetic>" {
            continue;
        }

        let rec = CachedClaudeRecord {
            timestamp: ts,
            model: intern_model(&mut models, model),
            input_tokens: usage.input_tokens.unwrap_or(0),
            output_tokens: usage.output_tokens.unwrap_or(0),
            cache_read_tokens: usage.cache_read_input_tokens.unwrap_or(0),
            cache_creation_tokens: usage.cache_creation_input_tokens.unwrap_or(0),
            cache_creation_1h_tokens: usage.cache_creation_1h_tokens(),
            cwd_count: cwds.len(),
            has_session_id: sid.is_some(),
        };

        if let Some(req_id) = parsed.request_id {
            by_request.insert(req_id.into_owned(), rec);
        } else {
            no_reqid_records.push(rec);
        }
    }

    let mut records: Vec<CachedClaudeRecord> = by_request.into_values().collect();
    records.extend(no_reqid_records);
    CachedClaudeFile {
        session_id: sid,
        cwds,
        records,
    }
}

fn materialize_claude_records(
    path: &Path,
    cached: &CachedClaudeFile,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    ws_map: &HashMap<PathBuf, String>,
    cwd_cache: &mut HashMap<String, Option<String>>,
    out: &mut Vec<UsageRecord>,
) {
    let (resolved_agent, resolved_at_count) =
        first_resolved_cwd_agent(path, &cached.cwds, ws_map, cwd_cache, "claude");
    for rec in &cached.records {
        if rec.timestamp < start || rec.timestamp > end {
            continue;
        }
        let agent = match (&resolved_agent, resolved_at_count) {
            (Some(name), Some(min_count)) if rec.cwd_count >= min_count => name.clone(),
            _ => "claude".into(),
        };
        out.push(UsageRecord {
            timestamp: rec.timestamp,
            model: rec.model.to_string(),
            input_tokens: rec.input_tokens,
            output_tokens: rec.output_tokens,
            cache_read_tokens: rec.cache_read_tokens,
            cache_creation_tokens: rec.cache_creation_tokens,
            cache_creation_1h_tokens: rec.cache_creation_1h_tokens,
            provider: "Claude".into(),
            agent,
            session_id: cached
                .session_id
                .as_ref()
                .filter(|_| rec.has_session_id)
                .cloned(),
        });
    }
}

fn parse_codex_file(path: &Path) -> CachedCodexFile {
    record_file_parse(path);
    let mut cwds: Vec<String> = Vec::new();
    let mut models = HashSet::new();
    let mut sid: Option<String> = None;
    let mut turns: Vec<CachedCodexTurn> = Vec::new();
    let mut current_turn = CachedCodexTurn {
        model: intern_model(&mut models, "codex"),
        snapshots: Vec::new(),
    };

    let Ok(file) = fs::File::open(path) else {
        return CachedCodexFile {
            session_id: None,
            cwds,
            turns,
        };
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        if !trimmed.contains("\"session_meta\"")
            && !trimmed.contains("\"turn_context\"")
            && !trimmed.contains("\"token_count\"")
        {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<CodexLine<'_>>(trimmed) else {
            continue;
        };
        let rtype = parsed.record_type.as_deref().unwrap_or("");

        if rtype == "session_meta" {
            sid = parsed
                .payload
                .as_ref()
                .and_then(|p| p.id.as_deref())
                .or(parsed.id.as_deref())
                .map(String::from);
            if let Some(cwd) = parsed.payload.as_ref().and_then(|p| p.cwd.as_deref()) {
                push_unique_cwd(&mut cwds, cwd);
            }
            continue;
        }
        if rtype == "turn_context" {
            if !current_turn.snapshots.is_empty() {
                let next_model = current_turn.model.clone();
                turns.push(current_turn);
                current_turn = CachedCodexTurn {
                    model: next_model,
                    snapshots: Vec::new(),
                };
            }
            if let Some(m) = parsed.payload.and_then(|p| p.model) {
                current_turn.model = intern_model(&mut models, &m);
            }
            continue;
        }
        if rtype != "event_msg" {
            continue;
        }

        let Some(payload) = parsed.payload else {
            continue;
        };
        if payload.payload_type.as_deref() != Some("token_count") {
            continue;
        }

        let Some(ts_str) = parsed.timestamp.as_deref() else {
            continue;
        };
        let Some(ts) = parse_ts(ts_str) else { continue };

        let Some(info) = payload.info else {
            continue;
        };
        let Some(total_usage) = info
            .total_token_usage
            .and_then(CodexTokenUsageRaw::into_usage)
        else {
            continue;
        };
        current_turn.snapshots.push((ts, total_usage));
    }
    if !current_turn.snapshots.is_empty() {
        turns.push(current_turn);
    }

    CachedCodexFile {
        session_id: sid,
        cwds,
        turns,
    }
}

fn materialize_codex_records(
    path: &Path,
    cached: &CachedCodexFile,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    ws_map: &HashMap<PathBuf, String>,
    cwd_cache: &mut HashMap<String, Option<String>>,
    out: &mut Vec<UsageRecord>,
) {
    let (resolved_agent, _) =
        first_resolved_cwd_agent(path, &cached.cwds, ws_map, cwd_cache, "codex");
    let agent = resolved_agent.unwrap_or_else(|| "codex".into());
    let mut previous_total: Option<CodexTokenUsage> = None;

    for turn in &cached.turns {
        let mut pending_total: Option<CodexTokenUsage> = None;
        let mut pending_timestamp: Option<DateTime<Utc>> = None;
        for &(ts, total_usage) in &turn.snapshots {
            if ts < start || ts > end {
                if pending_total.is_none() {
                    previous_total = Some(total_usage);
                }
                continue;
            }
            pending_total = Some(total_usage);
            pending_timestamp = Some(ts);
        }
        if let Some(total) = pending_total {
            let delta = codex_usage_delta(total, previous_total);
            previous_total = Some(total);
            if delta.input_tokens > 0 || delta.cached_input_tokens > 0 || delta.output_tokens > 0 {
                out.push(codex_usage_record(
                    turn.model.to_string(),
                    agent.clone(),
                    cached.session_id.clone(),
                    pending_timestamp.unwrap_or_else(Utc::now),
                    delta,
                ));
            }
        }
    }
}

#[derive(Clone, Copy)]
enum UsageFileKind {
    Claude,
    Codex,
}

async fn antigravity_usage_records_pg(
    pool: &PgPool,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<Vec<UsageRecord>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT finished_at, agent_id, COALESCE(session_id, session_key) AS session_id,
                input_tokens, output_tokens, cache_read_tokens, cache_create_tokens
           FROM turns
          WHERE provider = 'antigravity' AND finished_at BETWEEN $1 AND $2
            AND input_tokens + output_tokens + cache_read_tokens + cache_create_tokens > 0
         UNION ALL
         SELECT finished_at, agent_id, COALESCE(session_id, session_key),
                input_tokens, output_tokens, cache_read_tokens, cache_create_tokens
           FROM turns_archive
          WHERE provider = 'antigravity' AND finished_at BETWEEN $1 AND $2
            AND input_tokens + output_tokens + cache_read_tokens + cache_create_tokens > 0",
    )
    .bind(start)
    .bind(end)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| {
            let tokens =
                |column| Ok::<_, sqlx::Error>(row.try_get::<i64, _>(column)?.max(0) as u64);
            Ok(UsageRecord {
                timestamp: row.try_get("finished_at")?,
                model: "Antigravity".into(),
                input_tokens: tokens("input_tokens")?,
                output_tokens: tokens("output_tokens")?,
                cache_read_tokens: tokens("cache_read_tokens")?,
                cache_creation_tokens: tokens("cache_create_tokens")?,
                cache_creation_1h_tokens: 0,
                provider: "Antigravity".into(),
                agent: row
                    .try_get::<Option<String>, _>("agent_id")?
                    .unwrap_or_else(|| "antigravity".into()),
                session_id: row.try_get("session_id")?,
            })
        })
        .collect()
}

fn scan_usage_records(
    home: &Path,
    pool: Option<&PgPool>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Vec<UsageRecord> {
    let claude_root = home.join(".claude").join("projects");
    let codex_root = home.join(".codex").join("sessions");
    let claude_all = find_jsonl(&claude_root);
    let codex_all = find_jsonl(&codex_root);

    let mut active_files: HashSet<PathBuf> =
        HashSet::with_capacity(claude_all.len() + codex_all.len());
    for path in claude_all.iter().chain(codex_all.iter()) {
        active_files.insert(path.clone());
    }

    let start_sys = SystemTime::from(start);
    let mut candidates: Vec<(PathBuf, UsageFileKind, Option<FileStamp>)> = Vec::new();
    for path in claude_all {
        let stamp = file_stamp(&path);
        if stamp.is_none_or(|s| s.modified >= start_sys) {
            candidates.push((path, UsageFileKind::Claude, stamp));
        }
    }
    for path in codex_all {
        let stamp = file_stamp(&path);
        if stamp.is_none_or(|s| s.modified >= start_sys) {
            candidates.push((path, UsageFileKind::Codex, stamp));
        }
    }

    let mut resolved_files: Vec<(PathBuf, Arc<CachedParsedFile>)> =
        Vec::with_capacity(candidates.len());
    let mut misses: Vec<(PathBuf, UsageFileKind, Option<FileStamp>)> = Vec::new();

    {
        let mut cache = USAGE_FILE_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        cache.retain(|path, _| {
            if path.starts_with(&claude_root) || path.starts_with(&codex_root) {
                active_files.contains(path)
            } else {
                true
            }
        });
        for (path, kind, stamp) in candidates {
            let hit = stamp.and_then(|s| {
                cache
                    .get(&path)
                    .filter(|entry| entry.stamp == s)
                    .map(|entry| Arc::clone(&entry.parsed))
            });
            if let Some(parsed) = hit {
                resolved_files.push((path, parsed));
            } else {
                misses.push((path, kind, stamp));
            }
        }
    }

    if !misses.is_empty() {
        let mut newly_parsed: Vec<(PathBuf, Option<FileStamp>, Arc<CachedParsedFile>)> =
            Vec::with_capacity(misses.len());
        for (path, kind, stamp) in misses {
            let parsed = match kind {
                UsageFileKind::Claude => {
                    Arc::new(CachedParsedFile::Claude(parse_claude_file(&path)))
                }
                UsageFileKind::Codex => Arc::new(CachedParsedFile::Codex(parse_codex_file(&path))),
            };
            newly_parsed.push((path, stamp, parsed));
        }

        {
            let mut cache = USAGE_FILE_CACHE
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for (path, stamp, parsed) in &newly_parsed {
                if let Some(stamp) = *stamp {
                    cache.insert(
                        path.clone(),
                        CachedUsageFile {
                            stamp,
                            parsed: Arc::clone(parsed),
                        },
                    );
                }
            }
        }

        for (path, _, parsed) in newly_parsed {
            resolved_files.push((path, parsed));
        }
    }

    let ws_map = build_workspace_map(home);
    let mut cwd_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut all: Vec<UsageRecord> = Vec::new();

    for (path, parsed) in &resolved_files {
        match parsed.as_ref() {
            CachedParsedFile::Claude(cached) => materialize_claude_records(
                path,
                cached,
                start,
                end,
                &ws_map,
                &mut cwd_cache,
                &mut all,
            ),
            CachedParsedFile::Codex(cached) => materialize_codex_records(
                path,
                cached,
                start,
                end,
                &ws_map,
                &mut cwd_cache,
                &mut all,
            ),
        }
    }
    if let Some(pool) = pool {
        match Handle::current().block_on(antigravity_usage_records_pg(pool, start, end)) {
            Ok(records) => all.extend(records),
            Err(error) => tracing::warn!(%error, "antigravity usage query failed"),
        }
    }
    all.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));
    all
}

fn build_receipt_data(
    records: &[UsageRecord],
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    period_label: &str,
) -> ReceiptData {
    let mut total_msgs = 0u64;
    let mut sessions = HashSet::new();
    for record in records {
        total_msgs += 1;
        if let Some(session_id) = record.session_id.as_ref().filter(|value| !value.is_empty()) {
            sessions.insert(session_id.clone());
        }
    }

    let mut map: HashMap<(String, String), ModelAccum> = HashMap::new();
    for r in records {
        let acc = map
            .entry((r.provider.clone(), r.model.clone()))
            .or_default();
        acc.input_tokens += r.input_tokens;
        acc.output_tokens += r.output_tokens;
        acc.cache_read_tokens += r.cache_read_tokens;
        acc.cache_creation_tokens += r.cache_creation_tokens;
        acc.cache_creation_1h_tokens += r.cache_creation_1h_tokens;
        if acc.provider.is_empty() {
            acc.provider.clone_from(&r.provider);
        }
    }

    let mut entries: Vec<_> = map
        .into_iter()
        .map(|(key, acc)| {
            let pricing = pricing_for(&key.1);
            let cost = pricing.as_ref().map(|p| actual_cost(&acc, p));
            let sub = pricing.as_ref().map(|p| no_cache_cost(&acc, p));
            (key, acc, cost, sub)
        })
        .collect();
    entries.sort_by(|a, b| {
        b.2.partial_cmp(&a.2)
            .unwrap_or(cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut models = Vec::new();
    let mut grand_sub = 0.0f64;
    let mut grand_total = 0.0f64;

    for ((provider, model), acc, cost, sub) in &entries {
        grand_sub += sub.unwrap_or(0.0);
        grand_total += cost.unwrap_or(0.0);
        models.push(ModelLineItem {
            display_name: shorten_model(model),
            model: model.clone(),
            input_tokens: acc.input_tokens,
            output_tokens: acc.output_tokens,
            cache_read_tokens: acc.cache_read_tokens,
            cache_creation_tokens: acc.cache_creation_tokens,
            total_tokens: acc.input_tokens
                + acc.output_tokens
                + acc.cache_read_tokens
                + acc.cache_creation_tokens,
            cost: *cost,
            cost_without_cache: *sub,
            provider: provider.clone(),
        });
    }

    let mut agent_stats: HashMap<String, AgentAccum> = HashMap::new();
    for r in records {
        let stats = agent_stats.entry(r.agent.clone()).or_default();
        stats.tokens += record_total_tokens(r);
        if let Some((cost, sub)) = record_costs(r) {
            *stats.cost.get_or_insert(0.0) += cost;
            *stats.cost_without_cache.get_or_insert(0.0) += sub;
        }
        stats.input_tokens += r.input_tokens;
        stats.cache_read_tokens += r.cache_read_tokens;
        stats.cache_creation_tokens += r.cache_creation_tokens;
    }
    let agent_total_tok: u64 = agent_stats.values().map(|stats| stats.tokens).sum();
    let mut agents: Vec<AgentShare> = agent_stats
        .into_iter()
        .map(|(agent, stats)| AgentShare {
            percentage: if agent_total_tok > 0 {
                stats.tokens as f64 / agent_total_tok as f64 * 100.0
            } else {
                0.0
            },
            agent,
            tokens: stats.tokens,
            cost: stats.cost,
            cost_without_cache: stats.cost_without_cache,
            input_tokens: stats.input_tokens,
            cache_read_tokens: stats.cache_read_tokens,
            cache_creation_tokens: stats.cache_creation_tokens,
        })
        .collect();
    agents.sort_by(|a, b| {
        b.percentage
            .partial_cmp(&a.percentage)
            .unwrap_or(cmp::Ordering::Equal)
    });

    let mut prov_tokens: HashMap<String, u64> = HashMap::new();
    let mut total_tok = 0u64;
    for m in &models {
        *prov_tokens.entry(m.provider.clone()).or_default() += m.total_tokens;
        total_tok += m.total_tokens;
    }
    let mut providers: Vec<ProviderShare> = prov_tokens
        .into_iter()
        .map(|(prov, tok)| ProviderShare {
            provider: prov,
            tokens: tok,
            percentage: if total_tok > 0 {
                tok as f64 / total_tok as f64 * 100.0
            } else {
                0.0
            },
        })
        .collect();
    providers.sort_by(|a, b| {
        b.percentage
            .partial_cmp(&a.percentage)
            .unwrap_or(cmp::Ordering::Equal)
    });

    let start_local = start.with_timezone(&Local);
    let end_local = end.with_timezone(&Local);

    ReceiptData {
        period_label: period_label.into(),
        period_start: start_local.format("%Y-%m-%d").to_string(),
        period_end: end_local.format("%Y-%m-%d").to_string(),
        generated_at: end_local.to_rfc3339(),
        models,
        subtotal: grand_sub,
        cache_discount: (grand_sub - grand_total).max(0.0),
        total: grand_total,
        agents,
        stats: ReceiptStats {
            total_messages: total_msgs,
            total_sessions: sessions.len() as u64,
        },
        providers,
    }
}

fn build_daily_usage(
    records: &[UsageRecord],
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Vec<DailyTokenUsage> {
    let start_date = start.with_timezone(&Local).date_naive();
    let end_date = end.with_timezone(&Local).date_naive();
    let mut by_date: HashMap<chrono::NaiveDate, DailyAccum> = HashMap::new();

    for record in records {
        let day = record.timestamp.with_timezone(&Local).date_naive();
        if day < start_date || day > end_date {
            continue;
        }
        let entry = by_date.entry(day).or_default();
        entry.input_tokens += record.input_tokens;
        entry.output_tokens += record.output_tokens;
        entry.cache_read_tokens += record.cache_read_tokens;
        entry.cache_creation_tokens += record.cache_creation_tokens;
        entry.cost += record_costs(record).map_or(0.0, |(cost, _)| cost);
    }

    let mut daily = Vec::new();
    let days = (end_date - start_date).num_days();
    for offset in 0..=days {
        let day = start_date + Duration::days(offset);
        let accum = by_date.remove(&day).unwrap_or_default();
        daily.push(DailyTokenUsage {
            date: day.format("%Y-%m-%d").to_string(),
            input_tokens: accum.input_tokens,
            output_tokens: accum.output_tokens,
            cache_read_tokens: accum.cache_read_tokens,
            cache_creation_tokens: accum.cache_creation_tokens,
            total_tokens: accum.input_tokens
                + accum.output_tokens
                + accum.cache_read_tokens
                + accum.cache_creation_tokens,
            cost: accum.cost,
        });
    }
    daily
}

fn heatmap_level(value: u64, quantiles: &[u64; 3]) -> u8 {
    if value == 0 {
        0
    } else if value <= quantiles[0] {
        1
    } else if value <= quantiles[1] {
        2
    } else if value <= quantiles[2] {
        3
    } else {
        4
    }
}

fn build_heatmap(records: &[UsageRecord], end: DateTime<Utc>) -> Vec<TokenHeatmapCell> {
    let end_date = end.with_timezone(&Local).date_naive();
    let week_start = end_date - Duration::days(end_date.weekday().num_days_from_monday() as i64);
    let start_date = week_start - Duration::days(12 * 7);
    let mut by_date: HashMap<chrono::NaiveDate, (u64, f64)> = HashMap::new();

    for record in records {
        let day = record.timestamp.with_timezone(&Local).date_naive();
        if day < start_date || day > week_start + Duration::days(6) {
            continue;
        }
        let entry = by_date.entry(day).or_insert((0, 0.0));
        entry.0 += record_total_tokens(record);
        entry.1 += record_costs(record).map_or(0.0, |(cost, _)| cost);
    }

    let mut positive = Vec::new();
    for week in 0..13 {
        for weekday in 0..7 {
            let day = start_date + Duration::days((week * 7 + weekday) as i64);
            if day <= end_date {
                positive.push(by_date.get(&day).map(|value| value.0).unwrap_or(0));
            }
        }
    }
    positive.retain(|value| *value > 0);
    positive.sort_unstable();
    let quantiles = if positive.is_empty() {
        [0, 0, 0]
    } else {
        let last = positive.len() - 1;
        [
            positive[last / 4],
            positive[(last * 2) / 4],
            positive[(last * 3) / 4],
        ]
    };

    let mut cells = Vec::with_capacity(91);
    for week in 0..13 {
        for weekday in 0..7 {
            let day = start_date + Duration::days((week * 7 + weekday) as i64);
            let future = day > end_date;
            let (tokens, cost) = by_date.get(&day).copied().unwrap_or((0, 0.0));
            cells.push(TokenHeatmapCell {
                date: day.format("%Y-%m-%d").to_string(),
                week_index: week,
                weekday: weekday as u32,
                total_tokens: if future { 0 } else { tokens },
                cost: if future { 0.0 } else { cost },
                level: if future {
                    0
                } else {
                    heatmap_level(tokens, &quantiles)
                },
                future,
            });
        }
    }
    cells
}

pub fn collect(
    pool: Option<&PgPool>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    period_label: &str,
) -> ReceiptData {
    collect_from_home(
        &dirs::home_dir().unwrap_or_default(),
        pool,
        start,
        end,
        period_label,
    )
}

pub fn collect_from_home(
    home: &Path,
    pool: Option<&PgPool>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    period_label: &str,
) -> ReceiptData {
    let records = scan_usage_records(home, pool, start, end);
    build_receipt_data(&records, start, end, period_label)
}

pub fn collect_token_analytics(
    pool: Option<&PgPool>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    period_label: &str,
    period: &str,
) -> TokenAnalyticsData {
    collect_token_analytics_from_home(
        &dirs::home_dir().unwrap_or_default(),
        pool,
        start,
        end,
        period_label,
        period,
    )
}

pub fn collect_token_analytics_batch(
    pool: Option<&PgPool>,
    periods: &[TokenAnalyticsPeriodSpec<'_>],
    end: DateTime<Utc>,
) -> Vec<TokenAnalyticsData> {
    collect_token_analytics_batch_from_home(
        &dirs::home_dir().unwrap_or_default(),
        pool,
        periods,
        end,
    )
}

fn heatmap_window_start(end: DateTime<Utc>, fallback_start: DateTime<Utc>) -> DateTime<Utc> {
    let end_date = end.with_timezone(&Local).date_naive();
    let heatmap_week_start =
        end_date - Duration::days(end_date.weekday().num_days_from_monday() as i64);
    let heatmap_start_local = heatmap_week_start - Duration::days(12 * 7);
    Local
        .from_local_datetime(&heatmap_start_local.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| fallback_start - Duration::days(84))
}

fn build_token_analytics_data(
    records: &[UsageRecord],
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    period_label: &str,
    period: &str,
) -> TokenAnalyticsData {
    let filtered: Vec<UsageRecord> = records
        .iter()
        .filter(|record| record.timestamp >= start && record.timestamp <= end)
        .cloned()
        .collect();
    let receipt = build_receipt_data(&filtered, start, end, period_label);
    let daily = build_daily_usage(&filtered, start, end);
    let active_days = daily.iter().filter(|day| day.total_tokens > 0).count() as u32;
    let total_tokens: u64 = receipt.models.iter().map(|model| model.total_tokens).sum();
    let average_daily_tokens = if daily.is_empty() {
        0
    } else {
        total_tokens / daily.len() as u64
    };
    let peak_day = daily.iter().max_by(|left, right| {
        left.total_tokens
            .cmp(&right.total_tokens)
            .then_with(|| left.date.cmp(&right.date))
    });

    TokenAnalyticsData {
        period: period.to_string(),
        period_label: period_label.to_string(),
        days: daily.len() as u32,
        generated_at: end.with_timezone(&Local).to_rfc3339(),
        summary: TokenAnalyticsSummary {
            total_tokens,
            total_cost: receipt.total,
            cache_discount: receipt.cache_discount,
            total_messages: receipt.stats.total_messages,
            total_sessions: receipt.stats.total_sessions,
            active_days,
            average_daily_tokens,
            peak_day: peak_day.map(|day| TokenPeakDay {
                date: day.date.clone(),
                total_tokens: day.total_tokens,
                cost: day.cost,
            }),
        },
        receipt,
        daily,
        heatmap: build_heatmap(records, end),
    }
}

pub fn collect_token_analytics_batch_from_home(
    home: &Path,
    pool: Option<&PgPool>,
    periods: &[TokenAnalyticsPeriodSpec<'_>],
    end: DateTime<Utc>,
) -> Vec<TokenAnalyticsData> {
    let Some(earliest_start) = periods.iter().map(|spec| spec.start).min() else {
        return Vec::new();
    };
    let scan_start = heatmap_window_start(end, earliest_start).min(earliest_start);
    let records = scan_usage_records(home, pool, scan_start, end);
    periods
        .iter()
        .map(|spec| {
            build_token_analytics_data(&records, spec.start, end, spec.period_label, spec.period)
        })
        .collect()
}

pub fn collect_token_analytics_from_home(
    home: &Path,
    pool: Option<&PgPool>,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    period_label: &str,
    period: &str,
) -> TokenAnalyticsData {
    let scan_start = heatmap_window_start(end, start).min(start);
    let records = scan_usage_records(home, pool, scan_start, end);
    build_token_analytics_data(&records, start, end, period_label, period)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_pricing_prefers_specific_versions() {
        for (version, input, output, read) in [
            ("fable-5.2", 8.0, 40.0, 0.025),
            ("fable-5.1", 10.0, 50.0, 0.025),
            ("fable-5", 10.0, 50.0, 0.1),
            ("opus-5.6", 4.0, 20.0, 0.05),
            ("opus-5.5", 4.0, 20.0, 0.05),
            ("opus-5", 5.0, 25.0, 0.1),
            ("opus-4.8", 5.0, 25.0, 0.1),
            ("opus-4.7", 5.0, 25.0, 0.1),
            ("opus-4.6", 5.0, 25.0, 0.1),
            ("opus-4.5", 5.0, 25.0, 0.1),
            ("opus-4.1", 15.0, 75.0, 0.1),
            ("opus-4", 15.0, 75.0, 0.1),
            ("sonnet-5.6", 2.0, 10.0, 0.05),
            ("sonnet-5.5", 2.0, 10.0, 0.05),
            ("sonnet-5", 2.0, 10.0, 0.1),
            ("sonnet-4.6", 3.0, 15.0, 0.1),
            ("haiku-5.5", 0.1, 0.5, 0.1),
            ("haiku-4.5", 1.0, 5.0, 0.1),
        ] {
            let id = format!("claude-{version}");
            for model in [id.replace('.', "-"), id] {
                let p = pricing_for(&model).unwrap();
                assert_eq!(
                    (
                        p.input_per_m,
                        p.output_per_m,
                        p.cache_read_factor,
                        p.cache_create_factor,
                        p.cache_create_1h_factor
                    ),
                    (input, output, read, 1.25, 2.0),
                    "{model}"
                );
            }
        }
    }

    fn written_since(files: Vec<PathBuf>, start: DateTime<Utc>) -> Vec<PathBuf> {
        let start = std::time::SystemTime::from(start);
        files
            .into_iter()
            .filter(|path| {
                fs::metadata(path)
                    .and_then(|meta| meta.modified())
                    .map_or(true, |modified| modified >= start)
            })
            .collect()
    }

    fn parse_claude(
        path: &Path,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        ws_map: &HashMap<PathBuf, String>,
        cwd_cache: &mut HashMap<String, Option<String>>,
    ) -> (Vec<UsageRecord>, u64, Option<String>) {
        let mut agent_name = {
            let resolved = resolve_agent(path, None, ws_map, cwd_cache, "claude");
            if resolved != "claude" {
                Some(resolved)
            } else {
                None
            }
        };
        let mut sid: Option<String> = None;
        let mut by_request: HashMap<String, UsageRecord> = HashMap::new();
        let mut no_reqid_records: Vec<UsageRecord> = Vec::new();

        let Ok(file) = fs::File::open(path) else {
            return (Vec::new(), 0, None);
        };
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                continue;
            }

            let has_usage = trimmed.contains("\"usage\"");
            if !has_usage {
                let need_cwd = agent_name.is_none() && trimmed.contains("\"cwd\"");
                let need_sid = sid.is_none() && trimmed.contains("\"sessionId\"");
                if !need_cwd && !need_sid {
                    continue;
                }
                let Ok(meta) = serde_json::from_str::<ClaudeMetaLine<'_>>(trimmed) else {
                    continue;
                };
                if agent_name.is_none()
                    && let Some(cwd) = meta.cwd.as_deref()
                {
                    let name = resolve_agent(path, Some(cwd), ws_map, cwd_cache, "claude");
                    if name != "claude" {
                        agent_name = Some(name);
                    }
                }
                if sid.is_none()
                    && let Some(ts) = meta.timestamp.as_deref().and_then(parse_ts)
                    && ts >= start
                    && ts <= end
                {
                    sid = meta.session_id.map(Cow::into_owned);
                }
                continue;
            }

            let parsed = match serde_json::from_str::<ClaudeUsageLine<'_>>(trimmed) {
                Ok(v) => v,
                Err(_) => {
                    if (agent_name.is_none() || sid.is_none())
                        && let Ok(meta) = serde_json::from_str::<ClaudeMetaLine<'_>>(trimmed)
                    {
                        if agent_name.is_none()
                            && let Some(cwd) = meta.cwd.as_deref()
                        {
                            let name = resolve_agent(path, Some(cwd), ws_map, cwd_cache, "claude");
                            if name != "claude" {
                                agent_name = Some(name);
                            }
                        }
                        if sid.is_none()
                            && let Some(ts) = meta.timestamp.as_deref().and_then(parse_ts)
                            && ts >= start
                            && ts <= end
                        {
                            sid = meta.session_id.map(Cow::into_owned);
                        }
                    }
                    continue;
                }
            };

            if agent_name.is_none()
                && let Some(cwd) = parsed.cwd.as_deref()
            {
                let name = resolve_agent(path, Some(cwd), ws_map, cwd_cache, "claude");
                if name != "claude" {
                    agent_name = Some(name);
                }
            }

            let Some(ts_str) = parsed.timestamp.as_deref() else {
                continue;
            };
            let Some(ts) = parse_ts(ts_str) else { continue };
            if ts < start || ts > end {
                continue;
            }

            if sid.is_none() {
                sid = parsed.session_id.map(Cow::into_owned);
            }

            if parsed.record_type.as_deref() != Some("assistant") {
                continue;
            }
            let Some(message) = parsed.message else {
                continue;
            };
            let Some(usage) = message.usage else {
                continue;
            };
            let model = message.model.as_deref().unwrap_or("unknown");
            if model == "<synthetic>" {
                continue;
            }

            let rec = UsageRecord {
                timestamp: ts,
                model: model.into(),
                input_tokens: usage.input_tokens.unwrap_or(0),
                output_tokens: usage.output_tokens.unwrap_or(0),
                cache_read_tokens: usage.cache_read_input_tokens.unwrap_or(0),
                cache_creation_tokens: usage.cache_creation_input_tokens.unwrap_or(0),
                cache_creation_1h_tokens: usage.cache_creation_1h_tokens(),
                provider: "Claude".into(),
                agent: agent_name.clone().unwrap_or_else(|| "claude".into()),
                session_id: sid.clone(),
            };

            if let Some(req_id) = parsed.request_id {
                by_request.insert(req_id.into_owned(), rec);
            } else {
                no_reqid_records.push(rec);
            }
        }

        let msgs = (by_request.len() + no_reqid_records.len()) as u64;
        let mut records: Vec<UsageRecord> = by_request.into_values().collect();
        records.extend(no_reqid_records);
        (records, msgs, sid)
    }

    fn parse_codex(
        path: &Path,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
        ws_map: &HashMap<PathBuf, String>,
        cwd_cache: &mut HashMap<String, Option<String>>,
    ) -> (Vec<UsageRecord>, u64, Option<String>) {
        let mut agent_name: Option<String> = None;
        let mut records = Vec::new();
        let mut sid: Option<String> = None;
        let mut current_model = String::from("codex");
        let mut previous_total: Option<CodexTokenUsage> = None;
        let mut pending_total: Option<CodexTokenUsage> = None;
        let mut pending_timestamp: Option<DateTime<Utc>> = None;

        let Ok(file) = fs::File::open(path) else {
            return (records, 0, None);
        };
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                continue;
            }
            if !trimmed.contains("\"session_meta\"")
                && !trimmed.contains("\"turn_context\"")
                && !trimmed.contains("\"token_count\"")
            {
                continue;
            }
            let Ok(parsed) = serde_json::from_str::<CodexLine<'_>>(trimmed) else {
                continue;
            };
            let rtype = parsed.record_type.as_deref().unwrap_or("");

            if rtype == "session_meta" {
                sid = parsed
                    .payload
                    .as_ref()
                    .and_then(|p| p.id.as_deref())
                    .or(parsed.id.as_deref())
                    .map(String::from);
                if agent_name.is_none()
                    && let Some(cwd) = parsed.payload.as_ref().and_then(|p| p.cwd.as_deref())
                {
                    let name = resolve_agent(path, Some(cwd), ws_map, cwd_cache, "codex");
                    if name != "codex" {
                        agent_name = Some(name);
                    }
                }
                continue;
            }
            if rtype == "turn_context" {
                if let Some(total) = pending_total.take() {
                    let delta = codex_usage_delta(total, previous_total);
                    previous_total = Some(total);
                    if delta.input_tokens > 0
                        || delta.cached_input_tokens > 0
                        || delta.output_tokens > 0
                    {
                        records.push(codex_usage_record(
                            current_model.clone(),
                            agent_name.clone().unwrap_or_else(|| "codex".into()),
                            sid.clone(),
                            pending_timestamp.take().unwrap_or_else(Utc::now),
                            delta,
                        ));
                    }
                }
                pending_timestamp = None;
                if let Some(m) = parsed.payload.and_then(|p| p.model) {
                    current_model = m.into_owned();
                }
                continue;
            }
            if rtype != "event_msg" {
                continue;
            }

            let Some(payload) = parsed.payload else {
                continue;
            };
            if payload.payload_type.as_deref() != Some("token_count") {
                continue;
            }

            let Some(ts_str) = parsed.timestamp.as_deref() else {
                continue;
            };
            let Some(ts) = parse_ts(ts_str) else { continue };

            let Some(info) = payload.info else {
                continue;
            };
            let Some(total_usage) = info
                .total_token_usage
                .and_then(CodexTokenUsageRaw::into_usage)
            else {
                continue;
            };
            if ts < start || ts > end {
                if pending_total.is_none() {
                    previous_total = Some(total_usage);
                }
                continue;
            }

            pending_total = Some(total_usage);
            pending_timestamp = Some(ts);
        }
        if let Some(total) = pending_total.take() {
            let delta = codex_usage_delta(total, previous_total);
            if delta.input_tokens > 0 || delta.cached_input_tokens > 0 || delta.output_tokens > 0 {
                records.push(codex_usage_record(
                    current_model,
                    agent_name.unwrap_or_else(|| "codex".into()),
                    sid.clone(),
                    pending_timestamp.unwrap_or_else(Utc::now),
                    delta,
                ));
            }
        }
        let msgs = records.len() as u64;
        (records, msgs, sid)
    }

    #[test]
    fn receipt_excludes_historical_qwen_usage() {
        let home = tempfile::tempdir().expect("temporary usage home");
        let chats = home.path().join(".qwen/projects/-tmp-project/chats");
        fs::create_dir_all(&chats).unwrap();
        let line = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-10-02T00:00:00Z",
            "sessionId": "historical-qwen-session",
            "model": "qwen3.5-plus",
            "usageMetadata": {
                "promptTokenCount": 20,
                "candidatesTokenCount": 5,
                "cachedContentTokenCount": 8,
                "thoughtsTokenCount": 3,
            },
        });
        let qwen = chats.join("session.jsonl");
        let contents = format!("{line}\n");
        fs::write(&qwen, &contents).unwrap();

        let start = "2026-10-01T00:00:00Z".parse().unwrap();
        let end = "2026-10-30T00:00:00Z".parse().unwrap();
        let collect_usage = || {
            let records = scan_usage_records(home.path(), None, start, end);
            let receipt = build_receipt_data(&records, start, end, "October");
            let daily = build_daily_usage(&records, start, end);
            (
                receipt,
                daily.iter().map(|day| day.total_tokens).sum::<u64>(),
            )
        };
        let (empty, tokens) = collect_usage();
        assert!(empty.models.is_empty());
        assert!(empty.providers.is_empty());
        assert_eq!(tokens, 0);

        let claude = home.path().join(".claude/projects");
        fs::create_dir_all(&claude).unwrap();
        fs::write(
            claude.join("session.jsonl"),
            usage_line("2026-10-03T00:00:00Z"),
        )
        .unwrap();
        let codex = home.path().join(".codex/sessions");
        fs::create_dir_all(&codex).unwrap();
        let event = serde_json::json!({
            "type": "event_msg",
            "timestamp": "2026-10-02T00:00:00Z",
            "payload": {
                "type": "token_count",
                "info": {"total_token_usage": {
                    "input_tokens": 20, "cached_input_tokens": 8, "output_tokens": 5
                }}
            }
        });
        let rollout = [
            r#"{"type":"session_meta","payload":{"id":"s2"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
            &event.to_string(),
        ];
        fs::write(codex.join("rollout.jsonl"), rollout.join("\n")).unwrap();

        let (receipt, tokens) = collect_usage();
        assert_eq!(tokens, 40);
        assert_eq!(receipt.stats.total_messages, 2);
        assert_eq!(receipt.stats.total_sessions, 2);
        let [claude, codex] = receipt.models.as_slice() else {
            panic!("unexpected receipt models: {:?}", receipt.models);
        };
        assert_eq!(claude.provider, "Claude");
        assert_eq!(claude.display_name, "Sonnet 4.5");
        assert_eq!(claude.total_tokens, 15);
        assert!((claude.cost.unwrap() - 0.000105).abs() < f64::EPSILON);
        assert_eq!(codex.provider, "Codex");
        assert_eq!(codex.display_name, "gpt-6.2-sol");
        assert_eq!((codex.input_tokens, codex.cache_read_tokens), (12, 8));
        assert_eq!(codex.total_tokens, 25);
        assert!((codex.cost.unwrap() - 0.0000748).abs() < f64::EPSILON);
        assert!((receipt.total - 0.0001798).abs() < f64::EPSILON);
        assert_eq!(fs::read_to_string(qwen).unwrap(), contents);
    }

    #[test]
    fn receipt_prices_gpt6_and_hour_cache_and_leaves_unlisted_models_unpriced() {
        let home = tempfile::tempdir().unwrap();
        let claude = home.path().join(".claude/projects");
        let codex = home.path().join(".codex/sessions");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(&codex).unwrap();
        let stamp = "2026-10-03T00:00:00Z";
        let claude_lines = [
            "ocx-claude-native--gpt-6.3-astra",
            "ocx-claude-native--gpt-6.2-sol",
            "claude-opus-5-6",
            "claude-opus-5-9",
        ]
        .map(|model| {
            let usage = if model == "claude-opus-5-6" {
                serde_json::json!({
                    "cache_creation_input_tokens": 1_000_000,
                    "cache_creation": {"ephemeral_1h_input_tokens": 600_000}
                })
            } else {
                serde_json::json!({
                    "input_tokens": 1_000_000,
                    "cache_read_input_tokens": 1_000_000,
                    "output_tokens": 1_000_000
                })
            };
            serde_json::json!({
                "type": "assistant", "timestamp": stamp, "sessionId": "s1",
                "message": {"model": model, "usage": usage}
            })
            .to_string()
        });
        fs::write(claude.join("session.jsonl"), claude_lines.join("\n")).unwrap();
        for model in [
            "gpt-6.3-astra",
            "gpt-6.2-sol",
            "gpt-6-luna",
            "gpt-6.3-astra-law",
        ] {
            let rollout = [
                serde_json::json!({"type": "turn_context", "payload": {"model": model}}),
                serde_json::json!({
                    "type": "event_msg", "timestamp": stamp,
                    "payload": {"type": "token_count", "info": {"total_token_usage": {
                        "input_tokens": 2_000_000,
                        "cached_input_tokens": 1_000_000,
                        "output_tokens": 1_000_000
                    }}}
                }),
            ];
            fs::write(
                codex.join(format!("{model}.jsonl")),
                rollout.map(|line| line.to_string()).join("\n"),
            )
            .unwrap();
        }

        let time: DateTime<Utc> = stamp.parse().unwrap();
        let receipt = collect_from_home(home.path(), None, time, time, "window");
        let json = serde_json::to_value(&receipt).unwrap();
        let mut rows: Vec<_> = json["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                let cents = row["cost"]
                    .as_f64()
                    .map(|cost| (cost * 100.0).round() as u64);
                let name = row["display_name"].as_str().unwrap();
                (row["provider"].as_str().unwrap(), name, cents)
            })
            .collect();
        rows.sort();
        assert_eq!(
            rows,
            [
                ("Claude", "claude-opus-5-6", Some(680)),
                ("Claude", "claude-opus-5-9", None),
                ("Claude", "gpt-6.2-sol", Some(1210)),
                ("Claude", "gpt-6.3-astra", Some(4840)),
                ("Codex", "gpt-6-luna", Some(61)),
                ("Codex", "gpt-6.2-sol", Some(1210)),
                ("Codex", "gpt-6.3-astra", Some(4840)),
                ("Codex", "gpt-6.3-astra-law", None),
            ]
        );
        assert!((receipt.total - 128.41).abs() < 1e-9, "{}", receipt.total);
    }

    fn usage_line(timestamp: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "timestamp": timestamp,
            "sessionId": "s1",
            "message": {
                "id": format!("msg-{timestamp}"),
                "model": "claude-sonnet-4-5",
                "usage": {"input_tokens": 10, "output_tokens": 5}
            }
        })
        .to_string()
    }

    #[test]
    fn files_written_before_the_window_are_skipped_and_mixed_files_are_filtered() {
        let dir = tempfile::tempdir().expect("tempdir");
        let start: DateTime<Utc> = "2026-10-01T00:00:00Z".parse().unwrap();
        let end: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();

        let old = dir.path().join("old.jsonl");
        fs::write(&old, usage_line("2026-09-20T00:00:00Z") + "\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(std::time::SystemTime::from(start - Duration::days(3)))
            .unwrap();
        let mixed = dir.path().join("mixed.jsonl");
        let lines = [
            usage_line("2026-09-20T00:00:00Z"),
            usage_line("2026-10-02T00:00:00Z"),
        ];
        fs::write(&mixed, lines.join("\n") + "\n").unwrap();

        let kept = written_since(vec![old, mixed.clone()], start);
        assert_eq!(kept, vec![mixed.clone()]);

        let (records, _, _) =
            parse_claude(&mixed, start, end, &HashMap::new(), &mut HashMap::new());
        let stamps: Vec<String> = records.iter().map(|r| r.timestamp.to_rfc3339()).collect();
        assert_eq!(stamps, vec!["2026-10-02T00:00:00+00:00"]);
    }

    #[test]
    fn benchmark_scan_large_claude_and_codex_fixture() {
        let home = tempfile::tempdir().expect("tempdir");
        let claude_dir = home.path().join(".claude/projects/misc-session");
        let codex_dir = home.path().join(".codex/sessions/2026/10");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let big_payload = "x".repeat(4096);
        let unresolved_cwd = "/tmp/adk-nonexistent-bench/level1/level2/level3/level4/proj";

        for file_idx in 0..4usize {
            let mut content = String::with_capacity(2_500_000);
            for i in 0..500usize {
                let kind = match i % 3 {
                    0 => "user",
                    1 => "tool_result",
                    _ => "progress",
                };
                content.push_str(&format!(
                    r#"{{"type":"{kind}","timestamp":"2026-10-10T00:00:00Z","cwd":"{unresolved_cwd}","sessionId":"claude-bench-{file_idx}","message":{{"role":"user","content":"{big_payload}"}}}}"#
                ));
                content.push('\n');
            }
            for i in 0..25usize {
                let req_id = format!("req-{file_idx}-{i}");
                content.push_str(&format!(
                    r#"{{"type":"assistant","timestamp":"2026-10-10T01:00:00Z","cwd":"{unresolved_cwd}","sessionId":"claude-bench-{file_idx}","requestId":"{req_id}","message":{{"model":"claude-sonnet-4-5","content":"{big_payload}","usage":{{"input_tokens":100,"output_tokens":40,"cache_read_input_tokens":20,"cache_creation_input_tokens":10}}}}}}"#
                ));
                content.push('\n');
            }
            fs::write(
                claude_dir.join(format!("session-{file_idx}.jsonl")),
                content,
            )
            .unwrap();
        }

        for file_idx in 0..4usize {
            let mut content = String::with_capacity(2_500_000);
            content.push_str(&format!(
                r#"{{"type":"session_meta","payload":{{"id":"codex-bench-{file_idx}","cwd":"{unresolved_cwd}"}}}}"#
            ));
            content.push('\n');
            for i in 0..500usize {
                content.push_str(&format!(
                    r#"{{"type":"response_item","timestamp":"2026-10-10T00:00:00Z","payload":{{"type":"function_call_output","call_id":"call-{i}","output":"{big_payload}"}}}}"#
                ));
                content.push('\n');
            }
            let mut cum_in = 0u64;
            let mut cum_cached = 0u64;
            let mut cum_out = 0u64;
            for _ in 0..25usize {
                content.push_str(r#"{"type":"turn_context","payload":{"model":"gpt-5.4"}}"#);
                content.push('\n');
                cum_in += 120;
                cum_cached += 40;
                cum_out += 30;
                content.push_str(&format!(
                    r#"{{"type":"event_msg","timestamp":"2026-10-10T02:00:00Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{cum_in},"cached_input_tokens":{cum_cached},"output_tokens":{cum_out}}}}}}}}}"#
                ));
                content.push('\n');
            }
            fs::write(codex_dir.join(format!("rollout-{file_idx}.jsonl")), content).unwrap();
        }

        let start: DateTime<Utc> = "2026-10-01T00:00:00Z".parse().unwrap();
        let end: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();

        let t0 = std::time::Instant::now();
        let records = scan_usage_records(home.path(), None, start, end);
        let elapsed = t0.elapsed();
        eprintln!(
            "[receipt-bench] scanned {} records in {:.2} ms",
            records.len(),
            elapsed.as_secs_f64() * 1000.0
        );

        assert_eq!(records.len(), 200);
        let total_tokens: u64 = records.iter().map(record_total_tokens).sum();
        assert_eq!(total_tokens, 32_000);
    }

    #[test]
    fn functional_equivalence_claude_and_codex_receipt_and_analytics() {
        let home = tempfile::tempdir().expect("tempdir");

        let repo_dir = home.path().join("my-project");
        fs::create_dir_all(repo_dir.join(".git")).unwrap();
        let repo_sub = repo_dir.join("src");
        fs::create_dir_all(&repo_sub).unwrap();
        let repo_sub_str = repo_sub.to_string_lossy().to_string();

        let claude_dir = home.path().join(".claude/projects/misc-claude");
        let codex_dir = home.path().join(".codex/sessions/2026/10");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let huge_blob = "a".repeat(8192);

        let claude_lines = [
            serde_json::json!({
                "type": "progress",
                "timestamp": "2026-09-15T00:00:00Z",
                "cwd": repo_sub_str,
                "data": huge_blob,
            })
            .to_string(),
            serde_json::json!({
                "type": "user",
                "timestamp": "2026-10-10T08:00:00Z",
                "sessionId": "claude-sess-1",
                "message": {"role": "user", "content": huge_blob},
            })
            .to_string(),
            serde_json::json!({
                "type": "tool_result",
                "timestamp": "2026-10-10T08:01:00Z",
                "content": huge_blob,
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-10-10T08:02:00Z",
                "requestId": "req-dup",
                "message": {
                    "model": "claude-sonnet-4-5",
                    "content": huge_blob,
                    "usage": {
                        "input_tokens": 50,
                        "output_tokens": 10,
                        "cache_read_input_tokens": 5,
                        "cache_creation_input_tokens": 2
                    }
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-10-10T08:03:00Z",
                "requestId": "req-dup",
                "message": {
                    "model": "claude-sonnet-4-5",
                    "content": huge_blob,
                    "usage": {
                        "input_tokens": 100,
                        "output_tokens": 40,
                        "cache_read_input_tokens": 20,
                        "cache_creation_input_tokens": 10
                    }
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-10-10T08:04:00Z",
                "requestId": "req-synth",
                "message": {
                    "model": "<synthetic>",
                    "usage": {"input_tokens": 999, "output_tokens": 999}
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-10-11T09:00:00Z",
                "message": {
                    "usage": {"input_tokens": 30, "output_tokens": 15}
                }
            })
            .to_string(),
        ];
        fs::write(
            claude_dir.join("transcript.jsonl"),
            claude_lines.join("\n") + "\n",
        )
        .unwrap();

        let codex_lines = [
            serde_json::json!({
                "type": "session_meta",
                "payload": {"id": "codex-sess-1", "cwd": "/tmp/adk-nonexistent-codex-cwd"}
            })
            .to_string(),
            serde_json::json!({
                "type": "response_item",
                "timestamp": "2026-10-10T00:00:00Z",
                "payload": {"type": "function_call_output", "output": huge_blob}
            })
            .to_string(),
            serde_json::json!({
                "type": "turn_context",
                "payload": {"model": "gpt-6.2-sol"}
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-06-01T12:00:00Z",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 100,
                            "cached_input_tokens": 30,
                            "output_tokens": 20
                        }
                    }
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-10-10T10:00:00Z",
                "payload": {"type": "token_count", "info": null}
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-10-10T10:01:00Z",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 140,
                            "cached_input_tokens": 40,
                            "output_tokens": 35
                        }
                    }
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-10-10T10:02:00Z",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 200,
                            "cached_input_tokens": 60,
                            "output_tokens": 50
                        }
                    }
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "turn_context",
                "payload": {"model": "gpt-6-luna"}
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-10-12T11:00:00Z",
                "payload": {
                    "type": "token_count",
                    "info": {
                        "total_token_usage": {
                            "input_tokens": 250,
                            "cached_input_tokens": 70,
                            "output_tokens": 75
                        }
                    }
                }
            })
            .to_string(),
        ];
        fs::write(
            codex_dir.join("rollout.jsonl"),
            codex_lines.join("\n") + "\n",
        )
        .unwrap();

        let start: DateTime<Utc> = "2026-10-08T00:00:00Z".parse().unwrap();
        let end: DateTime<Utc> = "2026-10-14T23:59:59Z".parse().unwrap();

        let analytics =
            collect_token_analytics_from_home(home.path(), None, start, end, "7d", "7d");
        let receipt = &analytics.receipt;

        assert_eq!(receipt.stats.total_messages, 4);
        assert_eq!(receipt.stats.total_sessions, 2);
        assert_eq!(analytics.summary.total_messages, 4);
        assert_eq!(analytics.summary.total_sessions, 2);

        assert_eq!(analytics.summary.total_tokens, 420);

        assert_eq!(receipt.agents.len(), 2);
        let my_proj = receipt
            .agents
            .iter()
            .find(|a| a.agent == "my-project")
            .unwrap();
        let codex_agent = receipt.agents.iter().find(|a| a.agent == "codex").unwrap();
        assert_eq!(my_proj.tokens, 215);
        assert_eq!(codex_agent.tokens, 205);

        let expected_total_cost = 0.0009435 + 0.000443 + 0.0000166;
        assert!(
            (receipt.total - expected_total_cost).abs() < 1e-12,
            "got {}, expected {}",
            receipt.total,
            expected_total_cost
        );
        assert!((analytics.summary.total_cost - expected_total_cost).abs() < 1e-12);

        let daily_tokens: u64 = analytics.daily.iter().map(|d| d.total_tokens).sum();
        let daily_cost: f64 = analytics.daily.iter().map(|d| d.cost).sum();
        assert_eq!(daily_tokens, 420);
        assert!((daily_cost - expected_total_cost).abs() < 1e-12);
        assert!(analytics.summary.active_days >= 2);
        assert!(analytics.summary.peak_day.is_some());

        assert_eq!(analytics.heatmap.len(), 91);
        let heatmap_tokens: u64 = analytics.heatmap.iter().map(|c| c.total_tokens).sum();
        assert!(heatmap_tokens >= 420);
    }

    #[test]
    fn resolve_agent_memoizes_unresolved_cwd_misses_without_rewalking_fs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_root = dir.path().join("late-git-repo");
        let sub_dir = repo_root.join(r"nested\deep");
        fs::create_dir_all(&sub_dir).unwrap();
        let sub_str = sub_dir.to_string_lossy().to_string();

        let dummy_file = dir.path().join(".claude/projects/misc/session.jsonl");
        let ws_map: HashMap<PathBuf, String> = HashMap::new();
        let mut cwd_cache: HashMap<String, Option<String>> = HashMap::new();

        let first = resolve_agent(
            &dummy_file,
            Some(&sub_str),
            &ws_map,
            &mut cwd_cache,
            "claude",
        );
        assert_eq!(first, "claude");
        assert_eq!(cwd_cache.get(&sub_str), Some(&None));

        fs::create_dir_all(repo_root.join(".git")).unwrap();

        let second = resolve_agent(
            &dummy_file,
            Some(&sub_str),
            &ws_map,
            &mut cwd_cache,
            "claude",
        );
        assert_eq!(
            second, "claude",
            "cached negative miss must not re-walk filesystem"
        );

        let mut fresh_cache: HashMap<String, Option<String>> = HashMap::new();
        let uncached = resolve_agent(
            &dummy_file,
            Some(&sub_str),
            &ws_map,
            &mut fresh_cache,
            "claude",
        );
        assert_eq!(uncached, "late-git-repo");
        assert_eq!(
            fresh_cache.get(&sub_str),
            Some(&Some("late-git-repo".to_string()))
        );

        let unresolved_file = dir.path().join("repeated_cwd.jsonl");
        let user = serde_json::json!({
            "type": "user",
            "timestamp": "2026-10-10T00:00:00Z",
            "cwd": sub_str,
        });
        let assistant = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-10-10T00:01:00Z",
            "cwd": sub_str,
            "sessionId": "s-memo",
            "message": {
                "model": "claude-sonnet-4-5",
                "usage": {"input_tokens": 10, "output_tokens": 5}
            }
        });
        let users = format!("{user}\n").repeat(50);
        fs::write(&unresolved_file, format!("{users}{assistant}\n")).unwrap();

        let start: DateTime<Utc> = "2026-10-01T00:00:00Z".parse().unwrap();
        let end: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();
        let (recs, _, _) = parse_claude(&unresolved_file, start, end, &ws_map, &mut cwd_cache);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].agent, "claude");
        assert_eq!(cwd_cache.len(), 1);
    }

    #[test]
    fn skips_large_and_malformed_non_matching_lines_without_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let start: DateTime<Utc> = "2026-10-01T00:00:00Z".parse().unwrap();
        let end: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();
        let big = "z".repeat(16_384);

        let claude_dir = dir.path().join(".claude/projects/-tmp-workspaces-alpha");
        fs::create_dir_all(&claude_dir).unwrap();
        let claude_file = claude_dir.join("session.jsonl");
        let claude_content = [
            format!("{{malformed-claude-line-{big}"),
            r#"{"type":"user","timestamp":"2026-10-10T00:00:00Z","sessionId":"s-guard"}"#
                .to_string(),
            format!(
                r#"{{"type":"progress","timestamp":"2026-10-10T00:00:01Z","payload":"{big}"}}"#
            ),
            r#"{"type":"assistant","usage":BROKEN}"#.to_string(),
            r#"{"type":"assistant","timestamp":"2026-10-10T00:01:00Z","message":{"model":"claude-haiku-4-5","usage":{"input_tokens":12,"output_tokens":8}}}"#.to_string(),
        ]
        .join("\n")
            + "\n";
        fs::write(&claude_file, claude_content).unwrap();

        let mut cwd_cache = HashMap::new();
        let (claude_recs, claude_msgs, claude_sid) =
            parse_claude(&claude_file, start, end, &HashMap::new(), &mut cwd_cache);
        assert_eq!(claude_msgs, 1);
        assert_eq!(claude_sid.as_deref(), Some("s-guard"));
        assert_eq!(claude_recs.len(), 1);
        assert_eq!(claude_recs[0].agent, "alpha");
        assert_eq!(claude_recs[0].input_tokens, 12);
        assert_eq!(claude_recs[0].output_tokens, 8);
        assert!(cwd_cache.is_empty());

        let codex_file = dir.path().join("rollout.jsonl");
        let codex_content = [
            format!("{{malformed-codex-line-{big}"),
            r#"{"type":"session_meta","id":"codex-top-id"}"#.to_string(),
            format!(r#"{{"type":"response_item","payload":{{"output":"{big}"}}}}"#),
            r#"{"type":"event_msg","payload":{"type":"token_count","info":BROKEN}}"#.to_string(),
            r#"{"type":"turn_context","payload":{"model":"gpt-5.4"}}"#.to_string(),
            r#"{"type":"event_msg","timestamp":"2026-10-10T01:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":25,"output_tokens":10}}}}"#.to_string(),
        ]
        .join("\n")
            + "\n";
        fs::write(&codex_file, codex_content).unwrap();

        let (codex_recs, codex_msgs, codex_sid) =
            parse_codex(&codex_file, start, end, &HashMap::new(), &mut cwd_cache);
        assert_eq!(codex_msgs, 1);
        assert_eq!(codex_sid.as_deref(), Some("codex-top-id"));
        assert_eq!(codex_recs.len(), 1);
        assert_eq!(codex_recs[0].input_tokens, 25);
        assert_eq!(codex_recs[0].cache_read_tokens, 0);
        assert_eq!(codex_recs[0].output_tokens, 10);
    }

    fn uncached_scan_reference(
        home: &Path,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) -> Vec<UsageRecord> {
        let claude_files = written_since(find_jsonl(&home.join(".claude").join("projects")), start);
        let codex_files = written_since(find_jsonl(&home.join(".codex").join("sessions")), start);
        let ws_map = build_workspace_map(home);
        let mut cwd_cache: HashMap<String, Option<String>> = HashMap::new();
        let mut all = Vec::new();
        for f in &claude_files {
            let (recs, _, _) = parse_claude(f, start, end, &ws_map, &mut cwd_cache);
            all.extend(recs);
        }
        for f in &codex_files {
            let (recs, _, _) = parse_codex(f, start, end, &ws_map, &mut cwd_cache);
            all.extend(recs);
        }
        all.sort_by(|a, b| a.timestamp.cmp(&b.timestamp));
        all
    }

    fn costs_match(left: Option<f64>, right: Option<f64>) -> bool {
        match (left, right) {
            (Some(left), Some(right)) => (left - right).abs() < 1e-12,
            _ => left == right,
        }
    }

    fn assert_receipt_equivalent(left: &ReceiptData, right: &ReceiptData) {
        assert_eq!(left.period_label, right.period_label);
        assert_eq!(left.period_start, right.period_start);
        assert_eq!(left.period_end, right.period_end);
        assert_eq!(left.stats.total_messages, right.stats.total_messages);
        assert_eq!(left.stats.total_sessions, right.stats.total_sessions);
        assert!((left.subtotal - right.subtotal).abs() < 1e-12);
        assert!((left.cache_discount - right.cache_discount).abs() < 1e-12);
        assert!((left.total - right.total).abs() < 1e-12);
        assert_eq!(left.models.len(), right.models.len());
        for (a, b) in left.models.iter().zip(right.models.iter()) {
            assert_eq!(a.model, b.model);
            assert_eq!(a.provider, b.provider);
            assert_eq!(a.input_tokens, b.input_tokens);
            assert_eq!(a.output_tokens, b.output_tokens);
            assert_eq!(a.cache_read_tokens, b.cache_read_tokens);
            assert_eq!(a.cache_creation_tokens, b.cache_creation_tokens);
            assert_eq!(a.total_tokens, b.total_tokens);
            assert!(costs_match(a.cost, b.cost));
            assert!(costs_match(a.cost_without_cache, b.cost_without_cache));
        }
        assert_eq!(left.providers.len(), right.providers.len());
        for (a, b) in left.providers.iter().zip(right.providers.iter()) {
            assert_eq!(a.provider, b.provider);
            assert_eq!(a.tokens, b.tokens);
            assert!((a.percentage - b.percentage).abs() < 1e-12);
        }
        assert_eq!(left.agents.len(), right.agents.len());
        for (a, b) in left.agents.iter().zip(right.agents.iter()) {
            assert_eq!(a.agent, b.agent);
            assert_eq!(a.tokens, b.tokens);
            assert!(costs_match(a.cost, b.cost));
            assert!((a.percentage - b.percentage).abs() < 1e-12);
        }
    }

    fn assert_analytics_equivalent(left: &TokenAnalyticsData, right: &TokenAnalyticsData) {
        assert_eq!(left.period, right.period);
        assert_eq!(left.period_label, right.period_label);
        assert_eq!(left.days, right.days);
        assert_eq!(left.summary.total_tokens, right.summary.total_tokens);
        assert!((left.summary.total_cost - right.summary.total_cost).abs() < 1e-12);
        assert!((left.summary.cache_discount - right.summary.cache_discount).abs() < 1e-12);
        assert_eq!(left.summary.total_messages, right.summary.total_messages);
        assert_eq!(left.summary.total_sessions, right.summary.total_sessions);
        assert_eq!(left.summary.active_days, right.summary.active_days);
        assert_eq!(
            left.summary.average_daily_tokens,
            right.summary.average_daily_tokens
        );
        assert_eq!(
            left.summary
                .peak_day
                .as_ref()
                .map(|d| (&d.date, d.total_tokens)),
            right
                .summary
                .peak_day
                .as_ref()
                .map(|d| (&d.date, d.total_tokens))
        );
        assert_receipt_equivalent(&left.receipt, &right.receipt);
        assert_eq!(left.daily.len(), right.daily.len());
        for (a, b) in left.daily.iter().zip(right.daily.iter()) {
            assert_eq!(a.date, b.date);
            assert_eq!(a.total_tokens, b.total_tokens);
            assert!((a.cost - b.cost).abs() < 1e-12);
        }
        assert_eq!(left.heatmap.len(), right.heatmap.len());
        for (a, b) in left.heatmap.iter().zip(right.heatmap.iter()) {
            assert_eq!(a.date, b.date);
            assert_eq!(a.total_tokens, b.total_tokens);
            assert_eq!(a.level, b.level);
            assert_eq!(a.future, b.future);
            assert!((a.cost - b.cost).abs() < 1e-12);
        }
    }

    fn cached_source(path: &Path) -> Arc<CachedParsedFile> {
        Arc::clone(
            &USAGE_FILE_CACHE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)[path]
                .parsed,
        )
    }

    #[test]
    fn cached_claude_records_share_names_without_backfilling_the_session() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".claude/projects");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("receipt.jsonl");
        let stamp = "2020-01-01T00:00:00Z";
        let time: DateTime<Utc> = stamp.parse().unwrap();
        let start = time - Duration::seconds(1);
        let mut lines = vec![usage_line(stamp); 64];
        let mut first: Value = serde_json::from_str(&lines[0]).unwrap();
        first["sessionId"] = Value::Null;
        first["timestamp"] = start.to_rfc3339().into();
        lines[0] = first.to_string();
        let mut switched: Value = serde_json::from_str(&lines[32]).unwrap();
        switched["sessionId"] = "ignored-after-first".into();
        switched["message"]["model"] = "claude-haiku-4-5".into();
        lines[32] = switched.to_string();
        fs::write(&path, lines.join("\n")).unwrap();

        let reference = uncached_scan_reference(home.path(), start, time);
        assert_receipt_equivalent(
            &collect_from_home(home.path(), None, start, time, "window"),
            &build_receipt_data(&reference, start, time, "window"),
        );
        let records = scan_usage_records(home.path(), None, start, time);
        assert_eq!(records.len(), 64);
        assert!(records[0].session_id.is_none());
        assert!(
            records[1..]
                .iter()
                .all(|r| r.session_id.as_deref() == Some("s1"))
        );
        let parsed = cached_source(&path);
        let CachedParsedFile::Claude(file) = parsed.as_ref() else {
            panic!("expected Claude")
        };
        assert_eq!(file.session_id.as_deref(), Some("s1"));
        let main_model = &file.records[0].model;
        for row in file.records.iter().filter(|row| row.model == *main_model) {
            assert!(Arc::ptr_eq(&row.model, main_model));
        }
        type PreviousRow = (DateTime<Utc>, String, [u64; 4], usize, Option<String>);
        assert!(size_of::<CachedClaudeRecord>() + size_of::<&str>() <= size_of::<PreviousRow>());
        assert_eq!(file_parse_count_for(&path), 1);
        fs::write(&path, switched.to_string()).unwrap();
        let after = scan_usage_records(home.path(), None, time, time);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].session_id.as_deref(), Some("ignored-after-first"));
        assert_eq!(after[0].model, "claude-haiku-4-5");
        assert_eq!(file_parse_count_for(&path), 2);
    }

    #[test]
    fn cached_codex_turns_share_models_across_switches_and_inheritance() {
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join(".codex/sessions");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("receipt.jsonl");
        let stamp = "2020-01-01T00:00:00Z";
        let time: DateTime<Utc> = stamp.parse().unwrap();
        let mut lines = vec![r#"{"type":"session_meta","id":"first"}"#.to_owned()];
        for (i, model) in [None, Some("gpt-5.4"), None, Some("codex"), Some("gpt-5.4")]
            .into_iter()
            .enumerate()
        {
            lines.push(
                serde_json::json!({"type":"turn_context","payload":{"model":model}}).to_string(),
            );
            lines.push(serde_json::json!({"type":"event_msg","timestamp":stamp,"payload":{
                "type":"token_count","info":{"total_token_usage":{"input_tokens":i + 1,"output_tokens":0}}
            }}).to_string());
        }
        lines.push(r#"{"type":"session_meta","id":"last"}"#.to_owned());
        fs::write(&path, lines.join("\n")).unwrap();

        let rows = scan_usage_records(home.path(), None, time, time);
        assert_eq!(
            rows.iter().map(|r| r.model.as_str()).collect::<Vec<_>>(),
            ["codex", "gpt-5.4", "gpt-5.4", "codex", "gpt-5.4"]
        );
        assert!(
            rows.iter()
                .all(|r| r.session_id.as_deref() == Some("last") && r.input_tokens == 1)
        );
        let parsed = cached_source(&path);
        let CachedParsedFile::Codex(file) = parsed.as_ref() else {
            panic!("expected Codex")
        };
        for (first, repeated) in [(0, 3), (1, 2), (1, 4)] {
            assert!(Arc::ptr_eq(
                &file.turns[first].model,
                &file.turns[repeated].model
            ));
        }
        assert!(
            size_of::<CachedCodexTurn>()
                < size_of::<(String, Vec<(DateTime<Utc>, CodexTokenUsage)>)>()
        );
    }

    #[test]
    fn per_file_cache_skips_unchanged_reparses_and_reparses_only_modified_file() {
        let home = tempfile::tempdir().expect("tempdir");
        let claude_dir = home.path().join(".claude/projects/-tmp-workspaces-alpha");
        let codex_dir = home.path().join(".codex/sessions/2026/10");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let claude_file = claude_dir.join("session.jsonl");
        let codex_file = codex_dir.join("rollout.jsonl");

        fs::write(&claude_file, usage_line("2026-10-10T10:00:00Z") + "\n").unwrap();
        let codex_content = [
            r#"{"type":"session_meta","payload":{"id":"codex-s1"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-5.4"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-10T11:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":40,"cached_input_tokens":10,"output_tokens":20}}}}"#,
        ]
        .join("\n")
            + "\n";
        fs::write(&codex_file, codex_content).unwrap();

        let start: DateTime<Utc> = "2026-10-01T00:00:00Z".parse().unwrap();
        let end: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();

        let first = collect_token_analytics_from_home(home.path(), None, start, end, "30d", "30d");
        assert_eq!(file_parse_count_under(home.path()), 2);
        assert_eq!(file_parse_count_for(&claude_file), 1);
        assert_eq!(file_parse_count_for(&codex_file), 1);
        assert_eq!(first.summary.total_tokens, 75);

        let second = collect_token_analytics_from_home(home.path(), None, start, end, "30d", "30d");
        assert_eq!(file_parse_count_under(home.path()), 2);
        assert_analytics_equivalent(&first, &second);

        let receipt_after = collect_from_home(home.path(), None, start, end, "30d");
        assert_eq!(file_parse_count_under(home.path()), 2);
        assert_receipt_equivalent(&first.receipt, &receipt_after);

        let updated_claude = [
            usage_line("2026-10-10T10:00:00Z"),
            usage_line("2026-10-11T10:00:00Z"),
        ]
        .join("\n")
            + "\n";
        fs::write(&claude_file, updated_claude).unwrap();

        let third = collect_token_analytics_from_home(home.path(), None, start, end, "30d", "30d");
        assert_eq!(file_parse_count_under(home.path()), 3);
        assert_eq!(file_parse_count_for(&claude_file), 2);
        assert_eq!(file_parse_count_for(&codex_file), 1);
        assert_eq!(third.summary.total_tokens, 90);
    }

    #[test]
    fn per_file_cache_prunes_deleted_files_and_reflects_workspace_map_changes() {
        let home = tempfile::tempdir().expect("tempdir");
        let claude_dir = home.path().join(".claude/projects/misc");
        fs::create_dir_all(&claude_dir).unwrap();

        let ws_dir = home.path().join(".adk/dev/workspaces/agent-one");
        fs::create_dir_all(&ws_dir).unwrap();
        let ws_str = ws_dir.to_string_lossy().to_string();

        let file_a = claude_dir.join("a.jsonl");
        let file_b = claude_dir.join("b.jsonl");
        let line_a = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-10-10T10:00:00Z",
            "cwd": ws_str,
            "sessionId": "s-a",
            "message": {
                "model": "claude-sonnet-4-5",
                "usage": {"input_tokens": 10, "output_tokens": 5}
            }
        })
        .to_string();
        fs::write(&file_a, format!("{line_a}\n")).unwrap();
        fs::write(&file_b, usage_line("2026-10-10T11:00:00Z") + "\n").unwrap();

        let start: DateTime<Utc> = "2026-10-01T00:00:00Z".parse().unwrap();
        let end: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();

        let initial = collect_from_home(home.path(), None, start, end, "Oct");
        assert_eq!(cached_file_count_under(home.path()), 2);
        assert_eq!(file_parse_count_under(home.path()), 2);
        assert!(initial.agents.iter().any(|a| a.agent == "agent-one"));

        fs::remove_file(&file_b).unwrap();
        let after_delete = collect_from_home(home.path(), None, start, end, "Oct");
        assert_eq!(cached_file_count_under(home.path()), 1);
        assert_eq!(file_parse_count_under(home.path()), 2);
        assert_eq!(after_delete.stats.total_messages, 1);

        let renamed_ws = home.path().join(".adk/dev/workspaces/agent-renamed");
        fs::create_dir_all(&renamed_ws).unwrap();
        let wt_dir = home.path().join(".adk/dev/worktrees/wt-1");
        fs::create_dir_all(&wt_dir).unwrap();
        fs::write(
            wt_dir.join(".git"),
            format!(
                "gitdir: {}/.git/worktrees/wt-1\n",
                renamed_ws.to_string_lossy()
            ),
        )
        .unwrap();

        let file_wt = claude_dir.join("wt.jsonl");
        let line_wt = serde_json::json!({
            "type": "assistant",
            "timestamp": "2026-10-10T12:00:00Z",
            "cwd": wt_dir.to_string_lossy(),
            "sessionId": "s-wt",
            "message": {
                "model": "claude-sonnet-4-5",
                "usage": {"input_tokens": 20, "output_tokens": 10}
            }
        })
        .to_string();
        fs::write(&file_wt, format!("{line_wt}\n")).unwrap();

        let before_rebind = collect_from_home(home.path(), None, start, end, "Oct");
        assert_eq!(file_parse_count_for(&file_wt), 1);
        assert!(
            before_rebind
                .agents
                .iter()
                .any(|a| a.agent == "agent-renamed")
        );

        let second_ws = home.path().join(".adk/dev/workspaces/agent-v2");
        fs::create_dir_all(&second_ws).unwrap();
        fs::write(
            wt_dir.join(".git"),
            format!(
                "gitdir: {}/.git/worktrees/wt-1\n",
                second_ws.to_string_lossy()
            ),
        )
        .unwrap();

        let after_rebind = collect_from_home(home.path(), None, start, end, "Oct");
        assert_eq!(file_parse_count_for(&file_wt), 1);
        assert!(after_rebind.agents.iter().any(|a| a.agent == "agent-v2"));
    }

    #[test]
    fn cached_and_batch_scans_match_uncached_reference_for_claude_and_codex() {
        let home = tempfile::tempdir().expect("tempdir");
        let claude_dir = home.path().join(".claude/projects/-tmp-workspaces-alpha");
        let codex_dir = home.path().join(".codex/sessions/2026/10");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let claude_lines = [
            serde_json::json!({
                "type": "user",
                "timestamp": "2026-09-20T08:00:00Z",
                "sessionId": "claude-eq-1",
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-09-20T08:05:00Z",
                "requestId": "req-old",
                "message": {
                    "model": "claude-sonnet-4-5",
                    "usage": {"input_tokens": 50, "output_tokens": 20}
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-10-10T08:02:00Z",
                "sessionId": "claude-eq-1",
                "requestId": "req-dup",
                "message": {
                    "model": "claude-sonnet-4-5",
                    "usage": {"input_tokens": 30, "output_tokens": 10}
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-10-10T08:03:00Z",
                "sessionId": "claude-eq-1",
                "requestId": "req-dup",
                "message": {
                    "model": "claude-sonnet-4-5",
                    "usage": {
                        "input_tokens": 90,
                        "output_tokens": 35,
                        "cache_read_input_tokens": 15,
                        "cache_creation_input_tokens": 5
                    }
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "assistant",
                "timestamp": "2026-10-13T09:00:00Z",
                "sessionId": "claude-eq-1",
                "message": {
                    "model": "claude-haiku-4-5",
                    "usage": {"input_tokens": 25, "output_tokens": 10}
                }
            })
            .to_string(),
        ];
        fs::write(
            claude_dir.join("transcript.jsonl"),
            claude_lines.join("\n") + "\n",
        )
        .unwrap();

        let codex_lines = [
            serde_json::json!({
                "type": "session_meta",
                "payload": {"id": "codex-eq-1"}
            })
            .to_string(),
            serde_json::json!({
                "type": "turn_context",
                "payload": {"model": "gpt-5.4"}
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-09-01T12:00:00Z",
                "payload": {
                    "type": "token_count",
                    "info": {"total_token_usage": {"input_tokens": 100, "cached_input_tokens": 30, "output_tokens": 20}}
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-10-10T10:01:00Z",
                "payload": {
                    "type": "token_count",
                    "info": {"total_token_usage": {"input_tokens": 180, "cached_input_tokens": 50, "output_tokens": 45}}
                }
            })
            .to_string(),
            serde_json::json!({
                "type": "turn_context",
                "payload": {"model": "gpt-5.3-codex"}
            })
            .to_string(),
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-10-12T11:00:00Z",
                "payload": {
                    "type": "token_count",
                    "info": {"total_token_usage": {"input_tokens": 260, "cached_input_tokens": 70, "output_tokens": 80}}
                }
            })
            .to_string(),
        ];
        fs::write(
            codex_dir.join("rollout.jsonl"),
            codex_lines.join("\n") + "\n",
        )
        .unwrap();

        let end: DateTime<Utc> = "2026-10-14T23:59:59Z".parse().unwrap();
        let start_7d: DateTime<Utc> = "2026-10-08T00:00:00Z".parse().unwrap();
        let start_30d: DateTime<Utc> = "2026-09-15T00:00:00Z".parse().unwrap();
        let start_90d: DateTime<Utc> = "2026-07-17T00:00:00Z".parse().unwrap();

        let specs = [
            TokenAnalyticsPeriodSpec {
                period: "7d",
                period_label: "Last 7 Days",
                start: start_7d,
            },
            TokenAnalyticsPeriodSpec {
                period: "30d",
                period_label: "Last 30 Days",
                start: start_30d,
            },
            TokenAnalyticsPeriodSpec {
                period: "90d",
                period_label: "Last 90 Days",
                start: start_90d,
            },
        ];

        let batch = collect_token_analytics_batch_from_home(home.path(), None, &specs, end);
        assert_eq!(batch.len(), 3);
        assert_eq!(file_parse_count_under(home.path()), 2);

        for (spec, batch_item) in specs.iter().zip(batch.iter()) {
            let scan_start = heatmap_window_start(end, spec.start).min(spec.start);
            let uncached_records = uncached_scan_reference(home.path(), scan_start, end);
            let reference = build_token_analytics_data(
                &uncached_records,
                spec.start,
                end,
                spec.period_label,
                spec.period,
            );
            assert_analytics_equivalent(&reference, batch_item);

            let warm = collect_token_analytics_from_home(
                home.path(),
                None,
                spec.start,
                end,
                spec.period_label,
                spec.period,
            );
            assert_analytics_equivalent(&reference, &warm);

            let receipt_ref = build_receipt_data(
                &uncached_scan_reference(home.path(), spec.start, end),
                spec.start,
                end,
                spec.period_label,
            );
            let receipt_warm =
                collect_from_home(home.path(), None, spec.start, end, spec.period_label);
            assert_receipt_equivalent(&receipt_ref, &receipt_warm);
        }

        assert_eq!(file_parse_count_under(home.path()), 2);
    }

    #[test]
    fn benchmark_warm_refresh_and_single_pass_prewarm() {
        let home = tempfile::tempdir().expect("tempdir");
        let claude_dir = home.path().join(".claude/projects/-tmp-workspaces-bench");
        let codex_dir = home.path().join(".codex/sessions/2026/10");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let big_payload = "x".repeat(4096);
        for file_idx in 0..4usize {
            let mut content = String::with_capacity(2_500_000);
            for i in 0..500usize {
                content.push_str(&format!(
                    r#"{{"type":"progress","timestamp":"2026-10-10T00:00:00Z","sessionId":"claude-b-{file_idx}","data":"{big_payload}","idx":{i}}}"#
                ));
                content.push('\n');
            }
            for i in 0..25usize {
                content.push_str(&format!(
                    r#"{{"type":"assistant","timestamp":"2026-10-10T01:00:00Z","sessionId":"claude-b-{file_idx}","requestId":"req-{file_idx}-{i}","message":{{"model":"claude-sonnet-4-5","content":"{big_payload}","usage":{{"input_tokens":100,"output_tokens":40,"cache_read_input_tokens":20,"cache_creation_input_tokens":10}}}}}}"#
                ));
                content.push('\n');
            }
            fs::write(
                claude_dir.join(format!("session-{file_idx}.jsonl")),
                content,
            )
            .unwrap();
        }
        for file_idx in 0..4usize {
            let mut content = String::with_capacity(2_500_000);
            content.push_str(&format!(
                r#"{{"type":"session_meta","payload":{{"id":"codex-b-{file_idx}"}}}}"#
            ));
            content.push('\n');
            for i in 0..500usize {
                content.push_str(&format!(
                    r#"{{"type":"response_item","timestamp":"2026-10-10T00:00:00Z","payload":{{"type":"function_call_output","call_id":"call-{i}","output":"{big_payload}"}}}}"#
                ));
                content.push('\n');
            }
            let mut cum_in = 0u64;
            let mut cum_cached = 0u64;
            let mut cum_out = 0u64;
            for _ in 0..25usize {
                content.push_str(r#"{"type":"turn_context","payload":{"model":"gpt-5.4"}}"#);
                content.push('\n');
                cum_in += 120;
                cum_cached += 40;
                cum_out += 30;
                content.push_str(&format!(
                    r#"{{"type":"event_msg","timestamp":"2026-10-10T02:00:00Z","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{cum_in},"cached_input_tokens":{cum_cached},"output_tokens":{cum_out}}}}}}}}}"#
                ));
                content.push('\n');
            }
            fs::write(codex_dir.join(format!("rollout-{file_idx}.jsonl")), content).unwrap();
        }

        let end: DateTime<Utc> = "2026-10-14T23:59:59Z".parse().unwrap();
        let specs = [
            TokenAnalyticsPeriodSpec {
                period: "7d",
                period_label: "Last 7 Days",
                start: "2026-10-08T00:00:00Z".parse().unwrap(),
            },
            TokenAnalyticsPeriodSpec {
                period: "30d",
                period_label: "Last 30 Days",
                start: "2026-09-15T00:00:00Z".parse().unwrap(),
            },
            TokenAnalyticsPeriodSpec {
                period: "90d",
                period_label: "Last 90 Days",
                start: "2026-07-17T00:00:00Z".parse().unwrap(),
            },
        ];

        let t_baseline = std::time::Instant::now();
        for spec in &specs {
            let scan_start = heatmap_window_start(end, spec.start).min(spec.start);
            let recs = uncached_scan_reference(home.path(), scan_start, end);
            let _ =
                build_token_analytics_data(&recs, spec.start, end, spec.period_label, spec.period);
        }
        let baseline_ms = t_baseline.elapsed().as_secs_f64() * 1000.0;

        let t_cold_batch = std::time::Instant::now();
        let batch = collect_token_analytics_batch_from_home(home.path(), None, &specs, end);
        let cold_batch_ms = t_cold_batch.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(batch.len(), 3);
        assert_eq!(file_parse_count_under(home.path()), 8);

        let t_warm = std::time::Instant::now();
        let warm = collect_token_analytics_from_home(
            home.path(),
            None,
            specs[1].start,
            end,
            specs[1].period_label,
            specs[1].period,
        );
        let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(file_parse_count_under(home.path()), 8);
        assert_eq!(warm.summary.total_tokens, 32_000);

        eprintln!(
            "[receipt-cache-bench] baseline_3x_uncached={baseline_ms:.2}ms cold_single_pass_batch={cold_batch_ms:.2}ms warm_refresh={warm_ms:.2}ms"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn antigravity_turns_join_the_usage_scan_without_changing_claude_and_codex_pg() {
        use crate::db::turns::{TerminalOutcome, TurnReceipt, TurnTokenUsage};

        let home = tempfile::tempdir().unwrap();
        let claude = home.path().join(".claude/projects");
        let codex = home.path().join(".codex/sessions");
        fs::create_dir_all(&claude).unwrap();
        fs::create_dir_all(&codex).unwrap();
        fs::write(
            claude.join("session.jsonl"),
            usage_line("2026-10-03T00:00:00Z"),
        )
        .unwrap();
        let rollout = [
            r#"{"type":"session_meta","payload":{"id":"s2"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
            r#"{"type":"event_msg","timestamp":"2026-10-02T00:00:00Z","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":20,"cached_input_tokens":8,"output_tokens":5}}}}"#,
        ];
        fs::write(codex.join("rollout.jsonl"), rollout.join("\n")).unwrap();

        let db = crate::db::test_postgres_db::TestPostgresDb::create().await;
        let pool = db.connect_and_migrate().await;
        let usage = TurnTokenUsage {
            input_tokens: 30,
            cache_create_tokens: 2,
            cache_read_tokens: 3,
            output_tokens: 5,
        };
        for (turn_id, provider, confirmed_at, usage) in [
            ("agy", "antigravity", "2026-10-04T00:00:00Z", Some(usage)),
            ("old", "antigravity", "2026-10-02T00:00:00Z", Some(usage)),
            ("none", "antigravity", "2026-10-05T00:00:00Z", None),
            ("out", "antigravity", "2026-09-01T00:00:00Z", Some(usage)),
            ("cc", "claude", "2026-10-03T00:00:00Z", Some(usage)),
            ("cdx", "codex", "2026-10-02T00:00:00Z", Some(usage)),
        ] {
            let receipt = TurnReceipt {
                turn_id,
                channel_id: "1",
                agent_id: None,
                provider,
                session_key: Some("agy-session"),
                started_at: Some(confirmed_at),
                consumed_origin_ids: &[],
                outcome: TerminalOutcome::Completed,
                confirmed_at: confirmed_at.parse().unwrap(),
            };
            let mut conn = pool.acquire().await.unwrap();
            crate::db::turns::record_turn_receipt_checked(&mut conn, &receipt, true, usage)
                .await
                .unwrap();
        }
        sqlx::query(
            "WITH moved AS (DELETE FROM turns WHERE turn_id = 'old' RETURNING *)
             INSERT INTO turns_archive (turn_id, session_key, channel_id, provider, started_at,
                 finished_at, input_tokens, cache_create_tokens, cache_read_tokens, output_tokens)
             SELECT turn_id, session_key, channel_id, provider, started_at, finished_at,
                 input_tokens, cache_create_tokens, cache_read_tokens, output_tokens FROM moved",
        )
        .execute(&pool)
        .await
        .unwrap();

        let start = "2026-10-01T00:00:00Z".parse().unwrap();
        let end = "2026-10-30T00:00:00Z".parse().unwrap();
        let scan_pool = pool.clone();
        let (files_only, all) = tokio::task::spawn_blocking(move || {
            let build = |pool| {
                let records = scan_usage_records(home.path(), pool, start, end);
                build_receipt_data(&records, start, end, "October")
            };
            (build(None), build(Some(&scan_pool)))
        })
        .await
        .unwrap();
        pool.close().await;
        db.drop().await;

        let rows = |data: &ReceiptData| serde_json::to_value(&data.models).unwrap();
        let shares: Vec<_> = all
            .providers
            .iter()
            .map(|share| (share.provider.as_str(), share.tokens, share.percentage))
            .collect();
        assert_eq!(
            shares,
            [
                ("Antigravity", 80, 80.0 / 120.0 * 100.0),
                ("Codex", 25, 25.0 / 120.0 * 100.0),
                ("Claude", 15, 15.0 / 120.0 * 100.0),
            ]
        );
        let agy = all.models.last().unwrap();
        assert_eq!(
            (agy.display_name.as_str(), agy.total_tokens, agy.cost),
            ("Antigravity", 80, None)
        );
        assert_eq!(
            rows(&files_only).as_array().unwrap()[..],
            rows(&all).as_array().unwrap()[..2]
        );
        assert_eq!(all.total, files_only.total);
        assert_eq!((all.stats.total_messages, all.stats.total_sessions), (4, 3));
    }
}
