mod actor;
#[cfg(unix)]
pub use actor::recorded_steering;
mod child;
mod child_record;
pub mod dialect;
#[cfg(unix)]
mod idle;
pub mod retention;
// Agy-specific ACP rules ported from T3 Code; the resident adapter consumes them.
#[cfg(unix)]
pub use idle::{IdleRelay, poll_idle_relay};
mod model;
pub mod plan;
pub mod protocol;
#[cfg(unix)]
pub mod relay;
mod rpc;
pub mod session_files;
pub mod steering;
pub mod support;
mod turn;
pub mod turn_outcome;
mod wire;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod lifecycle_tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{LazyLock, Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};

use crate::services::agent_protocol::StreamMessage;
use crate::services::platform::BinaryResolution;
use crate::services::stream_json_cli::ProviderTurnRequest;
use crate::services::stream_json_cli::policy::ToolPolicy;
use crate::services::tui_o::store::agy_spool::{AgySpool, Failure as SpoolFailure};
use dialect::Dialect;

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

pub struct AcpTurn<'a> {
    pub destination: u64,
    pub request: ProviderTurnRequest,
    /// The turn's provider-session value, returned to turn_bridge byte for byte.
    pub shared_session: Option<&'a str>,
    /// `None` starts the installed `agy acp`.
    pub launch: Option<Launch>,
    pub spool: Option<&'a mut AgySpool>,
}

pub fn run_turn(turn: AcpTurn<'_>, sender: Sender<StreamMessage>) -> Result<(), String> {
    let AcpTurn {
        destination,
        request,
        shared_session,
        launch,
        mut spool,
    } = turn;
    let launch = match launch.map_or_else(|| installed(&request, destination), Ok) {
        Ok(launch) => launch,
        Err(error) => {
            if let Some(spool) = spool.as_deref_mut()
                && let Err(storage) = spool.fail(SpoolFailure::Preparation)
            {
                tracing::warn!(%storage, "agy acp preparation failure could not be recorded");
            }
            return Err(error);
        }
    };
    static NEXT_TURN: AtomicU64 = AtomicU64::new(1);
    let (events, _) = std::sync::mpsc::channel();
    let actor_request = actor::TurnRequest {
        turn: NEXT_TURN.fetch_add(1, Ordering::Relaxed),
        launch,
        text: request.prompt.clone(),
        model: request.model,
        system: request
            .system_prompt
            .clone()
            .filter(|system| !system.is_empty()),
        uuid_session: spool.is_some(),
        events,
    };
    let outputs = turn::Outputs {
        sender,
        spool,
        shared_session: shared_session.map(str::to_owned),
        cancel: request.cancel.as_deref(),
        conversation: None,
    };
    turn::drive(&actor_for(destination), actor_request, outputs)
}

static ACTORS: LazyLock<Mutex<HashMap<u64, actor::Handle>>> = LazyLock::new(Default::default);

pub async fn invalidate_selector(destination: u64) -> Result<(), String> {
    let handle = ACTORS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&destination)
        .cloned();
    let Some(handle) = handle else { return Ok(()) };
    let (reply, result) = tokio::sync::oneshot::channel();
    if !handle.send(actor::Event::Invalidate { reply }) {
        return Err("agy resident unavailable".into());
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), result)
        .await
        .map_err(|_| "agy resident invalidation timed out")?
        .map_err(|_| "agy resident stopped")?
}

fn actor_for(destination: u64) -> actor::Handle {
    ACTORS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(destination)
        .or_insert_with(|| actor::spawn(state_dir(destination), actor::CANCEL_GRACE))
        .clone()
}

fn state_dir(destination: u64) -> Option<PathBuf> {
    crate::config::runtime_root().map(|root| root.join("agy_acp").join(destination.to_string()))
}

/// The destination's provider launch; a recorded relay starts `agy acp` with this same value.
pub(crate) fn installed(request: &ProviderTurnRequest, destination: u64) -> Result<Launch, String> {
    let dialect = Dialect::named(request.provider.as_str())
        .ok_or("this provider has no recorded ACP launch")?;
    if !matches!(
        request.tool_policy.effective_for_stream_json(),
        ToolPolicy::ProviderDefault
    ) {
        return Err(format!(
            "UnsupportedToolPolicy: {} restricted tool policy is not proven",
            dialect.label()
        ));
    }
    let mut env = crate::services::provider_auth_profile::overlay_env_pairs(&request.auth_overlay);
    let resolution = match dialect {
        Dialect::Agy => crate::services::stream_json_cli::dialects::agy::resolve_agy_binary(),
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

#[cfg(all(any(test, feature = "test-support"), unix))]
mod fake_agent {
    use super::*;
    use crate::services::provider::CancelToken;
    use std::path::Path;
    use std::sync::{Arc, mpsc::channel};
    use std::time::Duration;

    /// Scripted ACP agent: answers the handshake, then behaves per mode.
    const AGENT: &str = r#"mode=$1; log=$2; echo $$ > "$log.pid"; held=; sid=sess-1
[ "$mode" = uuid ] && sid=7c9e6679-7425-40de-944b-e07fc1f90ae7
model_options() { printf '[{"id":"model","name":"Model","type":"select","currentValue":"%s","options":[{"group":"gemini","name":"Gemini","options":[{"value":"gemini-3.8-flash","name":"Flash"},{"value":"gemini-3.8-flash-lite","name":"Flash Lite"},{"value":"gemini-3.8-pro","name":"Pro"}]}]}]' "$1"; }
send() { printf '%s\n' "$1"; }
chunk() { send "{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"$sid\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"$1\"}}}}"; }
stop() { send "{\"jsonrpc\":\"2.0\",\"id\":$1,\"result\":{\"stopReason\":\"$2\"}}"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$log"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
  *'"method":"initialize"'*) [ "$mode" = auth ] && { send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"error\":{\"code\":-32000,\"message\":\"see https://login\"}}"; continue; }
    v=1; [ "$mode" = v2 ] && v=2; cap='{}'
    [ "$mode" = append ] && cap='{"_meta":{"antigravity":{"systemPrompt":{"append":true}}}}'
    send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":$v,\"agentCapabilities\":$cap}}" ;;
  *'"method":"session/new"'*) options=
    case "$mode" in
    selector) sid="selector-$$-$id" ;;
    model_missing) options=",\"configOptions\":$(model_options gemini-3.8-flash)" ;;
    model*) options=",\"configOptions\":$(model_options default)" ;;
    esac
    send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"$sid\"$options}}" ;;
  *'"method":"session/set_config_option"'*) held=$id
    case "$mode" in
    model_keep) send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"configOptions\":$(model_options default)}}"; continue ;;
    model_lite) send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"configOptions\":$(model_options gemini-3.8-flash)}}"; continue ;;
    esac
    # The first write of these modes gets a broken reply; later writes are answered normally.
    if [ ! -f "$log.broken" ]; then case "$mode" in
      model_empty) : > "$log.broken"; send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"configOptions\":[]}}"; continue ;;
      model_missing) : > "$log.broken"; send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{}}"; continue ;;
    esac; fi
    send '{"jsonrpc":"2.0","id":"model-barrier","method":"session/request_permission","params":{"sessionId":"sess-1","options":[]}}' ;;
  *'"id":"model-barrier"'*) : > "$log.ready"
    (
      while [ ! -f "$log.approve" ] && [ -f "$log.ready" ]; do sleep 0.02; done
      [ -f "$log.approve" ] || exit
      printf 'model-approved\n' >> "$log"
      send "{\"jsonrpc\":\"2.0\",\"id\":$held,\"result\":{\"configOptions\":$(model_options gemini-3.8-flash)}}"
    ) & ;;
  *'"method":"session/prompt"'*) case "$mode" in
    eof) exit 0 ;;
    delayed) sleep 3; chunk hello; stop "$id" end_turn ;;
    hang|cancel) held=$id ;;
    deaf) exec sleep 1000 ;;
    group|gcancel) sleep 1000 & echo $! > "$log.grandchild"; held=$id ;;
    perm) held=$id; send '{"jsonrpc":"2.0","id":"p","method":"session/request_permission","params":{"options":[{"optionId":"always","kind":"allow_always"},{"optionId":"once","kind":"allow_once"}]}}' ;;
    empty) stop $id end_turn ;;
    refusal) chunk hello; stop $id refusal ;;
    long) i=0; while [ $i -lt 30 ]; do chunk "line $i of a long answer\\n"; i=$((i+1)); done; stop $id end_turn ;;
    *) chunk hello; stop $id end_turn ;;
    esac ;;
  *'"outcome"'*) chunk hello; stop $held end_turn ;;
  *'"method":"session/cancel"'*) case "$mode" in cancel|gcancel) stop $held cancelled ;; esac ;;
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

    /// A turn on `destination`'s production actor, run as `run_turn` runs it, cancelled by `cancel`.
    pub fn acp_turn(
        destination: u64,
        dir: &Path,
        mode: &str,
        cancel: Arc<CancelToken>,
    ) -> std::thread::JoinHandle<(Result<(), String>, Vec<String>)> {
        acp_turn_with_model(destination, dir, mode, Some(cancel), None)
    }

    pub(super) fn acp_turn_with_model(
        destination: u64,
        dir: &Path,
        mode: &str,
        cancel: Option<Arc<CancelToken>>,
        model: Option<&str>,
    ) -> std::thread::JoinHandle<(Result<(), String>, Vec<String>)> {
        acp_turn_map(destination, dir, mode, cancel, model, |message| {
            format!("{message:?}")
        })
    }

    fn acp_turn_map<T: Send + 'static>(
        destination: u64,
        dir: &Path,
        mode: &str,
        cancel: Option<Arc<CancelToken>>,
        model: Option<&str>,
        map_message: fn(StreamMessage) -> T,
    ) -> std::thread::JoinHandle<(Result<(), String>, Vec<T>)> {
        use crate::services::provider_auth_profile::ProviderAuthOverlay;
        let request = ProviderTurnRequest {
            provider: crate::services::provider::ProviderKind::Antigravity,
            prompt: "hi".into(),
            system_prompt: None,
            tool_policy: Default::default(),
            model: model.map(str::to_owned),
            working_directory: dir.into(),
            session: None,
            timeout: Duration::ZERO,
            cancel,
            auth_overlay: ProviderAuthOverlay::default_for(
                crate::services::provider::ProviderKind::Antigravity,
            ),
        };
        let launch = Some(fake_launch(dir, mode));
        std::thread::spawn(move || {
            let (sender, rx) = channel();
            let turn = AcpTurn {
                destination,
                request,
                shared_session: None,
                launch,
                spool: None,
            };
            let result = run_turn(turn, sender);
            (result, rx.try_iter().map(map_message).collect())
        })
    }

    pub fn assert_refusal_account_quota_outcome() {
        use crate::domain::provider_error::has_account_quota_marker;
        use crate::test_support::wait::{WAIT_CAP, join_within};

        let dir = tempfile::tempdir().unwrap();
        let destination = rand::random();
        let turn = acp_turn_map(
            destination,
            dir.path(),
            "refusal",
            None,
            None,
            std::convert::identity,
        );
        let (result, messages) = join_within(turn, WAIT_CAP);
        actor_for(destination).send(actor::Event::Shutdown);

        assert_eq!(result, Ok(()));
        let [
            StreamMessage::Text { content },
            StreamMessage::Error { message, .. },
        ] = messages.as_slice()
        else {
            panic!("expected text and one error, got {messages:?}");
        };
        assert_eq!(content, "hello");
        assert!(
            has_account_quota_marker(&message.to_lowercase()),
            "{message}"
        );
    }
}
