use super::paths::current_home_dir;
use super::*;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, Deserialize)]
struct SkillManifest {
    #[serde(default)]
    global_core_skills: Vec<String>,
    #[serde(default)]
    skills: BTreeMap<String, SkillManifestEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct SkillManifestEntry {
    #[serde(default)]
    providers: Vec<String>,
    #[serde(default)]
    workspaces: Vec<String>,
    #[serde(default)]
    global: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SkillDeploymentPlan {
    global_providers: Vec<String>,
    workspace_targets: Vec<WorkspaceSkillTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkspaceSkillTarget {
    root: PathBuf,
    providers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkState {
    Created,
    Updated,
    Unchanged,
    SkippedExisting,
}

pub(super) fn ensure_managed_skills_manifest(root: &Path) -> Result<(), String> {
    let skills_root = managed_skills_root(root);
    fs::create_dir_all(&skills_root)
        .map_err(|e| format!("Failed to create '{}': {e}", skills_root.display()))?;
    let manifest_path = managed_skills_manifest_path(root);
    if manifest_path.exists() {
        return Ok(());
    }

    let rendered = serde_json::to_string_pretty(&serde_json::json!({
        "version": 1,
        "global_core_skills": [],
        "skills": {}
    }))
    .map_err(|e| format!("Failed to serialize '{}': {e}", manifest_path.display()))?;
    fs::write(&manifest_path, rendered)
        .map_err(|e| format!("Failed to write '{}': {e}", manifest_path.display()))
}

pub fn sync_managed_skills(root: &Path) -> Result<SkillSyncReport, String> {
    ensure_managed_skills_manifest(root)?;
    let skills_root = managed_skills_root(root);
    if !skills_root.is_dir() {
        return Ok(SkillSyncReport::default());
    }

    let manifest = load_skill_manifest(root)?;
    let skill_dirs = discover_skill_dirs(root)?;
    if skill_dirs.is_empty() {
        return Ok(SkillSyncReport::default());
    }

    let workspace_names = discover_workspaces(root)?;
    let mut report = SkillSyncReport::default();

    for (skill_name, skill_dir) in skill_dirs {
        let deployment = skill_deployment_plan(&manifest, &skill_name, root);

        if !deployment.global_providers.is_empty() {
            let Some(home) = current_home_dir() else {
                return Ok(report);
            };
            for provider in &deployment.global_providers {
                let target_dir = provider_target_dir(provider, &home);
                match deploy_skill_link(provider, &skill_name, &skill_dir, &target_dir) {
                    Ok(LinkState::Created) => report.created_links += 1,
                    Ok(LinkState::Updated) => report.updated_links += 1,
                    Ok(LinkState::SkippedExisting) => report.skipped_existing += 1,
                    Ok(LinkState::Unchanged) => {}
                    Err(err) => {
                        return Err(format!(
                            "Failed to deploy global skill '{}' for {}: {}",
                            skill_name, provider, err
                        ));
                    }
                }
            }
        }

        for workspace_target in &deployment.workspace_targets {
            if !workspace_target.root.is_dir() {
                continue;
            }
            let workspace_label = workspace_target.root.display().to_string();
            for provider in &workspace_target.providers {
                let target_dir = provider_target_dir(provider, &workspace_target.root);
                match deploy_skill_link(provider, &skill_name, &skill_dir, &target_dir) {
                    Ok(LinkState::Created) => report.created_links += 1,
                    Ok(LinkState::Updated) => report.updated_links += 1,
                    Ok(LinkState::SkippedExisting) => report.skipped_existing += 1,
                    Ok(LinkState::Unchanged) => {}
                    Err(err) => {
                        return Err(format!(
                            "Failed to deploy workspace skill '{}' to {} ({}) : {}",
                            skill_name, workspace_label, provider, err
                        ));
                    }
                }
            }
        }

        prune_unplanned_managed_skill_links(
            root,
            &skill_name,
            &skill_dir,
            &deployment,
            &workspace_names,
        )?;
    }

    Ok(report)
}

fn skill_deployment_plan(
    manifest: &SkillManifest,
    skill_name: &str,
    root: &Path,
) -> SkillDeploymentPlan {
    let core_skill = manifest
        .global_core_skills
        .iter()
        .any(|name| name == skill_name);
    let Some(entry) = manifest.skills.get(skill_name) else {
        return SkillDeploymentPlan {
            global_providers: if core_skill {
                all_skill_providers()
            } else {
                Vec::new()
            },
            workspace_targets: Vec::new(),
        };
    };
    let providers = normalize_provider_list(&entry.providers);
    // An explicitly retired target must not fall back to every other provider.
    let retired_target = entry
        .providers
        .iter()
        .any(|provider| crate::domain::provider::retired_provider_id(provider).is_some());
    let providers = if providers.is_empty() && !retired_target {
        all_skill_providers()
    } else {
        providers
    };
    let workspace_targets = workspace_targets_for_names(
        root,
        &normalize_workspace_names(&entry.workspaces),
        &providers,
    );
    SkillDeploymentPlan {
        global_providers: if entry.global.unwrap_or(core_skill) {
            providers
        } else {
            Vec::new()
        },
        workspace_targets,
    }
}

fn workspace_targets_for_names(
    root: &Path,
    workspace_names: &[String],
    providers: &[String],
) -> Vec<WorkspaceSkillTarget> {
    let mut result = Vec::new();
    for workspace_name in workspace_names {
        let workspace_root = root.join("workspaces").join(workspace_name);
        if !workspace_root.is_dir() {
            continue;
        }
        result.push(WorkspaceSkillTarget {
            root: workspace_root,
            providers: providers.to_vec(),
        });
    }
    result
}

fn skill_target_identity(provider: &str, target: &Path) -> (bool, PathBuf) {
    // Directory aliases share entries, while Claude command links use a different filename.
    (
        provider == "claude",
        target
            .canonicalize()
            .unwrap_or_else(|_| target.to_path_buf()),
    )
}

fn prune_unplanned_managed_skill_links(
    root: &Path,
    skill_name: &str,
    skill_dir: &Path,
    deployment: &SkillDeploymentPlan,
    workspace_names: &[String],
) -> Result<(), String> {
    let mut desired_dirs = BTreeSet::new();
    if let Some(home) = current_home_dir() {
        for provider in &deployment.global_providers {
            desired_dirs.insert(skill_target_identity(
                provider,
                &provider_target_dir(provider, &home),
            ));
        }
    }
    for target in &deployment.workspace_targets {
        for provider in &target.providers {
            desired_dirs.insert(skill_target_identity(
                provider,
                &provider_target_dir(provider, &target.root),
            ));
        }
    }

    for (provider, target_dir) in skill_target_dirs(root, workspace_names, true) {
        if desired_dirs.contains(&skill_target_identity(&provider, &target_dir)) {
            continue;
        }
        let (source_path, link_path, _is_dir_link) =
            skill_link_paths(&provider, skill_name, skill_dir, &target_dir);
        if !path_exists(&link_path) {
            continue;
        }
        let Ok(metadata) = fs::symlink_metadata(&link_path) else {
            continue;
        };
        if metadata.file_type().is_symlink() && same_canonical_path(&link_path, &source_path) {
            remove_link_or_path(&link_path)?;
        }
    }
    Ok(())
}

fn skill_target_dirs(
    root: &Path,
    workspace_names: &[String],
    include_home: bool,
) -> Vec<(String, PathBuf)> {
    let home = if include_home {
        current_home_dir()
    } else {
        None
    };
    home.into_iter()
        .chain(
            workspace_names
                .iter()
                .map(|name| root.join("workspaces").join(name)),
        )
        .flat_map(|base| {
            all_skill_providers().into_iter().map(move |provider| {
                let target_dir = provider_target_dir(&provider, &base);
                (provider, target_dir)
            })
        })
        .collect()
}

fn load_skill_manifest(root: &Path) -> Result<SkillManifest, String> {
    let path = managed_skills_manifest_path(root);
    let content = fs::read_to_string(&path)
        .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    serde_json::from_str(&content).map_err(|e| format!("Failed to parse '{}': {e}", path.display()))
}

fn discover_skill_dirs(root: &Path) -> Result<Vec<(String, PathBuf)>, String> {
    let mut result = Vec::new();
    let skills_root = managed_skills_root(root);
    if !skills_root.is_dir() {
        return Ok(result);
    }
    let entries = fs::read_dir(&skills_root)
        .map_err(|e| format!("Failed to read '{}': {e}", skills_root.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if !path.join("SKILL.md").is_file() {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|value| value.to_str())
            .map(ToString::to_string)
        else {
            continue;
        };
        result.push((name, path));
    }
    result.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(result)
}

pub(super) fn discover_workspaces(root: &Path) -> Result<Vec<String>, String> {
    let workspaces_root = root.join("workspaces");
    let mut result = Vec::new();
    if !workspaces_root.is_dir() {
        return Ok(result);
    }
    let entries = fs::read_dir(&workspaces_root)
        .map_err(|e| format!("Failed to read '{}': {e}", workspaces_root.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        result.push(name.to_string());
    }
    result.sort();
    Ok(result)
}

fn normalize_provider_list(values: &[String]) -> Vec<String> {
    let mut providers = values
        .iter()
        .filter_map(|value| normalize_provider_name(value))
        .collect::<Vec<_>>();
    providers.sort();
    providers.dedup();
    providers
}

fn normalize_workspace_names(values: &[String]) -> Vec<String> {
    let mut workspaces = values
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    workspaces.sort();
    workspaces.dedup();
    workspaces
}

fn all_skill_providers() -> Vec<String> {
    vec![
        "antigravity".to_string(),
        "claude".to_string(),
        "codex".to_string(),
    ]
}

pub(super) fn migrate_legacy_skill_links(root: &Path) -> Result<(), String> {
    let workspace_names = discover_workspaces(root)?;
    let mut candidates = skill_target_dirs(
        root,
        &workspace_names,
        should_scan_global_skill_targets(root),
    );
    candidates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    candidates.dedup();

    for (provider, target_dir) in candidates {
        if !target_dir.is_dir() {
            continue;
        }
        migrate_legacy_skill_links_for_target(root, &provider, &target_dir)?;
    }
    Ok(())
}

fn should_scan_global_skill_targets(root: &Path) -> bool {
    crate::config::runtime_root()
        .map(|active_root| same_canonical_path(root, &active_root))
        .unwrap_or(false)
}

fn migrate_legacy_skill_links_for_target(
    root: &Path,
    provider: &str,
    target_dir: &Path,
) -> Result<(), String> {
    let entries = fs::read_dir(target_dir)
        .map_err(|e| format!("Failed to read '{}': {e}", target_dir.display()))?;
    for entry in entries.flatten() {
        let link_path = entry.path();
        let meta = match fs::symlink_metadata(&link_path) {
            Ok(meta) => meta,
            Err(_) => continue,
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let Some((skill_name, source_skill_dir)) =
            resolve_linked_skill_source(provider, &link_path)
        else {
            continue;
        };
        let managed_skill_dir = ensure_managed_skill_dir(root, &skill_name, &source_skill_dir)?;
        deploy_skill_link(provider, &skill_name, &managed_skill_dir, target_dir)?;
    }
    Ok(())
}

fn resolve_linked_skill_source(provider: &str, link_path: &Path) -> Option<(String, PathBuf)> {
    let resolved = fs::canonicalize(link_path).ok()?;
    let skill_name = if provider == "claude" {
        link_path.file_stem()?.to_str()?.to_string()
    } else {
        link_path.file_name()?.to_str()?.to_string()
    };
    let skill_dir = if resolved.is_dir() {
        resolved
    } else if resolved
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
    {
        resolved.parent()?.to_path_buf()
    } else {
        return None;
    };
    if !skill_dir.join("SKILL.md").is_file() {
        return None;
    }
    Some((skill_name, skill_dir))
}

pub(super) fn ensure_managed_skill_dir(
    root: &Path,
    skill_name: &str,
    source_skill_dir: &Path,
) -> Result<PathBuf, String> {
    let managed_dir = managed_skills_root(root).join(skill_name);
    // Never copy a skill onto itself; otherwise re-copy whenever the managed cache no
    // longer reflects the source (#4256: it used to be copy-once, ignoring later edits).
    if !same_canonical_path(&managed_dir, source_skill_dir)
        && managed_skill_dir_is_stale(source_skill_dir, &managed_dir)?
    {
        refresh_managed_skill_dir(root, skill_name, source_skill_dir, &managed_dir)?;
    }
    Ok(managed_dir)
}

/// Returns `true` when the managed cache must be re-copied: never populated, drifted
/// from the source, or carrying a file the source dropped (mirrors `rsync -aL --delete`).
fn managed_skill_dir_is_stale(source_skill_dir: &Path, managed_dir: &Path) -> Result<bool, String> {
    if !managed_dir.join("SKILL.md").is_file() {
        return Ok(true);
    }
    let mut source_files = BTreeMap::new();
    let mut managed_files = BTreeMap::new();
    collect_skill_files(source_skill_dir, Path::new(""), &mut source_files)?;
    collect_skill_files(managed_dir, Path::new(""), &mut managed_files)?;
    if !source_files.keys().eq(managed_files.keys()) {
        return Ok(true);
    }
    for (source, managed) in source_files.values().zip(managed_files.values()) {
        let read = |path: &Path| {
            fs::read(path).map_err(|e| format!("Failed to read '{}': {e}", path.display()))
        };
        if read(source)? != read(managed)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn refresh_lock_path(root: &Path, skill_name: &str) -> PathBuf {
    root.join(".skill-refresh-locks")
        .join(format!("{skill_name}.lock"))
}

/// Re-copies the source skill into a staging dir under `.skill-refresh` and renames it into
/// place while holding a per-skill OS file lock; a refresh that finds the lock held skips.
fn refresh_managed_skill_dir(
    root: &Path,
    skill_name: &str,
    source_skill_dir: &Path,
    managed_dir: &Path,
) -> Result<(), String> {
    let lock_path = refresh_lock_path(root, skill_name);
    let refresh_dir = root.join(".skill-refresh");
    for dir in [lock_path.parent().unwrap_or(root), refresh_dir.as_path()] {
        fs::create_dir_all(dir)
            .map_err(|e| format!("Failed to create '{}': {e}", dir.display()))?;
    }
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("Failed to lock '{}': {e}", lock_path.display()))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        Err(fs::TryLockError::Error(e)) => {
            return Err(format!("Failed to lock '{}': {e}", lock_path.display()));
        }
    }
    let result = tempfile::Builder::new()
        .prefix(&format!("{skill_name}."))
        .tempdir_in(&refresh_dir)
        .map_err(|e| format!("Failed to stage into '{}': {e}", refresh_dir.display()))
        .and_then(|staging_root| {
            let staging = staging_root.path().join(skill_name);
            copy_skill_dir_resolving_symlinks(source_skill_dir, &staging)?;
            swap_managed_skill_dir(&staging, managed_dir)
        });
    let _ = fs::remove_dir(&refresh_dir);
    drop(lock);
    result
}

fn swap_managed_skill_dir(staging: &Path, managed_dir: &Path) -> Result<(), String> {
    remove_dir_all_if_present(managed_dir).map_err(|e| {
        format!(
            "Failed to remove stale managed skill dir '{}': {e}",
            managed_dir.display()
        )
    })?;
    if let Some(parent) = managed_dir.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
    }
    fs::rename(staging, managed_dir).map_err(|e| {
        format!(
            "Failed to move refreshed skill dir into '{}': {e}",
            managed_dir.display()
        )
    })
}

pub fn provider_target_dir(provider: &str, base: &Path) -> PathBuf {
    match provider {
        "antigravity" => base.join(".agents").join("skills"),
        "claude" => base.join(".claude").join("commands"),
        "codex" => base.join(".codex").join("skills"),
        _ => base.join(".codex").join("skills"),
    }
}

fn deploy_skill_link(
    provider: &str,
    skill_name: &str,
    skill_dir: &Path,
    target_dir: &Path,
) -> Result<LinkState, String> {
    fs::create_dir_all(target_dir)
        .map_err(|e| format!("Failed to create '{}': {e}", target_dir.display()))?;

    let (source_path, link_path, is_dir_link) =
        skill_link_paths(provider, skill_name, skill_dir, target_dir);

    if !path_exists(&source_path) {
        return Ok(LinkState::SkippedExisting);
    }

    if let Ok(existing_target) = fs::read_link(&link_path) {
        let desired = relative_path_from(
            link_path.parent().unwrap_or(target_dir),
            &source_path.canonicalize().unwrap_or(source_path.clone()),
        );
        if existing_target == desired || same_canonical_path(&link_path, &source_path) {
            return Ok(LinkState::Unchanged);
        }
        if existing_skill_link_is_compatible(provider, skill_name, &link_path) {
            return Ok(LinkState::SkippedExisting);
        }
        remove_link_or_path(&link_path)?;
        create_symlink_entry(&source_path, &link_path, is_dir_link)?;
        return Ok(LinkState::Updated);
    }

    if path_exists(&link_path) {
        return Ok(LinkState::SkippedExisting);
    }

    create_symlink_entry(&source_path, &link_path, is_dir_link)?;
    Ok(LinkState::Created)
}

fn existing_skill_link_is_compatible(provider: &str, skill_name: &str, link_path: &Path) -> bool {
    let Ok(resolved) = fs::canonicalize(link_path) else {
        return false;
    };

    if provider == "claude" {
        return resolved
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
            && resolved.is_file()
            && resolved
                .parent()
                .and_then(|parent| parent.file_name())
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == skill_name);
    }

    let skill_dir = if resolved.is_dir() {
        resolved
    } else if resolved
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("SKILL.md"))
    {
        match resolved.parent() {
            Some(parent) => parent.to_path_buf(),
            None => return false,
        }
    } else {
        return false;
    };

    skill_dir.join("SKILL.md").is_file()
        && skill_dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == skill_name)
}

fn skill_link_paths(
    provider: &str,
    skill_name: &str,
    skill_dir: &Path,
    target_dir: &Path,
) -> (PathBuf, PathBuf, bool) {
    if provider == "claude" {
        (
            skill_dir.join("SKILL.md"),
            target_dir.join(format!("{skill_name}.md")),
            false,
        )
    } else {
        (skill_dir.to_path_buf(), target_dir.join(skill_name), true)
    }
}

pub fn copy_skill_dir_resolving_symlinks(src: &Path, dest: &Path) -> Result<(), String> {
    let mut files = BTreeMap::new();
    collect_skill_files(src, Path::new(""), &mut files)?;
    fs::create_dir_all(dest).map_err(|e| format!("Failed to create '{}': {e}", dest.display()))?;
    for (relative, source) in files {
        let target = dest.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
        }
        fs::copy(&source, &target).map_err(|e| {
            format!(
                "Failed to copy '{}' -> '{}': {e}",
                source.display(),
                target.display()
            )
        })?;
    }
    Ok(())
}

/// Maps each regular file under `path` (symlinks resolved, dangling links and junk entries
/// skipped) from its relative path to the file it resolves to.
fn collect_skill_files(
    path: &Path,
    relative: &Path,
    files: &mut BTreeMap<PathBuf, PathBuf>,
) -> Result<(), String> {
    if should_skip_skill_entry(path) {
        return Ok(());
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("Failed to stat '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return match fs::canonicalize(path) {
            Ok(resolved) => collect_skill_files(&resolved, relative, files),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!(
                "Failed to resolve symlink '{}': {error}",
                path.display()
            )),
        };
    }
    if !meta.is_dir() {
        files.insert(relative.to_path_buf(), path.to_path_buf());
        return Ok(());
    }
    let entries =
        fs::read_dir(path).map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    for entry in entries.flatten() {
        let child = entry.path();
        if let Some(name) = child.file_name() {
            collect_skill_files(&child, &relative.join(name), files)?;
        }
    }
    Ok(())
}

fn should_skip_skill_entry(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| {
            name.starts_with('.')
                || matches!(name, "__pycache__" | "node_modules" | "target" | "venv")
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod skill_cache_freshness_tests {
    use super::*;
    use filetime::FileTime;

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    /// Pins a file's mtime far in the past so a subsequent no-op sync can be proven
    /// to have left the file untouched (no re-copy, no rewrite).
    fn pin_mtime(path: &Path) -> FileTime {
        let past = FileTime::from_unix_time(1_000_000, 0);
        filetime::set_file_mtime(path, past).unwrap();
        past
    }

    fn mtime(path: &Path) -> FileTime {
        FileTime::from_last_modification_time(&fs::metadata(path).unwrap())
    }

    #[test]
    fn copies_initially_then_refreshes_on_content_change_and_deletion() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("source-skills").join("demo");
        write_file(&source.join("SKILL.md"), "version-1\n");
        write_file(&source.join("references").join("notes.md"), "alpha\n");

        // (a) first sync performs the initial copy.
        let managed = ensure_managed_skill_dir(root, "demo", &source).unwrap();
        assert_eq!(managed, managed_skills_root(root).join("demo"));
        assert_eq!(
            fs::read_to_string(managed.join("SKILL.md")).unwrap(),
            "version-1\n"
        );
        assert_eq!(
            fs::read_to_string(managed.join("references").join("notes.md")).unwrap(),
            "alpha\n"
        );

        // (b) after the source changes, the next sync re-copies the updated content.
        write_file(&source.join("SKILL.md"), "version-2\n");
        write_file(&source.join("references").join("notes.md"), "beta\n");
        ensure_managed_skill_dir(root, "demo", &source).unwrap();
        assert_eq!(
            fs::read_to_string(managed.join("SKILL.md")).unwrap(),
            "version-2\n"
        );
        assert_eq!(
            fs::read_to_string(managed.join("references").join("notes.md")).unwrap(),
            "beta\n"
        );

        // A file deleted upstream is pruned from the managed cache on refresh.
        fs::remove_file(source.join("references").join("notes.md")).unwrap();
        ensure_managed_skill_dir(root, "demo", &source).unwrap();
        assert!(!managed.join("references").join("notes.md").exists());
        assert_eq!(
            fs::read_to_string(managed.join("SKILL.md")).unwrap(),
            "version-2\n"
        );

        // No transient staging directory is left behind.
        assert!(!root.join(".skill-refresh").exists());
    }

    #[test]
    fn identical_source_does_not_churn_the_cache() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("source-skills").join("demo");
        write_file(&source.join("SKILL.md"), "stable\n");

        let managed = ensure_managed_skill_dir(root, "demo", &source).unwrap();
        let skill_md = managed.join("SKILL.md");
        let pinned = pin_mtime(&skill_md);

        // (c) an unchanged source must not trigger a re-copy or rewrite.
        ensure_managed_skill_dir(root, "demo", &source).unwrap();
        assert_eq!(fs::read_to_string(&skill_md).unwrap(), "stable\n");
        assert_eq!(mtime(&skill_md), pinned, "unchanged source must not churn");
    }

    /// #4256 concurrency safety: a leftover staging dir must not corrupt a later refresh, and a
    /// refresh lock held through another open handle makes the refresh skip until released.
    #[test]
    fn refresh_is_concurrency_safe_lock_and_staging() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("source-skills").join("demo");
        write_file(&source.join("SKILL.md"), "v1\n");

        let managed = ensure_managed_skill_dir(root, "demo", &source).unwrap();
        assert_eq!(
            fs::read_to_string(managed.join("SKILL.md")).unwrap(),
            "v1\n"
        );

        let leftover = root.join(".skill-refresh").join("demo.999999.0");
        write_file(&leftover.join("SKILL.md"), "garbage\n");
        write_file(&source.join("SKILL.md"), "v2\n");
        ensure_managed_skill_dir(root, "demo", &source).unwrap();
        assert_eq!(
            fs::read_to_string(managed.join("SKILL.md")).unwrap(),
            "v2\n"
        );

        let holder = fs::OpenOptions::new()
            .write(true)
            .open(refresh_lock_path(root, "demo"))
            .unwrap();
        holder.try_lock().unwrap();
        write_file(&source.join("SKILL.md"), "v3\n");
        ensure_managed_skill_dir(root, "demo", &source).unwrap();
        assert_eq!(
            fs::read_to_string(managed.join("SKILL.md")).unwrap(),
            "v2\n",
            "a held lock must cause the refresh to skip, not race"
        );

        drop(holder);
        ensure_managed_skill_dir(root, "demo", &source).unwrap();
        assert_eq!(
            fs::read_to_string(managed.join("SKILL.md")).unwrap(),
            "v3\n"
        );
        assert!(refresh_lock_path(root, "demo").is_file());
    }

    /// #4256: a failure during the swap must not leak the staging dir.
    #[test]
    fn refresh_cleans_up_staging_on_error() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let source = root.join("source-skills").join("demo");
        write_file(&source.join("SKILL.md"), "x\n");

        // Make the managed parent a regular file so the swap fails *after* the staging copy
        // succeeds, exercising the error cleanup path.
        let managed_parent = managed_skills_root(root);
        write_file(&managed_parent, "not a dir\n");
        let managed_dir = managed_parent.join("demo");

        assert!(
            refresh_managed_skill_dir(root, "demo", &source, &managed_dir).is_err(),
            "swap must fail when the managed parent is a file"
        );

        // No staging dir may leak on the error path.
        let refresh_dir = root.join(".skill-refresh");
        let leaked: Vec<_> = fs::read_dir(&refresh_dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .collect();
        assert!(leaked.is_empty(), "staging dir leaked on error: {leaked:?}");
    }
}

#[cfg(test)]
#[path = "skill_provider_sync_tests.rs"]
mod provider_sync_tests;
