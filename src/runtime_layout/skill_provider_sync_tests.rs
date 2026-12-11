use super::*;
use serde_json::Value;

fn isolated(run: impl FnOnce(&Path)) {
    let name = std::thread::current().name().unwrap().to_string();
    if std::env::var("ADK_SKILL_PROVIDER_TEST").as_deref() == Ok(&name) {
        run(&PathBuf::from(std::env::var_os("HOME").unwrap()).join("runtime"));
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &name, "--nocapture"])
        .env("ADK_SKILL_PROVIDER_TEST", &name)
        .env("HOME", temp.path())
        .env("USERPROFILE", temp.path())
        .env("AGENTDESK_ROOT_DIR", temp.path().join("runtime"))
        .env_remove("AGENTDESK_CONFIG")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn fixture(root: &Path, providers: Value) -> (PathBuf, PathBuf) {
    let skill = managed_skills_root(root).join("demo");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "demo").unwrap();
    let workspace = root.join("workspaces/project");
    fs::create_dir_all(&workspace).unwrap();
    fs::write(
        managed_skills_manifest_path(root),
        serde_json::to_string(&serde_json::json!({
            "skills": {"demo": {"providers":providers, "global": false, "workspaces":["project"]}}
        }))
        .unwrap(),
    )
    .unwrap();
    (skill, workspace)
}

#[test]
fn retired_gemini_is_not_recreated_by_default_explicit_or_legacy_manifests() {
    isolated(|root| {
        for providers in [serde_json::json!([]), serde_json::json!(["gemini"])] {
            let retired_only = providers == serde_json::json!(["gemini"]);
            let (_, workspace) = fixture(root, providers);
            let report = sync_managed_skills(root).unwrap();
            assert!(!workspace.join(".gemini/skills").exists());
            if retired_only {
                assert_eq!(report.created_links, 0);
                for path in [
                    ".claude/commands/demo.md",
                    ".codex/skills/demo",
                    ".qwen/skills/demo",
                    ".agents/skills/demo",
                ] {
                    assert!(!workspace.join(path).exists());
                }
            }
        }
        let (_, workspace) = fixture(root, serde_json::json!([]));
        fs::write(
            managed_skills_manifest_path(root),
            serde_json::to_string(&serde_json::json!({
                "demo":{"targets":[format!("gemini@{}",workspace.display())]}
            }))
            .unwrap(),
        )
        .unwrap();
        sync_managed_skills(root).unwrap();
        assert!(!workspace.join(".gemini/skills").exists());
    });
}

#[cfg(windows)]
#[test]
fn windows_link_removal_preserves_live_targets_and_removes_dangling_links() {
    isolated(|root| {
        use std::os::windows::fs::FileTypeExt;

        fs::create_dir_all(root).unwrap();
        for kind in ["file", "directory", "junction"] {
            for dangling in [false, true] {
                let target = root.join(format!("{kind}-{dangling}-target"));
                let link = root.join(format!("{kind}-{dangling}-link"));
                let content = if kind == "file" {
                    target.clone()
                } else {
                    fs::create_dir(&target).unwrap();
                    target.join("owned.txt")
                };
                fs::write(&content, "preserve").unwrap();
                match kind {
                    "file" => std::os::windows::fs::symlink_file(&target, &link).unwrap(),
                    "directory" => std::os::windows::fs::symlink_dir(&target, &link).unwrap(),
                    "junction" => {
                        crate::runtime_layout::windows_links::create_directory_junction(
                            &target, &link,
                        )
                        .unwrap();
                    }
                    _ => unreachable!(),
                }
                let file_type = fs::symlink_metadata(&link).unwrap().file_type();
                assert_eq!(file_type.is_symlink_file(), kind == "file");
                assert_eq!(file_type.is_symlink_dir(), kind != "file");
                if dangling {
                    fs::remove_file(&content).unwrap();
                    if kind != "file" {
                        fs::remove_dir(&target).unwrap();
                    }
                    assert_eq!(
                        fs::metadata(&link).unwrap_err().kind(),
                        std::io::ErrorKind::NotFound
                    );
                }
                remove_link_or_path(&link).unwrap();
                assert_eq!(
                    fs::symlink_metadata(&link).unwrap_err().kind(),
                    std::io::ErrorKind::NotFound
                );
                if !dangling {
                    assert_eq!(fs::read_to_string(&content).unwrap(), "preserve");
                }
            }
        }
    });
}

#[test]
fn antigravity_skills_support_default_explicit_alias_and_pruning_without_touching_codex() {
    isolated(|root| {
        for providers in [
            serde_json::json!([]),
            serde_json::json!(["antigravity"]),
            serde_json::json!(["agy", "antigravity", "codex"]),
        ] {
            let (skill, workspace) = fixture(root, providers);
            sync_managed_skills(root).unwrap();
            let agy = workspace.join(".agents/skills/demo");
            assert!(same_canonical_path(&agy, &skill));
            assert!(fs::symlink_metadata(&agy).unwrap().file_type().is_symlink());
            let first = fs::read_link(&agy).unwrap();
            assert_eq!(sync_managed_skills(root).unwrap().created_links, 0);
            assert_eq!(fs::read_link(&agy).unwrap(), first);
        }
        let (_, workspace) = fixture(root, serde_json::json!(["codex"]));
        sync_managed_skills(root).unwrap();
        assert!(!workspace.join(".agents/skills/demo").exists());
        assert!(workspace.join(".codex/skills/demo/SKILL.md").exists());
        let shared = workspace.join(".agents/skills");
        fs::remove_dir(&shared).unwrap();
        create_symlink_entry(&workspace.join(".codex/skills"), &shared, true).unwrap();
        let (skill, _) = fixture(root, serde_json::json!(["antigravity", "codex"]));
        remove_link_or_path(&workspace.join(".codex/skills/demo")).unwrap();
        assert_eq!(sync_managed_skills(root).unwrap().created_links, 1);
        fixture(root, serde_json::json!(["antigravity"]));
        assert_eq!(sync_managed_skills(root).unwrap().created_links, 0);
        assert!(same_canonical_path(&shared.join("demo"), &skill));
        assert!(workspace.join(".codex/skills/demo/SKILL.md").exists());
    });
}
