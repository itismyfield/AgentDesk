use crate::services::session_host::terminal_choice::registration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::pane_probe::{
    self, HostOs, ProcessOs, codex_transcript, current_conversation, process_cwd,
};
use crate::domain::provider::ProviderKind;
use crate::services::agy_acp::session_files;

const PROBE_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProbeRefusal {
    #[error("name one registered endpoint of this node")]
    EndpointUnknown,
    #[error("AgentDesk가 관리 중인 세션은 다시 등록할 수 없습니다.")]
    ManagedPane,
    #[error("the pane runs no provider")]
    ProviderAbsent,
    #[error("Claude, Codex, agy 세션에서만 쓸 수 있습니다.")]
    ProviderUnsupported,
    #[error("the pane's transcript is not proven by its process")]
    TranscriptUnproven,
    #[error(
        "codex exec 등 대화형 CLI로 이어 열 수 없는 Codex 세션은 연결할 수 없습니다. codex로 대화를 열어 다시 시도하세요."
    )]
    CodexNotResumable,
}

impl ProbeRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            Self::EndpointUnknown => "endpoint_unknown",
            Self::ManagedPane => "agentdesk_session",
            Self::ProviderAbsent => "provider_unverified",
            Self::ProviderUnsupported => "provider_unsupported",
            Self::TranscriptUnproven => "transcript_unproven",
            Self::CodexNotResumable => "codex_not_resumable",
        }
    }
}

fn conversation(
    os: &dyn ProcessOs,
    pid: u32,
    provider: &ProviderKind,
    environ: &[String],
    binding: bool,
) -> Result<(String, PathBuf, PathBuf, Option<PathBuf>), ProbeRefusal> {
    let cwd = process_cwd(pid).ok_or(ProbeRefusal::TranscriptUnproven)?;
    let home = Home::of(provider, environ).ok_or(ProbeRefusal::TranscriptUnproven)?;
    let (provider_session_id, transcript) = match provider {
        ProviderKind::Claude => {
            let session = current_conversation(os, "claude", pid, &home.path);
            let session = session.ok_or(ProbeRefusal::TranscriptUnproven)?;
            let transcript = claude_transcript(&session, &cwd, &home.path);
            let transcript = transcript.ok_or(ProbeRefusal::TranscriptUnproven)?;
            (session, transcript)
        }
        ProviderKind::Antigravity => {
            let id = current_conversation(os, provider.as_str(), pid, &home.path)
                .ok_or(ProbeRefusal::TranscriptUnproven)?;
            if session_files::homes(&home.path, &id).len() != 1 {
                return Err(ProbeRefusal::TranscriptUnproven);
            }
            let file = session_files::transcript_path(&home.path, &id)
                .filter(|path| path.is_file())
                .ok_or(ProbeRefusal::TranscriptUnproven)?;
            (id, file)
        }
        _ => {
            use crate::services::codex_tui::session::source_observation::{
                CodexHookSourceRejection, verify_resume_source,
            };
            let (id, path) =
                codex_transcript(pid, &home.path).ok_or(ProbeRefusal::TranscriptUnproven)?;
            if binding {
                verify_resume_source(&home.path.join("sessions"), &id, &path).map_err(
                    |reason| match reason {
                        CodexHookSourceRejection::SourceMismatch { .. } => {
                            ProbeRefusal::CodexNotResumable
                        }
                        _ => ProbeRefusal::TranscriptUnproven,
                    },
                )?;
            }
            (id, path)
        }
    };
    let named = home.named.then_some(home.path);
    Ok((provider_session_id, transcript, cwd, named))
}

pub fn caller(
    pid: u32,
) -> Result<(ProviderKind, crate::domain::host_observation::EffortResume), ProbeRefusal> {
    identify(pid, true)
}

pub fn identify(
    mut pid: u32,
    binding: bool,
) -> Result<(ProviderKind, crate::domain::host_observation::EffortResume), ProbeRefusal> {
    use crate::domain::host_observation::{EffortResume, OriginalSession};
    let absent = |_| ProbeRefusal::ProviderAbsent;
    while pid > 1 {
        pid = HostOs.parent(pid).map_err(absent)?;
        let exec = HostOs.exec_path(pid);
        let argv = HostOs.argv(pid).unwrap_or_default();
        let Ok(provider) = provider_of(&argv, exec.as_deref()) else {
            continue;
        };
        if provider == ProviderKind::Antigravity
            && argv
                .iter()
                .skip(1)
                .any(|s| matches!(s.as_str(), "server" | "--server"))
        {
            return Err(ProbeRefusal::TranscriptUnproven);
        }
        let process = super::observe::process_stamp(pid).map_err(absent)?;
        let env = HostOs.environ(pid).map_err(absent)?;
        let (native_session, path, cwd, home) =
            conversation(&HostOs, pid, &provider, &env, binding)?;
        if pane_probe::process_ended(&HostOs, &process) != Ok(false) {
            return Err(ProbeRefusal::ProviderAbsent);
        }
        let node =
            crate::config::session_hosts::local_node().ok_or(ProbeRefusal::EndpointUnknown)?;
        let original = Some(Box::new(OriginalSession {
            process,
            path,
            cwd,
            home,
            node,
        }));
        return Ok((
            provider,
            EffortResume {
                original,
                native_session,
                retired_nonce: String::new(),
                required: true,
                operation: uuid::Uuid::new_v4().to_string(),
            },
        ));
    }
    Err(ProbeRefusal::ProviderUnsupported)
}

pub fn launched_for(provider: &ProviderKind, pid: u32) -> Result<Option<u64>, ProbeRefusal> {
    use crate::services::tui_prompt_dedupe::binding_context::{
        AbsentReason, CapturedContext, HookBindingEnvelope,
    };
    let mut environ = HostOs
        .environ(pid)
        .map_err(|_| ProbeRefusal::ProviderAbsent)?;
    if *provider == ProviderKind::Antigravity
        && let Ok(parent) = HostOs.parent(pid).and_then(|id| HostOs.environ(id))
        && env_value(&parent, crate::services::agy_acp::relay::launch::RELAY_ENV).is_some()
    {
        environ = parent;
    }
    let value = |key: &str| Some(env_value(&environ, key)?.into());
    match HookBindingEnvelope::capture_from_env(provider.as_str(), value).context {
        CapturedContext::Absent(AbsentReason::EnvUnset) => Ok(None),
        CapturedContext::Captured(context) if context.channel_id.is_some() => {
            Ok(context.channel_id)
        }
        _ => Err(ProbeRefusal::ManagedPane),
    }
}

fn provider_of(argv: &[String], exec: Option<&str>) -> Result<ProviderKind, ProbeRefusal> {
    let named = |path: &str| {
        Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name.trim_end_matches(".js").to_owned())
    };
    let names: BTreeSet<_> = argv
        .iter()
        .take(2)
        .map(String::as_str)
        .chain(exec)
        .filter_map(named)
        .collect();
    match (
        names.contains("claude"),
        names.contains("codex"),
        names.contains("agy"),
    ) {
        (true, false, false) => Ok(ProviderKind::Claude),
        (false, true, false) => Ok(ProviderKind::Codex),
        (false, false, true) => Ok(ProviderKind::Antigravity),
        _ => Err(ProbeRefusal::ProviderUnsupported),
    }
}

fn env_value<'e>(environ: &'e [String], key: &str) -> Option<&'e str> {
    environ
        .iter()
        .find_map(|entry| entry.strip_prefix(key)?.strip_prefix('='))
}

struct Home {
    path: PathBuf,
    named: bool,
}

impl Home {
    fn of(provider: &ProviderKind, environ: &[String]) -> Option<Self> {
        if *provider == ProviderKind::Antigravity {
            let path = session_files::profile_dir(|key| env_value(environ, key).map(Into::into))?;
            return Some(Self { path, named: true });
        }
        let value = |key: &str| {
            env_value(environ, key)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let (key, directory) = match provider {
            ProviderKind::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
            _ => ("CODEX_HOME", ".codex"),
        };
        let given = value(key);
        let named = given.is_some();
        let path = given.or_else(|| Some(value("HOME")?.join(directory)))?;
        path.is_absolute().then_some(Self { path, named })
    }
}

fn claude_transcript(session: &str, cwd: &Path, home: &Path) -> Option<PathBuf> {
    let transcript = crate::services::claude_tui::transcript_tail::claude_transcript_path(
        cwd,
        session,
        Some(home),
    )
    .ok()?;
    transcript.is_file().then_some(transcript)
}

pub fn original_matches(channel: u64, provider: &str) -> Option<bool> {
    let intent = registration(channel)?;
    let at = intent.original?;
    let pid = at.process.pid;
    if pane_probe::process_ended(&HostOs, &at.process).ok()? {
        return None;
    }
    let environ = HostOs.environ(pid).ok()?;
    let home = Home::of(&ProviderKind::from_str(provider)?, &environ)?;
    let now = current_conversation(&HostOs, provider, pid, &home.path)?;
    let same = now == intent.native_session;
    (!same || at.path.is_file()).then_some(same)
}

pub async fn available(channel: u64, provider: &str) -> bool {
    let Some((at, id)) = registration(channel).and_then(|m| Some((m.original?, m.native_session)))
    else {
        return false;
    };
    if !at.path.is_file() || pane_probe::process_ended(&HostOs, &at.process) != Ok(true) {
        return false;
    }
    if provider == "claude" {
        use crate::services::session_resume::background::listed;
        return listed(&id, Some(channel), "", Some(at.home)).await == Some(false);
    }
    use tokio::process::Command;
    let mut list = if cfg!(target_os = "macos") {
        Command::new("/usr/sbin/lsof")
    } else {
        Command::new("/usr/bin/lsof")
    };
    list.args(["-w", "-nP", "-t", "--"]).kill_on_drop(true);
    if provider == "antigravity" {
        let Some(profile) = at.home else { return false };
        let lock = session_files::presence(&profile, &id);
        match lock.try_exists() {
            Ok(true) => {
                list.arg(lock);
            }
            Ok(false) => {}
            Err(_) => return false,
        }
        let Some(brain) = at.path.ancestors().nth(3) else {
            return false;
        };
        list.arg(brain);
    } else {
        list.arg(at.path);
    }
    let Ok(Ok(read)) = tokio::time::timeout(PROBE_WINDOW, list.output()).await else {
        return false;
    };
    read.stderr.is_empty()
        && (read.status.code() == Some(1) && read.stdout.is_empty()
            || provider != "antigravity"
                && read.status.success()
                && String::from_utf8_lossy(&read.stdout)
                    .lines()
                    .all(|p| p.parse() == Ok(std::process::id())))
}
