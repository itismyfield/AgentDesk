//! Token usage receipt: JSONL log parsing, cost calculation, and HTML rendering.

use chrono::{DateTime, Datelike, Duration, Local, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::Row;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::{cmp, fs};

// ── Public types ───────────────────────────────────────────────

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

#[derive(Debug, Clone, Serialize)]
pub struct ModelLineItem {
    pub model: String,
    pub display_name: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub total_tokens: u64,
    pub cost: f64,
    pub cost_without_cache: f64,
    pub provider: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReceiptStats {
    pub total_messages: u64,
    pub total_sessions: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderShare {
    pub provider: String,
    pub tokens: u64,
    pub percentage: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentShare {
    pub agent: String,
    pub tokens: u64,
    pub cost: f64,
    pub cost_without_cache: f64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub percentage: f64,
}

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

#[derive(Debug, Clone, Serialize)]
pub struct TokenPeakDay {
    pub date: String,
    pub total_tokens: u64,
    pub cost: f64,
}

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

// ── Internal types ─────────────────────────────────────────────

#[derive(Clone)]
struct UsageRecord {
    timestamp: DateTime<Utc>,
    model: String,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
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
    cost: f64,
    cost_without_cache: f64,
    input_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
}

struct Pricing {
    input_per_m: f64,
    output_per_m: f64,
    cache_read_factor: f64,
    cache_create_factor: f64,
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

fn pricing_for(model: &str) -> Pricing {
    match model {
        // Gemini pricing (Google AI / ai.google.dev, USD per 1M tokens, ≤200K context)
        // Source: https://ai.google.dev/gemini-api/docs/pricing (checked 2026-04-15)
        m if m.contains("gemini-3.1-pro-preview") || m.contains("gemini-2.5-pro") => Pricing {
            input_per_m: 2.00,
            output_per_m: 12.00,
            cache_read_factor: 0.1,   // $0.20/$2.00
            cache_create_factor: 0.0, // cache storage billed per-hour, not per-token
        },
        m if m.contains("gemini-2.5-flash-lite") || m.contains("flash-lite") => Pricing {
            input_per_m: 0.10,
            output_per_m: 0.40,
            cache_read_factor: 0.1, // $0.01/$0.10
            cache_create_factor: 0.0,
        },
        m if m.contains("gemini-2.5-flash") || (m.contains("gemini") && m.contains("flash")) => {
            Pricing {
                input_per_m: 0.30,
                output_per_m: 2.50,
                cache_read_factor: 0.1, // $0.03/$0.30
                cache_create_factor: 0.0,
            }
        }
        // Gemini fallback (unknown Gemini model) — N/A
        m if m.contains("gemini") => Pricing {
            input_per_m: 0.0,
            output_per_m: 0.0,
            cache_read_factor: 0.0,
            cache_create_factor: 0.0,
        },
        m if m.contains("opus-4-8") || m.contains("opus-4-6") || m.contains("opus-4-5") => {
            Pricing {
                input_per_m: 15.0,
                output_per_m: 75.0,
                cache_read_factor: 0.1,
                cache_create_factor: 1.25,
            }
        }
        m if m.contains("sonnet-4-6") || m.contains("sonnet-4-5") => Pricing {
            input_per_m: 3.0,
            output_per_m: 15.0,
            cache_read_factor: 0.1,
            cache_create_factor: 1.25,
        },
        m if m.contains("haiku-4-5") || m.contains("haiku-4") => Pricing {
            input_per_m: 0.80,
            output_per_m: 4.0,
            cache_read_factor: 0.1,
            cache_create_factor: 1.25,
        },
        m if m.contains("gpt-5") || m.contains("codex") => Pricing {
            input_per_m: 2.0,
            output_per_m: 8.0,
            cache_read_factor: 0.5,
            cache_create_factor: 1.0,
        },
        _ => Pricing {
            input_per_m: 3.0,
            output_per_m: 15.0,
            cache_read_factor: 0.1,
            cache_create_factor: 1.25,
        },
    }
}

fn actual_cost(acc: &ModelAccum, p: &Pricing) -> f64 {
    let inp = acc.input_tokens as f64 * p.input_per_m / 1e6;
    let cr = acc.cache_read_tokens as f64 * p.input_per_m * p.cache_read_factor / 1e6;
    let cc = acc.cache_creation_tokens as f64 * p.input_per_m * p.cache_create_factor / 1e6;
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

fn record_cost(record: &UsageRecord) -> f64 {
    let pricing = pricing_for(&record.model);
    let acc = ModelAccum {
        input_tokens: record.input_tokens,
        output_tokens: record.output_tokens,
        cache_read_tokens: record.cache_read_tokens,
        cache_creation_tokens: record.cache_creation_tokens,
        provider: record.provider.clone(),
    };
    actual_cost(&acc, &pricing)
}

fn record_no_cache_cost(record: &UsageRecord) -> f64 {
    let pricing = pricing_for(&record.model);
    let acc = ModelAccum {
        input_tokens: record.input_tokens,
        output_tokens: record.output_tokens,
        cache_read_tokens: record.cache_read_tokens,
        cache_creation_tokens: record.cache_creation_tokens,
        provider: record.provider.clone(),
    };
    no_cache_cost(&acc, &pricing)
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
        provider: "Codex".into(),
        agent,
        session_id,
    }
}

fn shorten_model(model: &str) -> String {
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

    // 2. Match cwd against known workspace/worktree paths (most accurate —
    //    worktrees are resolved to their parent workspace by build_workspace_map)
    for (ws_path, agent_name) in ws_map {
        if cwd_path.starts_with(ws_path) {
            return Some(agent_name.clone());
        }
    }

    // 3. Path marker heuristic — only `workspaces/` (NOT `worktrees/`)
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

    // 4. Git repo root — walk cwd ancestors looking for .git dir/file.
    //    Uses the repo directory name as the project label so non-ADK
    //    sessions get a meaningful name instead of the provider fallback.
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

    // 2-4. cwd-based resolution (memoized per scan, including negative misses)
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

/// Drops files last written before `start`. Usage logs are appended to or
/// rewritten whole, so such a file holds no record at or after `start`.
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

// ── Claude Code JSONL parsing ──────────────────────────────────

fn parse_claude(
    path: &Path,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    ws_map: &HashMap<PathBuf, String>,
    cwd_cache: &mut HashMap<String, Option<String>>,
) -> (Vec<UsageRecord>, u64, Option<String>) {
    // Resolve agent from file path first (Claude paths always encode workspace)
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
                // Rare fallback: a non-assistant line containing `"usage"` in text
                // with a non-object `message` field may still carry `cwd`/`sessionId`.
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

        // Fallback: try cwd from records if file path didn't resolve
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
            provider: "Claude".into(),
            agent: agent_name.clone().unwrap_or_else(|| "claude".into()),
            session_id: sid.clone(),
        };

        // Use requestId to deduplicate — last entry wins (cumulative usage)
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

// ── Codex JSONL parsing ────────────────────────────────────────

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
    // Codex token_count snapshots are cumulative within the session.
    // Keep the final in-range total per turn and subtract the previous turn's
    // final total to recover that turn's actual usage.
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
            // Extract agent from session_meta.payload.cwd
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

        // Overwrite the turn's pending total — only the final in-range snapshot matters.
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

// ── Rate limit window ──────────────────────────────────────────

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

pub async fn ratelimit_window_start_pg(pool: &sqlx::PgPool) -> Option<DateTime<Utc>> {
    let row = sqlx::query("SELECT data FROM rate_limit_cache WHERE provider = 'claude' AND profile_id = 'default' LIMIT 1")
        .fetch_optional(pool)
        .await
        .ok()??;
    let data: String = row.get("data");
    parse_ratelimit_window_start_data(&data)
}

// ── Collection entry point ─────────────────────────────────────

fn scan_usage_records(home: &Path, start: DateTime<Utc>, end: DateTime<Utc>) -> Vec<UsageRecord> {
    let claude_files = written_since(find_jsonl(&home.join(".claude").join("projects")), start);
    let codex_files = written_since(find_jsonl(&home.join(".codex").join("sessions")), start);
    let ws_map = build_workspace_map(home);
    let mut cwd_cache: HashMap<String, Option<String>> = HashMap::new();

    let mut all: Vec<UsageRecord> = Vec::new();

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

    // Aggregate by model
    let mut map: HashMap<(String, String), ModelAccum> = HashMap::new();
    for r in records {
        let acc = map
            .entry((r.provider.clone(), r.model.clone()))
            .or_default();
        acc.input_tokens += r.input_tokens;
        acc.output_tokens += r.output_tokens;
        acc.cache_read_tokens += r.cache_read_tokens;
        acc.cache_creation_tokens += r.cache_creation_tokens;
        if acc.provider.is_empty() {
            acc.provider.clone_from(&r.provider);
        }
    }

    // Sort by cost descending
    let mut entries: Vec<_> = map.into_iter().collect();
    entries.sort_by(|a, b| {
        let ca = actual_cost(&a.1, &pricing_for(&a.0.1));
        let cb = actual_cost(&b.1, &pricing_for(&b.0.1));
        cb.partial_cmp(&ca).unwrap_or(cmp::Ordering::Equal)
    });

    let mut models = Vec::new();
    let mut grand_sub = 0.0f64;
    let mut grand_total = 0.0f64;

    for ((provider, model), acc) in &entries {
        let p = pricing_for(model);
        let cost = actual_cost(acc, &p);
        let sub = no_cache_cost(acc, &p);
        grand_sub += sub;
        grand_total += cost;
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
            cost,
            cost_without_cache: sub,
            provider: provider.clone(),
        });
    }

    // Agent shares — per-(agent, provider) for accurate provider-split filtering.
    let mut ap_stats: HashMap<(String, String), AgentAccum> = HashMap::new();
    for r in records {
        let stats = ap_stats
            .entry((r.agent.clone(), r.provider.clone()))
            .or_default();
        stats.tokens += record_total_tokens(r);
        stats.cost += record_cost(r);
        stats.cost_without_cache += record_no_cache_cost(r);
        stats.input_tokens += r.input_tokens;
        stats.cache_read_tokens += r.cache_read_tokens;
        stats.cache_creation_tokens += r.cache_creation_tokens;
    }
    // Collapse to per-agent for the combined receipt
    let mut agent_stats: HashMap<String, AgentAccum> = HashMap::new();
    for ((agent, _prov), stats) in &ap_stats {
        let entry = agent_stats.entry(agent.clone()).or_default();
        entry.tokens += stats.tokens;
        entry.cost += stats.cost;
        entry.cost_without_cache += stats.cost_without_cache;
        entry.input_tokens += stats.input_tokens;
        entry.cache_read_tokens += stats.cache_read_tokens;
        entry.cache_creation_tokens += stats.cache_creation_tokens;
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

    // Provider shares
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
        entry.cost += record_cost(record);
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
        entry.1 += record_cost(record);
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

pub fn collect(start: DateTime<Utc>, end: DateTime<Utc>, period_label: &str) -> ReceiptData {
    let records = scan_usage_records(&dirs::home_dir().unwrap_or_default(), start, end);
    build_receipt_data(&records, start, end, period_label)
}

pub fn collect_token_analytics(
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    period_label: &str,
    period: &str,
) -> TokenAnalyticsData {
    collect_token_analytics_from_home(
        &dirs::home_dir().unwrap_or_default(),
        start,
        end,
        period_label,
        period,
    )
}

fn collect_token_analytics_from_home(
    home: &Path,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    period_label: &str,
    period: &str,
) -> TokenAnalyticsData {
    let end_date = end.with_timezone(&Local).date_naive();
    let heatmap_week_start =
        end_date - Duration::days(end_date.weekday().num_days_from_monday() as i64);
    let heatmap_start_local = heatmap_week_start - Duration::days(12 * 7);
    let heatmap_start = Local
        .from_local_datetime(&heatmap_start_local.and_hms_opt(0, 0, 0).unwrap())
        .single()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| start - Duration::days(84));

    let records = scan_usage_records(home, heatmap_start, end);
    let filtered: Vec<UsageRecord> = records
        .iter()
        .filter(|record| record.timestamp >= start)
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
        heatmap: build_heatmap(&records, end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            let records = scan_usage_records(home.path(), start, end);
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
            r#"{"type":"turn_context","payload":{"model":"gpt-5.4"}}"#,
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
        assert!((claude.cost - 0.000105).abs() < f64::EPSILON);
        assert_eq!(codex.provider, "Codex");
        assert_eq!(codex.display_name, "GPT-5.4");
        assert_eq!((codex.input_tokens, codex.cache_read_tokens), (12, 8));
        assert_eq!(codex.total_tokens, 25);
        assert!((codex.cost - 0.000072).abs() < f64::EPSILON);
        assert!((receipt.total - 0.000177).abs() < f64::EPSILON);
        assert_eq!(fs::read_to_string(qwen).unwrap(), contents);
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

        // 4 Claude files x (500 large non-usage lines + 25 usage lines) ~= 9 MB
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

        // 4 Codex files x (500 large non-matching lines + 25 token_count turns) ~= 9 MB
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
        let records = scan_usage_records(home.path(), start, end);
        let elapsed = t0.elapsed();
        eprintln!(
            "[receipt-bench] scanned {} records in {:.2} ms",
            records.len(),
            elapsed.as_secs_f64() * 1000.0
        );

        assert_eq!(records.len(), 200);
        let total_tokens: u64 = records.iter().map(record_total_tokens).sum();
        // Claude: 100 records * (100+40+20+10) = 17_000
        // Codex:  100 records * ((120-40)+30+40) = 15_000
        assert_eq!(total_tokens, 32_000);
    }

    #[test]
    fn functional_equivalence_claude_and_codex_receipt_and_analytics() {
        let home = tempfile::tempdir().expect("tempdir");

        // Create a real git repo to exercise git-root agent resolution via cwd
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

        // Claude transcript with:
        // - cwd on out-of-range non-assistant line (still resolves agent_name)
        // - sessionId on in-range non-assistant user line with huge payload
        // - large tool_result & progress non-usage lines
        // - duplicate requestId (last entry wins)
        // - <synthetic> model (excluded)
        // - missing model (falls back to "unknown")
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
            // First snapshot for req-dup (should be overwritten by second)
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
            // Final snapshot for req-dup (wins)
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
            // <synthetic> model must be excluded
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
            // Missing model -> "unknown", no requestId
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

        // Codex multi-turn rollout with:
        // - session_meta with unresolved cwd -> falls back to "codex"
        // - out-of-range token_count baseline (sets previous_total)
        // - info: null event (ignored)
        // - turn 1 with two snapshots (only final snapshot matters; delta from baseline)
        // - turn 2 with model switch and delta from turn 1
        // - large non-matching response_item lines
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
                "payload": {"model": "gpt-5.4"}
            })
            .to_string(),
            // Out-of-range baseline before both start (2026-10-08) and 13-week heatmap_start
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
            // Null info should be ignored
            serde_json::json!({
                "type": "event_msg",
                "timestamp": "2026-10-10T10:00:00Z",
                "payload": {"type": "token_count", "info": null}
            })
            .to_string(),
            // Turn 1 intermediate snapshot (overwritten by next)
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
            // Turn 1 final snapshot -> delta from baseline (100, 30, 20) = (100, 30, 30)
            // => uncached input = 70, cache_read = 30, output = 30, total = 130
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
            // Turn 2 flushes turn 1 and switches model
            serde_json::json!({
                "type": "turn_context",
                "payload": {"model": "gpt-5.3-codex"}
            })
            .to_string(),
            // Turn 2 final snapshot -> delta from (200, 60, 50) = (50, 10, 25)
            // => uncached input = 40, cache_read = 10, output = 25, total = 75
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

        let analytics = collect_token_analytics_from_home(home.path(), start, end, "7d", "7d");
        let receipt = &analytics.receipt;

        // Total messages: 2 Claude (req-dup + no-reqid) + 2 Codex turns = 4
        assert_eq!(receipt.stats.total_messages, 4);
        assert_eq!(receipt.stats.total_sessions, 2);
        assert_eq!(analytics.summary.total_messages, 4);
        assert_eq!(analytics.summary.total_sessions, 2);

        // Total tokens:
        // Claude sonnet-4-5: 100 + 40 + 20 + 10 = 170
        // Claude unknown:    30 + 15 = 45
        // Codex gpt-5.4:     70 + 30 + 30 = 130
        // Codex gpt-5.3:     40 + 10 + 25 = 75
        // Grand total = 420
        assert_eq!(analytics.summary.total_tokens, 420);

        // Verify agent shares: "my-project" (215 tokens) and "codex" (205 tokens)
        assert_eq!(receipt.agents.len(), 2);
        let my_proj = receipt
            .agents
            .iter()
            .find(|a| a.agent == "my-project")
            .unwrap();
        let codex_agent = receipt.agents.iter().find(|a| a.agent == "codex").unwrap();
        assert_eq!(my_proj.tokens, 215);
        assert_eq!(codex_agent.tokens, 205);

        // Verify exact costs:
        // sonnet-4-5 ($3/M in, $15/M out, 0.1 cr, 1.25 cc):
        //   (100*3 + 20*0.3 + 10*3.75 + 40*15) / 1e6 = (300 + 6 + 37.5 + 600) / 1e6 = 0.0009435
        // unknown (default $3/M in, $15/M out):
        //   (30*3 + 15*15) / 1e6 = 0.000315
        // gpt-5.4 ($2/M in, $8/M out, 0.5 cr):
        //   (70*2 + 30*1 + 30*8) / 1e6 = (140 + 30 + 240) / 1e6 = 0.000410
        // gpt-5.3-codex ($2/M in, $8/M out, 0.5 cr):
        //   (40*2 + 10*1 + 25*8) / 1e6 = (80 + 10 + 200) / 1e6 = 0.000290
        let expected_total_cost = 0.0009435 + 0.000315 + 0.000410 + 0.000290;
        assert!(
            (receipt.total - expected_total_cost).abs() < 1e-12,
            "got {}, expected {}",
            receipt.total,
            expected_total_cost
        );
        assert!((analytics.summary.total_cost - expected_total_cost).abs() < 1e-12);

        // Verify daily buckets sum to exact total tokens & cost
        let daily_tokens: u64 = analytics.daily.iter().map(|d| d.total_tokens).sum();
        let daily_cost: f64 = analytics.daily.iter().map(|d| d.cost).sum();
        assert_eq!(daily_tokens, 420);
        assert!((daily_cost - expected_total_cost).abs() < 1e-12);
        assert!(analytics.summary.active_days >= 2);
        assert!(analytics.summary.peak_day.is_some());

        // Verify 13-week heatmap has 91 cells and includes our period's tokens
        assert_eq!(analytics.heatmap.len(), 91);
        let heatmap_tokens: u64 = analytics.heatmap.iter().map(|c| c.total_tokens).sum();
        assert!(heatmap_tokens >= 420);
    }

    #[test]
    fn resolve_agent_memoizes_unresolved_cwd_misses_without_rewalking_fs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo_root = dir.path().join("late-git-repo");
        let sub_dir = repo_root.join("nested/deep");
        fs::create_dir_all(&sub_dir).unwrap();
        let sub_str = sub_dir.to_string_lossy().to_string();

        let dummy_file = dir.path().join(".claude/projects/misc/session.jsonl");
        let ws_map: HashMap<PathBuf, String> = HashMap::new();
        let mut cwd_cache: HashMap<String, Option<String>> = HashMap::new();

        // 1. First lookup: no .git exists yet -> miss is cached as None
        let first = resolve_agent(
            &dummy_file,
            Some(&sub_str),
            &ws_map,
            &mut cwd_cache,
            "claude",
        );
        assert_eq!(first, "claude");
        assert_eq!(cwd_cache.get(&sub_str), Some(&None));

        // 2. Create .git on disk AFTER the miss was cached.
        //    If resolve_agent re-walked the filesystem, it would now return "late-git-repo".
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

        // 3. A fresh cache DOES walk the filesystem and finds "late-git-repo"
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

        // 4. Repeated unresolved cwd lines across a Claude file populate exactly one cache entry
        let unresolved_file = dir.path().join("repeated_cwd.jsonl");
        let mut lines = String::new();
        for _ in 0..50 {
            lines.push_str(&format!(
                r#"{{"type":"user","timestamp":"2026-10-10T00:00:00Z","cwd":"{sub_str}"}}"#
            ));
            lines.push('\n');
        }
        lines.push_str(&format!(
            r#"{{"type":"assistant","timestamp":"2026-10-10T00:01:00Z","cwd":"{sub_str}","sessionId":"s-memo","message":{{"model":"claude-sonnet-4-5","usage":{{"input_tokens":10,"output_tokens":5}}}}}}"#
        ));
        lines.push('\n');
        fs::write(&unresolved_file, lines).unwrap();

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

        // Claude file in encoded workspace path (agent resolved immediately from path)
        let claude_dir = dir.path().join(".claude/projects/-tmp-workspaces-alpha");
        fs::create_dir_all(&claude_dir).unwrap();
        let claude_file = claude_dir.join("session.jsonl");
        let claude_content = [
            // Malformed line without usage/cwd/sessionId — skipped by byte pre-filter
            format!("{{malformed-claude-line-{big}"),
            // Valid non-usage line that sets sessionId
            r#"{"type":"user","timestamp":"2026-10-10T00:00:00Z","sessionId":"s-guard"}"#
                .to_string(),
            // Large non-usage line after both agent_name and sid are known — skipped
            format!(
                r#"{{"type":"progress","timestamp":"2026-10-10T00:00:01Z","payload":"{big}"}}"#
            ),
            // Malformed line that mentions "usage" — deserialize fails gracefully
            r#"{"type":"assistant","usage":BROKEN}"#.to_string(),
            // Valid assistant usage line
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

        // Codex file with malformed non-matching lines and huge non-matching events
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
}
