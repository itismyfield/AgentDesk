use super::prompt::text_trim::{BUILTIN_SKILLS, extract_skill_description};
use super::status::state::{EngineRuntime, session::CoreState};
use crate::domain::provider::{ProviderKind, SkillLayout};
use std::fs;
use std::path::{Path, PathBuf};

pub fn scan_project_skills<'a>(
    provider: &ProviderKind,
    paths: impl IntoIterator<Item = &'a str>,
) -> Vec<(String, String)> {
    if let Some(root) = crate::config::runtime_root() {
        let _ = crate::runtime_layout::sync_managed_skills(&root);
    }

    let Some(layout) = provider
        .descriptor()
        .ok()
        .and_then(|entry| entry.skill_layout)
    else {
        return Vec::new();
    };
    let mut skills = std::collections::BTreeMap::new();
    if layout == SkillLayout::CommandFiles {
        for &(name, desc) in BUILTIN_SKILLS {
            skills.insert(name.to_owned(), desc.to_owned());
        }
    }

    let mut collect = |path: &Path| {
        let (name, file) = match layout {
            SkillLayout::CommandFiles if path.extension().is_some_and(|ext| ext == "md") => {
                (path.file_stem(), path.to_owned())
            }
            SkillLayout::SkillDirs => {
                let file = path.join("SKILL.md");
                if !file.is_file() {
                    return;
                }
                (path.file_name(), file)
            }
            SkillLayout::CommandFiles => return,
        };
        if let Some(name) = name.and_then(|s| s.to_str()) {
            skills.entry(name.to_owned()).or_insert_with(|| {
                fs::read_to_string(file)
                    .ok()
                    .map(|content| extract_skill_description(&content))
                    .unwrap_or_else(|| format!("Skill: {name}"))
            });
        }
    };
    for root in collect_provider_skill_roots(provider, paths) {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            collect(&path);
            if layout == SkillLayout::SkillDirs
                && path.is_dir()
                && let Ok(nested) = fs::read_dir(&path)
            {
                for child in nested.flatten() {
                    collect(&child.path());
                }
            }
        }
    }
    skills.into_iter().collect()
}

pub struct SkillSnapshot {
    paths: Vec<String>,
    fingerprint: (usize, u64),
    skills: Vec<(String, String)>,
}

fn active_project_paths(core: &CoreState) -> Vec<String> {
    let mut paths: Vec<_> = core
        .sessions
        .values()
        .filter_map(|s| s.current_path.clone())
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

pub(super) async fn merge_restored_project_skills(
    shared: &EngineRuntime,
    provider: &ProviderKind,
    path: &str,
) {
    let restored = scan_project_skills(provider, Some(path));
    let mut cache = shared.skills_cache.write().await;
    let core = shared.core.lock().await;
    if core
        .sessions
        .values()
        .any(|s| s.current_path.as_deref() == Some(path))
    {
        cache.extend(restored);
        cache.sort_by(|a, b| a.0.cmp(&b.0));
        cache.dedup_by(|next, previous| next.0 == previous.0);
    }
}

async fn publish_active_skills(
    shared: &EngineRuntime,
    paths: &[String],
    skills: &[(String, String)],
) -> bool {
    let mut cache = shared.skills_cache.write().await;
    let core = shared.core.lock().await;
    if active_project_paths(&core).as_slice() != paths {
        return false;
    }
    cache.clear();
    cache.extend_from_slice(skills);
    true
}

pub async fn refresh_active_skills(
    shared: &EngineRuntime,
    provider: &ProviderKind,
    last: &mut Option<SkillSnapshot>,
) -> Option<(usize, usize)> {
    let paths = {
        let core = shared.core.lock().await;
        active_project_paths(&core)
    };
    let fp = skill_dir_fingerprint_with_projects(provider, &paths);
    if let Some(previous) = last.as_ref()
        && previous.paths == paths
        && previous.fingerprint == fp
        && *shared.skills_cache.read().await == previous.skills
    {
        return None;
    }
    let merged = scan_project_skills(provider, paths.iter().map(String::as_str));
    let count = merged.len();
    if !publish_active_skills(shared, &paths, &merged).await {
        return None;
    }
    *last = Some(SkillSnapshot {
        paths,
        fingerprint: fp,
        skills: merged,
    });
    Some((count, fp.0))
}

fn walk_mtime(dir: &Path, count: &mut usize, max_mtime: &mut u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_mtime(&path, count, max_mtime);
        } else if path.extension().is_some_and(|ext| ext == "md") {
            *count += 1;
            if let Ok(modified) = fs::metadata(&path).and_then(|meta| meta.modified())
                && let Ok(elapsed) = modified.duration_since(std::time::UNIX_EPOCH)
            {
                *max_mtime = (*max_mtime).max(elapsed.as_secs());
            }
        }
    }
}

pub fn skill_dir_fingerprint_with_projects(
    provider: &ProviderKind,
    project_paths: &[String],
) -> (usize, u64) {
    let mut count = 0;
    let mut max_mtime = 0;
    let mut dirs = collect_provider_skill_roots(provider, project_paths.iter().map(String::as_str));
    if provider.is_supported()
        && let Some(root) = crate::config::runtime_root()
    {
        dirs.push(crate::runtime_layout::managed_skills_root(&root));
    }
    for dir in dirs {
        walk_mtime(&dir, &mut count, &mut max_mtime);
    }
    (count, max_mtime)
}

fn provider_skill_dir(provider: &ProviderKind, root: &Path) -> Option<PathBuf> {
    provider
        .is_supported()
        .then(|| crate::runtime_layout::skill_sync::provider_target_dir(provider.as_str(), root))
}

fn collect_provider_skill_roots<'a>(
    provider: &ProviderKind,
    paths: impl IntoIterator<Item = &'a str>,
) -> Vec<PathBuf> {
    let home = dirs::home_dir().and_then(|root| provider_skill_dir(provider, &root));
    let projects = paths
        .into_iter()
        .filter_map(|path| provider_skill_dir(provider, Path::new(path)));
    home.into_iter().chain(projects).collect()
}

#[cfg(test)]
#[cfg(unix)]
#[path = "skills/active_skill_cache_tests"]
mod active_skill_cache_tests {
    use super::*;
    use crate::domain::ids::ChannelId;
    use std::io::Write;
    use std::time::{Duration, UNIX_EPOCH};

    fn add_skill(root: &Path, name: &str, desc: &str) -> PathBuf {
        let dir = root.join(".agents/skills").join(name);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("SKILL.md");
        let mut file = fs::File::create(&path).unwrap();
        write!(file, "---\ndescription: {desc}\n---").unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(100))
            .unwrap();
        path
    }

    async fn bind(shared: &EngineRuntime, channel: u64, path: Option<&Path>) {
        shared
            .core
            .lock()
            .await
            .session_entry(ChannelId::new(channel))
            .current_path = path.map(|path| path.to_str().unwrap().to_string());
    }

    async fn names(shared: &EngineRuntime) -> Vec<String> {
        shared
            .skills_cache
            .read()
            .await
            .iter()
            .map(|(name, _)| name.clone())
            .collect()
    }

    #[tokio::test]
    async fn restored_project_skills_merge_and_hot_reload_never_publishes_stale_paths() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime = temp.path().join("runtime");
        let a = temp.path().join("a");
        let b = temp.path().join("b");
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _home = set("HOME", &home);
        let _runtime = set("AGENTDESK_ROOT_DIR", &runtime);
        let _config = set("AGENTDESK_CONFIG", &temp.path().join("config.yaml"));
        let shared = super::super::make_shared_data_for_tests();
        let provider = ProviderKind::Antigravity;
        let mut last = None;
        assert_eq!(
            refresh_active_skills(&shared, &provider, &mut last).await,
            Some((0, 0))
        );
        assert!(names(&shared).await.is_empty());

        add_skill(&home, "shared", "home");
        assert!(
            refresh_active_skills(&shared, &provider, &mut last)
                .await
                .is_some()
        );
        assert_eq!(names(&shared).await, ["shared"]);
        let a_file = add_skill(&a, "a-only", "a");
        add_skill(&a, "shared", "a");
        add_skill(&a, "project-shared", "a");
        add_skill(&b, "b-only", "b");
        add_skill(&b, "shared", "b");
        add_skill(&b, "project-shared", "b");

        assert_eq!(
            scan_project_skills(&provider, a.to_str()),
            [
                ("a-only".to_owned(), "a".to_owned()),
                ("project-shared".to_owned(), "a".to_owned()),
                ("shared".to_owned(), "home".to_owned()),
            ]
        );

        bind(&shared, 1, Some(&a)).await;
        assert!(
            refresh_active_skills(&shared, &provider, &mut last)
                .await
                .is_some()
        );
        assert_eq!(names(&shared).await, ["a-only", "project-shared", "shared"]);
        let same_count = last.as_ref().unwrap().fingerprint;
        bind(&shared, 1, Some(&b)).await;
        assert_eq!(
            skill_dir_fingerprint_with_projects(&provider, &[b.display().to_string()]),
            same_count
        );
        assert!(
            refresh_active_skills(&shared, &provider, &mut last)
                .await
                .is_some()
        );
        assert_eq!(names(&shared).await, ["b-only", "project-shared", "shared"]);

        bind(&shared, 1, Some(&a)).await;
        assert!(
            refresh_active_skills(&shared, &provider, &mut last)
                .await
                .is_some()
        );
        merge_restored_project_skills(&shared, &provider, a.to_str().unwrap()).await;
        assert_eq!(names(&shared).await, ["a-only", "project-shared", "shared"]);
        let stale_paths = vec![a.display().to_string()];
        let stale = scan_project_skills(&provider, stale_paths.iter().map(String::as_str));
        bind(&shared, 2, Some(&b)).await;
        merge_restored_project_skills(&shared, &provider, b.to_str().unwrap()).await;
        assert_eq!(
            names(&shared).await,
            ["a-only", "b-only", "project-shared", "shared"]
        );
        {
            let cache = shared.skills_cache.read().await;
            assert_eq!(cache[2].1, "a");
            assert_eq!(cache[3].1, "home");
        }
        assert!(!publish_active_skills(&shared, &stale_paths, &stale).await);
        assert_eq!(
            names(&shared).await,
            ["a-only", "b-only", "project-shared", "shared"]
        );
        bind(&shared, 2, None).await;
        assert!(
            refresh_active_skills(&shared, &provider, &mut last)
                .await
                .is_some()
        );
        assert_eq!(names(&shared).await, ["a-only", "project-shared", "shared"]);
        bind(&shared, 2, Some(&b)).await;

        assert!(
            refresh_active_skills(&shared, &provider, &mut last)
                .await
                .is_some()
        );
        fs::remove_file(a_file).unwrap();
        assert!(
            refresh_active_skills(&shared, &provider, &mut last)
                .await
                .is_some()
        );
        assert_eq!(names(&shared).await, ["b-only", "project-shared", "shared"]);
        assert!(
            refresh_active_skills(&shared, &provider, &mut last)
                .await
                .is_none()
        );
        assert_eq!(names(&shared).await, ["b-only", "project-shared", "shared"]);
    }

    #[test]
    fn skill_scan_follows_provider_layout_across_providers() {
        let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let runtime = temp.path().join("runtime");
        let project = temp.path().join("project");
        let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
        let _home = set("HOME", &home);
        let _runtime = set("AGENTDESK_ROOT_DIR", &runtime);
        let _config = set("AGENTDESK_CONFIG", &temp.path().join("config.yaml"));

        for rel in [".claude/commands", ".codex/skills", ".agents/skills"] {
            let root = project.join(rel);
            fs::create_dir_all(root.join("dir-skill")).unwrap();
            fs::create_dir_all(root.join("group/nested-skill")).unwrap();
            fs::write(root.join("cmd-file.md"), "---\ndescription: cmd\n---").unwrap();
            fs::write(
                root.join("dir-skill/SKILL.md"),
                "---\ndescription: dir\n---",
            )
            .unwrap();
            fs::write(
                root.join("group/nested-skill/SKILL.md"),
                "---\ndescription: nested\n---",
            )
            .unwrap();
        }

        let mut claude_expected: Vec<String> = BUILTIN_SKILLS
            .iter()
            .map(|(name, _)| (*name).to_owned())
            .chain(std::iter::once("cmd-file".to_owned()))
            .collect();
        claude_expected.sort();
        let dir_expected = vec!["dir-skill".to_owned(), "nested-skill".to_owned()];

        for (provider, expected) in [
            (ProviderKind::Claude, claude_expected),
            (ProviderKind::Codex, dir_expected.clone()),
            (ProviderKind::Antigravity, dir_expected),
            (ProviderKind::Unsupported("other".into()), Vec::new()),
        ] {
            let found: Vec<String> = scan_project_skills(&provider, project.to_str())
                .into_iter()
                .map(|(name, _)| name)
                .collect();
            assert_eq!(found, expected, "provider={provider:?}");
        }
    }
}
