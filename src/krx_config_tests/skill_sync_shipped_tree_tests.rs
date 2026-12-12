//! Verify the shipped skills tree's manifest audit and provider links.

use crate::runtime_layout::{
    SkillSyncReport,
    copy_skill_dir_resolving_symlinks_for_test as copy_skill_dir_resolving_symlinks,
    managed_skills_manifest_path, managed_skills_root, sync_managed_skills,
};
use crate::services::skills_manifest_audit::{
    DirectoryScope, audit_skill_manifest_agents, build_manifest_audit_request,
};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

fn entries_under(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            entries_under(&path, out);
        } else {
            out.insert(path);
        }
    }
}

/// Boot and sync install the declared globals while preserving vault and dangling retired links.
#[test]
fn shipped_skills_tree_syncs_only_declared_global_links() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("runtime");
    let home = temp.path().join("home");
    let _root_env = crate::config::set_agentdesk_root_for_test(&root);
    let _home_env =
        crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock("HOME", &home);
    let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("skills");
    let skills_root = managed_skills_root(&root);
    let manifest_path = managed_skills_manifest_path(&root);
    copy_skill_dir_resolving_symlinks(&shipped, &skills_root).unwrap();
    let audit = audit_skill_manifest_agents(build_manifest_audit_request(
        ["live".to_string()].into(),
        Some(["live".to_string()].into()),
        Some(BTreeSet::new()),
        vec![(manifest_path.clone(), DirectoryScope::OwnManifest)],
    ));
    assert_eq!(
        audit.warning(),
        None,
        "the shipped manifest must audit clean"
    );

    let manifest: serde_json::Value =
        serde_json::from_reader(fs::File::open(manifest_path).unwrap()).unwrap();
    let mut expected_links = Vec::new();
    for (name, skill) in manifest["skills"].as_object().unwrap() {
        if skill["global"].as_bool() != Some(true) {
            continue;
        }
        let target = skills_root.join(name);
        for provider in skill["providers"].as_array().unwrap() {
            let entry = match provider.as_str().unwrap() {
                "claude" => (
                    home.join(format!(".claude/commands/{name}.md")),
                    target.join("SKILL.md"),
                ),
                "codex" => (home.join(".codex/skills").join(name), target.clone()),
                "antigravity" => (home.join(".agents/skills").join(name), target.clone()),
                provider => panic!("unexpected provider {provider} for shipped skill {name}"),
            };
            expected_links.push(entry);
        }
    }

    // A retired skill's link dangles once deploy replaced the tree; a vault skill
    // linked into the codex home is what the boot migration copies into the cache.
    let stale = home.join(".claude").join("commands").join("memory-read.md");
    let vault_link = home.join(".codex").join("skills").join("vault-skill");
    let vault_skill = temp.path().join("vault").join("vault-skill");
    for dir in [
        stale.parent().unwrap(),
        vault_link.parent().unwrap(),
        &vault_skill,
    ] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(vault_skill.join("SKILL.md"), "vault\n").unwrap();
    let stale_target = skills_root.join("memory-read/SKILL.md");
    std::os::unix::fs::symlink(&stale_target, &stale).unwrap();
    std::os::unix::fs::symlink(&vault_skill, &vault_link).unwrap();

    let mut expected_paths = BTreeSet::from([stale.clone(), vault_link.clone()]);
    expected_paths.extend(expected_links.iter().map(|(link, _)| link.clone()));
    let assert_provider_links = || {
        let mut linked = BTreeSet::new();
        entries_under(&home, &mut linked);
        assert_eq!(
            linked, expected_paths,
            "provider links must match the manifest and existing links"
        );
        for (link, target) in &expected_links {
            assert!(link.is_symlink(), "{} must be a symlink", link.display());
            assert_eq!(
                link.canonicalize().unwrap(),
                target.canonicalize().unwrap(),
                "unexpected target for {}",
                link.display()
            );
        }
        assert_eq!(fs::read_link(&vault_link).unwrap(), vault_skill);
        assert!(vault_link.is_dir(), "the vault skill's link must resolve");
        assert_eq!(fs::read_link(&stale).unwrap(), stale_target);
        assert!(
            !stale.try_exists().unwrap(),
            "the retired skill's link must stay unresolved"
        );
    };

    crate::runtime_layout::ensure_runtime_layout(&root).unwrap();
    assert_eq!(
        sync_managed_skills(&root).unwrap(),
        SkillSyncReport {
            created_links: expected_links.len(),
            ..SkillSyncReport::default()
        }
    );
    assert_provider_links();

    assert_eq!(
        sync_managed_skills(&root).unwrap(),
        SkillSyncReport::default(),
        "resync must leave provider links unchanged"
    );
    assert_provider_links();
}
