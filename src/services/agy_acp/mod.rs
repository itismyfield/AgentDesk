mod actor {
    pub mod recorded_steering;
}
pub use actor::recorded_steering;
mod child;
mod child_record;
pub mod dialect;
mod idle;
pub mod retention;
pub use idle::{IdleRelay, close_relay, end_relay, leave_quiet};
mod model;
pub use model::{ModelOptions, effort_suffix};
pub mod plan;
pub mod protocol;
pub mod relay;
mod rpc;
pub use rpc::login_required;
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

pub use boot_switch::ENABLED;

mod boot_switch {
    use std::sync::atomic::AtomicBool;

    pub static ENABLED: AtomicBool = AtomicBool::new(false);
}

const ADAPTERS: &str = "acp-agents/node_modules/.bin";

pub static CLAUDE_CLI: OnceLock<fn() -> Result<BinaryResolution, String>> = OnceLock::new();

pub(crate) const AUTO_COMPACT_ENV: &str = "AGY_CLI_AUTO_COMPACT_OVERRIDE";
const CODE_MODE_ENV: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";

const ACP_ARGS: [&str; 4] = [
    "acp",
    "--dangerously-skip-permissions",
    "--app-data-dir",
    "antigravity-acp",
];

pub fn install(config: &crate::config::Config) {
    ENABLED.store(config.agy_acp.enabled, Ordering::Relaxed);
}

#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub resolution: Option<BinaryResolution>,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub unset_env: Vec<String>,
}

impl Launch {
    pub fn supported(&self, dialect: Dialect) -> Result<(), String> {
        let (Some(required), Some(resolution)) = (dialect.minimum_cli(), &self.resolution) else {
            return Ok(());
        };
        let path = resolution.resolved_path.as_deref().unwrap_or_default();
        let (version, _) =
            crate::services::platform::binary_resolver::probe_resolved_binary_version(
                path, resolution,
            );
        let number = version.as_deref().map(|text| {
            let start = text.find(|c: char| c.is_ascii_digit());
            &text[start.unwrap_or(text.len())..]
        });
        if support::parse_version(number).is_some_and(|found| found >= required) {
            return Ok(());
        }
        Err(format!(
            "{} CLI {} 이상이 필요해요. 지금 버전은 {}이에요.",
            dialect.label(),
            required.map(|part| part.to_string()).join("."),
            version.as_deref().unwrap_or("확인하지 못한 버전")
        ))
    }

    pub(crate) fn start_new(
        &mut self,
        request: &ProviderTurnRequest,
        destination: u64,
        resume: Option<&str>,
    ) -> Result<(), String> {
        self.supported(Dialect::named(request.provider.as_str()).unwrap_or_default())?;
        let mode = match request.code_mode {
            Some(find) => find(request, destination, resume)?,
            None => None,
        };
        let value = mode.map(|on| if on { "1" } else { "0" });
        self.env
            .extend(value.map(|value| (CODE_MODE_ENV.into(), value.into())));
        Ok(())
    }
}

fn state_dir(destination: u64) -> Option<PathBuf> {
    crate::config::runtime_root().map(|root| root.join("agy_acp").join(destination.to_string()))
}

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
    env.extend(request.env.iter().cloned());
    let mut unset_env =
        crate::services::provider_auth_profile::overlay_unset_keys(&request.auth_overlay);
    unset_env.extend(dialect.withheld_env());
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
            .ok_or("공식 통신 프로그램이 설치되어 있지 않아요.")?;
        env.push((adapter.cli_env.into(), cli));
        (entry, Vec::new())
    } else {
        env.push(("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "1".into()));
        if let Some(percent) = request
            .compact_percent
            .filter(|percent| (1..=100).contains(percent))
        {
            env.push((AUTO_COMPACT_ENV.into(), format!("{percent}%")));
        }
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
        unset_env,
    })
}
