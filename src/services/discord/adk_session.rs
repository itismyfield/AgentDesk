use crate::services::provider::ProviderRuntimeExt;
use std::path::Path;
use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::SharedData;
use crate::services::observability::turn_lifecycle::{
    ContextCompactionDetails, TurnEvent, TurnLifecycleEmit, emit_turn_lifecycle,
    provider_session_fingerprint,
};
use crate::services::provider::ProviderKind;

const SESSION_INFO_MAX_CHARS: usize = 60;
pub(super) const CONTEXT_COMPACTION_PRESERVED_SECTIONS: [&str; 5] =
    ["Goal", "Progress", "Decisions", "Files", "Next"];

/// Parse `DISPATCH:<uuid> - <title>` format and return the dispatch_id (uuid part).
pub fn parse_dispatch_id(text: &str) -> Option<String> {
    // Search each line for "DISPATCH:" prefix (the message may have a
    // decorative header line like "── implementation dispatch ──" before it).
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("DISPATCH:") {
            let rest = rest.trim();
            let id = rest.split_whitespace().next().unwrap_or(rest).trim();
            if !id.is_empty() {
                return Some(id.to_string());
            }
        }
    }
    None
}

/// #222: Look up a pending implementation/rework dispatch for a thread channel
/// via the ADK API. Used as fallback when parse_dispatch_id fails (unified threads
/// where user_text doesn't contain DISPATCH: prefix).
pub async fn lookup_pending_dispatch_for_thread(
    _api_port: u16,
    thread_channel_id: u64,
) -> Option<String> {
    let body = super::internal_api::lookup_pending_dispatch_for_thread(thread_channel_id)
        .await
        .ok()?;
    body.get("dispatch_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

pub fn parse_thread_channel_id_from_name(channel_name: &str) -> Option<u64> {
    let pos = channel_name.rfind("-t")?;
    let suffix = &channel_name[pos + 2..];
    if suffix.len() < 15 || !suffix.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u64>().ok()
}

pub async fn build_adk_session_key(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    // #4658: when set (scheduled-snapshot turns), the key is derived from this
    // label instead of the channel name, so the reserved turn gets a distinct
    // `sessions.session_key` and never overwrites the channel's live session row
    // (AC-2; independent of the #4634 session_key collision class).
    session_basis_override: Option<&str>,
) -> Option<String> {
    let channel_name = if session_basis_override.is_some() {
        // Override short-circuits the channel-name lookup entirely, so a
        // snapshot turn never needs (and never touches) the channel's session.
        None
    } else {
        let from_memory = {
            let data = shared.core.lock().await;
            data.sessions
                .get(&channel_id)
                .and_then(|s| s.channel_name.as_ref())
                .cloned()
        };
        from_memory.or_else(|| registered_channel_fallback_name(channel_id, provider))
    };
    let basis = resolve_session_key_basis(session_basis_override, channel_name.as_deref())?;
    let tmux_name = provider.build_tmux_session_name(&basis);

    let preferred = build_namespaced_session_key(&shared.token_hash, provider, &tmux_name);
    if session_basis_override.is_some() {
        return Some(preferred);
    }
    super::session_locator::channel_key(shared, provider, channel_id.get(), preferred).await
}

/// [`build_adk_session_key`] for a turn; a channel with no name takes the key of its row returning
/// to tmux, so the queue gate and the turn judge the same row.
pub async fn turn_session_key(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    match build_adk_session_key(shared, channel_id, provider, None).await {
        Some(key) => Some(key),
        None => {
            let returning = super::host_defer_gate::returning_session_key;
            returning(shared, provider, channel_id.get()).await
        }
    }
}

/// #4658 session-isolation guard: choose the session-key basis. When a
/// scheduled-snapshot override is present it always wins over the channel name,
/// so the derived `sessions.session_key` can never collide with the channel's
/// live session (AC-2). Returns `None` only when neither source is available.
pub(in crate::services::discord) fn resolve_session_key_basis(
    session_basis_override: Option<&str>,
    channel_name: Option<&str>,
) -> Option<String> {
    match session_basis_override {
        Some(override_basis) => Some(override_basis.to_string()),
        None => channel_name.map(str::to_string),
    }
}

pub fn registered_channel_fallback_name(
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    super::settings::list_registered_channel_bindings()
        .into_iter()
        .find(|binding| {
            binding.channel_id == channel_id.get() && binding.owner_provider == *provider
        })
        .and_then(|binding| binding.fallback_name)
}

pub fn build_namespaced_session_key(
    token_hash: &str,
    provider: &ProviderKind,
    tmux_name: &str,
) -> String {
    let hostname = crate::services::platform::session_host_label();
    format!(
        "{}/{}/{}:{}",
        provider.as_str(),
        token_hash,
        hostname,
        tmux_name
    )
}

pub fn build_legacy_session_key(tmux_name: &str) -> String {
    let hostname = crate::services::platform::session_host_label();
    format!("{}:{}", hostname, tmux_name)
}

pub(in crate::services::discord) fn build_session_key_candidates(
    token_hash: &str,
    provider: &ProviderKind,
    tmux_name: &str,
) -> [String; 2] {
    [
        build_namespaced_session_key(token_hash, provider, tmux_name),
        build_legacy_session_key(tmux_name),
    ]
}

pub fn legacy_session_key_from_namespaced(session_key: &str) -> Option<String> {
    let mut parts = session_key.splitn(3, '/');
    let _provider = parts.next()?;
    let _token_hash = parts.next()?;
    let legacy = parts.next()?.trim();
    if legacy.is_empty() {
        return None;
    }
    Some(legacy.to_string())
}

pub fn derive_adk_session_info(
    user_text: Option<&str>,
    channel_name: Option<&str>,
    current_path: Option<&str>,
) -> String {
    if let Some(text) = user_text.and_then(normalize_user_task_summary) {
        return text;
    }

    let base = current_path.and_then(path_label).or_else(|| {
        channel_name
            .and_then(clean_nonempty)
            .map(trim_channel_suffix)
            .map(str::to_string)
    });
    let action = user_text.and_then(infer_generic_task_action);

    if let Some(base) = base {
        return describe_task(&base, action);
    }

    if let Some(action) = action {
        return format!("AgentDesk {} 작업 진행 중", action);
    }

    if let Some(channel) = channel_name.and_then(clean_nonempty) {
        return format!("{} 작업 진행 중", trim_channel_suffix(channel));
    }

    if let Some(label) = current_path.and_then(path_label) {
        return format!("{} 작업 진행 중", label);
    }

    "AgentDesk 작업 진행 중".to_string()
}

/// Persist the origin classification at turn start. Every started turn overwrites
/// the previous marker, so an ordinary interactive turn can never inherit a
/// dispatched-origin marker from an older turn.
pub async fn record_turn_start_origin(
    shared: &SharedData,
    session_key: Option<&str>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    turn_nonce: Option<&str>,
    dispatched_origin: bool,
) {
    let (Some(session_key), Some(turn_nonce)) =
        (session_key, turn_nonce.filter(|value| !value.is_empty()))
    else {
        return;
    };
    if super::session_locator::origin_deferred(shared, provider, channel_id.get(), session_key)
        .await
    {
        return;
    }
    let body = crate::services::dispatched_sessions::HookSessionBody {
        session_key: session_key.to_string(),
        instance_id: None,
        agent_id: None,
        status: Some(crate::db::session_status::TURN_ACTIVE.to_string()),
        provider: Some(provider.as_str().to_string()),
        session_info: None,
        name: None,
        model: None,
        tokens: None,
        cwd: None,
        dispatch_id: None,
        thread_channel_id: None,
        claude_session_id: None,
        session_id: None,
        channel_id: Some(channel_id.get().to_string()),
        identity_kind: None,
        parent_channel_id: super::session_runtime::known_thread_parent(channel_id)
            .map(|id| id.to_string()),
        discord_token_hash: None,
        turn_start_nonce: Some(turn_nonce.to_string()),
        dispatched_origin: Some(dispatched_origin),
    };
    if let Err(err) = super::internal_api::hook_session(body).await {
        tracing::warn!(channel_id = channel_id.get(), error = %err, "failed to persist turn-start origin marker");
    }
}

pub use super::session_status_hook::post_legacy as post_adk_session_status;
pub use super::session_status_hook::{
    TurnTerminalStatus, post_turn_terminal as post_adk_turn_terminal_status,
};

/// Delete a session row from the DB by session_key.
/// Used to clean up thread sessions after dispatch completion.
pub async fn delete_adk_session(session_key: &str, _api_port: u16) {
    if let Err(err) = super::internal_api::delete_session(session_key).await {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::warn!("  [{ts}] ⚠ ADK session DELETE failed: {err}");
    }

    if let Some(legacy_key) = legacy_session_key_from_namespaced(session_key) {
        let _ = super::internal_api::delete_session(&legacy_key).await;
    }
}

#[path = "adk_session_selector.rs"]
mod selector;
pub use selector::{
    clear_provider_session_id, clear_provider_session_id_pg, save_provider_session_id,
};

pub fn context_usage_percent(tokens: u64, context_window: u64) -> u64 {
    if context_window == 0 {
        return 0;
    }
    let percent = ((u128::from(tokens) * 100) / u128::from(context_window)) as u64;
    percent.min(100)
}

pub(super) fn context_compaction_details(
    before_pct: u64,
    after_pct: Option<u64>,
) -> ContextCompactionDetails {
    ContextCompactionDetails {
        before_pct,
        after_pct,
        preserved_sections: CONTEXT_COMPACTION_PRESERVED_SECTIONS
            .iter()
            .map(|section| (*section).to_string())
            .collect(),
    }
}

pub(super) async fn emit_context_compacted_lifecycle_for_inflight(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    before_pct: u64,
    after_pct: Option<u64>,
) -> bool {
    let Some(pool) = shared.pg_pool.as_ref() else {
        return false;
    };
    let Some(inflight) = super::inflight::load_inflight_state(provider, channel_id.get()) else {
        return false;
    };
    if inflight.rebind_origin || inflight.user_msg_id == 0 {
        return false;
    }

    let turn_id = format!("discord:{}:{}", channel_id.get(), inflight.user_msg_id);
    let mut emit = TurnLifecycleEmit::new(
        turn_id.clone(),
        channel_id.get().to_string(),
        TurnEvent::ContextCompacted(context_compaction_details(before_pct, after_pct)),
        "automatic context compaction completed",
    );
    if let Some(session_key) = inflight
        .session_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        emit = emit.session_key(session_key.to_string());
    }
    if let Some(dispatch_id) = inflight
        .dispatch_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        emit = emit.dispatch_id(dispatch_id.to_string());
    }

    match emit_turn_lifecycle(pool, emit).await {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(
                "failed to emit context compacted lifecycle event for turn {}: {error}",
                turn_id
            );
            false
        }
    }
}

/// Fetch the stored executable provider session selector from DB for a given session_key.
/// Prefer the server-resolved `session_id` field: it may distrust a stale
/// legacy `claude_session_id` when the raw provider selector points at the
/// growing transcript. Legacy fields remain fallbacks for older endpoints.
pub async fn fetch_provider_session_id(
    session_key: &str,
    provider: &ProviderKind,
    api_port: u16,
) -> Option<String> {
    if let Some(found) = fetch_provider_session_id_once(session_key, provider, api_port).await {
        return Some(found);
    }

    let Some(legacy_key) = legacy_session_key_from_namespaced(session_key) else {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] [session-restore] no provider session selector for key={} provider={} legacy_key_present=false",
            session_key,
            provider.as_str()
        );
        return None;
    };

    let restored = fetch_provider_session_id_once(&legacy_key, provider, api_port).await;
    if restored.is_none() {
        let ts = chrono::Local::now().format("%H:%M:%S");
        tracing::info!(
            "  [{ts}] [session-restore] no provider session selector for key={} provider={} legacy_key_present=true",
            session_key,
            provider.as_str()
        );
    }
    restored
}

async fn fetch_provider_session_id_once(
    session_key: &str,
    provider: &ProviderKind,
    _api_port: u16,
) -> Option<String> {
    let json = match super::internal_api::get_provider_session_id(
        session_key,
        Some(provider.as_str()),
    )
    .await
    {
        Ok(json) => json,
        Err(error) => {
            let ts = chrono::Local::now().format("%H:%M:%S");
            tracing::warn!(
                "  [{ts}] ⚠ [session-restore] provider session lookup failed: key={} provider={} error={}",
                session_key,
                provider.as_str(),
                error
            );
            return None;
        }
    };
    // #107: Filter empty strings — a stale clear path may have stored ""
    // instead of NULL; treat it as no session ID.
    // Also try session_id field as fallback for provider-agnostic lookup.
    // #4091: GET /claude-session-id resolves `session_id` after freshness
    // checking `claude_session_id` against `raw_provider_session_id`. Trust that
    // selected field first so a frozen transient Claude transcript cannot shadow
    // the still-growing raw provider session.
    let selector = json
        .get("session_id")
        .and_then(|v| v.as_str())
        .or_else(|| json.get("claude_session_id").and_then(|v| v.as_str()))
        .or_else(|| json.get("raw_provider_session_id").and_then(|v| v.as_str()))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let ts = chrono::Local::now().format("%H:%M:%S");
    if let Some(ref selector) = selector {
        tracing::info!(
            "  [{ts}] [session-restore] provider session selector found: key={} provider={} selector_fp={}",
            session_key,
            provider.as_str(),
            provider_session_fingerprint(selector)
        );
    } else {
        let has_claude_selector = json
            .get("claude_session_id")
            .and_then(|v| v.as_str())
            .map(|value| !value.is_empty())
            .unwrap_or(false);
        let has_raw_session_id = json
            .get("session_id")
            .and_then(|v| v.as_str())
            .map(|value| !value.is_empty())
            .unwrap_or(false);
        let has_raw_provider_session_id = json
            .get("raw_provider_session_id")
            .and_then(|v| v.as_str())
            .map(|value| !value.is_empty())
            .unwrap_or(false);
        tracing::info!(
            "  [{ts}] [session-restore] provider session lookup returned no usable selector: key={} provider={} has_claude_selector={} has_session_id={} has_raw_provider_session_id={}",
            session_key,
            provider.as_str(),
            has_claude_selector,
            has_raw_session_id,
            has_raw_provider_session_id
        );
    }
    selector
}

fn normalize_user_task_summary(input: &str) -> Option<String> {
    let first_line = input
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("```"))?;

    let collapsed = collapse_whitespace(trim_leading_marker(
        first_line.replace('`', " ").replace("```", " ").trim(),
    ));

    if collapsed.is_empty()
        || looks_like_raw_command_or_path(&collapsed)
        || looks_like_generic_user_ack(&collapsed)
    {
        return None;
    }

    Some(truncate_chars(&collapsed, SESSION_INFO_MAX_CHARS))
}

fn trim_leading_marker(input: &str) -> &str {
    let mut text = input.trim();
    loop {
        let trimmed = text.trim_start_matches(['-', '*', '#', '>', ' ']);
        if trimmed != text {
            text = trimmed.trim_start();
            continue;
        }

        let bytes = text.as_bytes();
        let mut idx = 0;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx > 0 && idx < bytes.len() && (bytes[idx] == b'.' || bytes[idx] == b')') {
            text = text[idx + 1..].trim_start();
            continue;
        }

        break;
    }
    text.trim()
}

fn looks_like_raw_command_or_path(text: &str) -> bool {
    let lower = text.to_lowercase();
    let command_prefixes = [
        "/",
        "~/",
        "./",
        "cd ",
        "git ",
        "cargo ",
        "npm ",
        "pnpm ",
        "yarn ",
        "sed ",
        "cat ",
        "rg ",
        "ls ",
        "find ",
        "curl ",
        "python ",
        "python3 ",
        "bash ",
        "zsh ",
        "sh ",
        "launchctl ",
        "tmux ",
        "agentdesk ",
        "agentdesk ",
    ];

    command_prefixes
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn looks_like_generic_user_ack(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    let char_count = lower.chars().count();
    let exact_matches = [
        "ㅇㅇ",
        "ㅇㅋ",
        "ㄱㄱ",
        "고고",
        "ok",
        "okay",
        "yes",
        "응",
        "그래",
        "좋아",
        "알겠어",
        "알겠음",
        "됐다",
        "됐어",
        "진행해",
        "계속해",
        "맞춰줘",
        "고쳐줘",
        "고쳐",
        "해줘",
        "해봐",
        "봐줘",
        "검증해",
        "테스트해",
        "배포해",
        "재시작해",
        "확인해",
    ];

    if exact_matches.contains(&lower.as_str()) {
        return true;
    }

    char_count <= 8
        && (lower.ends_with("해줘")
            || lower.ends_with("해봐")
            || lower.ends_with("해")
            || lower.ends_with("봐줘"))
}

fn infer_generic_task_action(input: &str) -> Option<&'static str> {
    let lower = input.trim().to_lowercase();

    if lower.is_empty() {
        return None;
    }

    if ["검증", "테스트", "스모크", "확인", "체크"]
        .iter()
        .any(|keyword| lower.contains(keyword))
    {
        return Some("검증");
    }
    if ["배포", "릴리즈", "설치", "promote"]
        .iter()
        .any(|keyword| lower.contains(keyword))
    {
        return Some("배포");
    }
    if ["재시작", "restart", "kickstart"]
        .iter()
        .any(|keyword| lower.contains(keyword))
    {
        return Some("재시작");
    }
    if ["고쳐", "수정", "맞춰", "개선", "다듬", "정리"]
        .iter()
        .any(|keyword| lower.contains(keyword))
    {
        return Some("개선");
    }
    if ["구현", "추가", "만들", "작성"]
        .iter()
        .any(|keyword| lower.contains(keyword))
    {
        return Some("구현");
    }

    None
}

fn describe_task(base: &str, action: Option<&str>) -> String {
    match action {
        Some(action) => format!("{} {} 작업 진행 중", base, action),
        None => format!("{} 작업 진행 중", base),
    }
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let char_count = input.chars().count();
    if char_count <= max_chars {
        return input.to_string();
    }

    if max_chars <= 1 {
        return "…".to_string();
    }

    input.chars().take(max_chars - 1).collect::<String>() + "…"
}

fn trim_channel_suffix(input: &str) -> &str {
    input
        .strip_suffix("-cc")
        .or_else(|| input.strip_suffix("-cdx"))
        .or_else(|| input.strip_suffix("-ag"))
        .unwrap_or(input)
}

fn path_label(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }

    Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(clean_nonempty)
        .map(|name| name.to_string())
}

fn clean_nonempty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[cfg(test)]
mod session_key_basis_tests {
    use super::{
        build_namespaced_session_key, derive_adk_session_info, resolve_session_key_basis,
        trim_channel_suffix,
    };
    use crate::services::provider::ProviderKind;

    #[test]
    fn antigravity_channel_suffix_is_trimmed_from_the_task_label() {
        assert_eq!(trim_channel_suffix("my-agent-ag"), "my-agent");
        assert_eq!(trim_channel_suffix("my-ag-agent"), "my-ag-agent");
        assert_eq!(
            derive_adk_session_info(None, Some("my-agent-ag"), None),
            "my-agent 작업 진행 중"
        );
    }

    // #4658 session-isolation guard. Mutation proof: make
    // `resolve_session_key_basis` ignore the override (always return the channel
    // name) and both the override-wins and non-collision assertions below fail.
    #[test]
    fn snapshot_override_wins_over_channel_name() {
        let basis = resolve_session_key_basis(Some("scheduled:smsg_abc"), Some("general"));
        assert_eq!(basis.as_deref(), Some("scheduled:smsg_abc"));
        // Falls back to the channel name only when no override is present.
        assert_eq!(
            resolve_session_key_basis(None, Some("general")).as_deref(),
            Some("general")
        );
        assert_eq!(resolve_session_key_basis(None, None), None);
    }

    #[test]
    fn snapshot_session_key_never_collides_with_channel_session_key() {
        let provider = ProviderKind::Claude;
        let token_hash = "tok";
        let channel_name = "team-backend";

        let channel_basis =
            resolve_session_key_basis(None, Some(channel_name)).expect("channel basis");
        let snapshot_basis =
            resolve_session_key_basis(Some("scheduled:smsg_abc"), Some(channel_name))
                .expect("snapshot basis");

        let channel_key = build_namespaced_session_key(
            token_hash,
            &provider,
            &provider.build_tmux_session_name(&channel_basis),
        );
        let snapshot_key = build_namespaced_session_key(
            token_hash,
            &provider,
            &provider.build_tmux_session_name(&snapshot_basis),
        );
        assert_ne!(
            channel_key, snapshot_key,
            "a snapshot turn must derive a session_key distinct from the channel's live session"
        );
    }
}

#[cfg(test)]
mod parse_dispatch_id_tests {
    use super::parse_dispatch_id;

    #[test]
    fn parse_dispatch_id_strips_profile_label() {
        let result = parse_dispatch_id(
            "DISPATCH:550e8400-e29b-41d4-a716-446655440000 [review] - #2762 Review",
        );
        assert_eq!(
            result,
            Some("550e8400-e29b-41d4-a716-446655440000".to_string())
        );
    }
}

#[cfg(test)]
mod context_usage_tests {
    use super::context_usage_percent;

    #[test]
    fn context_usage_percent_is_bounded_to_window() {
        assert_eq!(context_usage_percent(850, 1_000), 85);
        assert_eq!(context_usage_percent(1_780, 1_000), 100);
        assert_eq!(context_usage_percent(1, 0), 0);
    }
}

#[cfg(test)]
mod compact_threshold_tests {
    use super::ContextThresholds;
    use crate::services::provider::ProviderKind;

    /// A configured `context_compact_percent_claude` value must remain distinct
    /// from the generic and Codex percentages.
    #[test]
    fn compact_pct_for_claude_uses_claude_specific_override() {
        let thresholds = ContextThresholds {
            compact_pct: 80,
            compact_pct_codex: 100,
            compact_pct_claude: 60,
            compact_lower_bound_tokens: 300_000,
            context_window: 1_000_000,
        };
        // Claude takes its own override, distinct from the generic value.
        assert_eq!(thresholds.compact_pct_for(&ProviderKind::Claude), 60);
        // Codex still uses its own override.
        assert_eq!(thresholds.compact_pct_for(&ProviderKind::Codex), 100);
        // Other providers fall back to the generic value.
        assert_eq!(thresholds.compact_pct_for(&ProviderKind::Antigravity), 80);
        // The launch path turns this percentage into an absolute safe window.
        assert!(thresholds.compact_pct_for(&ProviderKind::Claude) > 0);
    }

    /// Rows come straight from `kv_meta`; an unreadable kv layer still resolves from YAML
    /// and the defaults, and each outage is reported once rather than on every turn.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn context_thresholds_read_kv_rows_and_report_each_outage_once() {
        use std::sync::atomic::AtomicBool;
        let db = crate::dispatch::test_support::DispatchPostgresTestDb::create(
            "agentdesk_context_thresholds",
            "context thresholds",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        for (key, value) in [
            ("context_compact_percent", "70"),
            ("context_compact_percent_claude", "bad"),
            ("context_compact_lower_bound_tokens", "200000"),
        ] {
            sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2)")
                .bind(key)
                .bind(value)
                .execute(&pool)
                .await
                .expect("seed context threshold rows");
        }
        let values = |t: &ContextThresholds| {
            let lower = t.compact_lower_bound_tokens;
            (
                t.compact_pct,
                t.compact_pct_codex,
                t.compact_pct_claude,
                lower,
            )
        };
        let read = super::fetch_context_thresholds(Some(&pool)).await;
        assert_eq!(values(&read), (70, 100, 70, 200_000));

        pool.close().await;
        let closed = super::load_context_threshold_rows(Some(&pool)).await;
        assert!(closed.is_err());
        let mut yaml = crate::config::Config::default();
        yaml.runtime.context_compact_percent_codex = Some(90);
        let failing = AtomicBool::new(false);
        let turns: Vec<_> = (0..3)
            .map(|_| super::resolve_context_thresholds(&closed, Some(&yaml), &failing))
            .collect();
        assert_eq!(values(&turns[2].0), (60, 90, 60, 300_000));
        let (failed, message) = turns[0]
            .1
            .clone()
            .expect("the first failed read is reported");
        assert!(failed && message.contains("context_compact_percent_codex=90 (Yaml)"));
        assert!(
            message.contains("context_compact_percent=60 (Default)"),
            "{message}"
        );
        assert!(turns[1].1.is_none() && turns[2].1.is_none());
        let recovered = super::resolve_context_thresholds(&Ok(Default::default()), None, &failing);
        assert_eq!(recovered.1.map(|(failed, _)| failed), Some(false));
        assert!(super::load_context_threshold_rows(None).await.is_err());
        db.drop().await;
    }

    /// When only the generic threshold is configured, Claude inherits it.
    #[test]
    fn compact_pct_for_claude_falls_back_to_generic() {
        let thresholds = ContextThresholds {
            compact_pct: 55,
            compact_pct_codex: 100,
            compact_pct_claude: 55,
            compact_lower_bound_tokens: 300_000,
            context_window: 1_000_000,
        };
        assert_eq!(thresholds.compact_pct_for(&ProviderKind::Claude), 55);
    }
}

/// Context window management thresholds, resolved through the settings key table.
/// Provider-specific overrides: `context_compact_percent_codex`, `context_compact_percent_claude`.
pub struct ContextThresholds {
    pub compact_pct: u64,
    pub compact_pct_codex: u64,
    /// Falls back to `compact_pct` when no Claude-specific value is set.
    pub compact_pct_claude: u64,
    /// Provider-neutral minimum occupancy before compacting. Claude applies it
    /// to its model-aware context window.
    pub compact_lower_bound_tokens: u64,
    pub context_window: u64,
}

impl ContextThresholds {
    /// Get compact percent for a specific provider.
    pub fn compact_pct_for(&self, provider: &crate::services::provider::ProviderKind) -> u64 {
        match provider {
            crate::services::provider::ProviderKind::Codex => self.compact_pct_codex,
            crate::services::provider::ProviderKind::Claude => self.compact_pct_claude,
            _ => self.compact_pct,
        }
    }
}

const CONTEXT_THRESHOLD_KEYS: [&crate::services::settings::RowSetting; 4] = [
    &crate::services::settings::CONTEXT_COMPACT_PERCENT,
    &crate::services::settings::CONTEXT_COMPACT_PERCENT_CODEX,
    &crate::services::settings::CONTEXT_COMPACT_PERCENT_CLAUDE,
    &crate::services::settings::CONTEXT_COMPACT_LOWER_BOUND_TOKENS,
];

const CONTEXT_KV_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether the last context-threshold kv read failed, so the warning fires once per outage.
static CONTEXT_KV_READ_FAILING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Context thresholds from the `kv_meta` rows, else the live YAML snapshot, else the defaults.
/// An unreadable kv layer never blocks the turn; it is logged with the fallback sources.
pub async fn fetch_context_thresholds(pg_pool: Option<&sqlx::PgPool>) -> ContextThresholds {
    let read = load_context_threshold_rows(pg_pool).await;
    let live = crate::config_live_reload::current();
    let (thresholds, notice) =
        resolve_context_thresholds(&read, live.as_deref(), &CONTEXT_KV_READ_FAILING);
    match notice {
        Some((true, message)) => tracing::warn!("{message}"),
        Some((false, message)) => tracing::info!("{message}"),
        None => {}
    }
    thresholds
}

type ContextRows = std::collections::HashMap<String, String>;

/// The thresholds plus a `(failing, message)` notice when the kv read state just changed.
fn resolve_context_thresholds(
    read: &Result<ContextRows, String>,
    yaml: Option<&crate::config::Config>,
    failing: &std::sync::atomic::AtomicBool,
) -> (ContextThresholds, Option<(bool, String)>) {
    let empty = ContextRows::new();
    let rows = read.as_ref().unwrap_or(&empty);
    let resolved =
        CONTEXT_THRESHOLD_KEYS.map(|key| crate::services::settings::resolve_row(key, rows, yaml));
    let changed =
        failing.swap(read.is_err(), std::sync::atomic::Ordering::Relaxed) != read.is_err();
    let notice = changed.then(|| {
        let sources = CONTEXT_THRESHOLD_KEYS
            .iter()
            .zip(&resolved)
            .map(|(key, setting)| {
                format!("{}={} ({:?})", key.kv_key(), setting.value, setting.source)
            })
            .collect::<Vec<_>>()
            .join(", ");
        match read {
            Err(error) => (
                true,
                format!(
                    "context thresholds: kv_meta unreadable ({error}); falling back to {sources}"
                ),
            ),
            Ok(_) => (
                false,
                format!("context thresholds: kv_meta readable again: {sources}"),
            ),
        }
    });
    let [
        compact_pct,
        compact_pct_codex,
        compact_pct_claude,
        compact_lower_bound_tokens,
    ] = resolved.map(|setting| setting.value);
    let thresholds = ContextThresholds {
        compact_pct,
        compact_pct_codex,
        compact_pct_claude,
        compact_lower_bound_tokens,
        context_window: 1_000_000,
    };
    (thresholds, notice)
}

async fn load_context_threshold_rows(
    pg_pool: Option<&sqlx::PgPool>,
) -> Result<ContextRows, String> {
    let pool = pg_pool.ok_or_else(|| "no postgres pool".to_string())?;
    let keys: Vec<&str> = CONTEXT_THRESHOLD_KEYS
        .iter()
        .flat_map(|key| key.row_keys())
        .collect();
    let query = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT key, value FROM kv_meta WHERE key = ANY($1)",
    )
    .bind(keys)
    .fetch_all(pool);
    let rows = tokio::time::timeout(CONTEXT_KV_READ_TIMEOUT, query)
        .await
        .map_err(|_| format!("timed out after {CONTEXT_KV_READ_TIMEOUT:?}"))?
        .map_err(|error| error.to_string())?;
    Ok(rows
        .into_iter()
        .filter_map(|(key, value)| Some((key, value?)))
        .collect())
}

/// #2849 + #3262: at a watcher-completed turn boundary (pane idle), backfill the
/// exact final context usage onto the status panel AND — for Claude only — inject
/// `/compact` if live usage just crossed the configured
/// `context_compact_percent_claude` threshold.
///
/// Extracted from the tmux_watcher completion path so the trigger rides the same
/// turn-idle signal the panel backfill already uses (exact usage, resolvable
/// window). Degrades safely: no exact usage, a `0` window, or a non-Claude
/// provider simply skips. The compact injection itself is once-per-fill-cycle and
/// pane-ready-gated inside `claude_compact_trigger` / `send_followup_prompt`.
pub(super) async fn backfill_completed_panel_usage_and_maybe_inject_compact(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    state: &crate::services::session_backend::StreamLineState,
    provider: &ProviderKind,
    tmux_session_name: &str,
) {
    // One usage signal feeds both the panel Context line and the Claude `/compact`
    // trigger, so it is computed once for every turn completion.
    let usage = crate::db::turns::TurnTokenUsage {
        input_tokens: state.accum_input_tokens,
        cache_create_tokens: state.accum_cache_create_tokens,
        cache_read_tokens: state.accum_cache_read_tokens,
        output_tokens: state.accum_output_tokens,
    };
    let occupied = usage.context_occupancy_input_tokens();
    // A Claude pane's real window belongs to its launch-time provenance, not
    // today's live config. A mutable TUI can only ever prove the conservative
    // launch-bound maximum, so the trigger uses that bound while panel display
    // keeps the provider's model-derived window.
    let claude_trigger_window = matches!(provider, ProviderKind::Claude)
        .then(|| {
            crate::services::claude_compact_context::context_window_for_turn(
                tmux_session_name,
                state.last_model.as_deref(),
            )
        })
        .flatten();
    let compact_window_source = claude_trigger_window
        .map(|_| crate::services::claude_compact_trigger::CompactWindowSource::FallbackMax);
    let context_window = provider.resolve_context_window(state.last_model.as_deref());
    let ctx_cfg = fetch_context_thresholds(shared.pg_pool.as_ref()).await;
    let compact_pct = ctx_cfg.compact_pct_for(provider);

    // The panel Context line needs real usage; this guard must not gate the compact
    // trigger below, whose re-arm signal is a post-compact drop to ~0 usage.
    if occupied != 0 && context_window != 0 {
        shared.ui.placeholder_live_events.set_context_panel_usage(
            channel_id,
            state.last_session_id.as_deref(),
            usage.input_tokens,
            usage.cache_create_tokens,
            usage.cache_read_tokens,
            context_window,
            compact_pct,
        );
    }

    // The token trigger runs even when `occupied == 0`: a post-compact usage
    // reset is the observable re-arm signal handled inside the trigger.
    // Launch-bound panes use the conservative maximum-window threshold; missing
    // provenance/model remains a no-op. Idempotency is keyed on observable USAGE
    // occupancy (`occupied`), never on a cosmetic `auto_compacted` string
    // heuristic.
    if matches!(provider, ProviderKind::Claude)
        && let Some(turn_identity) =
            super::ManagedCompactTurnIdentity::capture_live(channel_id.get(), tmux_session_name)
    {
        match compact_window_source {
            Some(window_source) => {
                crate::services::claude_compact_trigger::maybe_inject_compact_with_source(
                    turn_identity,
                    provider,
                    occupied,
                    claude_trigger_window,
                    compact_pct,
                    ctx_cfg.compact_lower_bound_tokens,
                    window_source,
                );
            }
            None => crate::services::claude_compact_trigger::maybe_inject_compact(
                turn_identity,
                provider,
                occupied,
                None,
                compact_pct,
                ctx_cfg.compact_lower_bound_tokens,
            ),
        }
    }
}

#[cfg(test)]
#[path = "adk_session/host_label_tests.rs"]
mod host_label_tests;
