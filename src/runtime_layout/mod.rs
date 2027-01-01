mod paths;
pub mod skill_sync;
#[cfg(windows)]
mod windows_links;

use crate::config::{FileMemoryConfig, MemoryConfig};
use skill_sync::{ensure_managed_skills_manifest, migrate_legacy_skill_links};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub use paths::boot_id;
#[allow(unused_imports)]
pub use paths::{
    config_dir, config_file_path, credential_dir, credential_token_path, expand_user_path,
    legacy_credential_dir, managed_agents_root, managed_memories_root,
    managed_skills_manifest_path, managed_skills_root, memories_archive_root, memory_backend_path,
    org_schema_path, resolve_memory_path, shared_agent_knowledge_dir, shared_prompt_path,
};

pub const REPO_ROOT: &str = env!("ADK_REPO_ROOT");

const DEFAULT_MEMORY_BACKEND: &str = "auto";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillSyncReport {
    pub created_links: usize,
    pub updated_links: usize,
    pub skipped_existing: usize,
}

fn normalize_memory_backend_name(raw: &str) -> String {
    let value = raw.trim();
    if ["file", "local", "mem0"]
        .iter()
        .any(|name| value.eq_ignore_ascii_case(name))
    {
        "file".to_string()
    } else if value.eq_ignore_ascii_case("memento") {
        "memento".to_string()
    } else {
        DEFAULT_MEMORY_BACKEND.to_string()
    }
}

fn with_memory_defaults(mut config: MemoryConfig) -> MemoryConfig {
    config.backend = normalize_memory_backend_name(&config.backend);
    let defaults = FileMemoryConfig::default();
    for (value, default) in [
        (&mut config.file.sak_path, defaults.sak_path),
        (&mut config.file.ltm_root, defaults.ltm_root),
    ] {
        if value.trim().is_empty() {
            *value = default;
        }
    }
    config
}

pub fn load_memory_backend(root: &Path) -> MemoryConfig {
    if let Some(config) = load_memory_backend_from_yaml(root) {
        return with_memory_defaults(config);
    }

    if let Ok(content) = fs::read_to_string(memory_backend_path(root))
        && let Ok(config) = serde_json::from_str::<MemoryConfig>(&content)
    {
        return with_memory_defaults(config);
    }
    with_memory_defaults(MemoryConfig::default())
}

pub fn shared_agent_knowledge_path(root: &Path) -> PathBuf {
    resolve_memory_path(root, &load_memory_backend(root).file.sak_path)
}

pub const PRIVATE_IMAGES: &str = "private_images";

pub fn private_images_dir(root: &Path) -> PathBuf {
    root.join("runtime").join(PRIVATE_IMAGES)
}

pub fn checked_private_images_dir(root: &Path) -> Option<PathBuf> {
    let dir = private_images_dir(root);
    crate::services::platform::private_file::check_directory(&dir).ok()?;
    Some(dir)
}

pub fn ensure_runtime_layout(root: &Path) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|e| format!("Failed to create '{}': {e}", root.display()))?;

    crate::services::platform::private_file::ensure_private_directory(&private_images_dir(root))
        .map_err(|e| format!("Failed to prepare private images directory: {e}"))?;
    ensure_layout_dirs(root)?;
    ensure_credential_layout(root)?;
    ensure_managed_skills_manifest(root)?;
    migrate_legacy_skill_links(root)
}

pub use skill_sync::sync_managed_skills;

#[cfg(all(any(test, feature = "test-support"), unix))]
pub use skill_sync::copy_skill_dir_resolving_symlinks as copy_skill_dir_resolving_symlinks_for_test;

pub fn distributed_workspace_names(root: &Path) -> Result<Vec<String>, String> {
    skill_sync::discover_workspaces(root)
}

fn ensure_layout_dirs(root: &Path) -> Result<(), String> {
    let backend = load_memory_backend(root);
    for dir in [
        config_dir(root),
        managed_agents_root(root),
        shared_agent_knowledge_path(root)
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| shared_agent_knowledge_dir(root)),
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

    crate::utils::secret_file::ensure_secret_dir(&canonical)
        .map_err(|e| format!("Failed to create '{}': {e}", canonical.display()))?;

    if !crate::config::allows_host_defaults() || path_exists(&legacy) {
        return Ok(());
    }
    if let Some(parent) = legacy.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
    }
    create_symlink_entry(&canonical, &legacy, true)
}

fn load_memory_backend_from_yaml(root: &Path) -> Option<MemoryConfig> {
    if crate::config::runtime_root().as_deref() == Some(root)
        && let Some(config) = crate::config::snapshot()
    {
        return config.memory.clone();
    }
    let path = crate::config::config_path::config_path_in(root);
    let config = crate::config::config_path::load_config_file(&path).ok()??;
    config.memory
}

fn normalize_provider_name(value: &str) -> Option<String> {
    crate::domain::provider::ProviderKind::from_str(value).map(|kind| kind.as_str().to_string())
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

fn path_exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn remove_link_or_path(path: &Path) -> Result<(), String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("Failed to stat '{}': {error}", path.display())),
    };
    #[cfg(windows)]
    let symlink_dir = {
        use std::os::windows::fs::FileTypeExt;
        meta.file_type().is_symlink_dir()
    };
    #[cfg(not(windows))]
    let symlink_dir = false;
    let removed = if meta.is_dir() {
        remove_dir_all_if_present(path)
    } else if symlink_dir {
        match fs::remove_dir(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            result => result.map(|()| true),
        }
    } else {
        remove_file_if_present(path)
    };
    removed
        .map(|_| ())
        .map_err(|error| format!("Failed to remove '{}': {error}", path.display()))
}

pub fn is_valid_commit_sha(commit: &str) -> bool {
    let len = commit.len();
    (7..=64).contains(&len)
        && commit
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub fn remove_file_if_present(path: &Path) -> std::io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub fn remove_dir_all_if_present(path: &Path) -> std::io::Result<bool> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod credential_layout_tests {
    use super::*;

    #[test]
    fn layout_does_not_create_role_map_and_ignores_leftover_json() {
        let root = tempfile::tempdir().unwrap();
        let _root = crate::config::set_agentdesk_root_for_test(root.path());
        ensure_runtime_layout(root.path()).unwrap();
        let legacy = root.path().join("config/role_map.json");
        assert!(!legacy.exists());
        std::fs::write(&legacy, "malformed legacy JSON must not be parsed").unwrap();
        ensure_runtime_layout(root.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(&legacy).unwrap(),
            "malformed legacy JSON must not be parsed"
        );
        assert!(!legacy.with_extension("json.migrated").exists());
    }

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
        for _ in 0..2 {
            prepare(&root);
            for (path, content) in &files {
                assert_eq!(fs::read_to_string(path).unwrap(), *content);
            }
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

    #[cfg(unix)]
    #[test]
    fn private_images_rejects_a_redirect_and_an_open_directory() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = tempfile::tempdir().unwrap();
        let dir = private_images_dir(root.path());
        crate::services::platform::private_file::ensure_private_directory(&dir).unwrap();
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(checked_private_images_dir(root.path()).is_none());
        fs::remove_dir(&dir).unwrap();
        let target = root.path().join("other");
        fs::create_dir(&target).unwrap();
        symlink(&target, &dir).unwrap();
        assert!(crate::services::platform::private_file::ensure_private_directory(&dir).is_err());
        assert!(checked_private_images_dir(root.path()).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn credential_dir_is_owner_only_when_fresh_and_when_already_open() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let open = |path: PathBuf, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        fs::create_dir_all(config_dir(root)).unwrap();
        open(config_dir(root), 0o755);

        ensure_credential_layout(root).unwrap();
        assert_eq!(mode(credential_dir(root)), 0o700);

        open(credential_dir(root), 0o775);
        ensure_credential_layout(root).unwrap();
        assert_eq!(mode(credential_dir(root)), 0o700);
        assert_eq!(mode(config_dir(root)), 0o755);
    }
}

#[cfg(test)]
mod snapshot_reader_tests;
