#[cfg(unix)]
mod child;
mod child_record;
#[cfg(unix)]
mod idle;
#[cfg(unix)]
#[path = "actor/recorded_steering.rs"]
pub mod recorded_steering;
pub mod retention;
// Agy-specific ACP rules ported from T3 Code; the resident adapter consumes them.
#[cfg(unix)]
pub use idle::{IdleRelay, poll_idle_relay};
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
pub mod lifecycle_tests;

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};

use crate::services::platform::BinaryResolution;
use crate::services::stream_json_cli::ProviderTurnRequest;
use crate::services::stream_json_cli::policy::ToolPolicy;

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

fn state_dir(destination: u64) -> Option<PathBuf> {
    crate::config::runtime_root().map(|root| root.join("agy_acp").join(destination.to_string()))
}

/// The destination's provider launch; a recorded relay starts `agy acp` with this same value.
pub(crate) fn installed(request: &ProviderTurnRequest, destination: u64) -> Result<Launch, String> {
    if !matches!(
        request.tool_policy.effective_for_stream_json(),
        ToolPolicy::ProviderDefault
    ) {
        return Err(
            "UnsupportedToolPolicy: Antigravity restricted tool policy is not proven".into(),
        );
    }
    let resolution = crate::services::stream_json_cli::dialects::agy::resolve_agy_binary();
    let program = resolution
        .resolved_path
        .clone()
        .ok_or_else(|| "Antigravity CLI (agy) not found".to_string())?;
    let mut env = crate::services::provider_auth_profile::overlay_env_pairs(&request.auth_overlay);
    env.push(("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "1".into()));
    if crate::config::allows_host_defaults()
        && let Some(tmp) = state_dir(destination).map(|dir| dir.join("tmp"))
    {
        std::fs::create_dir_all(&tmp).map_err(|error| format!("agy acp TMPDIR: {error}"))?;
        env.push(("TMPDIR".into(), tmp.to_string_lossy().into_owned()));
    }
    Ok(Launch {
        program: program.into(),
        resolution: Some(resolution),
        args: ACP_ARGS.map(str::to_owned).to_vec(),
        cwd: request.working_directory.clone(),
        env,
        unset_env: crate::services::provider_auth_profile::overlay_unset_keys(
            &request.auth_overlay,
        ),
    })
}

#[cfg(all(any(test, feature = "test-support"), unix))]
mod fake_agent {
    use super::*;
    use std::path::Path;

    /// Scripted ACP agent: answers the handshake, then behaves per mode.
    const AGENT: &str = r#"mode=$1; log=$2; echo $$ > "$log.pid"; held=; sid=sess-1
[ "$mode" = uuid ] && sid=7c9e6679-7425-40de-944b-e07fc1f90ae7
send() { printf '%s\n' "$1"; }
chunk() { send "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"$sid\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$1\"}}}}"; }
stop() { send "{\"jsonrpc\":\"2.0\",\"id\":$1,\"result\":{\"stopReason\":\"$2\"}}"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
  *'"method":"initialize"'*) [ "$mode" = auth ] && { send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32000,\"message\":\"see https://login\"}}"; continue; }
    send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}" ;;
  *'"method":"session/new"'*)
    send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"$sid\"}}" ;;
  *'"method":"session/prompt"'*) case "$mode" in
    cancel) held=$id ;;
    *) chunk hello; stop $id end_turn ;;
    esac ;;
  *'"method":"session/cancel"'*) case "$mode" in cancel) stop $held cancelled ;; esac ;;
  esac
done
"#;

    pub fn fake_launch(dir: &Path, mode: &str) -> Launch {
        let script = dir.join("agent.sh");
        std::fs::write(&script, AGENT).unwrap();
        let log = dir.join(format!("{mode}.log"));
        Launch {
            program: "/bin/sh".into(),
            resolution: None,
            args: vec![
                script.display().to_string(),
                mode.into(),
                log.display().to_string(),
            ],
            cwd: dir.into(),
            env: Vec::new(),
            unset_env: Vec::new(),
        }
    }
}
