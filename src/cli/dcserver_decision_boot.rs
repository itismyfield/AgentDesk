use crate::services::decision_gate::{self, SecretString};
use tokio_util::sync::CancellationToken;

static STAGED_KEYS: std::sync::Mutex<Option<[Option<SecretString>; 2]>> =
    std::sync::Mutex::new(None);

pub(crate) fn prepare_fake_fixture() -> Result<bool, &'static str> {
    let Some(mode) = std::env::var_os("AGENTDESK_FAKE_E2E_DECISION_GATE") else {
        return Ok(false);
    };
    #[cfg(all(feature = "fake-e2e", debug_assertions, target_os = "linux"))]
    return fake_fixture::prepare(&mode).map(|()| true);
    #[cfg(not(all(feature = "fake-e2e", debug_assertions, target_os = "linux")))]
    {
        let _ = mode;
        Err("fake decision fixture unavailable in this build")
    }
}

#[cfg(any(test, all(feature = "fake-e2e", debug_assertions, target_os = "linux")))]
mod fixture_declaration {
    use serde_json::{Map, Value, json};
    use std::collections::HashSet;
    use std::fs;
    use std::path::Path;

    pub(super) const REJECTED: &str = "fake decision fixture isolation rejected";
    const MAX_AGENTS: usize = 8;
    const MAX_ALLOWED_USERS: usize = 8;

    fn non_zero_id_str(value: &Value) -> Option<&str> {
        value
            .as_str()
            .filter(|id| id.parse::<std::num::NonZeroU64>().is_ok())
    }

    fn non_zero_id_value(value: &Value) -> Option<u64> {
        value.as_u64().filter(|id| *id > 0).or_else(|| {
            value
                .as_str()
                .and_then(|id| id.parse::<std::num::NonZeroU64>().ok())
                .map(std::num::NonZeroU64::get)
        })
    }

    fn valid_agent_id(value: &Value) -> Option<&str> {
        let id = value.as_str()?;
        if id.is_empty()
            || id.len() > 64
            || !id
                .chars()
                .all(|ch| ch.is_alphanumeric() || matches!(ch, '-' | '_'))
        {
            return None;
        }
        Some(id)
    }

    fn valid_label(value: &Value) -> Option<&str> {
        let label = value.as_str()?;
        if label.is_empty()
            || label.len() > 64
            || label.trim().is_empty()
            || label.chars().any(char::is_control)
        {
            return None;
        }
        Some(label)
    }

    fn valid_tui_provider(value: &Value) -> Option<&'static str> {
        let raw = value.as_str()?;
        crate::domain::provider::provider_catalog()
            .iter()
            .find(|entry| entry.supports_tui_hosting && entry.id == raw)
            .map(|entry| entry.id)
    }

    fn valid_model(value: &Value) -> Option<&str> {
        let model = value.as_str()?;
        if model.is_empty()
            || model.len() > 64
            || !model.chars().all(|ch| {
                ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | ':' | '[' | ']')
            })
        {
            return None;
        }
        Some(model)
    }

    fn valid_effort(value: &Value) -> Option<&str> {
        let effort = value.as_str()?;
        crate::config::AUTO_EFFORT_LEVELS
            .contains(&effort)
            .then_some(effort)
    }

    fn bot_with_optional_auth(
        actual_bot: &Value,
        provider: &str,
        token: &str,
    ) -> Result<Value, &'static str> {
        let mut bot = Map::from_iter([
            ("provider".into(), json!(provider)),
            ("token".into(), json!(token)),
        ]);
        if let Some(auth) = actual_bot.get("auth") {
            let allowed = auth["allowed_user_ids"].as_array().ok_or(REJECTED)?;
            if allowed.is_empty() || allowed.len() > MAX_ALLOWED_USERS {
                return Err(REJECTED);
            }
            let mut seen_users = HashSet::new();
            for entry in allowed {
                let uid = non_zero_id_value(entry).ok_or(REJECTED)?;
                if !seen_users.insert(uid) {
                    return Err(REJECTED);
                }
            }
            bot.insert("auth".into(), json!({"allowed_user_ids": allowed}));
        }
        Ok(Value::Object(bot))
    }

    pub(super) fn validate(root: &Path, path: &Path) -> Result<(), &'static str> {
        let raw = fs::read(path).map_err(|_| REJECTED)?;
        let actual: Value = serde_yaml::from_slice(&raw).map_err(|_| REJECTED)?;
        let port = actual["server"]["port"]
            .as_u64()
            .filter(|port| *port > 0 && *port <= u64::from(u16::MAX))
            .ok_or(REJECTED)?;
        let config_hot_reload = actual["config_hot_reload"].as_bool().ok_or(REJECTED)?;
        let guild = non_zero_id_str(&actual["discord"]["guild_id"]).ok_or(REJECTED)?;
        let owner_raw = &actual["discord"]["owner_id"];
        non_zero_id_value(owner_raw).ok_or(REJECTED)?;

        let actual_agents = actual["agents"].as_array().ok_or(REJECTED)?;
        if actual_agents.is_empty() || actual_agents.len() > MAX_AGENTS {
            return Err(REJECTED);
        }
        let mut agent_ids = HashSet::new();
        let mut channel_ids = HashSet::new();
        let mut used_providers = HashSet::new();
        let mut expected_agents = Vec::with_capacity(actual_agents.len());
        for agent in actual_agents {
            let agent_id = valid_agent_id(&agent["id"]).ok_or(REJECTED)?;
            let agent_name = valid_label(&agent["name"]).ok_or(REJECTED)?;
            let provider = valid_tui_provider(&agent["provider"]).ok_or(REJECTED)?;
            let actual_channel = &agent["channels"][provider];
            let channel = non_zero_id_str(&actual_channel["id"]).ok_or(REJECTED)?;
            let channel_name = valid_label(&actual_channel["name"]).ok_or(REJECTED)?;
            if !agent_ids.insert(agent_id) || !channel_ids.insert(channel) {
                return Err(REJECTED);
            }
            used_providers.insert(provider);
            let mut channel_map = Map::from_iter([
                ("id".into(), json!(channel)),
                ("name".into(), json!(channel_name)),
                ("workspace".into(), json!(root.join("work"))),
                ("prompt_file".into(), json!(root.join("prompt.md"))),
                ("runtime".into(), json!("tui")),
            ]);
            if let Some(raw_model) = actual_channel.get("model") {
                let model = valid_model(raw_model).ok_or(REJECTED)?;
                channel_map.insert("model".into(), json!(model));
            }
            if let Some(raw_effort) = actual_channel.get("reasoning_effort") {
                let effort = valid_effort(raw_effort).ok_or(REJECTED)?;
                channel_map.insert("reasoning_effort".into(), json!(effort));
            }
            expected_agents.push(json!({
                "id": agent_id,
                "name": agent_name,
                "provider": provider,
                "channels": {
                    (provider): Value::Object(channel_map)
                }
            }));
        }

        let provider_bot = bot_with_optional_auth(
            &actual["discord"]["bots"]["provider"],
            "claude",
            "fake-claude",
        )?;
        let provider_2 = bot_with_optional_auth(
            &actual["discord"]["bots"]["provider_2"],
            "codex",
            "fake-codex",
        )?;

        let mut discord = Map::from_iter([
            ("guild_id".into(), json!(guild)),
            ("owner_id".into(), owner_raw.clone()),
            (
                "bots".into(),
                json!({
                    "provider": provider_bot,
                    "provider_2": provider_2,
                    "command": {"token": "fake-announce"},
                    "notify": {"token": "fake-notify"}
                }),
            ),
        ]);
        if let Some(auto_reads) = actual["discord"].get("auto_reads_owner_text") {
            let entries = auto_reads.as_array().ok_or(REJECTED)?;
            if entries.len() > MAX_AGENTS {
                return Err(REJECTED);
            }
            let mut seen = HashSet::new();
            for entry in entries {
                let id = valid_agent_id(entry).ok_or(REJECTED)?;
                if !agent_ids.contains(id) || !seen.insert(id) {
                    return Err(REJECTED);
                }
            }
            discord.insert("auto_reads_owner_text".into(), json!(entries));
        }
        if let Some(raw_auto_models) = actual["discord"].get("auto_models") {
            let parsed: crate::config::AutoModelsConfig =
                serde_json::from_value(raw_auto_models.clone()).map_err(|_| REJECTED)?;
            parsed.validate().map_err(|_| REJECTED)?;
            discord.insert("auto_models".into(), raw_auto_models.clone());
        }

        let expected_providers: Map<String, Value> = used_providers
            .into_iter()
            .map(|provider| (provider.to_owned(), json!({"runtime": "tui"})))
            .collect();

        let expected = json!({
            "server": {"port": port, "host": "127.0.0.1"},
            "cluster": {"instance_id": "single-node"},
            "discord": Value::Object(discord),
            "providers": Value::Object(expected_providers),
            "agents": expected_agents,
            "session_hosts": {"herdr_core": {"default_endpoint": "local", "endpoints": {"local": {
                "execution_node": "single-node",
                "socket_path": root.join("run/hc.sock")
            }}}},
            "github": {"repos": [], "sync_interval_minutes": 0},
            "data": {"dir": root.join("data")},
            "database": {"enabled": true},
            "config_hot_reload": config_hot_reload,
        });
        if actual != expected {
            return Err(REJECTED);
        }
        Ok(())
    }
}

#[cfg(all(feature = "fake-e2e", debug_assertions, target_os = "linux"))]
mod fake_fixture {
    use super::fixture_declaration::{REJECTED, validate};
    use adk_runtime::services::discord_http;
    use serde_json::{Value, json};
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    static MODE: OnceLock<bool> = OnceLock::new();

    fn fixture_path(root: &Path, relative: &str, variable: &str) -> Result<PathBuf, &'static str> {
        let expected = root.join(relative);
        if std::env::var_os(variable).as_deref() != Some(expected.as_os_str())
            || expected.canonicalize().ok().as_ref() != Some(&expected)
        {
            return Err(REJECTED);
        }
        Ok(expected)
    }

    pub(super) fn prepare(mode: &OsStr) -> Result<(), &'static str> {
        let enabled = match mode.to_str() {
            Some("on") => true,
            Some("off") => false,
            _ => return Err(REJECTED),
        };
        let interfaces = fs::read_to_string("/proc/net/dev").map_err(|_| REJECTED)?;
        if interfaces
            .lines()
            .skip(2)
            .map(|line| line.split(':').next().unwrap_or("").trim())
            .collect::<Vec<_>>()
            != ["lo"]
            || crate::config::test_instance::requested()
            || [
                "GEMINI_API_KEY",
                "GEMINI_API_KEY_FALLBACK",
                "AGENTDESK_TOKEN",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
        {
            return Err(REJECTED);
        }
        discord_http::discord_proxy_origin()?.ok_or(REJECTED)?;
        let root = std::env::var_os("AGENTDESK_ROOT_DIR")
            .map(PathBuf::from)
            .ok_or(REJECTED)?;
        if root.parent() != Some(Path::new("/tmp"))
            || !root
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| name.starts_with("adk-"))
            || root.canonicalize().ok().as_ref() != Some(&root)
            || !root.metadata().is_ok_and(|m| {
                m.is_dir()
                    && m.mode() & 0o777 == 0o700
                    && fs::metadata("/proc/self").is_ok_and(|process| process.uid() == m.uid())
            })
            || std::env::current_dir().ok() != Some(root.join("work"))
        {
            return Err(REJECTED);
        }
        for (relative, variable) in [
            ("home", "HOME"),
            ("home/.config", "XDG_CONFIG_HOME"),
            ("run", "XDG_RUNTIME_DIR"),
            ("tmp", "TMPDIR"),
            ("codex-home", "CODEX_HOME"),
            ("claude-config", "CLAUDE_CONFIG_DIR"),
            ("bin/codex", "AGENTDESK_CODEX_PATH"),
        ] {
            fixture_path(&root, relative, variable)?;
        }
        if std::env::var("PATH").ok().as_deref()
            != Some(format!("{}:/usr/bin:/bin", root.join("bin").display()).as_str())
            || std::env::var_os("HC_SOCKET").as_deref()
                != Some(root.join("run/hc.sock").as_os_str())
            || std::env::var_os("AGENTDESK_CLAUDE_PATH").as_deref()
                != Some(root.join("bin/claude").as_os_str())
            || std::env::var("AGENTDESK_INSTANCE_ID").as_deref() != Ok("single-node")
            || std::env::var_os("AGENTDESK_AGY_PATH").is_some()
        {
            return Err(REJECTED);
        }
        for relative in [
            "bin",
            "data",
            "work",
            "prompt.md",
            "home/.codex",
            "home/.codex/auth.json",
            "home/.codex/models_cache.json",
            "codex-home/auth.json",
            "codex-home/models_cache.json",
        ] {
            let entry = root.join(relative);
            if entry.canonicalize().ok().as_ref() != Some(&entry) {
                return Err(REJECTED);
            }
        }
        for relative in ["home/.codex/auth.json", "codex-home/auth.json"] {
            let actual = fs::read(root.join(relative)).map_err(|_| REJECTED)?;
            if serde_json::from_slice::<Value>(&actual).ok()
                != Some(json!({"tokens":{"access_token":"fake-codex-login"}}))
            {
                return Err(REJECTED);
            }
        }
        for relative in [
            "config",
            "credential",
            "runtime",
            "logs",
            "scripts",
            "o_store",
        ] {
            let entry = root.join(relative);
            match entry.symlink_metadata() {
                Ok(meta) if !meta.is_dir() => return Err(REJECTED),
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(REJECTED),
            }
        }
        let database: sqlx::postgres::PgConnectOptions = std::env::var("DATABASE_URL")
            .map_err(|_| REJECTED)?
            .parse()
            .map_err(|_| REJECTED)?;
        if !database
            .get_host()
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
            || database.get_socket().is_some()
            || !database
                .get_database()
                .and_then(|name| name.strip_prefix("agentdesk_e2e_smoke_"))
                .is_some_and(|suffix| suffix.len() == 32 && uuid::Uuid::parse_str(suffix).is_ok())
        {
            return Err(REJECTED);
        }
        validate(
            &root,
            &fixture_path(&root, "agentdesk.yaml", "AGENTDESK_CONFIG")?,
        )?;
        MODE.set(enabled).map_err(|_| REJECTED)
    }

    pub(super) async fn initialize() -> Option<Result<(), &'static str>> {
        let enabled = *MODE.get()?;
        let gateway = discord_http::verify_proxy_gateway(REJECTED).await;
        Some(gateway.and_then(|()| super::decision_gate::install_fake_discord_gate(enabled)))
    }
}

pub(crate) fn stage(captured: [Option<SecretString>; 2]) {
    *STAGED_KEYS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(captured);
}

pub(crate) async fn initialize_staged() -> Result<(), &'static str> {
    let staged = STAGED_KEYS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    let Some(captured) = staged else {
        return Ok(());
    };
    #[cfg(all(feature = "fake-e2e", debug_assertions, target_os = "linux"))]
    if let Some(outcome) = fake_fixture::initialize().await {
        return outcome;
    }
    if initialize(captured).await {
        Ok(())
    } else {
        Err("dcserver startup cancelled")
    }
}

pub(super) async fn initialize(captured: [Option<SecretString>; 2]) -> bool {
    let Ok(termination) = StartupTermination::listen() else {
        tracing::info!(outcome = "Off(cancelled)", "Decision gate availability");
        return false;
    };
    let cancel = CancellationToken::new();
    let lookup = decision_gate::initialize(captured, &cancel);
    tokio::pin!(lookup);
    tokio::select! {
        biased;
        _ = termination.wait() => {
            cancel.cancel();
            lookup.await;
            false
        }
        _ = &mut lookup => true,
    }
}

#[cfg(unix)]
static TERMINATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(unix)]
struct StartupTermination(libc::sigaction);

#[cfg(unix)]
extern "C" fn mark_terminated(_: libc::c_int) {
    TERMINATED.store(true, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(unix)]
impl StartupTermination {
    fn listen() -> std::io::Result<Self> {
        TERMINATED.store(false, std::sync::atomic::Ordering::SeqCst);
        unsafe {
            let mut previous: libc::sigaction = std::mem::zeroed();
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = mark_terminated as *const () as usize;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(libc::SIGTERM, &action, &mut previous) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(Self(previous))
        }
    }

    async fn wait(&self) {
        while !TERMINATED.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }
}

#[cfg(unix)]
impl Drop for StartupTermination {
    fn drop(&mut self) {
        unsafe {
            libc::sigaction(libc::SIGTERM, &self.0, std::ptr::null_mut());
            if TERMINATED.swap(false, std::sync::atomic::Ordering::SeqCst) {
                libc::raise(libc::SIGTERM);
            }
        }
    }
}

#[cfg(not(unix))]
struct StartupTermination;

#[cfg(not(unix))]
impl StartupTermination {
    fn listen() -> std::io::Result<Self> {
        Ok(Self)
    }

    async fn wait(&self) {
        std::future::pending::<()>().await;
    }
}

#[cfg(all(test, unix))]
#[path = "dcserver_decision_boot_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "dcserver_decision_stage_tests.rs"]
mod stage_tests;
