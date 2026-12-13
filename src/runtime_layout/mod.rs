pub mod boot_id;
mod config_merge;
mod paths;
mod skill_refresh;
pub mod skill_sync;
#[cfg(windows)]
mod windows_links;

use config_merge::update_org_yaml_prompt_paths;
use serde::{Deserialize, Serialize};
use skill_sync::{ensure_managed_skills_manifest, migrate_legacy_skill_links};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

#[allow(unused_imports)]
pub use paths::{
    config_dir, config_file_path, credential_dir, credential_token_path, expand_user_path,
    legacy_credential_dir, managed_agents_root, managed_memories_root,
    managed_skills_manifest_path, managed_skills_root, memories_archive_root, memory_backend_path,
    org_schema_path, resolve_memory_path, shared_agent_knowledge_dir, shared_prompt_path,
};

/// Source checkout root at build time, set by this crate's build script from its manifest location.
pub const REPO_ROOT: &str = env!("ADK_REPO_ROOT");

pub const MEMORY_LAYOUT_VERSION: u32 = 2;
const DEFAULT_MEMORY_BACKEND: &str = "auto";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryBackendConfig {
    #[serde(default = "default_memory_layout_version")]
    pub version: u32,
    #[serde(default = "default_memory_backend")]
    pub backend: String,
    #[serde(default)]
    pub file: FileMemoryBackendConfig,
    #[serde(default)]
    pub mcp: McpMemoryBackendConfig,
    #[serde(default, rename = "sak_path", skip_serializing)]
    legacy_sak_path: Option<String>,
    #[serde(default, rename = "sam_path", skip_serializing)]
    legacy_sam_path: Option<String>,
    #[serde(default, rename = "ltm_root", skip_serializing)]
    legacy_ltm_root: Option<String>,
}

impl Default for MemoryBackendConfig {
    fn default() -> Self {
        Self {
            version: default_memory_layout_version(),
            backend: default_memory_backend(),
            file: FileMemoryBackendConfig::default(),
            mcp: McpMemoryBackendConfig::default(),
            legacy_sak_path: None,
            legacy_sam_path: None,
            legacy_ltm_root: None,
        }
    }
}

impl MemoryBackendConfig {
    fn normalized(mut self) -> Self {
        self.backend = normalize_memory_backend_name(Some(&self.backend));
        self.file = self.file.normalized(
            self.legacy_sak_path.take(),
            self.legacy_sam_path.take(),
            self.legacy_ltm_root.take(),
        );
        self
    }

    fn with_defaults(mut self) -> Self {
        self.backend = normalize_memory_backend_name(Some(&self.backend));
        self.file = self.file.with_defaults();
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileMemoryBackendConfig {
    #[serde(default = "default_sak_path")]
    pub sak_path: String,
    #[serde(default = "default_sam_path")]
    pub sam_path: String,
    #[serde(default = "default_ltm_root")]
    pub ltm_root: String,
    #[serde(default = "default_auto_memory_root")]
    pub auto_memory_root: String,
}

impl Default for FileMemoryBackendConfig {
    fn default() -> Self {
        Self {
            sak_path: default_sak_path(),
            sam_path: default_sam_path(),
            ltm_root: default_ltm_root(),
            auto_memory_root: default_auto_memory_root(),
        }
    }
}

impl FileMemoryBackendConfig {
    fn normalized(
        mut self,
        legacy_sak_path: Option<String>,
        legacy_sam_path: Option<String>,
        legacy_ltm_root: Option<String>,
    ) -> Self {
        self.sak_path =
            normalize_file_memory_path(self.sak_path, legacy_sak_path, default_sak_path);
        self.sam_path =
            normalize_file_memory_path(self.sam_path, legacy_sam_path, default_sam_path);
        self.ltm_root =
            normalize_file_memory_path(self.ltm_root, legacy_ltm_root, default_ltm_root);
        if self.auto_memory_root.trim().is_empty() {
            self.auto_memory_root = default_auto_memory_root();
        }
        self
    }

    fn with_defaults(mut self) -> Self {
        if self.sak_path.trim().is_empty() {
            self.sak_path = default_sak_path();
        }
        if self.sam_path.trim().is_empty() {
            self.sam_path = default_sam_path();
        }
        if self.ltm_root.trim().is_empty() {
            self.ltm_root = default_ltm_root();
        }
        if self.auto_memory_root.trim().is_empty() {
            self.auto_memory_root = default_auto_memory_root();
        }
        self
    }
}

fn normalize_file_memory_path(
    current: String,
    legacy: Option<String>,
    default_value: fn() -> String,
) -> String {
    let current_trimmed = current.trim();
    let default_path = default_value();
    let legacy = legacy.filter(|value| !value.trim().is_empty());

    if current_trimmed.is_empty() {
        if let Some(legacy) = legacy.as_ref() {
            tracing::warn!(
                path = %legacy,
                "memory path empty in config, falling back to legacy path"
            );
            return legacy.clone();
        }
        return default_path;
    }

    if current == default_path {
        return legacy.unwrap_or(default_path);
    }

    current
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpMemoryBackendConfig {
    pub endpoint: String,
    pub access_key_env: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillSyncReport {
    pub created_links: usize,
    pub updated_links: usize,
    pub skipped_existing: usize,
}

fn default_memory_layout_version() -> u32 {
    MEMORY_LAYOUT_VERSION
}

fn default_memory_backend() -> String {
    DEFAULT_MEMORY_BACKEND.to_string()
}

fn default_sak_path() -> String {
    "memories/shared-agent-knowledge/shared_knowledge.md".to_string()
}

fn default_sam_path() -> String {
    "memories/shared-agent-memory".to_string()
}

fn default_ltm_root() -> String {
    "memories/long-term".to_string()
}

fn default_auto_memory_root() -> String {
    "~/.claude/projects/*{workspace}*/memory/".to_string()
}

fn default_skill_manifest_version() -> u32 {
    1
}

fn normalize_memory_backend_name(raw: Option<&str>) -> String {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        None => DEFAULT_MEMORY_BACKEND.to_string(),
        Some(value) if value.eq_ignore_ascii_case("auto") => "auto".to_string(),
        Some(value) if value.eq_ignore_ascii_case("file") => "file".to_string(),
        Some(value) if value.eq_ignore_ascii_case("local") => "file".to_string(),
        Some(value) if value.eq_ignore_ascii_case("mem0") => "file".to_string(),
        Some(value) if value.eq_ignore_ascii_case("memento") => "memento".to_string(),
        Some(_) => DEFAULT_MEMORY_BACKEND.to_string(),
    }
}

pub fn load_memory_backend(root: &Path) -> MemoryBackendConfig {
    if let Some(config) = load_memory_backend_from_yaml(root) {
        return config.with_defaults();
    }

    let candidates = [memory_backend_path(root), root.join("memory-backend.json")];
    for path in candidates {
        if let Ok(content) = fs::read_to_string(&path) {
            if let Ok(config) = serde_json::from_str::<MemoryBackendConfig>(&content) {
                // #3280: this loader sits on hot paths (turn finalize, periodic
                // ticks), and the json fallback is a supported config state — warn
                // once per process instead of flooding the logs on every lookup.
                static YAML_FALLBACK_WARN: std::sync::Once = std::sync::Once::new();
                if once_should_fire(&YAML_FALLBACK_WARN) {
                    tracing::warn!(
                        "memory backend config not found in YAML, falling back to memory-backend.json"
                    );
                }
                return config.normalized();
            }
        }
    }
    MemoryBackendConfig::default()
}

/// Returns `true` only for the first caller of the given [`std::sync::Once`]
/// (process-global once guard, same pattern as
/// `runtime_bootstrap::recover_orphan_pending_dispatches`). Used to bound a
/// hot-path log statement to a single emission per process (#3280).
fn once_should_fire(once: &std::sync::Once) -> bool {
    let mut first = false;
    once.call_once(|| first = true);
    first
}

pub fn shared_agent_knowledge_path(root: &Path) -> PathBuf {
    resolve_memory_path(root, &load_memory_backend(root).file.sak_path)
}

pub fn ensure_runtime_layout(root: &Path) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|e| format!("Failed to create '{}': {e}", root.display()))?;

    ensure_layout_dirs(root)?;
    ensure_credential_layout(root)?;
    update_org_yaml_prompt_paths(root)?;
    ensure_managed_skills_manifest(root)?;
    migrate_legacy_skill_links(root)
}

pub fn sync_managed_skills(root: &Path) -> Result<SkillSyncReport, String> {
    skill_sync::sync_managed_skills(root)
}

#[cfg(any(test, feature = "test-support"))]
pub fn legacy_config_file_path(root: &Path) -> PathBuf {
    crate::config::config_path::selection::legacy_config_file_path(root)
}

/// Copies a skill tree as the refresh path does, for the shipped-tree test in the root test host.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub fn copy_skill_dir_resolving_symlinks_for_test(src: &Path, dest: &Path) -> Result<(), String> {
    skill_sync::copy_skill_dir_resolving_symlinks(src, dest)
}

/// Workspace directory names the skill distributor actually walks. Manifest
/// workspace names are resolved against these and silently dropped otherwise,
/// so this set - not the configured roster - decides delivery (#5720).
pub fn distributed_workspace_names(root: &Path) -> Result<Vec<String>, String> {
    skill_sync::discover_workspaces(root)
}

fn ensure_layout_dirs(root: &Path) -> Result<(), String> {
    let backend = load_memory_backend(root).with_defaults();
    for dir in [
        config_dir(root),
        credential_dir(root),
        managed_agents_root(root),
        shared_agent_knowledge_path(root)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| shared_agent_knowledge_dir(root)),
        resolve_memory_path(root, &backend.file.sam_path),
        resolve_memory_path(root, &backend.file.ltm_root),
        memories_archive_root(root),
        managed_skills_root(root),
    ] {
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create '{}': {e}", dir.display()))?;
    }
    Ok(())
}

pub fn ensure_credential_layout(root: &Path) -> Result<(), String> {
    let canonical = credential_dir(root);
    let legacy = legacy_credential_dir(root);

    fs::create_dir_all(&canonical)
        .map_err(|e| format!("Failed to create '{}': {e}", canonical.display()))?;

    if path_exists(&legacy) {
        if same_canonical_path(&legacy, &canonical) {
            return Ok(());
        }

        migrate_legacy_credential_entries(&legacy, &canonical)?;
        remove_link_or_path(&legacy)?;
    }

    if !path_exists(&legacy) {
        if let Some(parent) = legacy.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
        }
        create_symlink_entry(&canonical, &legacy, true)?;
    }

    Ok(())
}

fn migrate_legacy_credential_entries(legacy: &Path, canonical: &Path) -> Result<(), String> {
    for entry in read_dir_resolved(legacy)? {
        let Some(name) = entry.file_name() else {
            continue;
        };
        let destination = canonical.join(name);
        if path_exists(&destination) {
            continue;
        }
        copy_path_resolving_symlinks(&entry, &destination)?;
    }

    Ok(())
}

fn load_memory_backend_from_yaml(root: &Path) -> Option<MemoryBackendConfig> {
    if crate::config::runtime_root().as_deref() == Some(root)
        && let Some(config) = crate::config::snapshot()
    {
        return config.memory.clone().map(memory_backend_from_config);
    }
    let path = crate::config::config_path::config_path_in(root);
    let config = crate::config::config_path::load_config_file(&path).ok()??;
    config.memory.map(memory_backend_from_config)
}

fn memory_backend_from_config(config: crate::config::MemoryConfig) -> MemoryBackendConfig {
    MemoryBackendConfig {
        version: MEMORY_LAYOUT_VERSION,
        backend: config.backend,
        file: FileMemoryBackendConfig {
            sak_path: config.file.sak_path,
            sam_path: config.file.sam_path,
            ltm_root: config.file.ltm_root,
            auto_memory_root: config.file.auto_memory_root,
        },
        mcp: McpMemoryBackendConfig {
            endpoint: config.mcp.endpoint,
            access_key_env: config.mcp.access_key_env,
        },
        legacy_sak_path: None,
        legacy_sam_path: None,
        legacy_ltm_root: None,
    }
}

fn normalize_provider_name(value: &str) -> Option<String> {
    crate::services::provider::ProviderKind::from_str(value).map(|kind| kind.as_str().to_string())
}

fn same_canonical_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(lhs), Ok(rhs)) => lhs == rhs,
        _ => a == b,
    }
}

fn create_symlink_entry(source: &Path, link_path: &Path, is_dir_link: bool) -> Result<(), String> {
    let link_parent = link_path
        .parent()
        .ok_or_else(|| format!("Link path '{}' has no parent", link_path.display()))?;
    let target = relative_path_from(
        link_parent,
        &source
            .canonicalize()
            .unwrap_or_else(|_| source.to_path_buf()),
    );
    #[cfg(unix)]
    {
        let _ = is_dir_link;
        use std::os::unix::fs::symlink;
        match symlink(&target, link_path) {
            Ok(()) => Ok(()),
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && same_canonical_path(link_path, source) =>
            {
                Ok(())
            }
            Err(error) => Err(format!(
                "Failed to create symlink '{}': {error}",
                link_path.display()
            )),
        }
    }
    #[cfg(windows)]
    {
        let result = if is_dir_link {
            std::os::windows::fs::symlink_dir(&target, link_path).or_else(|error| {
                if error.raw_os_error() == Some(1314) {
                    windows_links::create_directory_junction(source, link_path)
                } else {
                    Err(error)
                }
            })
        } else {
            std::os::windows::fs::symlink_file(&target, link_path)
        };
        match result {
            Ok(()) => Ok(()),
            Err(error)
                if error.kind() == std::io::ErrorKind::AlreadyExists
                    && same_canonical_path(link_path, source) =>
            {
                Ok(())
            }
            Err(error) => {
                let kind = if is_dir_link {
                    "dir symlink"
                } else {
                    "file symlink"
                };
                Err(format!(
                    "Failed to create {kind} '{}': {error}",
                    link_path.display()
                ))
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = is_dir_link;
        Err(format!(
            "Symlink deployment is not supported on this platform for '{}'",
            link_path.display()
        ))
    }
}

fn relative_path_from(from_dir: &Path, to_path: &Path) -> PathBuf {
    let from_canonical = from_dir
        .canonicalize()
        .unwrap_or_else(|_| from_dir.to_path_buf());
    let to_canonical = to_path
        .canonicalize()
        .unwrap_or_else(|_| to_path.to_path_buf());
    let from_components = normalize_components(&from_canonical);
    let to_components = normalize_components(&to_canonical);

    let mut common = 0usize;
    while common < from_components.len()
        && common < to_components.len()
        && from_components[common] == to_components[common]
    {
        common += 1;
    }

    let mut relative = PathBuf::new();
    for _ in common..from_components.len() {
        relative.push("..");
    }
    for component in &to_components[common..] {
        relative.push(component.as_os_str());
    }
    if relative.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        relative
    }
}

fn normalize_components(path: &Path) -> Vec<Component<'_>> {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

fn read_dir_resolved(path: &Path) -> Result<Vec<PathBuf>, String> {
    let root = resolved_existing_dir(path).unwrap_or_else(|| path.to_path_buf());
    let entries =
        fs::read_dir(&root).map_err(|e| format!("Failed to read '{}': {e}", root.display()))?;
    Ok(entries.flatten().map(|entry| entry.path()).collect())
}

fn resolved_existing_dir(path: &Path) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        fs::canonicalize(path).ok()
    } else {
        Some(path.to_path_buf())
    }
}

fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn copy_path_resolving_symlinks(src: &Path, dest: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("Failed to stat '{}': {e}", src.display()))?;
    if meta.file_type().is_symlink() {
        let resolved = fs::canonicalize(src)
            .map_err(|e| format!("Failed to resolve symlink '{}': {e}", src.display()))?;
        return copy_path_resolving_symlinks(&resolved, dest);
    }

    if meta.is_dir() {
        fs::create_dir_all(dest)
            .map_err(|e| format!("Failed to create '{}': {e}", dest.display()))?;
        let entries =
            fs::read_dir(src).map_err(|e| format!("Failed to read '{}': {e}", src.display()))?;
        for entry in entries.flatten() {
            let child = entry.path();
            let Some(name) = child.file_name() else {
                continue;
            };
            copy_path_resolving_symlinks(&child, &dest.join(name))?;
        }
        return Ok(());
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
    }
    fs::copy(src, dest).map_err(|e| {
        format!(
            "Failed to copy '{}' -> '{}': {e}",
            src.display(),
            dest.display()
        )
    })?;
    Ok(())
}

fn remove_link_or_path(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Failed to stat '{}': {error}", path.display())),
    };
    if meta.file_type().is_symlink() {
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTypeExt;

            if meta.file_type().is_symlink_dir() {
                return remove_dir_idempotent(path);
            }
        }
        return remove_file_idempotent(path);
    }

    if meta.is_dir() {
        remove_dir_all_idempotent(path)
    } else {
        #[cfg(windows)]
        {
            match fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(file_err) if file_err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(file_err) if meta.file_type().is_symlink() => {
                    fs::remove_dir(path).or_else(|dir_err| {
                        if dir_err.kind() == std::io::ErrorKind::NotFound {
                            return Ok(());
                        }
                        Err(dir_err)
                    }).map_err(|dir_err| {
                        format!(
                            "Failed to remove '{}': {file_err}; fallback remove_dir also failed: {dir_err}",
                            path.display()
                        )
                    })
                }
                Err(file_err) => {
                    Err(format!("Failed to remove '{}': {file_err}", path.display()))
                }
            }
        }
        #[cfg(not(windows))]
        {
            remove_file_idempotent(path)
        }
    }
}

/// Accept the lowercase hexadecimal Git object names used by review markers.
pub fn is_valid_commit_sha(commit: &str) -> bool {
    let len = commit.len();
    (7..=64).contains(&len)
        && commit
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn remove_file_idempotent(path: &Path) -> Result<(), String> {
    remove_file_if_present(path)
        .map(|_| ())
        .map_err(|error| format!("Failed to remove '{}': {error}", path.display()))
}

pub fn remove_file_if_present(path: &Path) -> std::io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

// Only reachable from the `#[cfg(windows)]` symlink-removal branch in
// `remove_link_or_path`; dead on other platforms.
#[cfg_attr(not(windows), allow(dead_code))]
fn remove_dir_idempotent(path: &Path) -> Result<(), String> {
    match fs::remove_dir(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("Failed to remove '{}': {error}", path.display())),
    }
}

fn remove_dir_all_idempotent(path: &Path) -> Result<(), String> {
    remove_dir_all_if_present(path)
        .map(|_| ())
        .map_err(|error| format!("Failed to remove '{}': {error}", path.display()))
}

pub fn remove_dir_all_if_present(path: &Path) -> std::io::Result<bool> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod warn_once_tests {
    use super::*;

    #[test]
    fn once_should_fire_only_for_first_caller() {
        // #3280: the memory-backend YAML fallback WARN must fire exactly once
        // per process; test the guard with a local Once (the process-global
        // static at the call site shares this exact code path).
        let once = std::sync::Once::new();
        assert!(once_should_fire(&once));
        assert!(!once_should_fire(&once));
        assert!(!once_should_fire(&once));
    }

    #[test]
    fn once_should_fire_fires_exactly_once_across_threads() {
        let once = std::sync::Once::new();
        let fired = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    if once_should_fire(&once) {
                        fired.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                });
            }
        });
        assert_eq!(fired.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod credential_layout_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn repeated_startup_prepares_managed_layout_and_preserves_user_files() {
        use crate::config::TestEnvVarGuard;

        let home = tempfile::tempdir().unwrap();
        let _home = TestEnvVarGuard::set_path("HOME", home.path());
        let prepare = |root: &Path| {
            let _root =
                TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root);
            let _config = TestEnvVarGuard::set_path_after_shared_test_env_lock(
                "AGENTDESK_CONFIG",
                &root.join("channels.yaml"),
            );
            ensure_runtime_layout(root).unwrap();
            assert!(managed_agents_root(root).is_dir());
            assert!(shared_agent_knowledge_dir(root).is_dir());
            assert!(managed_skills_manifest_path(root).is_file());
            assert!(same_canonical_path(
                &legacy_credential_dir(root),
                &credential_dir(root)
            ));
            for path in [
                root.join("config.backup-v1"),
                memory_backend_path(root),
                managed_agents_root(root).join("example.md"),
                shared_agent_knowledge_path(root),
                config_dir(root).join("_shared.md"),
                managed_agents_root(root).join("_shared.md"),
                home.path().join(".agentdesk/prompts/_shared.md"),
            ] {
                assert!(!path_exists(&path), "{}", path.display());
            }
        };

        let fresh = home.path().join("fresh");
        prepare(&fresh);
        prepare(&fresh);

        let root = home.path().join("existing");
        let files = [
            (
                root.join("channels.yaml"),
                "server: {}\nagents:\n  - id: example\n    name: Example\n    channels:\n      discord:\n        token: preserve\n",
            ),
            (root.join("memory-backend.json"), r#"{"version":1}"#),
            (root.join("role-context/example.md"), "role"),
            (
                root.join("shared_agent_memory/shared_knowledge.md"),
                "knowledge",
            ),
            (shared_prompt_path(&root), "shared"),
        ];
        for (path, content) in &files {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        fs::write(
            org_schema_path(&root),
            "promptFile: role-context/example.md\n",
        )
        .unwrap();
        for _ in 0..2 {
            prepare(&root);
            for (path, content) in &files {
                assert_eq!(fs::read_to_string(path).unwrap(), *content);
            }
            let org: serde_yaml::Value =
                serde_yaml::from_str(&fs::read_to_string(org_schema_path(&root)).unwrap()).unwrap();
            assert_eq!(org["promptFile"], "agents/example.md");
        }
    }

    #[test]
    fn ensure_credential_layout_creates_legacy_parent_for_fresh_root() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();

        assert!(!config_dir(root).exists());

        ensure_credential_layout(root).unwrap();

        assert!(credential_dir(root).is_dir());
        assert!(config_dir(root).is_dir());
        assert!(
            fs::symlink_metadata(legacy_credential_dir(root))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(same_canonical_path(
            &legacy_credential_dir(root),
            &credential_dir(root)
        ));
    }
}

#[cfg(test)]
mod snapshot_reader_tests;
