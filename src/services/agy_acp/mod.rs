#[cfg(unix)]
mod actor {
    pub mod recorded_steering;
}
#[cfg(unix)]
pub use actor::recorded_steering;
#[cfg(unix)]
mod child;
mod child_record;
pub mod dialect;
#[cfg(unix)]
mod idle;
pub mod retention;
#[cfg(unix)]
pub use idle::{IdleRelay, RelayRetirement, poll_idle_relay};
#[cfg(unix)]
mod model;
pub mod plan;
pub mod protocol;
#[cfg(unix)]
pub mod relay;
mod rpc;
pub mod session_files;
pub mod steering;
pub mod support;
pub mod turn_outcome;
mod wire;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use relay::lifecycle_tests;

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::services::platform::BinaryResolution;
mod request;
use dialect::Dialect;
pub use request::{ProviderTurnRequest, ToolPolicy, compose_envelope};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyAcpConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_translate_endpoint: Option<String>,
}

impl AgyAcpConfig {
    pub(crate) fn is_default(&self) -> bool {
        !self.enabled && self.thinking_translate_endpoint.is_none()
    }
}

/// Set once per boot: a config reload never moves running sessions between paths.
pub use boot_switch::ENABLED;

mod boot_switch {
    use std::sync::atomic::AtomicBool;

    pub static ENABLED: AtomicBool = AtomicBool::new(false);
}

const ADAPTERS: &str = "acp-agents/node_modules/.bin";

pub static CLAUDE_CLI: OnceLock<fn() -> Result<BinaryResolution, String>> = OnceLock::new();

const ACP_ARGS: [&str; 4] = [
    "acp",
    "--dangerously-skip-permissions",
    "--app-data-dir",
    "antigravity-acp",
];

pub fn install(config: &crate::config::Config) {
    ENABLED.store(config.agy_acp.enabled, Ordering::Relaxed);
}

/// How a destination's child is started.
#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub resolution: Option<BinaryResolution>,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub unset_env: Vec<String>,
}

pub fn installed_profile() -> Option<PathBuf> {
    let login = crate::config::test_instance::environment::provider_home("antigravity").ok()?;
    session_files::profile_dir(|key| match &login {
        Some(home) => (key == session_files::HOME_KEY).then(|| home.into()),
        None => std::env::var_os(key),
    })
}

fn state_dir(destination: u64) -> Option<PathBuf> {
    crate::config::runtime_root().map(|root| root.join("agy_acp").join(destination.to_string()))
}

/// The destination's provider launch; a recorded relay starts `agy acp` with this same value.
pub(crate) fn installed(request: &ProviderTurnRequest, destination: u64) -> Result<Launch, String> {
    let dialect = Dialect::named(request.provider.as_str())
        .ok_or("this provider has no recorded ACP launch")?;
    if request.tool_policy != ToolPolicy::ProviderDefault {
        return Err(format!(
            "UnsupportedToolPolicy: {} restricted tool policy is not proven",
            dialect.label()
        ));
    }
    let mut env = crate::services::provider_auth_profile::overlay_env_pairs(&request.auth_overlay);
    let resolution = match dialect {
        Dialect::Agy => crate::services::platform::resolve_agy_binary(),
        Dialect::Claude => CLAUDE_CLI
            .get()
            .ok_or("Claude CLI resolver not registered")?()?,
        Dialect::Codex => crate::services::platform::resolve_provider_binary(dialect.id()),
    };
    let cli = resolution
        .resolved_path
        .clone()
        .ok_or_else(|| match dialect {
            Dialect::Agy => "Antigravity CLI (agy) not found".to_string(),
            _ => format!("{} CLI not found", dialect.label()),
        })?;
    let (program, args) = if let Some(adapter) = dialect.adapter() {
        let entry = crate::config::runtime_root()
            .map(|root| root.join(ADAPTERS).join(adapter.entry))
            .filter(|entry| entry.is_file())
            .ok_or_else(|| format!("{} ACP adapter not found", dialect.label()))?;
        env.push((adapter.cli_env.into(), cli));
        (entry, Vec::new())
    } else {
        env.push(("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "1".into()));
        if crate::config::allows_host_defaults()
            && let Some(tmp) = state_dir(destination).map(|dir| dir.join("tmp"))
        {
            std::fs::create_dir_all(&tmp).map_err(|error| format!("agy acp TMPDIR: {error}"))?;
            env.push(("TMPDIR".into(), tmp.to_string_lossy().into_owned()));
        }
        (cli.into(), ACP_ARGS.map(str::to_owned).to_vec())
    };
    Ok(Launch {
        program,
        resolution: Some(resolution),
        args,
        cwd: request.working_directory.clone(),
        env,
        unset_env: crate::services::provider_auth_profile::overlay_unset_keys(
            &request.auth_overlay,
        ),
    })
}
