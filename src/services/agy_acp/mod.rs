mod actor {
    pub mod recorded_steering;
}
pub use actor::recorded_steering;
mod child;
mod child_record;
pub mod dialect;
mod idle;
pub mod retention;
pub use idle::{
    IdleRelay, Outdated, can_leave_quiet, close_relay, end_relay, holds_background, leave_outdated,
    leave_quiet, outdated_rest,
};
mod model;
pub use model::{ModelOptions, Settings, effort_suffix};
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

#[cfg(feature = "test-support")]
pub fn foreground_prompt_for_test(previous: &str, system: &str, text: &str) -> serde_json::Value {
    let applied = wire::system_hash(previous);
    wire::foreground_prompt("fixture", text, Some(system), Some(applied)).0
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use relay::lifecycle_tests;

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use crate::services::platform::BinaryResolution;
mod request;
use dialect::Dialect;
pub use request::{ProviderTurnRequest, ToolPolicy, compose_envelope, refresh_guide};

pub use crate::config::runtime_settings::AgyAcpConfig;

pub use boot_switch::ENABLED;

mod boot_switch {
    use std::sync::atomic::AtomicBool;

    pub static ENABLED: AtomicBool = AtomicBool::new(false);
}

#[cfg(not(windows))]
const ADAPTERS: &str = "acp-agents/node_modules/.bin";
pub const RESTRICTED_TOOLS: &str = "공식 통신에서는 봇의 읽기 전용 도구 제한을 보장할 수 없어요.";
pub const MISSING_ADAPTER: &str = "공식 통신 프로그램이 설치되어 있지 않아요.";
pub const NODE_REQUIRED: &str = "공식 방식은 Node 22 이상이 필요해요.";

pub(crate) fn missing_node() -> bool {
    std::env::var_os("AGENTDESK_WSL_NODE_MISSING").is_some()
}

#[cfg(any(windows, test))]
pub fn windows_adapter_entry(root: &std::path::Path, dialect: Dialect) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};
    let invalid = || {
        Error::new(
            ErrorKind::InvalidData,
            "ACP adapter version or package is invalid",
        )
    };
    let adapter = dialect.adapter().ok_or_else(invalid)?;
    let name = format!("@agentclientprotocol/{}", adapter.entry);
    let pins: serde_json::Value =
        serde_json::from_str(include_str!("../../../sidecars/acp-agents/package.json"))
            .map_err(|_| invalid())?;
    let expected = pins["dependencies"][&name].as_str().ok_or_else(invalid)?;
    let package = root.join("acp-agents/node_modules").join(&name);
    let installed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(package.join("package.json"))?)
            .map_err(|_| invalid())?;
    if installed["version"].as_str() != Some(expected) {
        return Err(invalid());
    }
    let entry = package.join("dist/index.js");
    if !entry.metadata()?.is_file() {
        return Err(invalid());
    }
    Ok(entry)
}

#[cfg(windows)]
pub fn windows_node() -> Option<PathBuf> {
    crate::services::platform::binary_resolver::resolve_binary_with_login_shell("node.exe")
        .map(PathBuf::from)
}

pub static CLAUDE_CLI: OnceLock<fn() -> Result<BinaryResolution, String>> = OnceLock::new();

pub(crate) const AUTO_COMPACT_ENV: &str = "AGY_CLI_AUTO_COMPACT_OVERRIDE";
const CODE_MODE_ENV: &str = "CLAUDE_CODE_EXPERIMENTAL_CODE_MODE";

pub const ACP_ARGS: [&str; 4] = [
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

    pub fn start_new(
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

pub fn installed(request: &ProviderTurnRequest, destination: u64) -> Result<Launch, String> {
    let dialect = Dialect::named(request.provider.as_str())
        .ok_or("this provider has no recorded ACP launch")?;
    if request.tool_policy != ToolPolicy::ProviderDefault {
        return Err(RESTRICTED_TOOLS.into());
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
        #[cfg(unix)]
        let cli = match request.auth_overlay.cswap_account.as_deref() {
            Some(alias) => crate::services::cswap::project_cli(alias, &cli)?,
            None => cli,
        };
        env.push((adapter.cli_env.into(), cli));
        #[cfg(windows)]
        {
            let root =
                crate::config::runtime_root().ok_or("ACP adapter runtime root unavailable")?;
            let entry = windows_adapter_entry(&root, dialect)
                .map_err(|_| "고정 버전 통신 프로그램을 설치하고 초기화를 확인하세요.")?;
            let node = windows_node().ok_or("Node.js 22 이상이 필요해요.")?;
            (node, vec![entry.to_string_lossy().into_owned()])
        }
        #[cfg(not(windows))]
        {
            if missing_node() {
                return Err(NODE_REQUIRED.into());
            }
            let entry = crate::config::runtime_root()
                .map(|root| root.join(ADAPTERS).join(adapter.entry))
                .filter(|entry| entry.is_file())
                .ok_or(MISSING_ADAPTER)?;
            (entry, Vec::new())
        }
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

#[cfg(test)]
mod adapter_install_tests {
    use super::*;

    #[test]
    fn windows_adapter_requires_the_pinned_package_and_real_javascript_entry() {
        let root = tempfile::tempdir().unwrap();
        let pins: serde_json::Value =
            serde_json::from_str(include_str!("../../../sidecars/acp-agents/package.json"))
                .unwrap();
        for dialect in [Dialect::Claude, Dialect::Codex] {
            let name = format!("@agentclientprotocol/{}", dialect.adapter().unwrap().entry);
            let package = root.path().join("acp-agents/node_modules").join(&name);
            assert_eq!(
                windows_adapter_entry(root.path(), dialect)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::NotFound
            );
            std::fs::create_dir_all(package.join("dist")).unwrap();
            std::fs::write(package.join("package.json"), r#"{"version":"0.0.0"}"#).unwrap();
            assert_eq!(
                windows_adapter_entry(root.path(), dialect)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::InvalidData
            );
            let manifest = serde_json::json!({"version": pins["dependencies"][&name]});
            std::fs::write(package.join("package.json"), manifest.to_string()).unwrap();
            assert_eq!(
                windows_adapter_entry(root.path(), dialect)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::NotFound
            );
            let entry = package.join("dist/index.js");
            std::fs::write(&entry, "").unwrap();
            assert_eq!(windows_adapter_entry(root.path(), dialect).unwrap(), entry);
        }
    }
}
