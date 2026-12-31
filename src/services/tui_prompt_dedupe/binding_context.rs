use crate::services::claude_tui::hook_output_guard::configured_claude_projects_root;
use crate::services::claude_tui::hook_server::relay_receipts::LIFETIME as PERMISSION_LIFETIME;
use crate::services::session_host;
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
pub(crate) mod hosted_resume;
mod inventory;
pub use hosted_resume::ResumeStart;
#[cfg(unix)]
pub use hosted_resume::current_transcript_pin;
use inventory::read_hook_context;
pub use inventory::verified_codex_execution_root;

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

fn valid_execution_nonce(nonce: &str) -> bool {
    nonce.len() == 32 && nonce.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn context_path(provider: &str, nonce: &str) -> io::Result<PathBuf> {
    if !matches!(provider, "claude" | "codex" | "antigravity") || !valid_execution_nonce(nonce) {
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
        session_host::session_temp_path_read_only(tmux, "spawn_nonce"),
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

pub(crate) const CONTEXT_ENV: &str = "AGENTDESK_BINDING_CONTEXT";

pub fn inherited_execution_nonce() -> Option<String> {
    let path = PathBuf::from(std::env::var_os(CONTEXT_ENV)?);
    let nonce = path.file_stem()?.to_str()?;
    valid_execution_nonce(nonce).then(|| nonce.to_owned())
}
pub const BINDING_HEADER: &str = "x-agentdesk-binding-context";
const CONTEXT_LIMIT: u64 = 16 * 1024;
const HEADER_LIMIT: usize = 32 * 1024;

pub(crate) fn is_context_env(key: &str) -> bool {
    key == CONTEXT_ENV || cfg!(windows) && key.eq_ignore_ascii_case(CONTEXT_ENV)
}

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

pub fn execution_context(provider: &str, nonce: &str) -> Result<BindingContext, String> {
    let own = context_path(provider, nonce).map_err(|error| error.to_string())?;
    let ctx = checked_context(&own, provider).map_err(|reason| format!("{reason:?}"))?;
    if ctx.execution_nonce != nonce {
        return Err(format!("context names execution {}", ctx.execution_nonce));
    }
    Ok(ctx)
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
        sweep(provider, Utc::now(), 32);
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
                file.sync_all()?;
                fs::hard_link(&temp, &path)?;
                fs::remove_file(&temp)?;
                crate::domain::file_sync::fsync_parent_dir(&path)
            })();
            let _ = fs::remove_file(&temp);
            result
        })?;
        Ok(Self { context, path })
    }

    pub fn env_lines(&self) -> String {
        format!(
            "{UNSET_CONTEXT}export AGENTDESK_BINDING_CONTEXT={}\n",
            crate::services::process::shell_escape(&self.path.to_string_lossy())
        )
    }

    pub fn finish_spawn(&self, result: io::Result<String>) -> Result<(), String> {
        result
            .map(drop)
            .map_err(|error| format!("publish binding context: {error}"))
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

pub(crate) fn launch_mode(provider: &str, nonce: &str) -> Option<String> {
    let context = read_context(&context_path(provider, nonce).ok()?).ok()?;
    (context.execution_nonce == nonce).then_some(context.launch_mode)
}

pub(super) fn pane_context(tmux: &str, nonce: &str) -> Option<BindingContext> {
    let ctx = execution_context("claude", nonce).ok()?;
    (ctx.tmux_session == tmux).then_some(ctx)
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

fn sweep(provider: &str, now: DateTime<Utc>, budget: usize) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let Ok(path) = context_path(provider, &"0".repeat(32)) else {
        return;
    };
    let Some(parent) = path.parent() else { return };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let expired_key = |p: &PathBuf| {
        let lifetime = chrono::Duration::seconds(PERMISSION_LIFETIME as i64);
        p.extension().is_some_and(|e| e == "key")
            && fs::metadata(p)
                .and_then(|m| m.modified())
                .is_ok_and(|at| now.signed_duration_since(DateTime::<Utc>::from(at)) > lifetime)
    };
    let (keys, files): (Vec<_>, Vec<_>) =
        entries.flatten().map(|e| e.path()).partition(expired_key);
    for key in keys {
        let _ = fs::remove_file(key);
    }
    let mut paths: Vec<_> = files
        .into_iter()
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
        if ctx.retains_delivery_context() {
            continue;
        }
        session_host::with_tmux_source_authority(&ctx.tmux_session, |_| {
            let retired = match observe_spawn_nonce_marker(&ctx.tmux_session) {
                SpawnNonceMarker::Known(n) => n != ctx.execution_nonce,
                SpawnNonceMarker::Absent | SpawnNonceMarker::Unreadable => false,
            };
            if retired {
                let status = (!context_temp(path)).then(|| path.with_extension("status"));
                for file in status.iter().chain([path]) {
                    let _ = fs::remove_file(file);
                }
            }
        });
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

    #[test]
    fn binding_context_t8_gc_requires_retirement_and_rotates() {
        let (_root, _env) = fixture();
        for marker in ["same", "other", "absent", "unreadable"] {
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
                sweep("claude", Utc::now() + chrono::Duration::days(age), 128);
                let retired = age == 8 && marker == "other";
                assert_eq!(p.path.exists(), !retired, "{marker} {age}");
                if p.path.exists() {
                    fs::remove_file(p.path).unwrap();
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
        fs::write(
            session_host::session_temp_path(&retired.context.tmux_session, "spawn_nonce"),
            "replacement",
        )
        .unwrap();
        for _ in 0..3 {
            sweep("claude", Utc::now() + chrono::Duration::days(8), 1);
        }
        assert!(kept.path.exists());
        assert!(!retired.path.exists());
    }
    #[test]
    fn binding_context_tmp_sweep_preserves_live_writers_and_uncertain_evidence() {
        let (_root, _env) = fixture();
        let p = prepared();
        let key = p.path.with_extension("request.key");
        fs::write(&key, [0; 32]).unwrap();
        sweep("claude", Utc::now(), 128);
        assert!(key.exists(), "a waiting permission still needs its key");
        sweep("claude", Utc::now() + chrono::Duration::days(2), 128);
        assert!(!key.exists() && p.path.exists());
        let temp = p
            .path
            .with_file_name(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
        fs::rename(&p.path, &temp).unwrap();
        let now = Utc::now() + chrono::Duration::days(8);
        sweep("claude", now, 128);
        assert!(temp.exists());
        let marker = session_host::session_temp_path(&p.context.tmux_session, "spawn_nonce");
        fs::write(&marker, &p.context.execution_nonce).unwrap();
        sweep("claude", now, 128);
        assert!(temp.exists());
        fs::write(&marker, "replacement").unwrap();
        sweep("claude", Utc::now(), 128);
        assert!(temp.exists());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let worker = session_host::with_tmux_source_authority(&p.context.tmux_session, |_| {
                let worker = scope.spawn(|| {
                    tx.send(()).unwrap();
                    sweep("claude", now, 128);
                });
                rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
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
        sweep("claude", now, 128);
        assert!(temp.exists());
    }
}
