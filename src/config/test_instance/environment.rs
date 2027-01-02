use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::slots;
use super::{checked_path, current, json_path, json_text, rejected, requested, require_exact_keys};
use crate::domain::provider::ProviderKind;
use crate::domain::provider_auth_profile::{ProviderAuthOverlay, provider_credential_env_keys};

const PROVIDERS: [&str; 2] = ["claude", "codex"];
#[cfg(unix)]
pub(super) const CREDENTIALS: &[&str] = &[
    "claude_bot_token",
    "codex_bot_token",
    "command_bot_token",
    "notify_bot_token",
];

#[derive(Debug)]
pub struct Environment {
    api: String,
    claude_permission_channel: Option<u64>,
    codex_permission_channel: Option<u64>,
    claude_login: Option<ClaudeLogin>,
    codex_login: Option<CodexLogin>,
    pub(super) required: BTreeMap<String, String>,
    pub(super) flags: BTreeMap<String, String>,
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn load_for_test(root: &Path, manifest: &Value, config: &Value) -> Result<(), String> {
    Environment::load(root, manifest, config).map(drop)
}

impl Environment {
    pub(super) fn load(root: &Path, manifest: &Value, config: &Value) -> Result<Self, String> {
        let id = json_text(manifest, "instance_id", "environment.instance_id")?;
        let port = manifest["api"]["port"]
            .as_u64()
            .ok_or_else(|| rejected("environment.api_port"))?;
        let api = format!("http://127.0.0.1:{port}");
        if !(18791..=18806).contains(&port)
            || manifest["api"]["host"] != "127.0.0.1"
            || manifest["api"]["self_url"] != api
            || config["server"]["host"] != "127.0.0.1"
            || config["server"]["port"] != port
            || config["mcp_servers"]
                .as_object()
                .is_none_or(|map| !map.is_empty())
            || config["memory"]["backend"] != "file"
            || config["memory"]["mcp"]["endpoint"] != ""
        {
            return Err(rejected("environment.config"));
        }
        let claude_login = ClaudeLogin::load(root, manifest)?;
        let codex_login = CodexLogin::load(root, manifest)?;
        let claude_home = match &claude_login {
            Some(login) => login.config_dir.clone(),
            None => home_at(root, "claude")?,
        };
        let codex_home = home_at(root, "codex")?;
        let mut required = BTreeMap::new();
        for (key, path) in [
            ("HOME", root.join("home")),
            ("TMPDIR", root.join("tmp")),
            ("XDG_CONFIG_HOME", root.join("xdg")),
            ("CLAUDE_CONFIG_DIR", claude_home.clone()),
            ("CODEX_HOME", codex_home.clone()),
            ("AGENTDESK_ROOT_DIR", root.into()),
            (
                "AGENTDESK_CONFIG",
                crate::config::config_path::canonical_config_path(root),
            ),
            ("AGENTDESK_TEST_MANIFEST", root.join("manifest.json")),
            ("TMUX_TMPDIR", root.join("runtime/tmux")),
        ] {
            checked_path(&path)?;
            required.insert(key.into(), path.to_string_lossy().into_owned());
        }
        let worktree = Path::new(json_text(manifest, "worktree", "environment.worktree")?);
        checked_path(worktree)?;
        for (key, value) in [
            ("AGENTDESK_API_URL", api.clone()),
            ("ADK_API_URL", api.clone()),
            (
                "AGENTDESK_DCSERVER_LABEL",
                format!("com.agentdesk.test.{id}"),
            ),
            (
                "AGENTDESK_RELEASE_TMUX_SESSION",
                format!("AdkTest-{id}-dcserver"),
            ),
            (
                "PATH",
                required_runtime_path(worktree, claude_login.is_some() || codex_login.is_some())?,
            ),
        ] {
            required.insert(key.into(), value);
        }
        let claude = claude_login
            .iter()
            .map(|v| ("AGENTDESK_CLAUDE_PATH", &v.cli));
        let codex = codex_login.iter().map(|v| ("AGENTDESK_CODEX_PATH", &v.cli));
        for (key, cli) in claude.chain(codex) {
            required.insert(key.into(), cli.to_string_lossy().into_owned());
        }
        let org = super::read_yaml(&root.join("config/org.yaml"))?;
        if org["provider_auth_profiles"]
            .as_object()
            .is_none_or(|map| map.len() != PROVIDERS.len())
            || org["provider_auth_primary_profiles"]
                .as_object()
                .is_none_or(|map| map.len() != PROVIDERS.len())
        {
            return Err(rejected("environment.org_profiles"));
        }
        for (provider, home) in PROVIDERS.into_iter().zip([&claude_home, &codex_home]) {
            let profile = format!("test-{provider}");
            let def = &org["provider_auth_profiles"][&profile];
            if def["provider"] != provider
                || def["home"] != home.to_string_lossy().as_ref()
                || def["env"].as_object().is_none_or(|map| !map.is_empty())
                || org["provider_auth_primary_profiles"][provider] != profile
                || org["agents"][provider]["provider"] != provider
            {
                return Err(rejected("environment.org_profile"));
            }
        }
        for binding in [&org["agents"], &org["channels"]["by_id"]]
            .into_iter()
            .filter_map(Value::as_object)
            .flat_map(|map| map.values())
        {
            if let Some(pin) = binding.get("auth_profile") {
                let provider = binding["provider"]
                    .as_str()
                    .filter(|id| PROVIDERS.contains(id))
                    .ok_or_else(|| rejected("environment.org_provider"))?;
                if pin != &org["provider_auth_primary_profiles"][provider] {
                    return Err(rejected("environment.org_pin"));
                }
            }
        }
        let flags: BTreeMap<String, String> =
            serde_json::from_value(manifest["applied_env"].clone())
                .map_err(|_| rejected("environment.flags_parse"))?;
        if flags.keys().any(|key| {
            !matches!(
                key.as_str(),
                "ADK_TURN_PRESENCE_TAIL"
                    | "ADK_INTAKE_ROUTING_MODE"
                    | "ADK_BUSY_INJECT_DISCORD_CHANNELS"
            )
        }) {
            return Err(rejected("environment.flags"));
        }
        let profile = &manifest["profile"];
        let permission_channel = |agent: &str, index: usize| {
            (profile["features"][agent]["ask_permission"] == true)
                .then(|| profile["channels"][index].as_str()?.parse().ok())
                .flatten()
        };
        Ok(Self {
            api,
            claude_permission_channel: permission_channel("claude_agent", 0),
            codex_permission_channel: permission_channel("codex_agent", 1),
            claude_login,
            codex_login,
            required,
            flags,
        })
    }

    pub(super) fn verify(&self) -> Result<(), String> {
        if self
            .required
            .iter()
            .any(|(key, value)| std::env::var(key).as_ref() != Ok(value))
            || std::env::vars_os().any(|(key, _)| forbidden(&key.to_string_lossy()))
        {
            return Err(rejected("environment.verify"));
        }
        for key in [
            "HOME",
            "TMPDIR",
            "XDG_CONFIG_HOME",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
        ] {
            checked_path(Path::new(&self.required[key]))?;
        }
        Ok(())
    }
}

fn required_runtime_path(worktree: &Path, provider_login: bool) -> Result<String, String> {
    let base = format!("{}/target/debug:/usr/bin:/bin", worktree.display());
    #[cfg(target_os = "macos")]
    if provider_login {
        use std::os::unix::fs::PermissionsExt;
        let source = ["/opt/homebrew/opt/tmux/bin", "/usr/local/opt/tmux/bin"]
            .into_iter()
            .map(Path::new)
            .find(|path| path.exists())
            .ok_or_else(|| rejected("runtime_path.tmux_source"))?;
        let directory =
            std::fs::canonicalize(source).map_err(|_| rejected("runtime_path.tmux_canonical"))?;
        let entries = std::fs::read_dir(&directory)
            .map_err(|_| rejected("runtime_path.tmux_list"))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| rejected("runtime_path.tmux_entries"))?;
        let binary = std::fs::symlink_metadata(directory.join("tmux"))
            .map_err(|_| rejected("runtime_path.tmux_metadata"))?;
        if entries.len() != 1
            || entries[0] != "tmux"
            || !binary.is_file()
            || binary.permissions().mode() & 0o111 == 0
        {
            return Err(rejected("runtime_path.tmux_layout"));
        }
        return Ok(format!("{base}:{}", directory.display()));
    }
    let _ = provider_login;
    Ok(base)
}

const FORBIDDEN_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "XAI_API_KEY",
    "DASHSCOPE_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "NVIDIA_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "BASH_ENV",
    "ENV",
    "ZDOTDIR",
    "USERPROFILE",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "QWEN_HOME",
    "GEMINI_CLI_HOME",
    "GROK_HOME",
    "OPENCODE_CONFIG",
];

fn forbidden(key: &str) -> bool {
    FORBIDDEN_KEYS.contains(&key)
        || key.starts_with("MEMENTO_")
        || key.starts_with("OP_")
        || key.starts_with("AGENT_OP_")
        || key.contains("DISCORD") && (key.ends_with("TOKEN") || key.ends_with("KEY"))
        || key.ends_with("_BOT_TOKEN")
        || key == "AGENTDESK_TOKEN"
}

fn scope() -> Result<Option<&'static Environment>, String> {
    let Some(instance) = current()? else {
        return Ok(None);
    };
    instance.environment.verify()?;
    Ok(Some(&instance.environment))
}

pub(crate) fn relay_shell_environment() -> Result<String, String> {
    Ok(scope()?.map_or_else(String::new, |snapshot| snapshot.shell_script(" && ")))
}

pub(crate) fn runtime_path() -> Result<Option<&'static str>, String> {
    Ok(scope()?.map(|snapshot| snapshot.required["PATH"].as_str()))
}

pub(super) fn home_at(root: &Path, provider: &str) -> Result<PathBuf, String> {
    match provider {
        "claude" | "codex" => Ok(root
            .join("home/.adk/profiles")
            .join(provider)
            .join(format!("test-{provider}"))),
        _ => Err(rejected("home_at.provider")),
    }
}

pub(crate) fn default_provider_home(
    provider: &str,
    configured: Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    if super::requested() {
        return provider_home(provider).ok().flatten();
    }
    configured
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(format!(".{provider}"))))
}

pub fn provider_home(provider: &str) -> Result<Option<PathBuf>, String> {
    let Some(snapshot) = scope()? else {
        return Ok(None);
    };
    let home = home_at(
        Path::new(&snapshot.required["AGENTDESK_ROOT_DIR"]),
        provider,
    )?;
    Ok(Some(snapshot.login_env(provider).map_or(home, |env| {
        PathBuf::from(&env["CLAUDE_CONFIG_DIR"])
    })))
}

pub(crate) fn managed_profiles_root() -> Result<Option<PathBuf>, String> {
    Ok(scope()?.map(|env| Path::new(&env.required["HOME"]).join(".adk/profiles")))
}

pub fn validate_provider_home(provider: &str, path: &Path) -> Result<(), String> {
    if let Some(expected) = provider_home(provider)? {
        if path != expected {
            return Err(rejected("validate_provider_home.path"));
        }
        checked_path(path)?;
    }
    Ok(())
}

pub(crate) fn validate_overlay(
    provider: &str,
    profile_id: &str,
    home: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> Result<(), String> {
    let Some(expected) = provider_home(provider)? else {
        return Ok(());
    };
    if profile_id != format!("test-{provider}") || home != Some(expected.as_path()) {
        return Err(rejected("validate_overlay.profile"));
    }
    let snapshot = scope()?.ok_or_else(|| rejected("validate_overlay.scope"))?;
    if provider == "codex" && snapshot.check_codex_login()? {
        if env.len() != 1 || env.get("CODEX_HOME") != snapshot.required.get("CODEX_HOME") {
            return Err(rejected("validate_overlay.codex_env"));
        }
        return validate_provider_home(provider, &expected);
    }
    if let Some(login_env) = snapshot.login_env(provider) {
        return if *env == login_env {
            Ok(())
        } else {
            Err(rejected("validate_overlay.claude_env"))
        };
    }
    if env.iter().any(|(key, value)| {
        forbidden(key)
            || snapshot
                .required
                .get(key)
                .is_some_and(|expected| value != expected)
    }) {
        return Err(rejected("validate_overlay.env"));
    }
    validate_provider_home(provider, &expected)
}

pub(crate) fn configure_version_probe(command: &mut Command, binary: &str) -> Result<(), String> {
    if binary == "agy" {
        provider_home("antigravity")?;
    }
    configure_child_command(command)
}

pub fn configure_child_command(command: &mut Command) -> Result<(), String> {
    if let Some(snapshot) = scope()? {
        let extras: Vec<_> = command
            .get_envs()
            .filter_map(|(key, value)| value.map(|value| (key.to_owned(), value.to_owned())))
            .collect();
        let marked = extras
            .iter()
            .any(|(key, value)| key == "AGENTDESK_TEST_CLAUDE_LOGIN" && value == "1");
        let provider = snapshot
            .claude_login
            .as_ref()
            .filter(|_| marked)
            .map(ClaudeLogin::provider_env);
        for (key, value) in &extras {
            let key = key.to_string_lossy();
            let allowed = provider.as_ref().and_then(|env| env.get(key.as_ref()));
            if forbidden(&key)
                || snapshot.required.get(key.as_ref()).is_some_and(|expected| {
                    value != expected.as_str() && allowed.is_none_or(|v| value != v.as_str())
                })
            {
                return Err(rejected("configure_child_command.env"));
            }
        }
        command
            .env_clear()
            .envs(extras)
            .envs(&snapshot.flags)
            .envs(&snapshot.required)
            .env("LANG", "C.UTF-8")
            .env("LC_ALL", "C.UTF-8")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        if let Some(provider) = provider {
            command.envs(provider);
        }
    }
    Ok(())
}

pub fn shell_environment() -> Result<String, String> {
    Ok(scope()?.map_or_else(String::new, |snapshot| snapshot.shell_script("\n")))
}

impl Environment {
    fn shell_script(&self, separator: &str) -> String {
        let mut script = format!(
            "unset {} MEMENTO_ACCESS_KEY OP_SERVICE_ACCOUNT_TOKEN OP_CONNECT_TOKEN AGENTDESK_TOKEN DISCORD_TOKEN DISCORD_BOT_TOKEN CLAUDE_BOT_TOKEN CODEX_BOT_TOKEN DRIVER_BOT_TOKEN TMUX TMUX_PANE{separator}",
            FORBIDDEN_KEYS.join(" ")
        );
        script.push_str(r#"for adk_instance_env_key in $(/usr/bin/env | /usr/bin/sed -n 's/^\([A-Za-z_][A-Za-z0-9_]*\)=.*/\1/p'); do case "$adk_instance_env_key" in MEMENTO_*|OP_*|AGENT_OP_*|*DISCORD*TOKEN|*DISCORD*KEY|*_BOT_TOKEN) unset "$adk_instance_env_key";; esac; done"#);
        script.push_str(&format!("{separator}unset adk_instance_env_key{separator}"));
        if self.claude_login.is_some() {
            script.push_str("unset AGENTDESK_TEST_CLAUDE_LOGIN CLAUDE_SECURESTORAGE_CONFIG_DIR");
            script.push_str(separator);
        }
        script.push_str(&exports(self.flags.iter().chain(&self.required), separator));
        script
    }

    fn login_env(&self, provider: &str) -> Option<BTreeMap<String, String>> {
        match provider {
            "claude" => self.claude_login.as_ref().map(ClaudeLogin::provider_env),
            _ => None,
        }
    }
}

fn exports<'a>(vars: impl Iterator<Item = (&'a String, &'a String)>, separator: &str) -> String {
    vars.map(|(key, value)| {
        let value = crate::utils::format::shell_escape(value);
        format!("export {key}={value}{separator}")
    })
    .collect()
}

pub fn validate_api_target(target: &str) -> Result<(), String> {
    if let Some(snapshot) = scope()?
        && snapshot.api != target
    {
        return Err(rejected("validate_api_target.url"));
    }
    Ok(())
}

pub fn http_agent() -> ureq::Agent {
    if requested() {
        ureq::AgentBuilder::new()
            .redirects(0)
            .try_proxy_from_env(false)
            .build()
    } else {
        ureq::Agent::new()
    }
}

pub fn refuse_service_management() -> Result<(), String> {
    if requested() {
        Err(rejected("service_management.instance"))
    } else {
        Ok(())
    }
}

pub(crate) fn validate_config(config: &crate::config::Config) -> Result<(), String> {
    if let Some(snapshot) = scope()?
        && (config.server.local_base_url() != snapshot.api
            || config.server.host != "127.0.0.1"
            || !config.mcp_servers.is_empty()
            || config
                .memory
                .as_ref()
                .is_none_or(|memory| memory.backend != "file" || !memory.mcp.endpoint.is_empty()))
    {
        return Err(rejected("validate_config.scope"));
    }
    Ok(())
}

pub fn validate_path(path: &Path) -> Result<(), String> {
    if let Some(instance) = current()? {
        instance.environment.verify()?;
        let login = instance.environment.claude_login.as_ref();
        if !path.starts_with(&instance.root)
            && !login.is_some_and(|login| path.starts_with(login.config_dir.join("projects")))
        {
            return Err(rejected("validate_path.root"));
        }
        checked_path(path)?;
    }
    Ok(())
}

pub(crate) fn validate_claude_project_path(path: &Path) -> Result<(), String> {
    if let Some(home) = provider_home("claude")? {
        if !path.starts_with(home.join("projects")) {
            return Err(rejected("validate_claude_project_path.root"));
        }
        checked_path(path)?;
    }
    Ok(())
}

impl Environment {
    fn check_codex_login(&self) -> Result<bool, String> {
        if let Some(login) = &self.codex_login {
            login.verify()?;
        }
        Ok(self.codex_login.is_some())
    }
}

impl super::TestInstance {
    pub(crate) fn claude_login_slot(&self) -> Option<&Path> {
        self.environment.claude_login.as_ref()?.config_dir.parent()
    }
}

fn claude_login() -> Result<Option<&'static ClaudeLogin>, String> {
    Ok(scope()?.and_then(|snapshot| snapshot.claude_login.as_ref()))
}

pub fn claude_login_enabled() -> bool {
    claude_login_enabled_checked().unwrap_or(false)
}

pub fn resolve_profile(
    provider: &str,
    selected: Option<&str>,
) -> Result<Option<ProviderAuthOverlay>, String> {
    let Some(snapshot) = scope()? else {
        return Ok(None);
    };
    let home = provider_home(provider)?;
    if selected.is_none() {
        return Err("test instance requires a named provider profile".into());
    }
    let Some(env) = snapshot.login_env(provider) else {
        return Ok(None);
    };
    let profile_id = format!("test-{provider}");
    if selected != Some(profile_id.as_str()) {
        return Err(rejected("resolve_profile.claude"));
    }
    let unset = provider_credential_env_keys(&ProviderKind::Claude);
    Ok(Some(ProviderAuthOverlay {
        cswap_account: None,
        profile_id,
        provider: ProviderKind::Claude,
        home,
        env,
        unset: unset.iter().map(|key| (*key).into()).collect(),
    }))
}

pub fn provider_shell_environment(overlay: &ProviderAuthOverlay) -> Result<String, String> {
    let mut script = shell_environment()?;
    let provider = &overlay.provider;
    let codex = *provider == ProviderKind::Codex && codex_login_enabled_checked()?;
    let claude = *provider == ProviderKind::Claude && claude_login_enabled_checked()?;
    if claude {
        claude_launch_admission()?;
    }
    if codex || claude {
        validate_overlay(
            provider.as_str(),
            &overlay.profile_id,
            overlay.home.as_deref(),
            &overlay.env,
        )?;
    }
    if claude {
        script.push_str(&claude_provider_exports()?);
    }
    Ok(script)
}

pub(crate) fn claude_permission_check(channel: Option<u64>) -> Result<bool, String> {
    Ok(channel.is_some()
        && scope()?.is_some_and(|env| {
            env.claude_login.is_some() && env.claude_permission_channel == channel
        }))
}

pub(crate) fn codex_permission_channel() -> Result<Option<u64>, String> {
    Ok(scope()?
        .filter(|env| env.codex_login.is_some())
        .and_then(|env| env.codex_permission_channel))
}

pub(crate) fn claude_launch_args() -> Vec<String> {
    if !claude_login_enabled() {
        return Vec::new();
    }
    [
        "--strict-mcp-config",
        "--mcp-config",
        r#"{"mcpServers":{}}"#,
        "--setting-sources",
        "",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

pub(crate) fn claude_startup_prompt_accepted(endpoint: &str) -> bool {
    #[cfg(unix)]
    if let Ok(Some(snapshot)) = scope()
        && snapshot.api == endpoint
        && let Some(login) = &snapshot.claude_login
        && let Ok(directory) =
            crate::utils::secret_file::private_directory::PrivateDirectory::open(&login.config_dir)
        && let Ok(Some(bytes)) = directory.read("settings.json")
        && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
    {
        return value["skipDangerousModePermissionPrompt"].as_bool() == Some(true);
    }
    #[cfg(not(unix))]
    let _ = endpoint;
    false
}

pub(crate) enum LoginRelay {
    Claude,
    Codex,
}

impl LoginRelay {
    pub(crate) fn command(
        self,
        agentdesk_exe: &str,
        endpoint: &str,
        configured_provider: &str,
        event: &str,
        session_id: &str,
        quote: fn(&str) -> String,
    ) -> String {
        let Ok(snapshot) = scope() else {
            return "/usr/bin/false".into();
        };
        let (provider, snapshot, prefix) = match self {
            Self::Claude => (
                "claude",
                snapshot.filter(|env| env.claude_login.is_some()),
                "/usr/bin/env -u AGENTDESK_TEST_CLAUDE_LOGIN -u CLAUDE_SECURESTORAGE_CONFIG_DIR",
            ),
            Self::Codex => (
                "codex",
                snapshot.filter(|env| env.codex_login.is_some()),
                "/usr/bin/env",
            ),
        };
        let command = [
            quote(agentdesk_exe),
            format!("{provider}-hook-relay"),
            "--endpoint".into(),
            quote(endpoint),
            "--provider".into(),
            quote(configured_provider),
            "--event".into(),
            quote(event),
            "--session-id".into(),
            quote(session_id),
        ]
        .join(" ");
        let Some(snapshot) = snapshot else {
            return command;
        };
        if endpoint != snapshot.api || configured_provider != provider {
            return "/usr/bin/false".into();
        }
        let mut prefix = prefix.to_owned();
        for (key, value) in snapshot.flags.iter().chain(&snapshot.required) {
            prefix.push_str(&format!(" {}", quote(&format!("{key}={value}"))));
        }
        format!("{prefix} {command}")
    }
}

pub fn claude_login_presence() -> Option<bool> {
    Some(match &claude_login().ok().flatten()?.slot {
        Some(slot) => slots::claude_logged_in(slot),
        None => claude_login_metadata_command()
            .is_some_and(|mut command| metadata_command_present(&mut command)),
    })
}

pub fn claude_login_metadata_command() -> Option<Command> {
    let user = crate::utils::home_path::effective_login_user()?;
    let mut command = Command::new(metadata_program());
    command
        .args([
            "find-generic-password",
            "-s",
            "Claude Code-credentials",
            "-a",
            &user,
        ])
        .env("USER", &user)
        .env("LOGNAME", &user);
    if let Ok(Some(login)) = claude_login() {
        command.env("HOME", &login.home);
    }
    Some(command)
}

pub(crate) fn metadata_command_present(command: &mut Command) -> bool {
    bounded_success(command, std::time::Duration::from_secs(2))
}

fn bounded_success(command: &mut Command, timeout: std::time::Duration) -> bool {
    use std::process::Stdio;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

pub(crate) fn claude_login_enabled_checked() -> Result<bool, String> {
    Ok(claude_login()?.is_some())
}

pub(crate) fn codex_login_enabled_checked() -> Result<bool, String> {
    scope()?.map_or(Ok(false), Environment::check_codex_login)
}

pub(crate) fn provider_resolution_allowed(provider: &str) -> Result<bool, String> {
    if !provider.trim().eq_ignore_ascii_case("codex") {
        return Ok(true);
    }
    let codex = codex_login_enabled_checked()?;
    Ok(!claude_login_enabled_checked()? || codex)
}

#[cfg(any(test, feature = "test-support"))]
static METADATA_TEST_PROGRAM: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(any(test, feature = "test-support"))]
pub fn set_metadata_program_for_tests(path: PathBuf) {
    *METADATA_TEST_PROGRAM.lock().unwrap() = Some(path);
}

fn metadata_program() -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(path) = METADATA_TEST_PROGRAM.lock().unwrap().clone() {
        return path;
    }
    PathBuf::from("/usr/bin/security")
}

const CLAUDE_ADMISSION: &str = r#"import json, os, signal, subprocess, sys

def run(argv, timeout, capture=False, env=None):
    child = subprocess.Popen(argv, stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE if capture else subprocess.DEVNULL,
        stderr=subprocess.DEVNULL, env=env, start_new_session=True)
    try:
        output, _ = child.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        try: os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError: pass
        child.communicate()
        raise
    return child.returncode, output

try:
    home, declared, metadata, user = sys.argv[1:]
    code, output = run([home+'/.local/bin/cswap', 'list', '--json'], 30, True,
        {'HOME': home, 'PATH': '/opt/homebrew/bin:/usr/bin:/bin'})
    slot = json.loads(output)['activeAccountNumber']
    if code or type(slot) is not int or slot not in (2, 3) or slot != int(declared):
        sys.exit(1)
    code, _ = run([metadata, 'find-generic-password', '-s', 'Claude Code-credentials', '-a', user], 2,
        env={**os.environ, 'HOME': home, 'USER': user, 'LOGNAME': user})
    if code: sys.exit(1)
except Exception:
    sys.exit(1)
"#;

fn admission_command(login: &ClaudeLogin) -> Command {
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-c", CLAUDE_ADMISSION])
        .arg(&login.home)
        .arg(login.account_slot.to_string())
        .arg(metadata_program())
        .arg(&login.user);
    command
}

pub fn claude_launch_admission() -> Result<(), String> {
    if let Some(login) = claude_login()?
        && !(if let Some(slot) = &login.slot {
            slots::claude_logged_in(slot)
        } else {
            bounded_success(
                &mut admission_command(login),
                std::time::Duration::from_secs(35),
            )
        })
    {
        return Err("test instance Claude login admission refused".into());
    }
    Ok(())
}

pub fn claude_provider_exports() -> Result<String, String> {
    Ok(claude_login()?.map_or_else(String::new, |login| {
        exports(login.provider_env().iter(), "\n")
    }))
}

pub(crate) fn claude_pre_exec_admission() -> Result<String, String> {
    let Some(login) = claude_login()? else {
        return Ok(String::new());
    };
    if let Some(slot) = &login.slot {
        let credentials = slot.join(".credentials.json");
        let credentials = crate::utils::format::shell_escape(&credentials.to_string_lossy());
        return Ok(format!("test -s {credentials} || exit 1\n"));
    }
    let command = admission_command(login);
    let line = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|part| crate::utils::format::shell_escape(&part.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ");
    Ok(format!("{line} || exit 1\n"))
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn login_fixture_for_tests() -> (tempfile::TempDir, PathBuf, PathBuf) {
    super::login_test_support::review_fixture()
}

#[derive(Debug)]
struct ClaudeLogin {
    home: PathBuf,
    config_dir: PathBuf,
    cli: PathBuf,
    account_slot: u64,
    slot: Option<PathBuf>,
    user: String,
}

impl ClaudeLogin {
    fn load(root: &Path, manifest: &Value) -> Result<Option<Self>, String> {
        let Some(value) = manifest.get("claude_login") else {
            return Ok(None);
        };
        let Some(account_slot @ (2 | 3)) = value["account_slot"].as_u64() else {
            return Err(rejected("claude_login.schema"));
        };
        if !require_exact_keys(
            value,
            &["mode", "account_slot", "login_home", "config_dir", "cli"],
        ) || !matches!(value["mode"].as_str(), Some("default_active" | slots::MODE))
        {
            return Err(rejected("claude_login.schema"));
        }
        let path = |key| json_path(value, key, "claude_login.path");
        let home = path("login_home")?;
        let config_dir = path("config_dir")?;
        let cli = path("cli")?;
        let directory = slots::directory(&home, "claude", account_slot);
        if root.parent() != Some(home.join(".adk/dev/instances").as_path())
            || config_dir != directory.join("profile")
            || !cli.starts_with(home.join(".local"))
        {
            return Err(rejected("claude_login.layout"));
        }
        let slot = (value["mode"] == slots::MODE).then_some(directory);
        for p in [&home, &config_dir, &cli].into_iter().chain(&slot) {
            checked_path(p)?;
        }
        let user = crate::utils::home_path::effective_login_user()
            .ok_or_else(|| rejected("claude_login.user"))?;
        Ok(Some(Self {
            home,
            config_dir,
            cli,
            account_slot,
            slot,
            user,
        }))
    }

    fn provider_env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("HOME".into(), self.home.to_string_lossy().into_owned()),
            (
                "CLAUDE_CONFIG_DIR".into(),
                self.config_dir.to_string_lossy().into_owned(),
            ),
            ("USER".into(), self.user.clone()),
            ("LOGNAME".into(), self.user.clone()),
            (
                "CLAUDE_SECURESTORAGE_CONFIG_DIR".into(),
                self.slot
                    .as_ref()
                    .map(|slot| slot.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            ("DISABLE_AUTOUPDATER".into(), "1".into()),
            ("AGENTDESK_TEST_CLAUDE_LOGIN".into(), "1".into()),
        ])
    }
}

#[derive(Debug)]
struct CodexLogin {
    login_home: PathBuf,
    codex_home: PathBuf,
    cli: PathBuf,
}

impl CodexLogin {
    fn load(root: &Path, manifest: &Value) -> Result<Option<Self>, String> {
        let Some(value) = manifest.get("codex_login") else {
            return Ok(None);
        };
        if !require_exact_keys(
            value,
            &["mode", "account_slot", "login_home", "codex_home", "cli"],
        ) || value["mode"] != slots::MODE
        {
            return Err(rejected("codex_login.schema"));
        }
        let slot = value["account_slot"]
            .as_u64()
            .filter(|n| (1..=3).contains(n))
            .ok_or_else(|| rejected("codex_login.slot"))?;
        let path = |key| json_path(value, key, "codex_login.path");
        let login = Self {
            login_home: path("login_home")?,
            codex_home: path("codex_home")?,
            cli: path("cli")?,
        };
        let instances = root
            .parent()
            .ok_or_else(|| rejected("codex_login.layout"))?;
        let home = instances
            .ancestors()
            .nth(3)
            .filter(|home| instances == home.join(".adk/dev/instances"))
            .ok_or_else(|| rejected("codex_login.layout"))?;
        if login.login_home != slots::directory(home, "codex", slot)
            || login.codex_home != home_at(root, "codex")?
        {
            return Err(rejected("codex_login.layout"));
        }
        login.verify()?;
        Ok(Some(login))
    }

    fn verify(&self) -> Result<(), String> {
        for path in [&self.login_home, &self.codex_home, &self.cli] {
            checked_path(path)?;
        }
        if !slots::codex_logged_in(&self.login_home)
            || !slots::codex_logged_in(&self.codex_home)
            || !self
                .login_home
                .ancestors()
                .nth(4)
                .is_some_and(|home| slots::codex_executable(&self.cli, home))
        {
            return Err(rejected("codex_login.metadata"));
        }
        Ok(())
    }
}
