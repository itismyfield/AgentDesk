//! The host pane runs the recorded relay, which owns the provider's pipes and lifetime.
//! AgentDesk connects as a client. The relay and provider survive its exit, crash, or redeploy.

#[path = "recorded_turn.rs"]
mod recorded_turn;
pub(crate) use recorded_turn::recover_prompt;
pub use recorded_turn::{PromptFailure, RecordedObserver, RecordedRequest, prompt_recorded};

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::journal::{check_socket, invalid, open_private};
use super::{Controller, Header, Relay};
use crate::services::agy_acp::Launch;
use crate::services::agy_acp::plan::RecordedStdio;
use crate::services::herdr_launch::{HERDR_PANE_ENV, HerdrLaunchEndpoint, unset_herdr_env};
use crate::services::process::reaping::CommandReapExt;
use crate::services::session_host::ServerWitness;
use crate::services::tui_prompt_dedupe::binding_context::{CONTEXT_ENV, context_path};

/// The spec handoff the pane command gives this binary; `run_from_args` serves it before parsing
/// arguments, so the relay needs no CLI surface and no server initialization.
pub const RELAY_ENV: &str = "AGENTDESK_AGY_ACP_RELAY_SPEC";
const SPEC: &str = "spec.json";
const RELAY: &str = "relay";

/// What the relay process needs: the execution's header and the provider launch, already
/// resolved, so the relay reads no AgentDesk configuration.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Spec {
    header: Header,
    dir: PathBuf,
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    unset_env: Vec<String>,
}

/// One prepared relay execution. Its directory is fresh: a surviving execution's endpoint, log or
/// spec is never reused.
#[derive(Debug)]
pub struct RelayLaunch {
    plan: RecordedStdio,
    header: Header,
    dir: PathBuf,
    cwd: PathBuf,
    command: String,
}

/// The parts of a host create a relay launch must match.
pub struct CreateView<'a> {
    pub endpoint: &'a HerdrLaunchEndpoint,
    pub label: &'a str,
    pub nonce: &'a str,
    pub cwd: &'a Path,
    pub command: &'a str,
    pub witness: &'a ServerWitness,
}

impl RelayLaunch {
    /// Writes a private spec under `root/<nonce>/` using the destination's direct `agy acp` launch.
    /// It keeps the auth overlay, unset keys, cwd, app-data-dir, auto-update and permission flags.
    pub fn prepare(
        root: &Path,
        plan: RecordedStdio,
        provider: &Launch,
        config_id: String,
        relay_entry: &Path,
    ) -> io::Result<Self> {
        let destination = plan
            .owner
            .channel_id
            .parse()
            .map_err(|_| invalid("relay destination is not a channel id"))?;
        let nonce = plan.nonce();
        let context = context_path(&plan.owner.provider, &nonce)?;
        let mut header = Header::new(destination, plan.execution_nonce, config_id);
        header.owner_node = Some(plan.owner.owner_node.clone());
        fs::create_dir_all(root)?;
        let base = root.join(nonce);
        fs::DirBuilder::new().mode(0o700).create(&base)?;
        let spec_path = base.join(SPEC);
        let spec = Spec {
            header: header.clone(),
            dir: base.join(RELAY),
            program: provider.program.clone(),
            args: provider.args.clone(),
            cwd: provider.cwd.clone(),
            env: resolved_env(provider),
            unset_env: provider
                .unset_env
                .iter()
                .cloned()
                .chain(HERDR_PANE_ENV.map(str::to_owned))
                .collect(),
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&spec_path)?;
        file.write_all(&serde_json::to_vec(&spec)?)?;
        file.sync_all()?;
        let quote = |path: &Path| crate::services::process::shell_escape(&path.to_string_lossy());
        // Herdr can inspect the child shell before it execs. Publish the binding
        // only in the relay's exec environment, after removing the pane variables.
        let environment = crate::config::test_instance::environment::relay_shell_environment()
            .map_err(io::Error::other)?;
        let child = format!(
            "{} && {environment}export {CONTEXT_ENV}=\"$1\" {RELAY_ENV}=\"$2\" && shift 2 && exec \"$@\"",
            unset_herdr_env(false)
        );
        let command = format!(
            "unset {CONTEXT_ENV} {RELAY_ENV} && /bin/sh -c {} relay {} {} {}",
            crate::services::process::shell_escape(&child),
            quote(&context),
            quote(&spec_path),
            quote(relay_entry)
        );
        Ok(Self {
            plan,
            header,
            dir: spec.dir,
            cwd: provider.cwd.clone(),
            command,
        })
    }

    pub(crate) fn inactive(
        root: &str,
        execution_nonce: &str,
        channel_id: &str,
        owner_node: &str,
        source: Option<&str>,
    ) -> io::Result<bool> {
        let Some(spec) = Self::owned_spec((root, execution_nonce, owner_node), source, channel_id)?
        else {
            return Ok(false);
        };
        Relay::inactive(&spec.dir, &spec.header, false)
    }

    pub(crate) fn unadmitted_for_recovery(
        owner: (&str, &str, &str),
        source: Option<&str>,
        (destination, turn_nonce): (std::num::NonZeroU64, uuid::Uuid),
    ) -> io::Result<bool> {
        let Some(spec) = Self::owned_spec(owner, source, &destination.to_string())? else {
            return Ok(false);
        };
        if turn_nonce.is_nil() {
            return Ok(false);
        }
        Relay::inactive(&spec.dir, &spec.header, true)
    }

    pub(crate) fn owned_spec(
        (root, execution_nonce, owner_node): (&str, &str, &str),
        source: Option<&str>,
        channel: &str,
    ) -> io::Result<Option<Spec>> {
        let nonce =
            uuid::Uuid::parse_str(execution_nonce).map_err(|_| invalid("invalid relay nonce"))?;
        let base = Path::new(root).join("ar").join(nonce.simple().to_string());
        super::journal::check_directory(&base)?;
        let spec: Spec = serde_json::from_reader(open_private(&base.join(SPEC))?)?;
        Ok((spec.header.destination.to_string() == channel
            && spec.dir == base.join(RELAY)
            && spec.header.execution_nonce == nonce
            && spec.header.owner_node.as_deref() == Some(owner_node)
            && source == Some(format!("{}:{}", spec.header.log_id, spec.dir.display()).as_str()))
        .then_some(spec))
    }

    pub fn reopen(
        root: &Path,
        plan: RecordedStdio,
        source: &str,
        provider: &Launch,
    ) -> io::Result<Self> {
        let (id, source) = source
            .split_once(':')
            .ok_or_else(|| invalid("invalid relay source"))?;
        let id = uuid::Uuid::parse_str(id).map_err(|_| invalid("invalid relay log id"))?;
        let base = root.join(plan.nonce());
        let dir = base.join(RELAY);
        if dir != Path::new(source) || !dir.canonicalize()?.starts_with(root.canonicalize()?) {
            return Err(invalid("relay source belongs to another runtime"));
        }
        let spec: Spec = serde_json::from_reader(open_private(&base.join(SPEC))?)?;
        let header = super::Prefix::header(&dir, id)?;
        if header != spec.header
            || spec.dir != dir
            || spec.cwd != provider.cwd
            || spec.program != provider.program
            || spec.args != provider.args
            || spec.env != resolved_env(provider)
            || !spec.unset_env.iter().map(String::as_str).eq(provider
                .unset_env
                .iter()
                .map(String::as_str)
                .chain(HERDR_PANE_ENV))
            || header.destination.to_string() != plan.owner.channel_id
            || header.owner_node.as_deref() != Some(plan.owner.owner_node.as_str())
            || header.execution_nonce != plan.execution_nonce
        {
            return Err(invalid("relay source differs from the launch"));
        }
        Ok(Self {
            plan,
            header,
            dir,
            cwd: spec.cwd,
            command: String::new(),
        })
    }

    pub(super) fn reattached(&self) -> bool {
        self.command.is_empty()
    }

    pub fn plan(&self) -> &RecordedStdio {
        &self.plan
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The relay's directory: its log and endpoint.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cancel_source(&self) -> Option<String> {
        Some(format!("{}:{}", self.header.log_id, self.dir.to_str()?))
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// One line for the pane; it starts the relay, never the provider itself.
    pub fn command(&self) -> &str {
        &self.command
    }

    /// A create for this execution must match the planned server, endpoint, owner label, nonce,
    /// working directory and command before it reaches the host.
    pub fn admit(&self, create: CreateView<'_>) -> Result<(), String> {
        if create.witness != &self.plan.witness {
            return Err("relay create witness differs from the plan".into());
        }
        if create.endpoint != &self.plan.endpoint || create.label != self.plan.owner.logical_key {
            return Err("relay create names another owner or endpoint".into());
        }
        if create.nonce != self.plan.nonce() {
            return Err("relay create nonce differs from the plan".into());
        }
        if create.cwd != self.cwd || create.command != self.command {
            return Err("relay create names another command".into());
        }
        Ok(())
    }

    /// Attaches to this execution's endpoint with its own header. An endpoint that serves another
    /// execution holds the attach. A ready socket is not a ready ACP session.
    pub async fn attach(&self, within: Duration) -> io::Result<Controller> {
        self.attach_for_turn(within, true).await
    }

    async fn attach_for_turn(&self, within: Duration, steering: bool) -> io::Result<Controller> {
        let deadline = Instant::now() + within;
        while let Err(error) = check_socket(&self.dir) {
            if Instant::now() >= deadline {
                return Err(error);
            }
            let retry = Instant::now() + Duration::from_millis(20);
            tokio::time::sleep_until(retry.min(deadline)).await;
        }
        tokio::time::timeout_at(
            deadline,
            Controller::attach_for_turn(&self.dir, &self.header, steering),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "relay attach timed out"))?
    }
}

/// The resolver's PATH, unless the launch unsets it, then the launch's own variables: the order
/// the direct child applies them in.
fn resolved_env(provider: &Launch) -> Vec<(String, String)> {
    let mut command = std::process::Command::new(&provider.program);
    if let Some(resolution) = &provider.resolution {
        crate::services::platform::apply_binary_resolution(&mut command, resolution);
    }
    let resolved = command.get_envs().filter_map(|(key, value)| {
        let key = key.to_string_lossy().into_owned();
        let kept = !provider.unset_env.contains(&key);
        Some((key, value?.to_string_lossy().into_owned())).filter(|_| kept)
    });
    resolved.chain(provider.env.iter().cloned()).collect()
}

/// The relay process: reads its private spec, claims the fresh relay directory, starts the
/// provider in its own process group and serves until the provider exits.
pub async fn serve(spec_path: &Path) -> io::Result<()> {
    let mut body = Vec::new();
    open_private(spec_path)?.read_to_end(&mut body)?;
    let spec: Spec = serde_json::from_slice(&body).map_err(|_| invalid("invalid relay spec"))?;
    if spec_path.parent().map(|base| base.join(RELAY)) != Some(spec.dir.clone()) {
        return Err(invalid("relay spec names another directory"));
    }
    let relay = Relay::create(&spec.dir, spec.header)?;
    let mut command = std::process::Command::new(&spec.program);
    crate::services::process::configure_child_process_group(&mut command);
    for key in &spec.unset_env {
        command.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"HERDR_") {
            command.env_remove(key);
        }
    }
    command.env_remove(RELAY_ENV);
    command.envs(
        spec.env
            .into_iter()
            .filter(|(key, _)| !key.starts_with("HERDR_")),
    );
    if let Err(error) =
        crate::config::test_instance::environment::configure_child_command(&mut command)
    {
        return relay.fail_before_spawn(io::Error::other(error)).await;
    }
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    match command.spawn_reaping() {
        Ok(child) => relay.run_reaping(child).await,
        Err(error) => relay.fail_before_spawn(error).await,
    }
}

/// The relay process's entry when this binary was started with a spec handoff; `None` otherwise.
pub fn run_from_env() -> Option<Result<(), String>> {
    let spec = PathBuf::from(std::env::var_os(RELAY_ENV)?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    Some(match runtime {
        Ok(runtime) => runtime
            .block_on(serve(&spec))
            .map_err(|error| format!("agy acp relay: {error}")),
        Err(error) => Err(format!("agy acp relay runtime: {error}")),
    })
}
