//! Immutable launch evidence; binding authority remains with the runtime binding.

#[cfg(unix)]
pub mod registration;

use crate::services::claude_tui::hook_output_guard::configured_claude_projects_root;
use crate::services::session_host::{self, SessionPresence};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

pub(crate) const UNSET_CONTEXT: &str = "unset AGENTDESK_BINDING_CONTEXT\n";
pub(crate) mod herdr_resume;
mod inventory;
pub use herdr_resume::ResumeStart;
pub use inventory::inventory;
use inventory::read_hook_context;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingContext {
    pub schema: u32,
    pub provider: String,
    pub created_at: DateTime<Utc>,
    pub execution_nonce: String,
    pub tmux_session: String,
    pub channel_id: Option<u64>,
    pub owner_runtime_root: String,
    pub host: Option<String>,
    pub expected_native_session_id: Option<String>,
    pub launch_mode: String,
    pub provider_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_prompt_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_start: Option<ResumeStart>,
}

#[derive(Debug)]
pub struct PreparedIncarnation {
    pub context: BindingContext,
    pub path: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ContextPresence {
    Present,
    Absent,
    Unknown,
}
#[derive(Debug, PartialEq, Eq)]
pub enum SpawnNonceMarker {
    Known(String),
    Absent,
    Unreadable,
}

pub fn stable_host_identity() -> Option<String> {
    crate::config::runtime_config()
        .cluster
        .instance_id
        .into_iter()
        .chain(std::env::var("AGENTDESK_INSTANCE_ID").ok())
        .map(|id| id.trim().to_owned())
        .find(|id| !id.is_empty())
}

pub fn context_path(provider: &str, nonce: &str) -> io::Result<PathBuf> {
    if !matches!(provider, "claude" | "codex" | "antigravity")
        || nonce.len() != 32
        || !nonce.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid context identity",
        ));
    }
    crate::config::runtime_root()
        .map(|root| {
            root.join("runtime/binding_contexts")
                .join(provider)
                .join(format!("{nonce}.json"))
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "runtime root unavailable"))
}

pub fn context_presence(provider: &str, nonce: &str) -> ContextPresence {
    let Ok(path) = context_path(provider, nonce) else {
        return ContextPresence::Unknown;
    };
    match fs::metadata(path) {
        Ok(meta) if meta.is_file() => ContextPresence::Present,
        Err(e) if e.kind() == io::ErrorKind::NotFound => ContextPresence::Absent,
        _ => ContextPresence::Unknown,
    }
}

pub fn observe_spawn_nonce_marker(tmux: &str) -> SpawnNonceMarker {
    for path in [
        session_host::session_temp_path(tmux, "spawn_nonce"),
        session_host::legacy_tmp_session_path(tmux, "spawn_nonce"),
    ] {
        match fs::read_to_string(path) {
            Ok(s) if !s.trim().is_empty() => return SpawnNonceMarker::Known(s.trim().to_owned()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            _ => return SpawnNonceMarker::Unreadable,
        }
    }
    SpawnNonceMarker::Absent
}

// Hook capture reads this value without consulting mutable markers.
pub(crate) const CONTEXT_ENV: &str = "AGENTDESK_BINDING_CONTEXT";
pub const BINDING_HEADER: &str = "x-agentdesk-binding-context";
const CONTEXT_LIMIT: u64 = 16 * 1024;
const HEADER_LIMIT: usize = 32 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AbsentReason {
    EnvUnset,
    Unreadable,
    Corrupt,
    NonceMismatch,
    ProviderMismatch,
    SchemaUnsupported,
    LegacyRequest,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapturedContext {
    Captured(Box<BindingContext>),
    Absent(AbsentReason),
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedHookProcess {
    pub tmux: Option<String>,
    pub tmux_pane: Option<String>,
    pub provider_pid: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookBindingEnvelope {
    pub context: CapturedContext,
    pub observed: ObservedHookProcess,
}
impl HookBindingEnvelope {
    pub(crate) fn capture(provider: &str) -> Self {
        Self::capture_from_env(provider, |name| std::env::var_os(name))
    }

    pub fn capture_from_env(
        provider: &str,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Self {
        let capture = || {
            let path = env(CONTEXT_ENV).ok_or(AbsentReason::EnvUnset)?;
            checked_context(Path::new(&path), provider)
        };
        // Overlong observations are unavailable evidence, keeping the encoded header bounded.
        let observed = |key| {
            env(key)
                .and_then(|s| s.into_string().ok())
                .filter(|s| s.len() <= 256)
        };
        Self {
            context: capture()
                .map(Box::new)
                .map_or_else(CapturedContext::Absent, CapturedContext::Captured),
            observed: ObservedHookProcess {
                tmux: observed("TMUX"),
                tmux_pane: observed("TMUX_PANE"),
                provider_pid: observed("CLAUDE_PID"),
            },
        }
    }

    pub(crate) fn legacy_request() -> Self {
        Self {
            context: CapturedContext::Absent(AbsentReason::LegacyRequest),
            observed: ObservedHookProcess::default(),
        }
    }

    pub fn encode(&self) -> Result<String, String> {
        serde_json::to_vec(self)
            .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
            .map_err(|e| e.to_string())
    }
}

/// The context file a provider's environment names, as a hook trusts it: readable, named
/// after its own nonce, for `provider`, schema 1.
fn checked_context(path: &Path, provider: &str) -> Result<BindingContext, AbsentReason> {
    let ctx = read_hook_context(path).map_err(|error| match error.kind() {
        io::ErrorKind::InvalidData => AbsentReason::Corrupt,
        _ => AbsentReason::Unreadable,
    })?;
    if path.file_stem().and_then(|s| s.to_str()) != Some(&ctx.execution_nonce) {
        return Err(AbsentReason::NonceMismatch);
    }
    if ctx.provider != provider {
        return Err(AbsentReason::ProviderMismatch);
    }
    if ctx.schema != 1 {
        return Err(AbsentReason::SchemaUnsupported);
    }
    Ok(ctx)
}

/// Execution `nonce`'s own context, read from its own path under the hook's rules.
pub fn execution_context(provider: &str, nonce: &str) -> Result<BindingContext, String> {
    let own = context_path(provider, nonce).map_err(|error| error.to_string())?;
    let ctx = checked_context(&own, provider).map_err(|reason| format!("{reason:?}"))?;
    if ctx.execution_nonce != nonce {
        return Err(format!("context names execution {}", ctx.execution_nonce));
    }
    Ok(ctx)
}

/// Execution `nonce`'s context when `env_path`, as a provider's environment holds it, is
/// exactly that execution's own context path.
pub(crate) fn context_names_execution(
    provider: &str,
    nonce: &str,
    env_path: &Path,
) -> Result<BindingContext, String> {
    let own = context_path(provider, nonce).map_err(|error| error.to_string())?;
    if env_path != own {
        return Err(format!(
            "{} is not this execution's context",
            env_path.display()
        ));
    }
    execution_context(provider, nonce)
}

/// Whose context a provider's environment path names: this runtime's (checked as
/// [`context_names_execution`]), or another runtime's, which this one never judges.
pub(crate) fn context_of_env_path(env_path: &Path) -> Result<Option<BindingContext>, String> {
    let root = crate::config::runtime_root().ok_or("runtime root unavailable")?;
    let contexts = root.join("runtime/binding_contexts");
    let Ok(rest) = env_path.strip_prefix(&contexts) else {
        return Ok(None);
    };
    let mut parts = rest.iter().map(|part| part.to_str());
    let (Some(Some(provider)), Some(Some(file)), None) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(format!("{} is no context path", env_path.display()));
    };
    let nonce = file
        .strip_suffix(".json")
        .ok_or_else(|| format!("{} is no context path", env_path.display()))?;
    context_names_execution(provider, nonce, env_path).map(Some)
}

/// A candidate must retain both the canonical launch snapshot and its current nonce.
#[allow(dead_code)]
pub(crate) fn codex_context_candidate(
    captured: &BindingContext,
    prepared: &BindingContext,
    current_nonce: Option<&str>,
) -> Result<(), String> {
    let canonical = execution_context("codex", &prepared.execution_nonce)?;
    if captured != prepared
        || canonical != *prepared
        || current_nonce != Some(prepared.execution_nonce.as_str())
        || prepared.channel_id.is_none()
        || prepared.provider_root.is_none()
    {
        return Err("Codex launch context does not name the current execution".into());
    }
    Ok(())
}

#[allow(dead_code)]
pub(crate) fn decode_binding_header(header: &str) -> Result<HookBindingEnvelope, String> {
    if header.len() > HEADER_LIMIT {
        return Err("binding header exceeds size limit".into());
    }
    let bytes = URL_SAFE_NO_PAD.decode(header).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

pub(super) fn durable_directory(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        return Ok(());
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("context directory has no parent"))?;
    durable_directory(parent)?;
    match fs::create_dir(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => (),
        Err(e) => return Err(e),
    }
    #[cfg(test)]
    creation_fault("directory")?;
    crate::domain::file_sync::fsync_parent_dir(path)
}

impl PreparedIncarnation {
    pub fn prepare(
        provider: &str,
        tmux: &str,
        channel_id: Option<u64>,
        expected: Option<&str>,
        resume: bool,
    ) -> Result<Self, String> {
        let root = (provider == "claude")
            .then(configured_claude_projects_root)
            .flatten();
        Self::prepare_at(provider, tmux, channel_id, expected, resume, root)
    }

    /// Records `provider_root` as the source root the launched child will write under.
    pub fn prepare_at(
        provider: &str,
        tmux: &str,
        channel_id: Option<u64>,
        expected: Option<&str>,
        resume: bool,
        provider_root: Option<PathBuf>,
    ) -> Result<Self, String> {
        Self::prepare_pinned(
            provider,
            tmux,
            channel_id,
            expected,
            resume,
            provider_root,
            (None, None),
        )
    }

    /// Pins the exact argv digest and source policy before immutable publication.
    pub fn prepare_pinned(
        provider: &str,
        tmux: &str,
        channel_id: Option<u64>,
        expected: Option<&str>,
        resume: bool,
        provider_root: Option<PathBuf>,
        pinned: (Option<String>, Option<String>),
    ) -> Result<Self, String> {
        let context = BindingContext {
            schema: 1,
            provider: provider.to_owned(),
            created_at: Utc::now(),
            execution_nonce: uuid::Uuid::new_v4().simple().to_string(),
            tmux_session: tmux.to_owned(),
            channel_id,
            owner_runtime_root: session_host::current_tmux_owner_marker(),
            host: stable_host_identity(),
            expected_native_session_id: expected.map(str::to_owned),
            launch_mode: if resume { "resume" } else { "fresh" }.to_owned(),
            provider_root,
            first_prompt_digest: pinned.0,
            source_policy: pinned.1,
            resume_start: None,
        };
        sweep(
            provider,
            Utc::now(),
            32,
            crate::services::platform::tmux::session_presence,
        );
        Self::create(context).map_err(|e| format!("create binding context: {e}"))
    }

    pub fn create(context: BindingContext) -> io::Result<Self> {
        let path = context_path(&context.provider, &context.execution_nonce)?;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("context path has no parent"))?;
        durable_directory(parent)?;
        let temp = parent.join(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
        session_host::with_tmux_source_authority(&context.tmux_session, |_| {
            let result = (|| {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&temp)?;
                file.write_all(&serde_json::to_vec(&context)?)?;
                #[cfg(test)]
                creation_fault("file")?;
                file.sync_all()?;
                #[cfg(test)]
                creation_fault("link")?;
                fs::hard_link(&temp, &path)?;
                fs::remove_file(&temp)?;
                #[cfg(test)]
                creation_fault("parent")?;
                crate::domain::file_sync::fsync_parent_dir(&path)
            })();
            let _ = fs::remove_file(&temp);
            result
        })?;
        let prepared = Self { context, path };
        #[cfg(unix)]
        if prepared.context.provider == "codex"
            && prepared.context.source_policy.as_deref() == Some("verified")
        {
            prepared.archive_verified()?;
        }
        Ok(prepared)
    }

    /// The archive retains launch evidence; readers still require the canonical context.
    #[cfg(unix)]
    fn archive_verified(&self) -> io::Result<PathBuf> {
        use std::os::unix::fs::MetadataExt;
        session_host::with_tmux_source_authority(&self.context.tmux_session, |_| {
            let invalid = || io::Error::other("archive identity or snapshot mismatch");
            let canonical = context_path("codex", &self.context.execution_nonce)?;
            if self.context.provider != "codex"
                || self.context.source_policy.as_deref() != Some("verified")
                || self.path != canonical
                || self.context.owner_runtime_root != session_host::current_tmux_owner_marker()
            {
                return Err(invalid());
            }
            let file = fs::File::open(&canonical)?;
            let identity = file.metadata()?;
            let same_file = |path: &Path| {
                fs::symlink_metadata(path).is_ok_and(|meta| {
                    meta.is_file() && meta.dev() == identity.dev() && meta.ino() == identity.ino()
                })
            };
            let mut bytes = Vec::new();
            file.take(CONTEXT_LIMIT + 1).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > CONTEXT_LIMIT
                || serde_json::from_slice::<BindingContext>(&bytes)? != self.context
                || !same_file(&canonical)
            {
                return Err(invalid());
            }
            let archive = Path::new(&self.context.owner_runtime_root)
                .join("runtime/binding_evidence/codex")
                .join(format!("{}.json", self.context.execution_nonce));
            #[cfg(test)]
            creation_fault("archive_directory")?;
            durable_directory(archive.parent().ok_or_else(invalid)?)?;
            #[cfg(test)]
            creation_fault("archive_link")?;
            match fs::hard_link(&canonical, &archive) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
            if !same_file(&canonical)
                || !same_file(&archive)
                || read_hook_context(&archive)? != self.context
            {
                return Err(invalid());
            }
            sync_archive_parent(&archive)?;
            Ok(archive)
        })
    }

    pub fn env_lines(&self) -> String {
        format!(
            "{UNSET_CONTEXT}export AGENTDESK_BINDING_CONTEXT={}\n",
            crate::services::process::shell_escape(&self.path.to_string_lossy())
        )
    }

    pub fn finish_spawn(&self, result: io::Result<String>) -> Result<(), String> {
        result.map(|_| ()).map_err(|error| {
            session_host::TmuxHost.kill(
                &self.context.tmux_session,
                "binding context publication failed",
            );
            format!("publish binding context: {error}")
        })?;
        #[cfg(unix)]
        registration::complete(&self.context)
            .map_err(|error| format!("Held(registration_refused): {error}"))?;
        Ok(())
    }

    pub(crate) fn validate(&self, tmux: &str) -> io::Result<()> {
        let path = context_path(&self.context.provider, &self.context.execution_nonce)?;
        let valid = context_presence(&self.context.provider, &self.context.execution_nonce)
            == ContextPresence::Present
            && path == self.path
            && read_context(&path).is_ok_and(|ctx| {
                ctx.schema == 1 && ctx.tmux_session == tmux && ctx == self.context
            });
        if valid {
            Ok(())
        } else {
            Err(io::Error::other("ContextNotPublishable"))
        }
    }
}

fn read_context(path: &Path) -> io::Result<BindingContext> {
    serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)
}

/// `fresh` or `resume` as recorded when execution `nonce` was prepared.
pub(crate) fn launch_mode(provider: &str, nonce: &str) -> Option<String> {
    let context = read_context(&context_path(provider, nonce).ok()?).ok()?;
    (context.execution_nonce == nonce).then_some(context.launch_mode)
}

pub(crate) fn input_context(provider: &str, nonce: &str) -> Option<BindingContext> {
    read_hook_context(&context_path(provider, nonce).ok()?).ok()
}

pub(super) fn pane_context(tmux: &str, nonce: &str) -> Option<BindingContext> {
    let ctx = read_hook_context(&context_path("claude", nonce).ok()?).ok()?;
    (ctx.schema == 1
        && ctx.provider == "claude"
        && ctx.tmux_session == tmux
        && ctx.execution_nonce == nonce)
        .then_some(ctx)
}

fn context_temp(path: &Path) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| {
            name.strip_prefix('.')
                .and_then(|s| s.strip_suffix(".tmp"))
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        })
}

#[cfg(unix)]
fn sync_archive_parent(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    creation_fault("archive_parent")?;
    crate::domain::file_sync::fsync_parent_dir(path)
}

fn sweep(
    provider: &str,
    now: DateTime<Utc>,
    budget: usize,
    probe: impl Fn(&str) -> SessionPresence,
) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let Ok(path) = context_path(provider, &"0".repeat(32)) else {
        return;
    };
    let Some(parent) = path.parent() else { return };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let mut paths: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "json") || context_temp(p))
        .collect();
    paths.sort();
    if paths.is_empty() {
        return;
    }
    let start = NEXT.fetch_add(budget, Ordering::Relaxed) % paths.len();
    for path in paths
        .iter()
        .cycle()
        .skip(start)
        .take(budget.min(paths.len()))
    {
        let Ok(ctx) = read_context(path) else {
            continue;
        };
        if now.signed_duration_since(ctx.created_at) < chrono::Duration::days(7)
            || ctx.provider != provider
            || ctx.schema != 1
            || !context_path(&ctx.provider, &ctx.execution_nonce).is_ok_and(|canonical| {
                canonical == *path || (context_temp(path) && canonical.parent() == path.parent())
            })
        {
            continue;
        }
        // Retired executions may still own delivery evidence.
        if ctx.retains_delivery_context() {
            continue;
        }
        let presence = probe(&ctx.tmux_session);
        session_host::with_tmux_source_authority(&ctx.tmux_session, |_| {
            let retired = match observe_spawn_nonce_marker(&ctx.tmux_session) {
                SpawnNonceMarker::Known(n) => n != ctx.execution_nonce,
                SpawnNonceMarker::Absent => presence == SessionPresence::Missing,
                SpawnNonceMarker::Unreadable => false,
            };
            if retired {
                let _ = fs::remove_file(path);
            }
        });
    }
}

#[cfg(test)]
thread_local! { pub(crate) static CREATE_FAULT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) }; }
#[cfg(test)]
fn creation_fault(step: &str) -> io::Result<()> {
    if CREATE_FAULT.with(|f| f.get() == Some(step)) {
        Err(io::Error::other(format!("injected {step}")))
    } else {
        Ok(())
    }
}

#[cfg(all(any(test, feature = "test-support"), unix))]
pub(crate) mod test_support;
#[cfg(all(any(test, feature = "test-support"), unix))]
pub use test_support::fixture_after_shared_test_env_lock;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub mod tests {
    pub use super::test_support::{fixture, fixture_after_shared_test_env_lock};
    use super::*;
    use crate::config::TestEnvVarGuard as Guard;
    #[cfg(test)]
    use SessionPresence::{Missing, Present, ProbeFailed};
    use std::os::unix::fs::PermissionsExt;

    pub fn prepared() -> PreparedIncarnation {
        let tmux = format!("binding-{}", uuid::Uuid::new_v4().simple());
        PreparedIncarnation::prepare("claude", &tmux, Some(42), Some("native-id"), false).unwrap()
    }

    pub(crate) fn child_context(lines: &str, expected: Option<&Path>) {
        let inherited = prepared();
        let output = std::process::Command::new("/bin/bash")
            .args(["-c", &format!("{lines}\nexec /usr/bin/env")])
            .env("AGENTDESK_BINDING_CONTEXT", &inherited.path)
            .output()
            .unwrap();
        assert!(output.status.success());
        let env = String::from_utf8(output.stdout).unwrap();
        let value = env
            .lines()
            .find_map(|l| l.strip_prefix("AGENTDESK_BINDING_CONTEXT="));
        assert_eq!(value.map(Path::new), expected);
        if expected.is_none() {
            assert_eq!(
                HookBindingEnvelope::capture_from_env("claude", |key| {
                    env.lines()
                        .find_map(|line| line.strip_prefix(&format!("{key}=")).map(Into::into))
                })
                .context,
                CapturedContext::Absent(AbsentReason::EnvUnset)
            );
        }
    }
    pub fn fake_tmux(root: &Path) -> Guard {
        let stub = "#!/bin/bash\nprintf '%s\\n' \"$*\" >> \"$AGENTDESK_ROOT_DIR/tmux.calls\"\n";
        fs::write(root.join("tmux"), stub).unwrap();
        fs::set_permissions(root.join("tmux"), fs::Permissions::from_mode(0o700)).unwrap();
        crate::services::platform::tmux::session_identity_tests::mark_fixture_program(
            root.join("tmux"),
        );
        Guard::prepend_path_after_shared_test_env_lock(root)
    }
    #[cfg(test)]
    pub(crate) fn launch_failures(
        mut launch: impl FnMut(&str) -> Result<(), String>,
        script_ext: &str,
    ) {
        let (root, _env) = fixture();
        let _tmux = fake_tmux(root.path());
        for step in ["directory", "file", "link", "parent"] {
            CREATE_FAULT.with(|f| f.set(Some(step)));
            let result = launch("binding-launch-fault");
            CREATE_FAULT.with(|f| f.set(None));
            assert!(result.unwrap_err().contains(&format!("injected {step}")));
            assert!(
                !Path::new(&crate::services::tmux_common::tmux_owner_path(
                    "binding-launch-fault"
                ))
                .exists()
            );
            assert!(
                !Path::new(&session_host::session_temp_path(
                    "binding-launch-fault",
                    script_ext
                ))
                .exists()
            );
        }
        assert!(!root.path().join("tmux.calls").exists());
    }

    /// Tests that spawn by bare name never take the env lock, so the fake tmux must
    /// shadow `tmux` without hiding the system tools they run while it is installed.
    #[test]
    fn binding_context_fake_tmux_keeps_system_tools_resolvable() {
        let _env_lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let (root, _env) = fixture_after_shared_test_env_lock();
        let _tmux = fake_tmux(root.path());
        let found = std::process::Command::new("sh")
            .args(["-c", "sleep 0 && command -v tmux"])
            .output()
            .expect("sh must resolve from PATH while the fake tmux is installed");
        assert!(found.status.success(), "{found:?}");
        let stub = root.path().join("tmux");
        assert_eq!(
            String::from_utf8_lossy(&found.stdout).trim(),
            stub.to_str().unwrap()
        );
    }

    #[test]
    fn binding_context_t8_gc_requires_retirement_and_rotates() {
        let (_root, _env) = fixture();
        for marker in ["same", "other", "absent", "unreadable"] {
            for presence in [Present, Missing, ProbeFailed] {
                for age in [1, 8] {
                    let p = prepared();
                    let marker_path =
                        session_host::session_temp_path(&p.context.tmux_session, "spawn_nonce");
                    match marker {
                        "same" => fs::write(marker_path, &p.context.execution_nonce).unwrap(),
                        "other" => fs::write(marker_path, "replacement").unwrap(),
                        "unreadable" => fs::create_dir(marker_path).unwrap(),
                        _ => (),
                    }
                    sweep(
                        "claude",
                        Utc::now() + chrono::Duration::days(age),
                        128,
                        |_| presence,
                    );
                    let retired = age == 8
                        && (marker == "other" || (marker == "absent" && presence == Missing));
                    assert_eq!(p.path.exists(), !retired, "{marker} {presence:?} {age}");
                    if p.path.exists() {
                        fs::remove_file(p.path).unwrap();
                    }
                }
            }
        }
        let kept = prepared();
        fs::write(
            session_host::session_temp_path(&kept.context.tmux_session, "spawn_nonce"),
            &kept.context.execution_nonce,
        )
        .unwrap();
        let retired = prepared();
        for _ in 0..3 {
            sweep("claude", Utc::now() + chrono::Duration::days(8), 1, |_| {
                SessionPresence::Missing
            });
        }
        assert!(kept.path.exists());
        assert!(!retired.path.exists());
    }
    #[test]
    fn binding_context_tmp_sweep_preserves_live_writers_and_uncertain_evidence() {
        let (_root, _env) = fixture();
        let p = prepared();
        let temp = p
            .path
            .with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
        fs::rename(&p.path, &temp).unwrap();
        let now = Utc::now() + chrono::Duration::days(8);
        for presence in [Present, ProbeFailed] {
            sweep("claude", now, 128, |_| presence);
            assert!(temp.exists());
        }
        let marker = session_host::session_temp_path(&p.context.tmux_session, "spawn_nonce");
        fs::write(&marker, &p.context.execution_nonce).unwrap();
        sweep("claude", now, 128, |_| Missing);
        assert!(temp.exists());
        fs::remove_file(&marker).unwrap();
        sweep("claude", Utc::now(), 128, |_| Missing);
        assert!(temp.exists());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let worker = session_host::with_tmux_source_authority(&p.context.tmux_session, |_| {
                let worker = scope.spawn(|| {
                    sweep("claude", now, 128, |_| {
                        tx.send(()).unwrap();
                        Missing
                    })
                });
                rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(50));
                assert!(temp.exists(), "writer still owns the temporary context");
                worker
            });
            worker.join().unwrap();
        });
        assert!(
            !temp.exists(),
            "retired crash residue is swept after writer releases authority"
        );
        fs::write(&temp, b"partial JSON").unwrap();
        sweep("claude", now, 128, |_| Missing);
        assert!(temp.exists());
    }
}
