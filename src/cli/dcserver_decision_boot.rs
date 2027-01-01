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

#[cfg(all(feature = "fake-e2e", debug_assertions, target_os = "linux"))]
mod fake_fixture {
    use adk_runtime::services::discord_http;
    use serde_json::{Value, json};
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    const REJECTED: &str = "fake decision fixture isolation rejected";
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

    fn declaration(root: &Path, path: &Path) -> Result<(), &'static str> {
        let raw = fs::read(path).map_err(|_| REJECTED)?;
        let actual: Value = serde_yaml::from_slice(&raw).map_err(|_| REJECTED)?;
        let port = actual["server"]["port"]
            .as_u64()
            .filter(|port| *port > 0 && *port <= u64::from(u16::MAX))
            .ok_or(REJECTED)?;
        fn id(value: &Value) -> Option<&str> {
            value
                .as_str()
                .filter(|id| id.parse::<std::num::NonZeroU64>().is_ok())
        }
        let guild = id(&actual["discord"]["guild_id"]).ok_or(REJECTED)?;
        let channel = id(&actual["agents"][0]["channels"]["codex"]["id"]).ok_or(REJECTED)?;
        let owner = actual["discord"]["owner_id"]
            .as_u64()
            .filter(|id| *id > 0)
            .ok_or(REJECTED)?;
        let pick = root.join("bin/chat-pick");
        let meta = pick.symlink_metadata().map_err(|_| REJECTED)?;
        if !meta.is_file()
            || meta.permissions().mode() & 0o777 != 0o700
            || fs::read(&pick).ok().as_deref()
                != Some(include_bytes!("../../tests/fixtures/fake_e2e_chat_pick.py").as_slice())
        {
            return Err(REJECTED);
        }
        let expected = json!({
            "server":{"port":port,"host":"127.0.0.1"},
            "cluster":{"instance_id":"single-node"},
            "discord":{"guild_id":guild,"owner_id":owner,"bots":{
                "provider":{"provider":"claude","token":"fake-claude"},
                "provider_2":{"provider":"codex","token":"fake-codex"},
                "command":{"token":"fake-announce"},"notify":{"token":"fake-notify"}}},
            "providers":{"codex":{"runtime":"tui"}},
            "agents":[{"id":"scenario","name":"Scenario","provider":"codex","channels":{
                "codex":{"id":channel,"name":"scenario","workspace":root.join("work"),
                    "prompt_file":root.join("prompt.md"),"runtime":"tui",
                    "model":"gpt-5-codex","reasoning_effort":"medium"}}}],
            "session_hosts":{"herdr_core":{"default_endpoint":"local","endpoints":{"local":{
                "execution_node":"single-node","socket_path":root.join("run/hc.sock")
            }}}},
            "github":{"repos":[],"sync_interval_minutes":0},
            "data":{"dir":root.join("data")},"database":{"enabled":true},
            "projects":{"pick_order_command":[pick]},
            "config_hot_reload":false,
        });
        if actual != expected {
            return Err(REJECTED);
        }
        Ok(())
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
        declaration(
            &root,
            &fixture_path(&root, "agentdesk.yaml", "AGENTDESK_CONFIG")?,
        )?;
        MODE.set(enabled).map_err(|_| REJECTED)
    }

    pub(super) async fn initialize() -> Option<Result<(), &'static str>> {
        let enabled = *MODE.get()?;
        Some(
            async move {
                let origin = discord_http::discord_proxy_origin()?.ok_or(REJECTED)?;
                let reply = discord_http::build_discord_reqwest_client()
                    .get(format!("{origin}/api/v10/gateway"))
                    .timeout(std::time::Duration::from_secs(2))
                    .send()
                    .await
                    .map_err(|_| REJECTED)?;
                if !reply.status().is_success() {
                    return Err(REJECTED);
                }
                let data: Value = reply.json().await.map_err(|_| REJECTED)?;
                let gateway =
                    discord_http::validated_gateway_url(data["url"].as_str().ok_or(REJECTED)?)?;
                if gateway
                    != format!(
                        "ws://{}/gateway",
                        origin.strip_prefix("http://").ok_or(REJECTED)?
                    )
                {
                    return Err(REJECTED);
                }
                super::decision_gate::install_fake_discord_gate(enabled)
            }
            .await,
        )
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
