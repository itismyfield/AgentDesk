//! Human-authored Antigravity turns through a resident `agy acp` client (ACP v1),
//! behind `agy_acp.enabled`, read once at boot. Off by default: turns keep `agy --print`.

mod actor;
mod child;
mod model;
pub mod plan;
#[cfg(unix)]
pub mod relay;
mod rpc;
mod turn;
mod wire;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod lifecycle_tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::services::agent_protocol::StreamMessage;
use crate::services::platform::BinaryResolution;
use crate::services::stream_json_cli::ProviderTurnRequest;
use crate::services::stream_json_cli::policy::ToolPolicy;
use crate::services::tui_o::store::agy_spool::{AgySpool, Failure as SpoolFailure};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgyAcpConfig {
    /// Routes human-authored Antigravity turns through `agy acp`; false keeps `agy --print`.
    #[serde(default)]
    pub enabled: bool,
}

impl AgyAcpConfig {
    pub fn is_default(&self) -> bool {
        !self.enabled
    }
}

/// Set once per boot: a config reload never moves running sessions between paths.
pub static ENABLED: AtomicBool = AtomicBool::new(false);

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

fn actor_for(destination: u64) -> actor::Handle {
    static ACTORS: LazyLock<Mutex<HashMap<u64, actor::Handle>>> = LazyLock::new(Default::default);
    ACTORS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(destination)
        .or_insert_with(|| actor::spawn(state_dir(destination), actor::DEADLINES))
        .clone()
}

fn state_dir(destination: u64) -> Option<PathBuf> {
    crate::config::runtime_root().map(|root| root.join("agy_acp").join(destination.to_string()))
}

/// The destination's provider launch; a recorded relay starts `agy acp` with this same value.
pub fn installed(request: &ProviderTurnRequest, destination: u64) -> Result<Launch, String> {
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
    if let Some(tmp) = state_dir(destination).map(|dir| dir.join("tmp")) {
        std::fs::create_dir_all(&tmp).map_err(|error| format!("agy acp TMPDIR: {error}"))?;
        env.push(("TMPDIR".into(), tmp.to_string_lossy().into_owned()));
    }
    let args = [
        "acp",
        "--dangerously-skip-permissions",
        "--app-data-dir",
        "antigravity-acp",
    ];
    Ok(Launch {
        program: program.into(),
        resolution: Some(resolution),
        args: args.map(str::to_owned).to_vec(),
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
model_options() { printf '[{"id":"model","name":"Model","type":"select","currentValue":"%s","options":[{"group":"gemini","name":"Gemini","options":[{"value":"gemini-3.8-flash","name":"Flash"}]}]}]' "$1"; }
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
    [ "$mode" = model ] && options=",\"configOptions\":$(model_options default)"
    send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"$sid\"$options}}" ;;
  *'"method":"session/set_config_option"'*) held=$id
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
    hang|cancel) held=$id ;;
    deaf) exec sleep 1000 ;;
    group|gcancel) sleep 1000 & echo $! > "$log.grandchild"; held=$id ;;
    perm) held=$id; send '{"jsonrpc":"2.0","id":"p","method":"session/request_permission","params":{"options":[{"optionId":"always","kind":"allow_always"},{"optionId":"once","kind":"allow_once"}]}}' ;;
    empty) stop $id end_turn ;;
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

    fn acp_turn_with_model(
        destination: u64,
        dir: &Path,
        mode: &str,
        cancel: Option<Arc<CancelToken>>,
        model: Option<&str>,
    ) -> std::thread::JoinHandle<(Result<(), String>, Vec<String>)> {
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
            (
                result,
                rx.try_iter()
                    .map(|message| format!("{message:?}"))
                    .collect(),
            )
        })
    }

    #[cfg(test)]
    pub(super) fn check_model_selection() {
        use super::lifecycle_tests::{eventually, log};
        use crate::test_support::wait::{WAIT_CAP, join_within};
        use serde_json::{Value, json};

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let model = "gemini-3.8-flash-high";
        let destination = rand::random();
        let turn = acp_turn_with_model(destination, dir, "model", None, Some(model));
        // The permission round trip drains requests written before the model response.
        let ready = dir.join("model.log.ready");
        assert!(eventually(WAIT_CAP, || {
            ready.exists() || log(dir, "model").contains("session/prompt")
        }));
        let before = log(dir, "model");
        assert_eq!(before.matches("session/prompt").count(), 0, "{before}");
        assert!(ready.exists(), "{before}");
        let selection = before
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|line| line["method"] == "session/set_config_option")
            .unwrap();
        assert_eq!(
            selection["params"],
            json!({"sessionId":"sess-1","configId":"model","value":model})
        );

        std::fs::write(dir.join("model.log.approve"), []).unwrap();
        let (result, messages) = join_within(turn, WAIT_CAP);
        assert_eq!(result, Ok(()), "{messages:?}");
        let after = log(dir, "model");
        assert_eq!(after.matches("session/prompt").count(), 1, "{after}");
        assert!(
            after
                .split_once("model-approved")
                .unwrap()
                .1
                .contains("session/prompt")
        );
        actor_for(destination).send(actor::Event::Shutdown);

        let tmp = tempfile::tempdir().unwrap();
        let destination = rand::random();
        let turn = acp_turn_with_model(
            destination,
            tmp.path(),
            "model",
            None,
            Some("missing-model"),
        );
        let (result, messages) = join_within(turn, WAIT_CAP);
        assert!(
            result
                .unwrap_err()
                .contains("model 'missing-model' is unavailable")
        );
        assert!(messages.is_empty(), "{messages:?}");
        let transcript = log(tmp.path(), "model");
        assert!(transcript.contains("session/new"), "{transcript}");
        assert_eq!(
            transcript.matches("session/prompt").count(),
            0,
            "{transcript}"
        );
        actor_for(destination).send(actor::Event::Shutdown);
    }
}
