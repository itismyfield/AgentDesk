//! Platform-aware binary resolution.
//!
//! Provides a single resolution contract for provider CLIs across macOS,
//! Linux, and Windows.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::runtime_layout::expand_user_path;
use crate::services::claude_command::ClaudeSeal;
use crate::services::process::reaping::output_within;

pub(crate) mod resolution;
mod runtime_path;
use resolution::finalize_resolution;
use runtime_path::runtime_path_entries;
pub use runtime_path::{command_with_path, prepared_runtime_path, runtime_command};
#[cfg(any(windows, test))]
mod windows_codex;
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const VERSION_PROBE_MAX_OUTPUT_BYTES: usize = 8 * 1024;
const SHELL_ENV_DELIMITER: &str = "__AGENTDESK_SHELL_ENV__";

thread_local! {
    static ACTIVE_PROVIDER_CONTEXTS: RefCell<Vec<crate::services::provider_cli::ProviderExecutionContext>> =
        const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinaryResolution {
    pub requested_binary: String,
    // #4627: the public generic resolver `resolve_provider_binary` scrubs these
    // path fields to `None` for the normalized `claude` provider, so a raw Claude
    // executable path is unreachable through the generic seam. The sole sanctioned
    // raw-path seam is `resolve_claude_binary_sealed` (consumed only by
    // `ClaudeBinary::resolve`); diagnostics below (source/attempts/failure_kind)
    // are preserved by the scrub.
    pub resolved_path: Option<String>,
    pub canonical_path: Option<String>,
    pub source: Option<String>,
    pub attempts: Vec<String>,
    pub failure_kind: Option<String>,
    pub exec_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinaryVersionProbe {
    pub resolution: BinaryResolution,
    pub version_output: Option<String>,
    pub probe_failure_kind: Option<String>,
    pub skipped_candidate_failures: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BinaryCandidate {
    resolved_path: PathBuf,
    source: &'static str,
    priority: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ParsedCliVersion {
    major: u64,
    minor: u64,
    patch: u64,
}

#[derive(Clone, Debug)]
struct SuccessfulBinaryProbe {
    resolution: BinaryResolution,
    version_output: String,
    parsed_version: Option<ParsedCliVersion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BinaryProbeCacheKey {
    provider: String,
    candidates: Vec<BinaryProbeCandidateKey>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BinaryProbeCandidateKey {
    resolved_path: Option<String>,
    canonical_path: Option<String>,
    source: Option<String>,
    modified_ns: Option<u128>,
    len: Option<u64>,
}

impl BinaryProbeCacheKey {
    fn new(provider: &str, candidates: &[BinaryResolution]) -> Self {
        Self {
            provider: normalize_name(provider),
            candidates: candidates
                .iter()
                .map(BinaryProbeCandidateKey::new)
                .collect(),
        }
    }
}

impl BinaryProbeCandidateKey {
    fn new(candidate: &BinaryResolution) -> Self {
        let metadata = candidate
            .resolved_path
            .as_deref()
            .and_then(|path| std::fs::metadata(path).ok());
        let modified_ns = metadata
            .as_ref()
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos());
        let len = metadata.as_ref().map(std::fs::Metadata::len);
        Self {
            resolved_path: candidate.resolved_path.clone(),
            canonical_path: candidate.canonical_path.clone(),
            source: candidate.source.clone(),
            modified_ns,
            len,
        }
    }
}

fn probed_binary_cache() -> &'static Mutex<HashMap<BinaryProbeCacheKey, BinaryVersionProbe>> {
    static CACHE: OnceLock<Mutex<HashMap<BinaryProbeCacheKey, BinaryVersionProbe>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn git_binary() -> &'static OsString {
    static GIT_BINARY: OnceLock<OsString> = OnceLock::new();
    GIT_BINARY.get_or_init(|| {
        for key in ["AGENTDESK_TEST_GIT", "AGENTDESK_GIT"] {
            if let Some(configured) = std::env::var_os(key).filter(|value| !value.is_empty()) {
                return configured;
            }
        }
        #[cfg(windows)]
        {
            if let Ok(output) = Command::new(r"C:\Windows\System32\where.exe")
                .arg("git")
                .output()
            {
                if output.status.success() {
                    if let Some(path) = String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                    {
                        return path.into();
                    }
                }
            }
            for candidate in [
                r"C:\Program Files\Git\cmd\git.exe",
                r"C:\Program Files\Git\bin\git.exe",
                r"C:\Program Files (x86)\Git\cmd\git.exe",
                r"C:\Program Files (x86)\Git\bin\git.exe",
            ] {
                if Path::new(candidate).exists() {
                    return candidate.into();
                }
            }
            "git.exe".into()
        }
        #[cfg(not(windows))]
        {
            "git".into()
        }
    })
}

pub fn git_command() -> Command {
    Command::new(git_binary())
}

pub fn resolve_binary_with_login_shell(name: &str) -> Option<String> {
    resolve_binaries_with_shared_path(&[name])
        .next()?
        .1
        .map(|path| path.to_string_lossy().into_owned())
}

pub(crate) fn resolve_binaries_with_shared_path<'a>(
    names: &'a [&'a str],
) -> impl Iterator<Item = (&'a str, Option<PathBuf>)> + 'a {
    let cwd = current_dir_fallback();
    let path = std::env::var_os("PATH");
    let login = std::cell::LazyCell::new(resolve_login_shell_path_os);
    let fallback = std::cell::LazyCell::new(|| join_paths_lossy(standard_fallback_dirs()));
    names.iter().map(move |&name| {
        let found = resolve_in_paths(name, path.clone(), &cwd)
            .or_else(|| resolve_in_paths(name, (*login).clone(), &cwd))
            .or_else(|| resolve_in_paths(name, (*fallback).clone(), &cwd));
        (name, found)
    })
}

/// Public generic provider-binary resolver.
///
/// #4627: for the normalized `claude` provider this scrubs the raw path fields
/// (`resolved_path` / `canonical_path` / `exec_path`) to `None` by construction,
/// and additionally redacts the raw path components embedded in the `attempts`
/// diagnostics (several attempt lines carry `Path::display()` output, so leaving
/// them intact would let a caller reconstruct the raw Claude path from
/// `attempts`). The diagnostic *structure* (`source` / `failure_kind` and each
/// attempt's non-path fields) is preserved. A caller therefore cannot obtain a
/// raw Claude executable path through this generic seam. The only sanctioned way
/// to reach the raw Claude path is [`resolve_claude_binary_sealed`], consumed
/// solely by `ClaudeBinary::resolve`. Non-Claude providers are returned
/// unchanged.
pub fn resolve_provider_binary(provider: &str) -> BinaryResolution {
    scrub_sealed_provider_paths(resolve_provider_binary_unsealed(provider))
}

/// Internal unsealed resolver: returns the full [`BinaryResolution`] including the
/// raw Claude path. Deliberately not `pub` — the only callers are the scrubbing
/// public wrapper above and the sanctioned [`resolve_claude_binary_sealed`] seam.
fn resolve_provider_binary_unsealed(provider: &str) -> BinaryResolution {
    let mut candidates = resolution::resolve_provider_binary_set(provider);
    if candidates.len() == 1 {
        return candidates.remove(0);
    }
    cached_probe_provider_binary_candidates(provider, candidates).resolution
}

/// Sole raw-path seam for the Claude binary; other consumers use the scrubbing [`resolve_provider_binary`].
/// Only `claude_command` can build the [`ClaudeSeal`] argument, so `ClaudeBinary::resolve` is the only caller.
pub(crate) fn resolve_claude_binary_sealed(_: ClaudeSeal) -> BinaryResolution {
    resolve_provider_binary_unsealed("claude")
}

/// Marker substituted for any raw filesystem-path component when a Claude
/// resolution's diagnostics are redacted by [`scrub_sealed_provider_paths`].
const SEALED_PATH_MARKER: &str = "<sealed-path>";

/// Scrub the raw path fields of a Claude resolution while preserving diagnostics.
///
/// This is the by-construction seal for the generic public resolver: any
/// resolution whose normalized provider is `claude` has its `resolved_path`,
/// `canonical_path`, and `exec_path` set to `None`, and every raw-path component
/// embedded in its `attempts` lines redacted (see [`redact_paths_from_attempt`]).
/// Non-Claude resolutions pass through untouched.
fn scrub_sealed_provider_paths(mut resolution: BinaryResolution) -> BinaryResolution {
    if normalize_name(&resolution.requested_binary) == "claude" {
        resolution.resolved_path = None;
        resolution.canonical_path = None;
        resolution.exec_path = None;
        for attempt in &mut resolution.attempts {
            *attempt = redact_paths_from_attempt(attempt);
        }
    }
    resolution
}

/// Redact filesystem-path components from a single diagnostic attempt line while
/// keeping its structural fields (source label, `priority=N`, counts,
/// `version=…`, failure kind).
///
/// The resolver assembles every attempt as `:`-delimited fields and never embeds
/// a `:` inside an emitted path, so any field carrying a path separator (`/` or
/// `\`) is a path token and is replaced wholesale with [`SEALED_PATH_MARKER`].
/// This is deliberately over-inclusive (a `version=…` field that happens to
/// contain a separator is redacted too) because the seal's invariant — no raw
/// path survives in the generic seam's output — must hold regardless of which
/// attempt pattern produced the line (`env_override`, `selected_candidate`,
/// per-source `candidate`, `registry`, or the probe `skipped_candidate_*` /
/// `selected_candidate_version` lines).
fn redact_paths_from_attempt(attempt: &str) -> String {
    attempt
        .split(':')
        .map(|field| {
            if field.contains('/') || field.contains('\\') {
                SEALED_PATH_MARKER
            } else {
                field
            }
        })
        .collect::<Vec<_>>()
        .join(":")
}

pub fn probe_provider_binary_version(provider: &str) -> BinaryVersionProbe {
    let mut candidates = resolution::resolve_provider_binary_set(provider);
    if candidates.len() == 1 {
        return probe_single_provider_resolution(candidates.remove(0));
    }
    cached_probe_provider_binary_candidates(provider, candidates)
}

fn cached_probe_provider_binary_candidates(
    provider: &str,
    candidates: Vec<BinaryResolution>,
) -> BinaryVersionProbe {
    let key = BinaryProbeCacheKey::new(provider, &candidates);
    if let Some(cached) = probed_binary_cache()
        .lock()
        .ok()
        .and_then(|cache| cache.get(&key).cloned())
    {
        return cached;
    }

    let probe = probe_provider_binary_candidates(candidates);
    if let Ok(mut cache) = probed_binary_cache().lock() {
        cache.insert(key, probe.clone());
    }
    probe
}

fn probe_provider_binary_candidates(candidates: Vec<BinaryResolution>) -> BinaryVersionProbe {
    let requested_binary = candidates
        .first()
        .map(|candidate| candidate.requested_binary.clone())
        .unwrap_or_else(|| "provider".to_string());
    let mut failed_candidates = Vec::new();
    let mut first_failed_probe = None;
    let mut successful_candidates = Vec::new();
    for resolution in candidates {
        let Some(resolved_path) = resolution.resolved_path.clone() else {
            continue;
        };
        let (version_output, probe_failure_kind) =
            probe_resolved_binary_version(std::path::Path::new(&resolved_path), &resolution);
        if let Some(version_output) = version_output
            .as_deref()
            .filter(|output| !output.lines().next().unwrap_or("").trim().is_empty())
        {
            if requested_binary == "codex" {
                successful_candidates.push(SuccessfulBinaryProbe {
                    resolution,
                    version_output: version_output.to_string(),
                    parsed_version: parse_cli_semver(version_output),
                });
                continue;
            }

            return selected_binary_probe(
                resolution,
                version_output.to_string(),
                Vec::new(),
                failed_candidates,
            );
        }

        if first_failed_probe.is_none() {
            first_failed_probe = Some(BinaryVersionProbe {
                resolution: resolution.clone(),
                version_output: version_output.clone(),
                probe_failure_kind: probe_failure_kind.clone(),
                skipped_candidate_failures: Vec::new(),
            });
        }

        let failure = format!(
            "{}:{}",
            resolved_path,
            probe_failure_kind
                .clone()
                .unwrap_or_else(|| "version_probe_empty".to_string())
        );
        failed_candidates.push(failure);
    }

    if !successful_candidates.is_empty() {
        let selected =
            successful_candidates.remove(select_successful_candidate_index(&successful_candidates));
        return selected_binary_probe(
            selected.resolution,
            selected.version_output,
            successful_candidates,
            failed_candidates,
        );
    }

    first_failed_probe.unwrap_or_else(|| {
        probe_single_provider_resolution(unresolved_provider_binary(
            requested_binary,
            Vec::new(),
            "not_found",
        ))
    })
}

fn selected_binary_probe(
    mut resolution: BinaryResolution,
    version_output: String,
    skipped_successful_candidates: Vec<SuccessfulBinaryProbe>,
    failed_candidates: Vec<String>,
) -> BinaryVersionProbe {
    for failure in &failed_candidates {
        resolution
            .attempts
            .push(format!("skipped_candidate_failure:{failure}"));
    }
    for skipped in &skipped_successful_candidates {
        resolution.attempts.push(format!(
            "skipped_candidate_success:{}:version={}",
            skipped
                .resolution
                .resolved_path
                .as_deref()
                .unwrap_or("<unknown>"),
            first_output_line(&skipped.version_output)
        ));
    }
    resolution.attempts.push(format!(
        "selected_candidate_version:{}:version={}",
        resolution.resolved_path.as_deref().unwrap_or("<unknown>"),
        first_output_line(&version_output)
    ));

    BinaryVersionProbe {
        resolution,
        version_output: Some(version_output),
        probe_failure_kind: None,
        skipped_candidate_failures: failed_candidates,
    }
}

fn select_successful_candidate_index(candidates: &[SuccessfulBinaryProbe]) -> usize {
    let mut best: Option<(usize, ParsedCliVersion)> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        if let Some(version) = candidate.parsed_version
            && best.is_none_or(|(_, best_version)| version > best_version)
        {
            best = Some((index, version));
        }
    }
    best.map_or(0, |(index, _)| index)
}

fn parse_cli_semver(output: &str) -> Option<ParsedCliVersion> {
    for token in output.split_whitespace() {
        let token = token
            .trim_matches(|ch: char| {
                !(ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' || ch == '_')
            })
            .trim_start_matches('v');
        let version_part = token.split('-').next().unwrap_or(token);
        let parts: Option<Vec<u64>> = version_part
            .split('.')
            .map(|part| part.parse().ok())
            .collect();
        let Some([major, minor, patch]) = parts.and_then(|parts| <[u64; 3]>::try_from(parts).ok())
        else {
            continue;
        };
        return Some(ParsedCliVersion {
            major,
            minor,
            patch,
        });
    }
    None
}

fn first_output_line(output: &str) -> String {
    output.lines().next().unwrap_or(output).trim().to_string()
}

fn probe_single_provider_resolution(resolution: BinaryResolution) -> BinaryVersionProbe {
    let (version_output, probe_failure_kind) = resolution
        .resolved_path
        .as_ref()
        .map(|path| probe_resolved_binary_version(std::path::Path::new(path), &resolution))
        .unwrap_or((None, None));
    BinaryVersionProbe {
        resolution,
        version_output,
        probe_failure_kind,
        skipped_candidate_failures: Vec::new(),
    }
}

fn scan_provider_binaries(provider: &str) -> Vec<BinaryResolution> {
    let requested_binary = normalize_name(provider);
    let override_var = override_var_name(&requested_binary);
    let cwd = current_dir_fallback();
    let mut attempts = Vec::new();

    match std::env::var_os(&override_var).filter(|value| !os_value_is_empty(value)) {
        Some(raw_override) => {
            let expanded = expand_user_path(&raw_override.to_string_lossy())
                .unwrap_or_else(|| PathBuf::from(&raw_override));
            match resolve_candidate_path(&expanded, &cwd) {
                Ok(path) => {
                    attempts.push(format!(
                        "env_override:{}=found:{}",
                        override_var,
                        path.display()
                    ));
                    return vec![finalize_resolution(
                        requested_binary,
                        path,
                        "env_override".to_string(),
                        attempts,
                    )];
                }
                Err(error) => {
                    attempts.push(format!(
                        "env_override:{}=miss:{}:{}",
                        override_var,
                        expanded.display(),
                        error
                    ));
                    return vec![unresolved_provider_binary(
                        requested_binary,
                        attempts,
                        &error,
                    )];
                }
            }
        }
        None => attempts.push(format!("env_override:{}=unset", override_var)),
    }

    let fallback_dirs = provider_fallback_dirs(&requested_binary);
    let fallback_count = fallback_dirs.len();
    let mut candidates = Vec::new();
    for (source, paths, unavailable) in [
        ("current_path", std::env::var_os("PATH"), "unset"),
        (
            "login_shell_path",
            resolve_login_shell_path_os(),
            "unavailable",
        ),
        (
            "fallback_path",
            join_paths_lossy(fallback_dirs),
            "unavailable",
        ),
    ] {
        let found = match paths.filter(|value| !os_value_is_empty(value)) {
            None => {
                attempts.push(format!("{source}={unavailable}"));
                Vec::new()
            }
            Some(paths) => {
                let found = resolve_all_in_paths(&requested_binary, Some(paths), &cwd);
                attempts.push(if found.is_empty() {
                    format!("{source}=miss")
                } else {
                    format!("{source}=candidates:{}", found.len())
                });
                found
            }
        };
        if found.is_empty() && source == "fallback_path" {
            attempts.push(format!("fallback_path=miss:{fallback_count}dirs"));
        }
        for resolved_path in found {
            let priority = candidate_priority(&requested_binary, &resolved_path);
            attempts.push(format!(
                "{source}=candidate:priority={priority}:{}",
                resolved_path.display()
            ));
            candidates.push(BinaryCandidate {
                resolved_path,
                source,
                priority,
            });
        }
    }

    let mut seen = BTreeSet::new();
    candidates.retain(|candidate| seen.insert(candidate.resolved_path.clone()));
    candidates.sort_by_key(|candidate| candidate.priority);
    if candidates.is_empty() {
        return vec![unresolved_provider_binary(
            requested_binary,
            attempts,
            "not_found",
        )];
    }

    candidates
        .into_iter()
        .map(|candidate| {
            let mut candidate_attempts = attempts.clone();
            candidate_attempts.push(format!(
                "selected_candidate:{}:priority={}:{}",
                candidate.source,
                candidate.priority,
                candidate.resolved_path.display()
            ));
            finalize_resolution(
                requested_binary.clone(),
                candidate.resolved_path,
                candidate.source.to_string(),
                candidate_attempts,
            )
        })
        .collect()
}

fn unresolved_provider_binary(
    requested_binary: String,
    attempts: Vec<String>,
    failure_kind: &str,
) -> BinaryResolution {
    BinaryResolution {
        requested_binary,
        resolved_path: None,
        canonical_path: None,
        source: None,
        attempts,
        failure_kind: Some(failure_kind.to_string()),
        exec_path: merged_runtime_path(),
    }
}

pub fn candidate_priority(provider: &str, path: impl AsRef<Path>) -> u8 {
    let provider = normalize_name(provider);
    let path = normalized_path_text(path.as_ref());

    if path.contains("/.bun/bin/") || path.contains("/bun/bin/") {
        return 90;
    }
    if provider == "codex" && path.contains("/codex.app/contents/resources/") {
        return 5;
    }
    if provider == "claude" && path.contains("/.claude/local/") {
        return 0;
    }
    const VERSION_MANAGERS: [&str; 10] = [
        "/.volta/bin/",
        "/.asdf/shims/",
        "/.local/share/mise/shims/",
        "/.local/share/rtx/shims/",
        "/.npm-global/bin/",
        "/.nvm/",
        "/node_modules/.bin/",
        "/library/pnpm/",
        "/.local/share/pnpm/",
        "/pnpm/",
    ];
    if VERSION_MANAGERS.iter().any(|dir| path.contains(dir)) {
        return 10;
    }
    50
}

fn normalized_path_text(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

pub fn with_provider_execution_context<T>(
    ctx: crate::services::provider_cli::ProviderExecutionContext,
    run: impl FnOnce() -> T,
) -> T {
    struct Scope;
    impl Drop for Scope {
        fn drop(&mut self) {
            ACTIVE_PROVIDER_CONTEXTS.with_borrow_mut(Vec::pop);
        }
    }
    ACTIVE_PROVIDER_CONTEXTS.with_borrow_mut(|contexts| contexts.push(ctx));
    let _scope = Scope;
    run()
}

pub fn active_provider_context(
    provider: &str,
) -> Option<crate::services::provider_cli::ProviderExecutionContext> {
    ACTIVE_PROVIDER_CONTEXTS.with(|contexts| {
        contexts
            .borrow()
            .iter()
            .rev()
            .find(|ctx| ctx.provider.eq_ignore_ascii_case(provider))
            .cloned()
    })
}

pub fn merged_runtime_path() -> Option<String> {
    join_paths_lossy(runtime_path_entries()).map(|value| value.to_string_lossy().to_string())
}

pub fn apply_runtime_path(command: &mut Command) {
    if let Some(path) = merged_runtime_path() {
        command.env("PATH", path);
    } else if crate::config::test_instance::requested() {
        command.env("PATH", "");
    }
}

pub fn augment_exec_path(command: &mut Command, binary_path: impl AsRef<Path>) {
    if let Some(path) = exec_path_for_binary(binary_path.as_ref()) {
        command.env("PATH", path);
    } else {
        apply_runtime_path(command);
    }
}

pub fn apply_binary_resolution(command: &mut Command, resolution: &BinaryResolution) {
    if crate::config::test_instance::requested() {
        apply_runtime_path(command);
        return;
    }
    if let Some(path) = &resolution.exec_path {
        command.env("PATH", path);
    } else if let Some(path) = &resolution.resolved_path {
        augment_exec_path(command, path);
    } else {
        apply_runtime_path(command);
    }
}

fn kill_child(child: &mut Child) {
    let _ = child.kill();
}

pub fn probe_resolved_binary_version(
    binary_path: impl AsRef<OsStr>,
    resolution: &BinaryResolution,
) -> (Option<String>, Option<String>) {
    if !crate::config::test_instance::environment::provider_resolution_allowed(
        &resolution.requested_binary,
    )
    .unwrap_or(false)
    {
        return (None, Some("test_instance_provider_disabled".into()));
    }
    let mut command = if resolution.requested_binary == "claude" {
        let Some(binary) =
            crate::services::claude_command::ClaudeBinary::from_resolution(resolution)
        else {
            return (None, Some("version_probe_spawn_failed".to_string()));
        };
        match crate::services::claude_command::ClaudeCommandBuilder::for_resolved_version_probe(
            &binary, resolution,
        )
        .into_command()
        {
            Ok(command) => command,
            Err(_) => return (None, Some("test_instance_launch_rejected".into())),
        }
    } else {
        let mut command = Command::new(binary_path);
        apply_binary_resolution(&mut command, resolution);
        if crate::config::test_instance::environment::configure_version_probe(
            &mut command,
            &resolution.requested_binary,
        )
        .is_err()
        {
            return (None, Some("test_instance_launch_rejected".into()));
        }
        command
    };
    command.arg("--version");
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    let child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return (None, Some("permission_denied".to_string()));
        }
        Err(_) => return (None, Some("version_probe_spawn_failed".to_string())),
    };
    let failure = match output_within(child, VERSION_PROBE_TIMEOUT, "version probe", kill_child) {
        Ok(output) if output.status.success() => {
            let stdout = &output.stdout[..output.stdout.len().min(VERSION_PROBE_MAX_OUTPUT_BYTES)];
            let stdout = String::from_utf8_lossy(stdout).trim().to_string();
            if !stdout.is_empty() {
                return (Some(stdout), None);
            }
            "version_probe_empty"
        }
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => "version_probe_timeout",
        Ok(_) | Err(_) => "version_probe_failed",
    };
    (None, Some(failure.to_string()))
}

pub async fn async_resolve_binary_with_login_shell(name: &str) -> Option<String> {
    let name = name.to_string();
    tokio::task::spawn_blocking(move || resolve_binary_with_login_shell(&name))
        .await
        .ok()
        .flatten()
}

fn resolve_in_paths(
    binary_name: impl AsRef<OsStr>,
    paths: Option<OsString>,
    cwd: &Path,
) -> Option<PathBuf> {
    which::which_in(binary_name, paths, cwd).ok()
}

fn resolve_all_in_paths(
    binary_name: impl AsRef<OsStr>,
    paths: Option<OsString>,
    cwd: &Path,
) -> Vec<PathBuf> {
    which::which_in_all(binary_name, paths, cwd)
        .map(|iter| iter.collect())
        .unwrap_or_default()
}

fn resolve_candidate_path(candidate: &Path, cwd: &Path) -> Result<PathBuf, String> {
    if candidate.exists() && !is_effectively_executable(candidate) {
        return Err("permission_denied".to_string());
    }
    which::which_in(candidate.as_os_str(), Option::<OsString>::None, cwd)
        .map_err(|error| error.to_string())
}

fn is_effectively_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        return std::fs::metadata(path)
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
    }

    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn build_exec_path(resolved_path: &Path, canonical_path: Option<&Path>) -> Option<String> {
    join_paths_lossy(exec_path_entries(resolved_path, canonical_path))
        .map(|value| value.to_string_lossy().to_string())
}

fn exec_path_for_binary(binary_path: &Path) -> Option<String> {
    let canonical = std::fs::canonicalize(binary_path).ok();
    build_exec_path(binary_path, canonical.as_deref())
}

fn exec_path_entries(resolved_path: &Path, canonical_path: Option<&Path>) -> Vec<PathBuf> {
    if crate::config::test_instance::requested() {
        return runtime_path_entries();
    }
    let parents = [Some(resolved_path), canonical_path]
        .into_iter()
        .filter_map(|path| Some(path?.parent()?.to_path_buf()));
    unique_paths(parents.chain(runtime_path_entries()))
}

fn provider_fallback_dirs(provider: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join("AppData/Local/Programs").join(provider));
        }
        if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
            dirs.push(
                PathBuf::from(local_app_data)
                    .join("Programs")
                    .join(provider),
            );
        }
        dirs.push(PathBuf::from("C:/Program Files").join(provider));
        dirs.push(PathBuf::from("C:/Program Files (x86)").join(provider));
    }
    if cfg!(target_os = "macos") && normalize_name(provider) == "codex" {
        dirs.push("/Applications/Codex.app/Contents/Resources".into());
        if let Some(home) = dirs::home_dir() {
            dirs.push(home.join("Applications/Codex.app/Contents/Resources"));
        }
    }
    dirs.extend(standard_fallback_dirs());
    unique_paths(dirs)
}

fn standard_fallback_dirs() -> Vec<PathBuf> {
    let home = dirs::home_dir();
    let in_home = |suffixes: &[&str]| -> Vec<PathBuf> {
        let home = home.iter();
        home.flat_map(|home| suffixes.iter().map(move |suffix| home.join(suffix)))
            .collect()
    };
    let mut dirs = in_home(&[
        ".local/bin",
        "bin",
        ".volta/bin",
        ".bun/bin",
        ".asdf/shims",
        ".npm-global/bin",
    ]);
    if cfg!(unix) {
        dirs.push("/usr/local/bin".into());
    }
    if cfg!(target_os = "macos") {
        dirs.push("/opt/homebrew/bin".into());
        dirs.extend(in_home(&["Library/pnpm"]));
    }
    if cfg!(target_os = "linux") {
        dirs.extend(in_home(&[
            ".local/share/pnpm",
            ".local/share/mise/shims",
            ".local/share/rtx/shims",
        ]));
    }
    for (value, suffix) in [
        (std::env::var_os("PNPM_HOME"), ""),
        (std::env::var_os("VOLTA_HOME"), "bin"),
        (std::env::var_os("BUN_INSTALL"), "bin"),
        (std::env::var_os("ASDF_DATA_DIR"), "shims"),
        (std::env::var_os("MISE_DATA_DIR"), "shims"),
        (std::env::var_os("RTX_DATA_DIR"), "shims"),
        (std::env::var_os("N_PREFIX"), "bin"),
    ] {
        let Some(value) = value.filter(|value| !os_value_is_empty(value)) else {
            continue;
        };
        let dir =
            expand_user_path(&value.to_string_lossy()).unwrap_or_else(|| PathBuf::from(&value));
        dirs.push(if suffix.is_empty() {
            dir
        } else {
            dir.join(suffix)
        });
    }
    #[cfg(windows)]
    {
        for (root, suffixes) in [
            (std::env::var_os("APPDATA"), &["npm"][..]),
            (
                std::env::var_os("LOCALAPPDATA"),
                &["Volta/bin", "Programs"][..],
            ),
            (std::env::var_os("USERPROFILE"), &["scoop/shims"][..]),
        ] {
            if let Some(root) = root.map(PathBuf::from) {
                dirs.extend(suffixes.iter().map(|suffix| root.join(suffix)));
            }
        }
        dirs.push("C:/ProgramData/chocolatey/bin".into());
    }
    unique_paths(dirs)
}

#[cfg(unix)]
fn resolve_login_shell_path_os() -> Option<OsString> {
    static LOGIN_SHELL_PATH: OnceLock<Option<OsString>> = OnceLock::new();
    LOGIN_SHELL_PATH
        .get_or_init(resolve_login_shell_path_uncached)
        .clone()
}

#[cfg(not(unix))]
fn resolve_login_shell_path_os() -> Option<OsString> {
    None
}

#[cfg(unix)]
fn resolve_login_shell_path_uncached() -> Option<OsString> {
    let env_cmd = format!(
        "printf '%s' '{delimiter}'; command env; printf '%s' '{delimiter}'; exit",
        delimiter = SHELL_ENV_DELIMITER
    );

    for shell in login_shell_candidates() {
        let mut command = Command::new(&shell);
        command
            .args(["-ilc", &env_cmd])
            .env("DISABLE_AUTO_UPDATE", "true")
            .env("ZSH_TMUX_AUTOSTARTED", "true")
            .env("ZSH_TMUX_AUTOSTART", "false")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        let Ok(child) = command.spawn() else {
            continue;
        };
        let Ok(output) = output_within(child, LOGIN_SHELL_TIMEOUT, "login shell", kill_child)
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let Some((_, after_start)) = stdout.split_once(SHELL_ENV_DELIMITER) else {
            continue;
        };
        let Some((env_block, _)) = after_start.split_once(SHELL_ENV_DELIMITER) else {
            continue;
        };
        if let Some(path) = env_block
            .lines()
            .find_map(|line| line.strip_prefix("PATH="))
        {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                return Some(OsString::from(trimmed));
            }
        }
    }

    None
}

#[cfg(unix)]
fn login_shell_candidates() -> Vec<PathBuf> {
    let shell = std::env::var_os("SHELL").map(PathBuf::from);
    unique_paths(
        shell
            .into_iter()
            .chain(["/bin/zsh".into(), "/bin/bash".into()]),
    )
}

fn current_dir_fallback() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn override_var_name(provider: &str) -> String {
    let name = provider.replace(|ch: char| !ch.is_ascii_alphanumeric(), "_");
    format!("AGENTDESK_{}_PATH", name.to_ascii_uppercase())
}

fn normalize_name(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

fn os_value_is_empty(value: &OsStr) -> bool {
    value.to_string_lossy().trim().is_empty()
}

fn unique_paths(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut paths: Vec<_> = paths.into_iter().collect();
    paths.retain(|path| {
        let text = path.to_string_lossy().trim().to_string();
        !text.is_empty() && seen.insert(text)
    });
    paths
}

fn join_paths_lossy(paths: Vec<PathBuf>) -> Option<OsString> {
    if paths.is_empty() {
        return None;
    }
    std::env::join_paths(paths).ok()
}

fn registry_resolution(
    ctx: &crate::services::provider_cli::ProviderExecutionContext,
) -> Option<BinaryResolution> {
    let provider = normalize_name(&ctx.provider);
    let root = crate::config::runtime_root()?;
    let registry = crate::services::provider_cli::registry::load_registry(&root).ok()??;
    let channels = registry.providers.get(&provider)?;
    let agent_channel = ctx
        .agent_id
        .as_deref()
        .and_then(|id| registry.agent_channel(&provider, id));
    agent_channel
        .into_iter()
        .chain(["current"])
        .find_map(|name| {
            let channel = match name {
                "candidate" => &channels.candidate,
                "default" => &channels.default,
                "previous" => &channels.previous,
                _ => &channels.current,
            };
            registry_channel_resolution(ctx, &provider, name, channel.as_ref()?)
        })
}

fn registry_channel_resolution(
    ctx: &crate::services::provider_cli::ProviderExecutionContext,
    requested_binary: &str,
    channel_name: &str,
    channel: &crate::services::provider_cli::ProviderCliChannel,
) -> Option<BinaryResolution> {
    let cwd = current_dir_fallback();
    let expanded = expand_user_path(&channel.path).unwrap_or_else(|| PathBuf::from(&channel.path));
    let resolved_path = resolve_candidate_path(&expanded, &cwd).ok()?;
    let resolution = finalize_resolution(
        requested_binary.to_string(),
        resolved_path,
        format!("registry:{channel_name}"),
        vec![format!("registry:{channel_name}=found:{}", channel.path)],
    );
    record_context_launch_artifact(ctx, &resolution, channel_name, &channel.version);
    Some(resolution)
}

fn record_context_launch_artifact(
    ctx: &crate::services::provider_cli::ProviderExecutionContext,
    resolution: &BinaryResolution,
    channel_name: &str,
    cli_version: &str,
) {
    let Some(session_key) = ctx
        .session_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let Some(root) = crate::config::runtime_root() else {
        return;
    };
    let Some(cli_path) = resolution.resolved_path.clone() else {
        return;
    };
    let canonical_path = resolution
        .canonical_path
        .clone()
        .unwrap_or_else(|| cli_path.clone());

    let artifact = crate::services::provider_cli::LaunchArtifact {
        provider: resolution.requested_binary.clone(),
        agent_id: ctx.agent_id.clone(),
        channel_id: ctx.channel_id.clone(),
        session_key: Some(session_key.to_string()),
        channel: channel_name.to_string(),
        cli_path,
        canonical_path,
        cli_version: cli_version.to_string(),
        process_id: None,
        tmux_session: ctx.tmux_session.clone(),
        launched_at: chrono::Utc::now(),
    };

    let _ = crate::services::provider_cli::registry::save_launch_artifact(&root, &artifact);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_cli_semver_from_version_output() {
        assert_eq!(
            parse_cli_semver("codex-cli 0.142.3"),
            Some(ParsedCliVersion {
                major: 0,
                minor: 142,
                patch: 3
            })
        );
        assert_eq!(
            parse_cli_semver("codex-cli v1.2.3-beta\nextra"),
            Some(ParsedCliVersion {
                major: 1,
                minor: 2,
                patch: 3
            })
        );
        assert_eq!(parse_cli_semver("codex-cli dev-build"), None);
    }

    #[test]
    fn codex_app_bundle_candidate_gets_codex_only_priority() {
        let app_path = "/Applications/Codex.app/Contents/Resources/codex";

        assert_eq!(candidate_priority("codex", app_path), 5);
        assert_eq!(candidate_priority("claude", app_path), 50);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn codex_fallback_dirs_include_app_bundle_resources_on_macos() {
        let dirs = provider_fallback_dirs("codex");

        assert!(
            dirs.iter().any(|dir| {
                dir.to_string_lossy() == "/Applications/Codex.app/Contents/Resources"
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn codex_probe_selects_newest_successful_candidate_not_first_path_hit() {
        let temp = tempfile::tempdir().unwrap();
        let old_path = temp.path().join("homebrew/bin/codex");
        let new_path = temp
            .path()
            .join("Applications/Codex.app/Contents/Resources/codex");
        write_fake_version_binary(&old_path, "codex-cli 0.139.0");
        write_fake_version_binary(&new_path, "codex-cli 0.142.3");

        let old_resolution = finalize_resolution(
            "codex".to_string(),
            old_path.clone(),
            "current_path".to_string(),
            vec!["current_path=candidates:1".to_string()],
        );
        let new_resolution = finalize_resolution(
            "codex".to_string(),
            new_path.clone(),
            "fallback_path".to_string(),
            vec!["fallback_path=candidates:1".to_string()],
        );

        let probe = probe_provider_binary_candidates(vec![old_resolution, new_resolution]);

        assert_eq!(
            probe.resolution.resolved_path.as_deref(),
            Some(new_path.to_string_lossy().as_ref())
        );
        assert_eq!(probe.version_output.as_deref(), Some("codex-cli 0.142.3"));
        assert!(probe.resolution.attempts.iter().any(|attempt| {
            attempt.contains("skipped_candidate_success:") && attempt.contains("codex-cli 0.139.0")
        }));
        assert!(probe.resolution.attempts.iter().any(|attempt| {
            attempt.contains("selected_candidate_version:") && attempt.contains("codex-cli 0.142.3")
        }));
    }

    #[cfg(unix)]
    fn write_fake_version_binary(path: &Path, version_output: &str) {
        use std::os::unix::fs::PermissionsExt;

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then printf '%s\\n' '{}'; exit 0; fi\nexit 1\n",
                version_output
            ),
        )
        .unwrap();
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    #[cfg(unix)]
    fn write_executable_stub(path: &Path) {
        use std::os::unix::fs::PermissionsExt;

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    /// Lock serializing the `#[cfg(unix)]` tests that mutate
    /// `AGENTDESK_CLAUDE_PATH` / `PATH`. The Rust harness runs tests in parallel
    /// threads within one binary, so two env-mutating seal tests would otherwise
    /// race on the same variables.
    ///
    /// #5400: this MUST be the crate-wide
    /// [`crate::config::shared_test_env_lock`] and not a module-private mutex.
    /// `resolve_provider_binary_redacts_claude_paths_in_attempts` prepends a temp
    /// dir holding a `claude` stub to the process-global `PATH`, and
    /// `PATH` is process-global state that reaches far past this module: on
    /// non-Windows [`git_binary`] resolves to the bare name `git`, so every
    /// `Command::new(git_binary())` in the crate performs its lookup against
    /// whatever `PATH` holds AT SPAWN TIME. A module-private mutex excludes the
    /// other tests in this module and nothing else, so any test running
    /// concurrently on another harness thread saw its git subprocesses fail to
    /// spawn with `ENOENT` for the duration of the override. That surfaced as
    /// `worktree_orphan_sweep`'s
    /// `terminal_managed_worktree_is_swept_via_recursion` intermittently
    /// failing in full-suite runs: `cleanup_managed_worktree` maps a git spawn
    /// error onto its fail-closed KEEP arms (`skipped_dirty` when
    /// `git status --porcelain` cannot run, `skipped_unmerged` when
    /// `git rev-parse`/`merge-base` cannot), so the worktree was reported as
    /// "not removed" with no trace of the real cause.
    ///
    /// Poison is recovered by the canonical acquisition path (a mutation-demo
    /// panic while holding the lock must not cascade into unrelated failures),
    /// which also rejects same-thread re-entry.
    #[cfg(unix)]
    fn env_mutation_lock() -> crate::config::test_env_lock::SharedTestEnvLockGuard {
        crate::config::test_env_lock::acquire_shared_test_env_lock()
    }

    /// Scoped guard that unsets an env var and restores the previous value on
    /// drop.
    #[cfg(unix)]
    struct ScopedEnv {
        key: &'static str,
        previous: Option<OsString>,
    }

    #[cfg(unix)]
    impl ScopedEnv {
        fn unset(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            unsafe { std::env::remove_var(key) };
            Self { key, previous }
        }
    }

    #[cfg(unix)]
    impl Drop for ScopedEnv {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe { std::env::set_var(self.key, value) },
                None => unsafe { std::env::remove_var(self.key) },
            }
        }
    }

    /// Scoped guard that forces Claude resolution through the `env_override`
    /// branch by pointing `AGENTDESK_CLAUDE_PATH` at a real executable, then
    /// restores the previous value. Env-mutating seal tests hold
    /// [`env_mutation_lock`] so they do not race each other.
    #[cfg(unix)]
    struct ClaudePathOverrideGuard {
        previous: Option<OsString>,
    }

    #[cfg(unix)]
    impl ClaudePathOverrideGuard {
        fn set(path: &Path) -> Self {
            let previous = std::env::var_os("AGENTDESK_CLAUDE_PATH");
            unsafe { std::env::set_var("AGENTDESK_CLAUDE_PATH", path) };
            Self { previous }
        }
    }

    #[cfg(unix)]
    impl Drop for ClaudePathOverrideGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => unsafe { std::env::set_var("AGENTDESK_CLAUDE_PATH", value) },
                None => unsafe { std::env::remove_var("AGENTDESK_CLAUDE_PATH") },
            }
        }
    }

    /// #4627 mutation-proof seal test. With a real Claude executable forced via
    /// `AGENTDESK_CLAUDE_PATH`, the sanctioned sealed seam still surfaces the raw
    /// path (so `ClaudeBinary::resolve` keeps working), while the generic public
    /// `resolve_provider_binary` scrubs the raw path for `claude` and its
    /// whitespace/case variants — preserving diagnostics.
    ///
    /// Mutation proof: delete the `claude` branch in `scrub_sealed_provider_paths`
    /// and the `resolved_path.is_none()` assertions FAIL at runtime (assertion
    /// failure, not a compile error), because the override makes the unscrubbed
    /// `resolved_path` `Some(..)`.
    #[cfg(unix)]
    #[test]
    fn generic_seam_seals_claude_while_sealed_seam_exposes_it() {
        let _env = env_mutation_lock();
        let temp = tempfile::tempdir().unwrap();
        let claude_path = temp.path().join("bin/claude");
        write_executable_stub(&claude_path);
        let _guard = ClaudePathOverrideGuard::set(&claude_path);

        // The sanctioned raw-path seam still exposes the resolved path.
        let (_, sealed) = crate::services::claude_command::ClaudeBinary::resolve()
            .expect("forced Claude path resolves through the chokepoint");
        assert_eq!(
            sealed.resolved_path.as_deref(),
            Some(claude_path.to_string_lossy().as_ref()),
            "the sanctioned sealed seam must still surface the raw Claude path"
        );

        // The generic public seam scrubs the raw path for claude + variants.
        for provider in ["claude", "  CLAUDE ", "Claude"] {
            let resolution = resolve_provider_binary(provider);
            assert_eq!(resolution.requested_binary, "claude");
            assert!(
                resolution.resolved_path.is_none(),
                "claude resolved_path must be sealed for provider {provider:?}"
            );
            assert!(
                resolution.canonical_path.is_none(),
                "claude canonical_path must be sealed for provider {provider:?}"
            );
            assert!(
                resolution.exec_path.is_none(),
                "claude exec_path must be sealed for provider {provider:?}"
            );
            // Diagnostics survive the scrub.
            assert_eq!(resolution.source.as_deref(), Some("env_override"));
            assert!(resolution.failure_kind.is_none());
            assert!(!resolution.attempts.is_empty());
        }
    }

    /// Unit coverage for the scrub itself: only `claude` is sealed; its `attempts`
    /// have every raw-path component redacted while structural fields survive;
    /// other providers pass through untouched.
    #[test]
    fn scrub_seals_only_claude_paths() {
        let sample = |provider: &str| BinaryResolution {
            requested_binary: provider.to_string(),
            resolved_path: Some(format!("/opt/{provider}/bin/{provider}")),
            canonical_path: Some(format!("/opt/{provider}/bin/{provider}")),
            source: Some("env_override".to_string()),
            // Cover all path-bearing attempt patterns the resolver can emit.
            attempts: vec![
                format!(
                    "env_override:AGENTDESK_{provider}_PATH=found:/opt/{provider}/bin/{provider}"
                ),
                format!("current_path=candidate:priority=50:/usr/local/bin/{provider}"),
                format!("selected_candidate:current_path:priority=50:/usr/local/bin/{provider}"),
                format!("registry:current=found:/opt/{provider}/bin/{provider}"),
                format!("selected_candidate_version:/opt/{provider}/bin/{provider}:version=1.2.3"),
                "current_path=candidates:2".to_string(),
            ],
            failure_kind: None,
            exec_path: Some("/opt/bin".to_string()),
        };

        let claude = scrub_sealed_provider_paths(sample("claude"));
        assert!(claude.resolved_path.is_none());
        assert!(claude.canonical_path.is_none());
        assert!(claude.exec_path.is_none());
        assert_eq!(claude.source.as_deref(), Some("env_override"));
        // No attempt retains a raw path; structural prefixes/suffixes survive.
        for attempt in &claude.attempts {
            assert!(
                !attempt.contains('/') && !attempt.contains('\\'),
                "claude attempt still leaks a path: {attempt}"
            );
        }
        assert!(
            claude
                .attempts
                .iter()
                .any(|attempt| attempt == "env_override:AGENTDESK_claude_PATH=found:<sealed-path>"),
            "env_override structure must survive redaction: {:?}",
            claude.attempts
        );
        assert!(
            claude
                .attempts
                .iter()
                .any(|attempt| attempt
                    == "selected_candidate:current_path:priority=50:<sealed-path>"),
            "selected_candidate structure must survive redaction"
        );
        assert!(
            claude
                .attempts
                .iter()
                .any(|attempt| attempt == "selected_candidate_version:<sealed-path>:version=1.2.3"),
            "version diagnostic must survive path redaction"
        );
        assert!(
            claude
                .attempts
                .iter()
                .any(|attempt| attempt == "current_path=candidates:2"),
            "path-free attempts must be untouched"
        );

        for provider in ["codex", "gemini", "qwen", "opencode"] {
            let untouched = scrub_sealed_provider_paths(sample(provider));
            assert_eq!(
                untouched.resolved_path.as_deref(),
                Some(format!("/opt/{provider}/bin/{provider}").as_str()),
                "non-claude provider {provider} resolved_path must be unchanged"
            );
            assert!(untouched.canonical_path.is_some());
            assert!(untouched.exec_path.is_some());
            assert!(
                untouched
                    .attempts
                    .iter()
                    .any(|attempt| attempt.contains(&format!("/opt/{provider}/bin/{provider}"))),
                "non-claude provider {provider} attempts must be unchanged"
            );
        }
    }

    /// #4627 mutation-proof seal test for the `attempts` diagnostics. Two
    /// resolutions are exercised end-to-end through the generic public
    /// `resolve_provider_binary("claude")`:
    ///
    ///   1. `env_override` — attempt line `env_override:…=found:<path>` carries the
    ///      raw path.
    ///   2. `PATH` discovery — attempt lines `current_path=candidate:…:<path>` /
    ///      `selected_candidate:…:<path>` carry the raw path.
    ///
    /// In both cases NO returned attempt may contain a filesystem-path separator,
    /// and the specific temp paths must not appear anywhere in `attempts`.
    ///
    /// Mutation proof: delete the `attempts` redaction loop in
    /// `scrub_sealed_provider_paths` and both phases FAIL at runtime (assertion
    /// failure, not a compile error), because the raw override / candidate path
    /// then survives in `attempts`.
    #[cfg(unix)]
    #[test]
    fn resolve_provider_binary_redacts_claude_paths_in_attempts() {
        let _env = env_mutation_lock();
        let temp = tempfile::tempdir().unwrap();

        // Phase 1: env_override.
        let override_path = temp.path().join("override/bin/claude");
        write_executable_stub(&override_path);
        {
            let _guard = ClaudePathOverrideGuard::set(&override_path);
            let resolution = resolve_provider_binary("claude");
            assert_eq!(resolution.source.as_deref(), Some("env_override"));
            assert!(!resolution.attempts.is_empty());
            assert_attempts_are_path_free(&resolution.attempts, &override_path);
            assert!(
                resolution
                    .attempts
                    .iter()
                    .any(|attempt| attempt.starts_with("env_override:")
                        && attempt.ends_with(SEALED_PATH_MARKER)),
                "env_override attempt must be present and redacted: {:?}",
                resolution.attempts
            );
        }

        // Phase 2: PATH discovery of a `claude` in a temp bin put first on PATH. Other
        // candidates may appear too; NONE of the returned attempts may retain a raw path.
        let path_bin = temp.path().join("pathbin");
        write_executable_stub(&path_bin.join("claude"));
        let _no_override = ScopedEnv::unset("AGENTDESK_CLAUDE_PATH");
        let _path =
            crate::config::TestEnvVarGuard::prepend_path_after_shared_test_env_lock(&path_bin);

        let resolution = resolve_provider_binary("claude");
        assert!(!resolution.attempts.is_empty());
        assert_attempts_are_path_free(&resolution.attempts, &path_bin);
        assert!(
            resolution.attempts.iter().any(|attempt| {
                attempt.starts_with("current_path=candidate:")
                    && attempt.ends_with(SEALED_PATH_MARKER)
            }),
            "PATH-discovered candidate attempt must be present and redacted: {:?}",
            resolution.attempts
        );
    }

    /// Assert no attempt line retains a filesystem-path separator, and that the
    /// specific raw path (and its parent dir) never appears in any attempt.
    #[cfg(unix)]
    fn assert_attempts_are_path_free(attempts: &[String], raw_path: &Path) {
        let raw = raw_path.to_string_lossy();
        let parent = raw_path
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .unwrap_or_default();
        for attempt in attempts {
            assert!(
                !attempt.contains('/') && !attempt.contains('\\'),
                "attempt still contains a path separator: {attempt}"
            );
            assert!(
                !attempt.contains(raw.as_ref()),
                "attempt leaks the raw path {raw}: {attempt}"
            );
            assert!(
                parent.is_empty() || !attempt.contains(&parent),
                "attempt leaks the raw parent dir {parent}: {attempt}"
            );
        }
    }
}
