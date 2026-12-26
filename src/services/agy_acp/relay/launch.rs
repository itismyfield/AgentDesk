#[path = "recorded_turn.rs"]
mod recorded_turn;
pub use recorded_turn::{
    PromptFailure, RecordedObserver, RecordedRequest, TurnDisplay, last_model_options,
    prompt_recorded, recorded_state, recover_prompt,
};

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::journal::{check_socket, create_directory, invalid, open_private};
use super::{Controller, Header, Relay};
use crate::services::agy_acp::Launch;
use crate::services::agy_acp::plan::RecordedStdio;
use crate::services::herdr_launch::HERDR_PANE_ENV;
#[cfg(unix)]
use crate::services::herdr_launch::HerdrLaunchEndpoint;
#[cfg(unix)]
use crate::services::herdr_launch::unset_herdr_env;
use crate::services::platform::private_file::create_private;
#[cfg(unix)]
use crate::services::process::reaping::CommandReapExt;
#[cfg(unix)]
use crate::services::session_host::ServerWitness;
use crate::services::tui_prompt_dedupe::binding_context::{CONTEXT_ENV, context_path};

pub const RELAY_ENV: &str = "AGENTDESK_AGY_ACP_RELAY_SPEC";
const SPEC: &str = "spec.json";
const RELAY: &str = "relay";

#[cfg(windows)]
pub fn agy_process_ended(
    record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
) -> bool {
    let ended = RelayLaunch::runs(record, Duration::ZERO);
    record.location.is_none() && matches!(ended, Ok(Some(false)))
}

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

#[derive(Debug)]
pub struct RelayLaunch {
    plan: RecordedStdio,
    header: Header,
    dir: PathBuf,
    cwd: PathBuf,
    command: String,
    profile: Option<PathBuf>,
}

#[cfg(unix)]
pub struct CreateView<'a> {
    pub endpoint: &'a HerdrLaunchEndpoint,
    pub label: &'a str,
    pub nonce: &'a str,
    pub cwd: &'a Path,
    pub command: &'a str,
    pub witness: &'a ServerWitness,
}

fn lifetime_lock(base: &Path) -> io::Result<fs::File> {
    #[cfg(unix)]
    {
        fs::File::open(base)
    }
    #[cfg(windows)]
    {
        open_private(&base.join(SPEC))
    }
}

pub fn retention_status(
    base: &Path,
    protected: &std::collections::HashSet<uuid::Uuid>,
) -> io::Result<(u64, bool)> {
    super::journal::check_directory(base)?;
    let spec: Spec = serde_json::from_reader(open_private(&base.join(SPEC))?)?;
    let header = &spec.header;
    if spec.dir != base.join(RELAY)
        || base.file_name()
            != Some(std::ffi::OsStr::new(
                &header.execution_nonce.simple().to_string(),
            ))
        || header.destination == 0
    {
        return Err(invalid("invalid relay retention identity"));
    }
    let base_lock = lifetime_lock(base)?;
    let released = base_lock.try_lock().is_ok()
        && Relay::released(&spec.dir, header, protected).unwrap_or(false);
    Ok((header.destination, released))
}

#[cfg(unix)]
fn relay_command(context: &Path, spec_path: &Path, relay_entry: &Path) -> io::Result<String> {
    let quote = |path: &Path| crate::services::process::shell_escape(&path.to_string_lossy());
    let environment = crate::config::test_instance::environment::relay_shell_environment()
        .map_err(io::Error::other)?;
    let child = format!(
        "{} && {environment}export {CONTEXT_ENV}=\"$1\" {RELAY_ENV}=\"$2\" && shift 2 && exec \"$@\"",
        unset_herdr_env(false)
    );
    Ok(format!(
        "unset {CONTEXT_ENV} {RELAY_ENV} && /bin/sh -c {} relay {} {} {}",
        crate::services::process::shell_escape(&child),
        quote(context),
        quote(spec_path),
        quote(relay_entry)
    ))
}

#[cfg(windows)]
const DETACH_ENV: &str = "AGENTDESK_AGY_ACP_DETACH";

#[cfg(windows)]
fn relay_command(context: &Path, spec_path: &Path, relay_entry: &Path) -> io::Result<String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let quote = |path: &Path| {
        path.to_str()
            .map(|s| s.replace('\'', "''"))
            .ok_or_else(|| invalid("invalid relay path"))
    };
    let script = format!(
        "$env:{CONTEXT_ENV}='{}'; $env:{RELAY_ENV}='{}'; $env:{DETACH_ENV}='1'; & '{}'; exit $LASTEXITCODE",
        quote(context)?,
        quote(spec_path)?,
        quote(relay_entry)?
    );
    let encoded = STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    Ok(format!(
        "powershell.exe -NoProfile -NonInteractive -EncodedCommand {encoded}"
    ))
}

#[cfg(windows)]
fn detached_command() -> io::Result<std::process::Command> {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
    };
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS)
        .env_remove(DETACH_ENV)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

#[cfg(windows)]
fn run_detached() -> io::Result<()> {
    let status = detached_command()?.status()?;
    if !status.success() {
        return Err(io::Error::other(format!("relay exited with {status}")));
    }
    Ok(())
}

impl RelayLaunch {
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
        #[cfg(unix)]
        let publication = fs::File::open(root.join(".."))?;
        #[cfg(unix)]
        publication.lock_shared()?;
        let base = root.join(nonce);
        create_directory(&base)?;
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
        let mut file = create_private(&spec_path, false)?;
        file.write_all(&serde_json::to_vec(&spec)?)?;
        file.sync_all()?;
        #[cfg(unix)]
        drop(publication);
        let command = relay_command(&context, &spec_path, relay_entry)?;
        Ok(Self {
            plan,
            header,
            dir: spec.dir,
            cwd: provider.cwd.clone(),
            command,
            profile: provider.transcript_profile(),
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

    #[cfg(windows)]
    pub(crate) fn runs(
        record: &crate::db::dispatched_sessions::hosted_execution::HostedExecution,
        quiet: Duration,
    ) -> io::Result<Option<bool>> {
        let owner = &record.owner;
        let id = (
            &*owner.runtime_root,
            &*record.execution_nonce,
            &*owner.owner_node,
        );
        let source = record.source_ref.initial_source.as_deref();
        let Some(spec) = Self::owned_spec(id, source, &owner.channel_id)? else {
            return Ok(None);
        };
        let base = spec
            .dir
            .parent()
            .ok_or_else(|| invalid("missing relay base"))?;
        let lock = lifetime_lock(base)?;
        match lock.try_lock() {
            Ok(()) => {
                let age = lock.metadata()?.modified()?.elapsed().unwrap_or_default();
                Ok((age >= quiet).then_some(false))
            }
            Err(fs::TryLockError::WouldBlock) => Ok(Some(true)),
            Err(fs::TryLockError::Error(error)) => Err(error),
        }
    }

    #[cfg(windows)]
    pub fn start(&self) -> io::Result<()> {
        let base = self
            .dir
            .parent()
            .ok_or_else(|| invalid("missing relay base"))?;
        detached_command()?
            .env(RELAY_ENV, base.join(SPEC))
            .spawn()
            .map(drop)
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
        let differing = [
            ("header", header != spec.header),
            ("dir", spec.dir != dir),
            ("cwd", spec.cwd != provider.cwd),
            ("program", spec.program != provider.program),
            ("args", spec.args != provider.args),
            (
                "env",
                !identity_env(&spec.env).eq(identity_env(&resolved_env(provider))),
            ),
            (
                "unset_env",
                !spec.unset_env.iter().map(String::as_str).eq(provider
                    .unset_env
                    .iter()
                    .map(String::as_str)
                    .chain(HERDR_PANE_ENV)),
            ),
            (
                "destination",
                header.destination.to_string() != plan.owner.channel_id,
            ),
            (
                "owner_node",
                header.owner_node.as_deref() != Some(plan.owner.owner_node.as_str()),
            ),
            (
                "execution_nonce",
                header.execution_nonce != plan.execution_nonce,
            ),
        ]
        .into_iter()
        .filter_map(|(name, differs)| differs.then_some(name))
        .collect::<Vec<_>>()
        .join(",");
        if !differing.is_empty() {
            tracing::warn!(channel = header.destination, %differing, "agy running execution differs from the turn's launch");
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("relay source differs from the launch: {differing}"),
            ));
        }
        Ok(Self {
            plan,
            header,
            dir,
            cwd: spec.cwd,
            command: String::new(),
            profile: provider.transcript_profile(),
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

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cancel_source(&self) -> Option<String> {
        Some(format!("{}:{}", self.header.log_id, self.dir.to_str()?))
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    #[cfg(unix)]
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

fn identity_env(env: &[(String, String)]) -> impl Iterator<Item = &(String, String)> {
    env.iter()
        .filter(|(key, _)| key != crate::services::agy_acp::AUTO_COMPACT_ENV)
}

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

pub async fn serve(spec_path: &Path, on_tool_result: super::ToolResultObserver) -> io::Result<()> {
    let base = spec_path
        .parent()
        .ok_or_else(|| invalid("missing relay base"))?;
    #[cfg(windows)]
    super::journal::check_directory(base)?;
    let lifetime = lifetime_lock(base)?;
    lifetime.lock_shared()?;
    let mut body = Vec::new();
    open_private(spec_path)?.read_to_end(&mut body)?;
    let spec: Spec = serde_json::from_slice(&body).map_err(|_| invalid("invalid relay spec"))?;
    if base.join(RELAY) != spec.dir {
        return Err(invalid("relay spec names another directory"));
    }
    let relay = Relay::create(&spec.dir, spec.header)?.observing(on_tool_result)?;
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
    #[cfg(unix)]
    command.env_remove(RELAY_ENV);
    command.envs(
        spec.env
            .into_iter()
            .filter(|(key, _)| !key.starts_with("HERDR_")),
    );
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        command
            .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
            .env_remove(RELAY_ENV)
            .env_remove(DETACH_ENV);
    }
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
    #[cfg(windows)]
    match tokio::process::Command::from(command)
        .kill_on_drop(true)
        .spawn()
    {
        Ok(child) => relay.run(child).await,
        Err(error) => relay.fail_before_spawn(error).await,
    }
    #[cfg(unix)]
    match command.spawn_reaping() {
        Ok(child) => relay.run_reaping(child).await,
        Err(error) => relay.fail_before_spawn(error).await,
    }
}

pub fn run_from_env(on_tool_result: super::ToolResultObserver) -> Option<Result<(), String>> {
    let spec = PathBuf::from(std::env::var_os(RELAY_ENV)?);
    #[cfg(windows)]
    if std::env::var_os(DETACH_ENV).is_some() {
        return Some(run_detached().map_err(|error| error.to_string()));
    }
    #[cfg(windows)]
    if let Err(error) = crate::services::platform::windows_job::own_relay_children() {
        return Some(Err(error));
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    Some(match runtime {
        Ok(runtime) => runtime
            .block_on(serve(&spec, on_tool_result))
            .map_err(|error| format!("agy acp relay: {error}")),
        Err(error) => Err(format!("agy acp relay runtime: {error}")),
    })
}

#[cfg(test)]
mod recorded_tests {
    use super::{RecordedObserver, RecordedRequest, RelayLaunch};
    use crate::db::dispatched_session_canonical_identity::SessionIdentityKind;
    use crate::db::dispatched_sessions::hosted_execution::{HostedOwner, test_support::owner};
    use crate::services::agy_acp::plan::RecordedStdio;
    use crate::services::agy_acp::relay::{Header, Relay};
    use crate::services::agy_acp::relay::{Prefix, Record, output};
    #[cfg(unix)]
    use crate::services::herdr_launch::HerdrLaunchEndpoint;
    use crate::services::provider::CancelToken;
    #[cfg(unix)]
    use crate::services::session_host::ServerWitness;
    #[cfg(unix)]
    use crate::services::tui_o::ownership::OwnershipGate;
    use crate::services::tui_o::store::agy_delivery::TurnKey;
    use crate::test_support::wait::WAIT_CAP;
    use serde_json::Value;
    use std::num::NonZeroU64;
    use std::path::Path;
    use std::process::Stdio;
    use uuid::Uuid;

    #[derive(Default)]
    pub(super) struct Observation {
        pub(super) recover: bool,
        pub(super) refuse_bind: bool,
        pub(super) bound: Option<String>,
        pub(super) terminal: Option<String>,
        pub(super) written: Option<std::sync::Arc<tokio::sync::Notify>>,
    }

    impl RecordedObserver for Observation {
        fn may_recover(&self) -> bool {
            self.recover
        }

        async fn discard(&mut self, selector: &str) -> Result<(), String> {
            if self.bound.as_deref() != Some(selector) {
                return Err("fixture selector changed".into());
            }
            self.bound = None;
            Ok(())
        }

        async fn bind(&mut self, session: &str) -> Result<(), String> {
            if self.refuse_bind {
                return Err("fixture bind refused".into());
            }
            self.bound = Some(session.into());
            Ok(())
        }

        async fn observed(&mut self, prompt: &output::RecordedPrompt) -> Result<(), String> {
            if let Some(written) = self.written.take() {
                written.notify_one();
            }
            if prompt.terminal.is_some() {
                self.terminal = Some(prompt.output.body.clone());
            }
            Ok(())
        }
    }

    pub(super) struct TestRelay {
        pub(super) launch: RelayLaunch,
        pub(super) running: tokio::task::JoinHandle<std::io::Result<()>>,
        pub(super) key: TurnKey,
    }

    impl TestRelay {
        pub(super) fn plan() -> RecordedStdio {
            RecordedStdio {
                logical_channel: 41,
                #[cfg(unix)]
                endpoint: HerdrLaunchEndpoint {
                    execution_node: "test".into(),
                    config_key: "fixture".into(),
                    socket_addr: "/tmp/herdr-test.sock".into(),
                    herdr_session: "fixture".into(),
                },
                owner: HostedOwner {
                    provider: "antigravity".into(),
                    ..owner("41")
                },
                identity: SessionIdentityKind::DiscordChannel,
                execution_nonce: Uuid::new_v4(),
                #[cfg(unix)]
                witness: ServerWitness::for_test(1),
            }
        }

        pub(super) fn scripted(
            root: &Path,
            script: &str,
            args: impl IntoIterator<Item = String>,
        ) -> Self {
            Self::scripted_on(41, root, script, args)
        }

        pub(super) fn scripted_on(
            channel: u64,
            root: &Path,
            script: &str,
            args: impl IntoIterator<Item = String>,
        ) -> Self {
            let mut plan = Self::plan();
            plan.owner.channel_id = channel.to_string();
            plan.logical_channel = channel;
            Self::start_approved(
                root,
                &crate::services::agy_acp::Launch {
                    program: "/bin/sh".into(),
                    resolution: None,
                    args: ["-c".into(), script.into(), "fixture".into()]
                        .into_iter()
                        .chain(args)
                        .collect(),
                    cwd: root.to_owned(),
                    env: Vec::new(),
                    unset_env: Vec::new(),
                },
                plan,
            )
        }

        pub(super) fn start(root: &Path, provider: &crate::services::agy_acp::Launch) -> Self {
            Self::start_approved(root, provider, Self::plan())
        }

        pub(super) fn start_approved(
            root: &Path,
            provider: &crate::services::agy_acp::Launch,
            plan: RecordedStdio,
        ) -> Self {
            let channel = plan.owner.channel_id.parse().unwrap();
            let mut header = Header::new(channel, plan.execution_nonce, "fixture".into());
            header.owner_node = Some(plan.owner.owner_node.clone());
            let dir = root.join("relay");
            let relay = Relay::create(&dir, header.clone()).unwrap();
            let child = tokio::process::Command::new(&provider.program)
                .args(&provider.args)
                .envs(provider.env.iter().cloned())
                .current_dir(root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            Self {
                launch: RelayLaunch {
                    plan,
                    header,
                    dir,
                    cwd: root.to_owned(),
                    command: "fixture".into(),
                    profile: provider.transcript_profile(),
                },
                running: tokio::spawn(relay.run(child)),
                key: TurnKey {
                    destination: NonZeroU64::new(channel).unwrap(),
                    id: NonZeroU64::new(19).unwrap(),
                    nonce: Uuid::new_v4(),
                },
            }
        }

        pub(super) fn request<'a>(&self, cancel: Option<&'a CancelToken>) -> RecordedRequest<'a> {
            RecordedRequest {
                key: self.key,
                prompt: "original",
                system: None,
                model: None,
                effort: None,
                resume: None,
                cancel,
                budget: WAIT_CAP,
            }
        }

        pub(super) fn accepted(&self, method: &str) -> usize {
            self.params(method).len()
        }

        pub(super) fn params(&self, method: &str) -> Vec<Value> {
            let mut prefix = Prefix::open(self.launch.dir(), self.launch.header()).unwrap();
            let end = prefix.durable_end().unwrap();
            let mut params = Vec::new();
            while let Some(entry) = prefix.next_until(end).unwrap() {
                if let Record::Accepted { action, .. } = entry.record {
                    let frame: Value = serde_json::from_slice(&action.raw).unwrap();
                    if frame["method"] == method {
                        params.push(frame["params"].clone());
                    }
                }
            }
            params
        }
    }

    impl Drop for TestRelay {
        fn drop(&mut self) {
            self.running.abort();
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_relay_survives_launcher_job_exit() {
        use crate::services::agy_acp::relay::retire_quiet;
        use std::process::Command;
        const ROLE: &str = "ADK_TEST_RELAY_ROLE";
        let name = format!(
            "{}::windows_relay_survives_launcher_job_exit",
            module_path!().split_once("::").unwrap().1
        );
        let exe = std::env::current_exe().unwrap();
        match std::env::var(ROLE).as_deref() {
            Ok("host") => {
                crate::services::platform::windows_job::own_runtime_children().unwrap();
                let mut relay = super::detached_command().unwrap();
                relay.args(["--exact", &name]).env(ROLE, "relay");
                assert!(relay.status().unwrap().success());
                return;
            }
            Ok("relay") => {
                super::run_from_env(|_, _| {}).unwrap().unwrap();
                return;
            }
            _ => {}
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ar");
        let plan = TestRelay::plan();
        let provider = crate::services::agy_acp::Launch {
            program: "powershell.exe".into(),
            resolution: None,
            args: [
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[void][Console]::In.ReadLineAsync().Wait(30000)",
            ]
            .map(String::from)
            .to_vec(),
            cwd: tmp.path().into(),
            env: vec![],
            unset_env: vec![],
        };
        let launch =
            RelayLaunch::prepare(&root, plan.clone(), &provider, "fixture".into(), &exe).unwrap();
        let source = launch.cancel_source().unwrap();
        let mut host = Command::new(&exe)
            .args(["--exact", &name])
            .env(ROLE, "host")
            .env(
                super::RELAY_ENV,
                launch.dir().parent().unwrap().join(super::SPEC),
            )
            .spawn()
            .unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let first = launch.attach(WAIT_CAP).await.unwrap();
                host.kill().unwrap();
                host.wait().unwrap();
                drop(first);
                let reopened = RelayLaunch::reopen(&root, plan, &source, &provider).unwrap();
                let mut next = reopened.attach(WAIT_CAP).await.unwrap();
                let end = next.frontier().await.unwrap();
                assert!(
                    retire_quiet(reopened.dir(), reopened.header().clone(), end)
                        .await
                        .unwrap()
                );
                tokio::time::timeout(WAIT_CAP, async {
                    let mut end = end;
                    while let Ok(progress) = next.after(end).await {
                        end = progress;
                    }
                })
                .await
                .unwrap();
            });
    }

    #[tokio::test]
    async fn reopened_relay_delivers_once_across_controller_restart() {
        use crate::services::agy_acp::relay::{Action, Controller, Direction, transport};
        use tokio::time::timeout;
        #[cfg(unix)]
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(windows)]
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("relay user's root");
        let plan = TestRelay::plan();
        #[cfg(unix)]
        let (program, args) = ("/bin/sh", vec!["-c", "read a && read b && echo \"$a/$b\""]);
        #[cfg(windows)]
        let (program, args) = (
            "powershell.exe",
            vec![
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$a=[Console]::ReadLine(); $b=[Console]::ReadLine(); [Console]::WriteLine($a + '/' + $b)",
            ],
        );
        let provider = crate::services::agy_acp::Launch {
            program: program.into(),
            resolution: None,
            args: args.into_iter().map(str::to_owned).collect(),
            cwd: tmp.path().into(),
            env: vec![],
            unset_env: vec![],
        };
        let launch = RelayLaunch::prepare(
            &root,
            plan.clone(),
            &provider,
            "fixture".into(),
            &std::env::current_exe().unwrap(),
        )
        .unwrap();
        let source = launch.cancel_source().unwrap();
        let spec = launch.dir().parent().unwrap().join(super::SPEC);
        assert!(transport::connect(launch.dir()).await.is_err());
        let running = tokio::spawn(async move { super::serve(&spec, |_, _| {}).await });
        timeout(WAIT_CAP, async {
            let mut first = launch.attach(WAIT_CAP).await.unwrap();
            let cause = first.intent(serde_json::json!({"turn":1})).await.unwrap();
            let action = |text: &str| Action {
                key: text.into(),
                cause: cause.start,
                members: vec![],
                direction: Direction::Notification,
                rpc_id: None,
                raw: format!("{text}\n").into_bytes(),
            };
            let receipt = first.accept(action("first")).await.unwrap();
            drop(first);
            drop(launch);
            let provider = crate::services::agy_acp::Launch {
                env: vec![(
                    crate::services::agy_acp::AUTO_COMPACT_ENV.into(),
                    "60%".into(),
                )],
                ..provider
            };
            let reopened = RelayLaunch::reopen(&root, plan, &source, &provider).unwrap();
            let dir = reopened.dir();
            let mut foreign = reopened.header().clone();
            foreign.execution_nonce = Uuid::new_v4();
            assert!(Controller::attach(dir, &foreign).await.is_err());
            let mut next = reopened.attach(WAIT_CAP).await.unwrap();
            assert!(next.barrier().start >= receipt.end);
            assert!(next.accept(action("first")).await.is_err());
            let mut last = reopened.attach(WAIT_CAP).await.unwrap();
            last.accept(action("second")).await.unwrap();
            running.await.unwrap().unwrap();
            assert!(transport::connect(dir).await.is_err());
            let mut reader = Prefix::open(dir, reopened.header()).unwrap();
            let end = reader.durable_end().unwrap();
            let mut replies = vec![];
            while let Some(entry) = reader.next_until(end).unwrap() {
                if let Record::Inbound { raw, .. } = entry.record {
                    replies.push(String::from_utf8(raw).unwrap().trim().to_owned());
                }
            }
            assert_eq!(replies, ["first/second"]);
        })
        .await
        .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_refused_reattach_logs_its_channel_and_the_differing_fields() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let plan = TestRelay::plan();
        let mut provider = crate::services::agy_acp::Launch {
            program: "/bin/sh".into(),
            resolution: None,
            args: Vec::new(),
            cwd: root.path().join("old"),
            env: Vec::new(),
            unset_env: Vec::new(),
        };
        let launch = RelayLaunch::prepare(
            root.path(),
            plan.clone(),
            &provider,
            "fixture".into(),
            Path::new("/bin/false"),
        )
        .unwrap();
        drop(Relay::create(launch.dir(), launch.header().clone()).unwrap());
        let source = launch.cancel_source().unwrap();
        provider.cwd = root.path().join("new");
        let path = root.path().join("log");
        let log = std::sync::Arc::new(std::fs::File::create(&path).unwrap());
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(log)
            .finish();
        let error = tracing::subscriber::with_default(subscriber, || {
            RelayLaunch::reopen(root.path(), plan, &source, &provider).unwrap_err()
        });
        assert!(error.to_string().ends_with("launch: cwd"), "{error}");
        let log = std::fs::read_to_string(path).unwrap();
        assert!(
            log.contains("WARN") && log.contains("channel=41") && log.contains("differing=cwd"),
            "{log}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inline_media_recorded_recovery_replays_one_foreground_input() {
        for mode in ["recover", "repeat", "output", "tool", "usage"] {
            recorded_budget(mode).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inline_media_recorded_trajectory_stop_replays_without_profile() {
        recorded_budget("trajectory").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inline_media_recorded_planner_progress_prevents_duplicate_delivery() {
        recorded_budget("reached").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn inline_media_model_refusal_leaves_a_resumable_fresh_session() {
        recorded_budget("config").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn first_turn_error_step_names_the_limit_and_its_kst_reset() {
        recorded_budget("quota").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tool_only_error_step_is_not_sealed_as_an_answer() {
        recorded_budget("quota-tool").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bodyless_safety_error_step_names_the_safety_block() {
        recorded_budget("safety").await;
    }

    #[cfg(unix)]
    async fn recorded_budget(mode: &str) {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let program = root.path().join("agy");
        std::fs::write(&program, r#"#!/usr/bin/env python3
import json, os, pathlib, sqlite3, sys
sys.stdout.reconfigure(line_buffering=True)
mode = os.environ["MODE"]
folder = pathlib.Path.home() / ".gemini/antigravity-acp/conversations"
folder.mkdir(parents=True, exist_ok=True)
session = "7c9e6679-7425-40de-944b-e07fc1f90ae7"
for line in sys.stdin:
    frame = json.loads(line)
    method = frame["method"]
    response = dict(jsonrpc="2.0", id=frame["id"])
    if method == "initialize":
        result = dict(protocolVersion=1, agentCapabilities=dict(sessionCapabilities=dict(resume={})))
    elif method == "session/resume":
        assert frame["params"]["sessionId"] == session
        result = dict(configOptions=[dict(id="model", type="select", currentValue="flash", options=[dict(value="flash")])])
    elif method == "session/set_config_option":
        print(json.dumps(dict(**response, error=dict(code=-32602, message="config refused"))))
        continue
    elif method == "session/new":
        session = "7c9e6679-7425-40de-944b-e07fc1f90ae8"
        result = dict(sessionId=session, configOptions=[dict(id="model", type="select",
            currentValue="default", options=[dict(value="default"), dict(value="flash")])])
    else:
        assert method == "session/prompt" and frame["params"]["sessionId"] == session
        assert frame["params"]["prompt"][0]["text"] == "original"
        progress = dict(
            output=dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text="partial")),
            tool=dict(sessionUpdate="tool_call_update", toolCallId="exec", kind="execute", status="in_progress"),
            usage=dict(sessionUpdate="usage_update", used=1, size=2),
        ).get(mode)
        if progress:
            print(json.dumps(dict(jsonrpc="2.0", method="session/update", params=dict(sessionId=session, update=progress))))
        if session.endswith("7") and mode in ("trajectory", "reached"):
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, ?, ?)", (17 if mode == "trajectory" else 15,
                    b"exceeds remaining inline media budget" if mode == "trajectory" else b"planner"))
            if mode == "trajectory":
                print(json.dumps(dict(**response, result=dict(stopReason="end_turn"))))
                continue
        if session.endswith("7") or mode == "repeat":
            print(json.dumps(dict(**response, error=dict(code=-32000, message="request inline media budget exceeded"))))
            continue
        if mode.startswith("quota"):
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, 17, ?)",
                    (b"RESOURCE_EXHAUSTED (code 429): Individual quota reached. Resets in 145h16m40s",))
        if mode == "safety":
            with sqlite3.connect(folder / (session + ".db")) as db:
                db.execute("CREATE TABLE steps (idx INTEGER, step_type INTEGER, step_payload BLOB)")
                db.execute("INSERT INTO steps VALUES (0, 17, ?)",
                    (b"A response attempt was blocked by content safety filters",))
            print(json.dumps(dict(**response, result=dict(stopReason="end_turn"))))
            continue
        print(json.dumps(dict(jsonrpc="2.0", method="session/update", params=dict(sessionId=session,
            update=dict(sessionUpdate="tool_call", toolCallId="exec", kind="execute", title="ls", status="completed")
                if mode == "quota-tool" else
                dict(sessionUpdate="agent_message_chunk", content=dict(type="text", text="answer"))))))
        result = dict(stopReason="end_turn")
    print(json.dumps(dict(**response, result=result)))
"#).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut relay = TestRelay::start(
            root.path(),
            &crate::services::agy_acp::Launch {
                program,
                resolution: None,
                args: crate::services::agy_acp::ACP_ARGS
                    .map(str::to_owned)
                    .to_vec(),
                cwd: root.path().into(),
                env: vec![
                    ("HOME".into(), root.path().to_str().unwrap().into()),
                    ("MODE".into(), mode.into()),
                ],
                unset_env: vec!["GEMINI_HOME".into(), "GEMINI_CLI_HOME".into()],
            },
        );
        let answered = matches!(mode, "recover" | "trajectory" | "quota");
        let gate = OwnershipGate::default();
        let progressed = matches!(mode, "output" | "tool" | "usage" | "reached");
        let mut request = relay.request(None);
        let quota = matches!(mode, "quota" | "quota-tool");
        request.resume =
            (!quota && mode != "safety").then_some("7c9e6679-7425-40de-944b-e07fc1f90ae7");
        if mode == "config" {
            use super::{PromptFailure, prompt_recorded};
            let epoch = gate.acquired();
            let mut seen = Observation {
                recover: true,
                ..Default::default()
            };
            request.model = Some("flash");
            let failure = prompt_recorded(&relay.launch, request, (&gate, epoch), &mut seen).await;
            assert!(
                matches!(&failure, Err(PromptFailure::Held(why)) if why.contains("config refused")),
                "{failure:?}"
            );
            relay.launch.command.clear();
            let saved = seen.bound.clone().unwrap();
            let mut next = relay.request(None);
            next.key.id = NonZeroU64::new(20).unwrap();
            next.key.nonce = Uuid::new_v4();
            next.resume = Some(&saved);
            next.model = Some("default");
            prompt_recorded(&relay.launch, next, (&gate, epoch), &mut seen)
                .await
                .unwrap();
            assert_eq!(seen.terminal.as_deref(), Some("answer"));
            return;
        }
        let dir = relay.launch.dir();
        let header = relay.launch.header();
        crate::services::tui_o::writer::agy_delivery::recovery_tests::check_recovered_delivery(
            root.path(),
            &relay.launch,
            request,
            &gate,
            answered,
        )
        .await;
        if quota || mode == "safety" {
            let channel = relay.key.destination.get();
            let states =
                crate::services::tui_o::store::agy_delivery::survey(root.path(), channel).unwrap();
            let footer = states[0].restore_plan().unwrap().footer.payload;
            assert!(footer.starts_with("-# ⚠️ 오류"), "{footer}");
            let notice = if quota {
                let prompt = output::recorded_prompt(dir, header, relay.key)
                    .unwrap()
                    .unwrap();
                let reset = prompt.terminal_at.unwrap() + chrono::Duration::seconds(523_000);
                reset
                    .with_timezone(&chrono_tz::Asia::Seoul)
                    .format("재설정 시각은 %Y-%m-%d %H:%M:%S KST입니다.")
                    .to_string()
            } else {
                "\nAntigravity 안전 검토로 응답이 차단되었어요. 요청 내용을 검토한 뒤 다시 보내 주세요."
                    .to_owned()
            };
            assert!(footer.contains(&notice), "{notice}: {footer}");
            assert!(!footer.contains("clear"), "{footer}");
            assert!(!footer.contains("다시 시도"), "{footer}");
            let sealed = serde_json::to_value(&states[0]).unwrap();
            let body = sealed["recorded"]["terminal"]["Done"]["body"].as_str();
            assert_eq!(body, answered.then_some("answer"));
            return;
        }
        if mode == "trajectory" {
            std::fs::rename(root.path().join(".gemini"), root.path().join("offline")).unwrap();
        }
        let replay = output::recorded_prompt(dir, header, relay.key)
            .unwrap()
            .unwrap();
        if answered {
            assert_eq!(replay.output.body, "answer");
        } else {
            assert!(matches!(
                replay.terminal,
                Some((_, output::RecordedTerminal::Refused))
            ));
        }
        assert_eq!(
            replay.conversation.to_string(),
            if progressed {
                "7c9e6679-7425-40de-944b-e07fc1f90ae7"
            } else {
                "7c9e6679-7425-40de-944b-e07fc1f90ae8"
            }
        );
        assert_eq!(
            relay.accepted("session/prompt"),
            if progressed { 1 } else { 2 }
        );
        let mut prefix = Prefix::open(dir, header).unwrap();
        let end = prefix.durable_end().unwrap();
        let mut inputs = 0;
        while let Some(entry) = prefix.next_until(end).unwrap() {
            if matches!(entry.record, Record::Intent { body, .. } if body["kind"] == "foreground_prompt")
            {
                inputs += 1;
            }
        }
        assert_eq!(inputs, 1);
    }
}
