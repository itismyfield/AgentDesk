use std::path::Path;
use std::sync::Arc;

use poise::serenity_prelude as serenity;

use super::SharedData;
use crate::services::observability::turn_lifecycle::provider_session_fingerprint;
use crate::services::provider::{ProviderKind, ProviderRuntimeExt};

const SESSION_INFO_MAX_CHARS: usize = 60;

pub fn parse_thread_channel_id_from_name(channel_name: &str) -> Option<u64> {
    super::session_canonical_identity::thread_channel_id(channel_name)
}

pub async fn build_adk_session_key(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
    session_basis_override: Option<&str>,
) -> Option<String> {
    let channel_name = if session_basis_override.is_some() {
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

pub async fn turn_session_key(
    shared: &Arc<SharedData>,
    channel_id: serenity::ChannelId,
    provider: &ProviderKind,
) -> Option<String> {
    build_adk_session_key(shared, channel_id, provider, None).await
}

pub(in crate::services::discord) fn resolve_session_key_basis(
    session_basis_override: Option<&str>,
    channel_name: Option<&str>,
) -> Option<String> {
    session_basis_override.or(channel_name).map(str::to_owned)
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
    crate::db::dispatched_sessions::hosted_execution::derive::build_namespaced_session_key(
        token_hash,
        provider,
        &crate::services::platform::session_host_label(),
        tmux_name,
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
    clean_nonempty(session_key.splitn(3, '/').nth(2)?).map(str::to_owned)
}

pub fn derive_adk_session_info(
    user_text: Option<&str>,
    channel_name: Option<&str>,
    current_path: Option<&str>,
) -> String {
    if let Some(text) = user_text.and_then(normalize_user_task_summary) {
        return text;
    }

    let base = current_path
        .and_then(path_label)
        .or_else(|| {
            channel_name
                .and_then(clean_nonempty)
                .map(trim_channel_suffix)
        })
        .unwrap_or("AgentDesk");
    match user_text.and_then(infer_generic_task_action) {
        Some(action) => format!("{base} {action} 작업 진행 중"),
        None => format!("{base} 작업 진행 중"),
    }
}

pub async fn record_turn_start_origin(
    shared: &SharedData,
    session_key: Option<&str>,
    provider: &ProviderKind,
    channel_id: serenity::ChannelId,
    turn_nonce: Option<&str>,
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
        thread_channel_id: None,
        claude_session_id: None,
        session_id: None,
        channel_id: Some(channel_id.get().to_string()),
        identity_kind: None,
        parent_channel_id: super::session_runtime::known_thread_parent(channel_id)
            .map(|id| id.to_string()),
        discord_token_hash: None,
        turn_start_nonce: Some(turn_nonce.to_string()),
        dispatched_origin: Some(false),
    };
    if let Err(err) = super::internal_api::hook_session(body).await {
        tracing::warn!(channel_id = channel_id.get(), error = %err, "failed to persist turn-start origin marker");
    }
}

pub use super::session_status_hook::{
    TurnTerminalStatus, post_turn_terminal as post_adk_turn_terminal_status,
};

#[path = "adk_session_selector.rs"]
mod selector;
pub use selector::{clear_provider_session_id, finish_provider_reset};

pub async fn fetch_provider_session_id(
    session_key: &str,
    provider: &ProviderKind,
    _api_port: u16,
) -> Option<String> {
    let provider = provider.as_str();
    let legacy_key = legacy_session_key_from_namespaced(session_key);
    for key in std::iter::once(session_key).chain(legacy_key.as_deref()) {
        match super::internal_api::get_provider_session_id(key, Some(provider)).await {
            Ok(json) => {
                let selector = ["session_id", "claude_session_id", "raw_provider_session_id"]
                    .into_iter()
                    .find_map(|field| json.get(field)?.as_str())
                    .filter(|selector| !selector.is_empty());
                if let Some(selector) = selector {
                    let selector_fp = provider_session_fingerprint(selector);
                    tracing::info!(key, provider, %selector_fp, "[session-restore] provider session selector found");
                    return Some(selector.to_owned());
                }
            }
            Err(error) => {
                tracing::warn!(key, provider, %error, "[session-restore] provider session lookup failed");
            }
        }
    }
    let legacy_key_present = legacy_key.is_some();
    tracing::info!(
        key = session_key,
        provider,
        legacy_key_present,
        "[session-restore] no provider session selector"
    );
    None
}

fn normalize_user_task_summary(input: &str) -> Option<String> {
    let first_line = input
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with("```"))?;

    let line = first_line.replace('`', " ");
    let collapsed = trim_leading_marker(&line)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");

    let lower = collapsed.to_lowercase();
    if collapsed.is_empty()
        || looks_like_raw_command_or_path(&lower)
        || looks_like_generic_user_ack(&lower)
    {
        return None;
    }

    if collapsed.chars().count() <= SESSION_INFO_MAX_CHARS {
        return Some(collapsed);
    }
    let prefix: String = collapsed.chars().take(SESSION_INFO_MAX_CHARS - 1).collect();
    Some(prefix + "…")
}

fn trim_leading_marker(input: &str) -> &str {
    let mut text = input.trim_end();
    loop {
        text = text.trim_start_matches(|ch: char| {
            ch.is_whitespace() || matches!(ch, '-' | '*' | '#' | '>')
        });
        let suffix = text.trim_start_matches(|ch: char| ch.is_ascii_digit());
        if suffix.len() == text.len() {
            return text;
        }
        let Some(rest) = suffix.strip_prefix(['.', ')']) else {
            return text;
        };
        text = rest;
    }
}

fn looks_like_raw_command_or_path(lower: &str) -> bool {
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
    ];

    command_prefixes
        .iter()
        .any(|prefix| lower.starts_with(prefix))
}

fn looks_like_generic_user_ack(lower: &str) -> bool {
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
        "맞춰줘",
        "고쳐줘",
        "고쳐",
    ];

    if exact_matches.contains(&lower) {
        return true;
    }

    lower.chars().count() <= 8
        && (lower.ends_with("해줘")
            || lower.ends_with("해봐")
            || lower.ends_with("해")
            || lower.ends_with("봐줘"))
}

fn infer_generic_task_action(input: &str) -> Option<&'static str> {
    let lower = input.trim().to_lowercase();

    let actions: &[(&str, &[&str])] = &[
        ("검증", &["검증", "테스트", "스모크", "확인", "체크"]),
        ("배포", &["배포", "릴리즈", "설치", "promote"]),
        ("재시작", &["재시작", "restart", "kickstart"]),
        ("개선", &["고쳐", "수정", "맞춰", "개선", "다듬", "정리"]),
        ("구현", &["구현", "추가", "만들", "작성"]),
    ];
    actions.iter().find_map(|&(action, keywords)| {
        keywords
            .iter()
            .any(|&word| lower.contains(word))
            .then_some(action)
    })
}

fn trim_channel_suffix(input: &str) -> &str {
    input
        .strip_suffix("-cc")
        .or_else(|| input.strip_suffix("-cdx"))
        .or_else(|| input.strip_suffix("-ag"))
        .unwrap_or(input)
}

fn path_label(path: &str) -> Option<&str> {
    clean_nonempty(Path::new(path.trim()).file_name()?.to_str()?)
}

fn clean_nonempty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

#[cfg(test)]
mod session_key_basis_tests {
    use super::{build_namespaced_session_key, resolve_session_key_basis};
    use crate::services::provider::ProviderKind;

    #[test]
    fn snapshot_override_wins_over_channel_name() {
        let basis = resolve_session_key_basis(Some("scheduled:smsg_abc"), Some("general"));
        assert_eq!(basis.as_deref(), Some("scheduled:smsg_abc"));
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
mod compact_threshold_tests {
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn codex_compact_percent_reads_kv_rows_and_reports_each_outage_once() {
        use std::sync::atomic::AtomicBool;
        let db = crate::db::dispatch_test_db::DispatchPostgresTestDb::create(
            "agentdesk_context_thresholds",
            "context thresholds",
        )
        .await;
        let pool = db.connect_and_migrate().await;
        let failing = AtomicBool::new(false);
        let resolve = |read: &_, yaml: Option<&crate::config::Config>| {
            let (percent, notice) = super::resolve_codex_compact_percent(read, yaml, &failing);
            ((percent.value, percent.configured()), notice)
        };
        let unset = super::load_codex_compact_rows(Some(&pool)).await;
        assert_eq!(resolve(&unset, None), ((100, None), None));
        sqlx::query("INSERT INTO kv_meta (key, value) VALUES ($1, $2)")
            .bind("context_compact_percent_codex")
            .bind("70")
            .execute(&pool)
            .await
            .expect("seed context threshold rows");
        let mut yaml = crate::config::Config::default();
        yaml.runtime.context_compact_percent_codex = Some(90);
        let stored = super::load_codex_compact_rows(Some(&pool)).await;
        assert_eq!(resolve(&stored, Some(&yaml)), ((70, Some(70)), None));

        pool.close().await;
        let closed = super::load_codex_compact_rows(Some(&pool)).await;
        assert!(closed.is_err());
        let (percent, notice) = resolve(&closed, Some(&yaml));
        assert_eq!(percent, (90, Some(90)));
        let (failed, message) = notice.expect("the first failed read is reported");
        assert!(failed && message.contains("context_compact_percent_codex=90 (Yaml)"));
        assert_eq!(resolve(&closed, None), ((100, None), None));
        let (_, recovered) = resolve(&Ok(Default::default()), None);
        assert_eq!(recovered.map(|(failed, _)| failed), Some(false));
        assert!(super::load_codex_compact_rows(None).await.is_err());
        db.drop().await;
    }
}

const CONTEXT_KV_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

static CONTEXT_KV_READ_FAILING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

type ContextRows = std::collections::HashMap<String, String>;

pub async fn codex_compact_token_limit(
    pg_pool: Option<&sqlx::PgPool>,
    provider: &ProviderKind,
    model: Option<&str>,
) -> Option<u64> {
    if *provider != ProviderKind::Codex {
        return None;
    }
    let percent = compact_percent(pg_pool).await.value;
    provider
        .compact_cli_config(percent, provider.resolve_context_window(model))
        .first()
        .map(|(_, value)| value.parse::<u64>().unwrap_or(0))
}

pub async fn compact_percent(
    pg_pool: Option<&sqlx::PgPool>,
) -> crate::services::settings::Resolved<u64> {
    let read = load_codex_compact_rows(pg_pool).await;
    let live = crate::config_live_reload::current();
    let (percent, notice) =
        resolve_codex_compact_percent(&read, live.as_deref(), &CONTEXT_KV_READ_FAILING);
    match notice {
        Some((true, message)) => tracing::warn!("{message}"),
        Some((false, message)) => tracing::info!("{message}"),
        None => {}
    }
    percent
}

fn resolve_codex_compact_percent(
    read: &Result<ContextRows, String>,
    yaml: Option<&crate::config::Config>,
    failing: &std::sync::atomic::AtomicBool,
) -> (
    crate::services::settings::Resolved<u64>,
    Option<(bool, String)>,
) {
    let key = &crate::services::settings::CONTEXT_COMPACT_PERCENT_CODEX;
    let empty = ContextRows::new();
    let setting =
        crate::services::settings::resolve_row(key, read.as_ref().unwrap_or(&empty), yaml);
    let changed =
        failing.swap(read.is_err(), std::sync::atomic::Ordering::Relaxed) != read.is_err();
    let notice = changed.then(|| {
        let source = format!("{}={} ({:?})", key.kv_key(), setting.value, setting.source);
        match read {
            Err(error) => (
                true,
                format!(
                    "context thresholds: kv_meta unreadable ({error}); falling back to {source}"
                ),
            ),
            Ok(_) => (
                false,
                format!("context thresholds: kv_meta readable again: {source}"),
            ),
        }
    });
    (setting, notice)
}

async fn load_codex_compact_rows(pg_pool: Option<&sqlx::PgPool>) -> Result<ContextRows, String> {
    let pool = pg_pool.ok_or_else(|| "no postgres pool".to_string())?;
    let keys = vec![crate::services::settings::CONTEXT_COMPACT_PERCENT_CODEX.kv_key()];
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

#[cfg(test)]
#[path = "adk_session/host_label_tests.rs"]
mod host_label_tests;
