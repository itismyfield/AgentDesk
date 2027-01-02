#[path = "recorded_turn.rs"]
mod recorded_turn;
pub use recorded_turn::{
    BACKGROUND_CHANGED, PromptFailure, RecordedObserver, RecordedRequest, Screen, ScreenDecision,
    ScreenHost, ScreenWindow, TYPING_CHANGED, TurnDisplay, TurnProgress, last_model_options,
    prompt_on, prompt_recorded, recorded_channels, recorded_logs, recorded_state,
    recorded_state_for, recorded_typing, recover_prompt,
};

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use super::journal::{SPEC, check_socket, create_directory, invalid, lifetime_lock, open_private};
use super::{Controller, Header, Prefix, Relay};
use crate::db::dispatched_sessions::hosted_execution::ProcessStamp;
use crate::domain::host_observation as engines;
use crate::services::agy_acp::Launch;
use crate::services::agy_acp::model::Settings;
use crate::services::agy_acp::plan::RecordedStdio;
use crate::services::agy_acp::session_files::{Folder, homes};
use crate::services::hosted_launch::HostedLaunchEndpoint;
use crate::services::platform::private_file::create_private;
#[cfg(unix)]
use crate::services::process::{reaping::CommandReapExt, tree};
use crate::services::session_host::{ServerWitness, process_stamp};
use crate::services::tui_prompt_dedupe::binding_context::{
    CONTEXT_ENV, context_path, is_context_env,
};

pub const RELAY_ENV: &str = "AGENTDESK_AGY_ACP_RELAY_SPEC";
const RELAY: &str = "relay";
const PROCESS: &str = "process.json";

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    header: Header,
    dir: PathBuf,
    program: PathBuf,
    args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<[String; 2]>,
    cwd: PathBuf,
    env: Vec<(String, String)>,
    unset_env: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    direct: bool,
}

impl Spec {
    pub(crate) fn process(&self) -> io::Result<Option<ProcessStamp>> {
        Self::read_record(&self.dir.with_file_name(PROCESS))
    }

    fn read_record<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
        let base = path
            .parent()
            .ok_or_else(|| invalid("missing relay directory"))?;
        match super::journal::check_directory(base).and_then(|_| open_private(path)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            file => Ok(Some(serde_json::from_reader(file?)?)),
        }
    }

    fn record_dir(root: &str, nonce: &str) -> io::Result<PathBuf> {
        let nonce = uuid::Uuid::parse_str(nonce).map_err(|_| invalid("invalid relay nonce"))?;
        Ok(Path::new(root).join("ar").join(nonce.simple().to_string()))
    }

    pub(crate) fn retired_process(root: &str, nonce: &str) -> io::Result<Option<ProcessStamp>> {
        Self::read_record(&Self::record_dir(root, nonce)?.join(PROCESS))
    }

    #[cfg(unix)]
    pub(crate) fn children_running(root: &str, nonce: &str) -> io::Result<bool> {
        Self::group_running(&Self::record_dir(root, nonce)?)
    }

    #[cfg(unix)]
    fn group_running(base: &Path) -> io::Result<bool> {
        match Self::read_record::<tree::OwnedGroup>(&base.join(super::CHILD))? {
            Some(group) => group.runs(),
            None => Ok(false),
        }
    }

    fn released(
        &self,
        base: &Path,
        protected: &std::collections::HashSet<uuid::Uuid>,
    ) -> io::Result<bool> {
        let lock = lifetime_lock(base)?;
        Ok(lock.try_lock().is_ok()
            && Relay::released(&self.dir, &self.header, protected).unwrap_or(false))
    }

    pub fn released_for_move(&self, direct: bool) -> io::Result<bool> {
        let base = self
            .dir
            .parent()
            .ok_or_else(|| invalid("missing relay directory"))?;
        let quiet = if direct {
            self.released(base, &Default::default())?
        } else {
            Relay::inactive(&self.dir, &self.header, false)?
        };
        #[cfg(unix)]
        let quiet = quiet && !Self::group_running(base)?;
        Ok(quiet)
    }

    pub(crate) fn recorded(&self) -> bool {
        Prefix::header(&self.dir, self.header.log_id).is_ok_and(|header| header == self.header)
    }

    pub fn writer_active(&self) -> io::Result<bool> {
        if !self.recorded() {
            return Err(invalid("relay header changed"));
        }
        super::journal::exited(&self.dir).map(|gone| !gone)
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn live_cwd(root: &Path, channel: u64, provider: &str) -> Option<PathBuf> {
        let local = crate::config::session_hosts::local_node();
        fs::read_dir(root.join("ar")).ok()?.flatten().find_map(|e| {
            let spec: Self =
                serde_json::from_reader(open_private(&e.path().join(SPEC)).ok()?).ok()?;
            let nonce = spec.header.execution_nonce.simple().to_string();
            let expected = context_path(provider, &nonce).ok()?;
            (spec.header.destination == channel
                && spec
                    .header
                    .owner_node
                    .as_deref()
                    .is_none_or(|o| local.as_deref().is_none_or(|n| o == n))
                && spec
                    .env
                    .iter()
                    .any(|(k, v)| k == CONTEXT_ENV && Path::new(v) == expected)
                && matches!(spec.writer_active(), Ok(true)))
            .then_some(spec.cwd)
        })
    }

    pub fn folder(&self) -> Option<Folder> {
        self.args.last().and_then(|name| Folder::named(name))
    }
}

#[derive(Debug)]
pub struct RelayLaunch {
    plan: RecordedStdio,
    header: Header,
    dir: PathBuf,
    cwd: PathBuf,
    command: String,
    profile: Option<PathBuf>,
    screen: Option<Settings>,
    defer_replace: bool,
}

pub struct CreateView<'a> {
    pub endpoint: &'a HostedLaunchEndpoint,
    pub label: &'a str,
    pub nonce: &'a str,
    pub cwd: &'a Path,
    pub command: &'a str,
    pub witness: &'a ServerWitness,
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
    Ok((header.destination, spec.released(base, protected)?))
}

#[cfg(unix)]
fn relay_command(context: &Path, spec_path: &Path, relay_entry: &Path) -> io::Result<String> {
    let quote = |path: &Path| crate::services::process::shell_escape(&path.to_string_lossy());
    let environment = crate::config::test_instance::environment::relay_shell_environment()
        .map_err(io::Error::other)?;
    let sockets = engines::endpoint_vars().collect::<Vec<_>>().join(" ");
    let child = format!(
        "unset {CONTEXT_ENV} {RELAY_ENV} {sockets} && {environment}export {CONTEXT_ENV}=\"$1\" {RELAY_ENV}=\"$2\" && shift 2 && exec \"$@\"",
    );
    Ok(format!(
        "/bin/sh -c {} relay {} {} {}",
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

fn detached_command() -> io::Result<std::process::Command> {
    let mut command = std::process::Command::new(std::env::current_exe()?);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::services::process::configure_child_process_group(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{
            CREATE_BREAKAWAY_FROM_JOB, CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS,
        };
        command
            .creation_flags(CREATE_BREAKAWAY_FROM_JOB | CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS)
            .env_remove(DETACH_ENV);
    }
    #[cfg(any(test, feature = "test-support"))]
    command.arg("relay_started_without_a_terminal");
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

fn screen_command(provider: &Launch, plan: &RecordedStdio) -> io::Result<String> {
    use crate::services::process::shell_escape;
    let isolated = crate::config::test_instance::environment::relay_shell_environment()
        .map_err(io::Error::other)?;
    let mut hidden = provider.unset_env.clone();
    hidden.extend(engines::endpoint_vars().map(str::to_owned));
    let kind = &plan.owner.provider;
    let context = context_path(kind, &plan.nonce())?;
    let env = provider.bound_env(&context).into_iter();
    let env = env.map(|(key, value)| shell_escape(&format!("{key}={value}")));
    let program = provider.program.to_string_lossy();
    let args = provider.screen_args(kind);
    let words = std::iter::once(&*program).chain(args.iter().map(String::as_str));
    let run: Vec<_> = env.chain(words.map(shell_escape)).collect();
    let script = format!(
        "unset {}; {isolated}exec env {}",
        hidden.join(" "),
        run.join(" ")
    );
    Ok(format!("/bin/sh -c {}", shell_escape(&script)))
}

impl RelayLaunch {
    pub fn on_screen(
        plan: RecordedStdio,
        provider: &Launch,
        settings: Settings,
        running: bool,
    ) -> io::Result<Self> {
        let destination = plan.owner.channel_id.parse();
        let destination =
            destination.map_err(|_| invalid("screen destination is not a channel"))?;
        let core = (plan.endpoint()).ok_or_else(|| invalid("screen has no session host"))?;
        Ok(Self {
            header: Header::new(destination, plan.execution_nonce, core.config_key.clone()),
            dir: PathBuf::new(),
            cwd: provider.cwd.clone(),
            command: match running {
                true => String::new(),
                false => screen_command(provider, &plan)?,
            },
            plan,
            profile: provider.data_folder(),
            screen: Some(settings),
            defer_replace: false,
        })
    }

    pub fn screen(&self) -> bool {
        self.screen.is_some()
    }

    pub fn settings(&self) -> Settings {
        self.screen.clone().unwrap_or_default()
    }

    fn keeps(&self, conversation: &str) -> bool {
        let profile = self.profile.as_deref().and_then(Path::parent);
        profile.is_some_and(|profile| !homes(profile, conversation).is_empty())
    }

    pub fn prepare(
        root: &Path,
        plan: RecordedStdio,
        provider: &Launch,
        config_id: String,
        relay_entry: &Path,
    ) -> io::Result<Self> {
        Self::prepare_for_turn(root, plan, provider, config_id, relay_entry, None)
    }

    pub fn prepare_for_turn(
        root: &Path,
        plan: RecordedStdio,
        provider: &Launch,
        config_id: String,
        relay_entry: &Path,
        lane_review: Option<bool>,
    ) -> io::Result<Self> {
        if plan
            .core
            .as_ref()
            .is_some_and(|core| core.witness.is_none())
        {
            return Err(invalid("relay creation requires a server witness"));
        }
        let destination = plan
            .owner
            .channel_id
            .parse()
            .map_err(|_| invalid("relay destination is not a channel id"))?;
        let nonce = plan.nonce();
        let context = context_path(&plan.owner.provider, &nonce)?;
        let mut header = Header::new(destination, plan.execution_nonce, config_id);
        header.lane_review = lane_review;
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
            workspace: provider.workspace_args(&plan.owner.provider),
            cwd: provider.cwd.clone(),
            env: provider.bound_env(&context),
            unset_env: provider.unset_env.clone(),
            direct: plan.core.is_none(),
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
            profile: provider.data_folder(),
            screen: None,
            defer_replace: false,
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

    pub fn unadmitted_for_recovery(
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

    pub fn resident(
        root: &Path,
        plan: RecordedStdio,
        source: &str,
        provider: &Launch,
    ) -> io::Result<(Self, bool)> {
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
        let header = Prefix::header(&dir, id)?;
        if header != spec.header
            || spec.dir != dir
            || spec.direct != plan.core.is_none()
            || header.destination.to_string() != plan.owner.channel_id
            || header.owner_node.as_deref() != Some(plan.owner.owner_node.as_str())
            || header.execution_nonce != plan.execution_nonce
        {
            return Err(invalid("relay source belongs to another execution"));
        }
        let resolved = provider.resolved_env();
        let same_env = identity_env(&spec.env).eq(identity_env(&resolved));
        let changed = spec.cwd != provider.cwd
            || spec.program != provider.program
            || spec.args != provider.args
            || !same_env
            || spec.unset_env != provider.unset_env;
        let defer_replace = changed
            && spec.program == provider.program
            && spec.args == provider.args
            && spec.unset_env == provider.unset_env
            && (same_env || env_change_deferrable(&spec.env, &resolved));
        Ok((
            Self {
                plan,
                header,
                dir,
                cwd: spec.cwd,
                command: String::new(),
                profile: provider.data_folder(),
                screen: None,
                defer_replace,
            },
            changed,
        ))
    }

    pub fn can_defer_replacement(&self) -> bool {
        self.defer_replace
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
        if self.screen() {
            return None;
        }
        Some(format!("{}:{}", self.header.log_id, self.dir.to_str()?))
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn admit(&self, create: CreateView<'_>) -> Result<(), String> {
        let core = self.plan.core.as_ref().ok_or("relay runs without a core")?;
        if Some(create.witness) != core.witness.as_ref() {
            return Err("relay create witness differs from the plan".into());
        }
        if create.endpoint != &core.endpoint || create.label != self.plan.owner.logical_key {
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

    pub(crate) fn start_direct(&self) -> io::Result<ProcessStamp> {
        let spec = self.dir.with_file_name(SPEC);
        let context = context_path(&self.plan.owner.provider, &self.plan.nonce())?;
        let mut command = detached_command()?;
        command.env(RELAY_ENV, spec).env(CONTEXT_ENV, context);
        #[cfg(windows)]
        let mut relay = command.spawn()?;
        #[cfg(unix)]
        let mut relay = command.spawn_reaping()?;
        process_stamp(relay.id()).map_err(|error| {
            let _ = relay.kill().and_then(|()| relay.wait());
            io::Error::other(format!("{error:?}"))
        })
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
    use crate::services::agy_acp::{AUTO_COMPACT_ENV, CODE_MODE_ENV};
    env.iter().filter(|(key, _)| {
        !is_context_env(key) && ![AUTO_COMPACT_ENV, CODE_MODE_ENV].contains(&key.as_str())
    })
}

fn env_change_deferrable(old: &[(String, String)], new: &[(String, String)]) -> bool {
    use crate::services::agy_acp::dialect::Dialect;
    let map = |env| -> std::collections::BTreeMap<&str, &str> {
        identity_env(env)
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    };
    let (left, right) = (map(old), map(new));
    let cswap = |v: Option<&&str>| {
        v.is_some_and(|p| {
            Path::new(p)
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|dir| dir == "cswap")
        })
    };
    left.keys().chain(right.keys()).all(|&k| {
        let (a, b) = (left.get(k), right.get(k));
        a == b
            || matches!(
                k,
                "PATH"
                    | "TMPDIR"
                    | "AGY_CLI_DISABLE_AUTO_UPDATE"
                    | "CLAUDE_CODE_AUTO_COMPACT_WINDOW"
                    | "CLAUDE_CODE_THINKING_DISPLAY"
                    | "CLAUDE_CODE_RESUME_PROMPT"
                    | "CLAUDE_CODE_RESUME_INTERRUPTED_TURN"
                    | crate::services::agent_protocol::choice::CLAUDE_RM_WAIT
            )
            || (Dialect::ALL
                .into_iter()
                .filter_map(Dialect::adapter)
                .any(|ad| ad.cli_env == k)
                && !cswap(a)
                && !cswap(b))
    })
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
    if spec.direct {
        let process = process_stamp(std::process::id())
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        super::journal::replace_json(&base.join(PROCESS), &process)?;
    }
    let relay = Relay::create(&spec.dir, spec.header)?.observing(on_tool_result, &spec.cwd)?;
    let mut command = std::process::Command::new(&spec.program);
    crate::services::process::configure_child_process_group(&mut command);
    for key in &spec.unset_env {
        command.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if engines::terminal_env(key.as_encoded_bytes()) {
            command.env_remove(key);
        }
    }
    #[cfg(unix)]
    command.env_remove(RELAY_ENV);
    command.env_remove(CONTEXT_ENV);
    command.envs(
        spec.env
            .into_iter()
            .filter(|(key, _)| !engines::terminal_env(key.as_bytes())),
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
    #[cfg(unix)]
    if let Some(instance) = crate::config::test_instance::current().map_err(io::Error::other)? {
        let name = format!("agentdesk-{}", relay.header.destination);
        match super::journal::instance_tmp_dir(&instance.root, &name) {
            Ok(path) => command.env("CLAUDE_CODE_TMPDIR", path),
            Err(error) => return relay.fail_before_spawn(error).await,
        };
    } else {
        tree::mark_tools(&mut command, relay.header.destination);
    }
    let mut args = spec.args;
    if let Some(settings) = spec.workspace {
        let index = if settings[0] == "-c" { args.len() } else { 0 };
        args.splice(index..index, settings);
    }
    command
        .args(args)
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
        Ok(child) => {
            let path = base.join(super::CHILD);
            let group = tree::OwnedGroup::of(child.id());
            let recorded = super::journal::replace_json(&path, &group);
            if recorded.is_err() {
                let retire = |state: &mut super::State| {
                    state.retire();
                    Ok(())
                };
                relay.state.with(retire).await?;
            }
            #[cfg(target_os = "macos")]
            let shared = relay.state.clone();
            let ended = relay.run_reaping(child);
            #[cfg(target_os = "macos")]
            let ended = {
                let mut group = group;
                let mut tick = tokio::time::interval(Duration::from_millis(500));
                tokio::pin!(ended);
                loop {
                    tokio::select! {
                        result = &mut ended => break result,
                        _ = tick.tick() => {
                            if shared.0.try_lock().is_ok_and(|s| s.idle.dialect() == super::super::dialect::Dialect::Agy)
                                && group.observe_shells()
                                && let Err(error) = super::journal::replace_json(&path, &group)
                            {
                                tracing::warn!(%error, "could not record detached shells");
                            }
                        }
                    }
                }
            };
            #[cfg(not(target_os = "macos"))]
            let ended = ended.await;
            recorded.and(ended)
        }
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

#[cfg(any(test, feature = "test-support"))]
#[path = "recorded_fixture_tests.rs"]
pub mod recorded_fixture;

#[cfg(test)]
mod recorded_tests {
    use super::RelayLaunch;
    use super::recorded_fixture::TestRelay;
    use crate::services::agy_acp::relay::{Prefix, Record};
    use crate::test_support::wait::WAIT_CAP;
    use uuid::Uuid;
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
                let (reopened, changed) =
                    RelayLaunch::resident(&root, plan, &source, &provider).unwrap();
                assert!(!changed);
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
        let _root = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let _live = crate::config_live_reload::test_live_guard_after_shared_test_env_lock();
        relay_round_trip(false).await;
        #[cfg(unix)]
        relay_round_trip(true).await;
    }

    async fn relay_round_trip(registered: bool) {
        use crate::services::agy_acp::relay::{Action, Controller, Direction, transport};
        use tokio::time::timeout;
        #[cfg(unix)]
        let tmp = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(windows)]
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("relay user's root");
        let plan = TestRelay::plan();
        let context = super::context_path(&plan.owner.provider, &plan.nonce()).unwrap();
        let register = |enabled| {
            let mut config = crate::config::Config::default();
            if enabled {
                let agent = serde_json::json!({"id":"fixture","name":"Agent",
                    "channels":{"antigravity":{"workspace":tmp.path()}}});
                config.agents.push(serde_json::from_value(agent).unwrap());
            }
            crate::config_live_reload::install(config);
        };
        register(registered);
        #[cfg(unix)]
        let (program, args) = {
            use std::os::unix::fs::PermissionsExt;
            let script = tmp.path().join("agy");
            let flag = if registered { "--settings" } else { "acp" };
            let body = format!(
                "#!/bin/sh\n[ \"$1\" = {flag} ] && read a && read b && echo \"$a/$b $AGENTDESK_BINDING_CONTEXT\"\n"
            );
            std::fs::write(&script, body).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            (script, crate::services::agy_acp::ACP_ARGS.to_vec())
        };
        #[cfg(windows)]
        let (program, args) = (
            "powershell.exe".into(),
            vec![
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$a=[Console]::ReadLine(); $b=[Console]::ReadLine(); [Console]::WriteLine($a + '/' + $b + ' ' + $env:AGENTDESK_BINDING_CONTEXT)",
            ],
        );
        let provider = crate::services::agy_acp::Launch {
            program,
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
            register(!registered);
            let provider = crate::services::agy_acp::Launch {
                env: vec![(
                    crate::services::agy_acp::AUTO_COMPACT_ENV.into(),
                    "60%".into(),
                )],
                ..provider
            };
            let moved = tmp.path().join("different-working-directory");
            std::fs::create_dir(&moved).unwrap();
            for candidate in [
                super::Launch {
                    env: vec![("ADK_TEST_LAUNCH_VALUE".into(), "changed".into())],
                    ..provider.clone()
                },
                super::Launch {
                    env: vec![("ADK_TEST_PROFILE".into(), "changed".into())],
                    ..provider.clone()
                },
                super::Launch {
                    cwd: moved,
                    ..provider.clone()
                },
            ] {
                let (inspected, changed) =
                    RelayLaunch::resident(&root, plan.clone(), &source, &candidate).unwrap();
                assert!(changed);
                assert_eq!(inspected.cancel_source().as_deref(), Some(source.as_str()));
                assert_eq!(inspected.cwd(), provider.cwd.as_path());
                assert!(!running.is_finished());
            }
            let (reopened, changed) =
                RelayLaunch::resident(&root, plan, &source, &provider).unwrap();
            assert!(!changed);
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
            assert_eq!(replies, [format!("first/second {}", context.display())]);
        })
        .await
        .unwrap();
    }
}
