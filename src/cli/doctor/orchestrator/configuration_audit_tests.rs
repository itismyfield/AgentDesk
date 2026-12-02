use super::super::CheckStatus;
use super::*;
use std::collections::BTreeSet;

#[test]
fn runtime_cache_copies_of_vault_listed_skills_are_not_unlisted() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = temp.path().join("runtime");
    let home = temp.path().join("home");
    let cache = crate::runtime_layout::managed_skills_root(&runtime);
    let vault = home.join("ObsidianVault/RemoteVault/99_Skills");
    for dir in [&cache, &vault] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        cache.join("manifest.json"),
        r#"{"skills":{"memory-read":{}}}"#,
    )
    .unwrap();
    std::fs::write(
        vault.join("manifest.json"),
        r#"{"skills":{"named":{}},"create-issue":{"agents":["*"]},"global_core_skills":["core"]}"#,
    )
    .unwrap();
    for dir in [
        cache.join("create-issue"),
        cache.join("named"),
        cache.join("core"),
        vault.join("create-issue"),
    ] {
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), "skill").unwrap();
        assert!(
            !std::fs::symlink_metadata(&dir)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }
    let audit = || {
        let ids: BTreeSet<String> = ["live".to_string()].into();
        skills::audit_skill_manifest_agents(skills::build_manifest_audit_request(
            ids.clone(),
            Some(ids),
            Some(BTreeSet::new()),
            skills::skill_manifest_paths(Some(runtime.clone()), Some(home.clone())),
        ))
    };
    let clean = audit();
    assert_eq!(clean.to_json()["findings"], serde_json::json!([]));
    assert_eq!(clean.warning(), None);
    assert!(skill_manifest_check(&clean).status == CheckStatus::Pass);
    let orphan = cache.join("orphan");
    std::fs::create_dir(&orphan).unwrap();
    std::fs::write(orphan.join("SKILL.md"), "skill").unwrap();
    let bad = audit();
    assert_eq!(bad.to_json()["findings"].as_array().unwrap().len(), 1);
    assert_eq!(
        bad.to_json()["findings"][0]["path"],
        orphan.display().to_string()
    );
    assert!(skill_manifest_check(&bad).status == CheckStatus::Warn);
    assert!(bad.warning().is_some());
}
