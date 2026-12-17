//! KRX (memory/codex_tui/compact/observability/provider_cli) tests that call discord-layer items.
//! `#[path]` files keep their original cfg chain; the other children hold moved inline tests.

mod codex_submission_tests;
#[cfg(unix)]
mod codex_warm_followup_tests;
mod compact_trigger_tests;
#[cfg(test)]
#[path = "../memory/memento_scope_tests.rs"]
mod memento_scope_tests;
mod observability_cancel_tests;
#[cfg(unix)]
mod provider_cli_session_guard_tests;

#[cfg(unix)]
#[test]
fn skill_fingerprint_root_parity() {
    use super::skills_scan::skill_dir_fingerprint_with_projects as fingerprint;
    use crate::services::provider::ProviderKind;
    use std::time::{Duration, UNIX_EPOCH};

    let _lock = crate::config::test_env_lock::acquire_shared_test_env_lock();
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let runtime = temp.path().join("runtime");
    let project = temp.path().join("project");
    let set = crate::config::TestEnvVarGuard::set_path_after_shared_test_env_lock;
    let _home = set("HOME", &home);
    let _runtime = set("AGENTDESK_ROOT_DIR", &runtime);
    let path = project.to_str().unwrap().to_owned();
    let paths = [
        path.clone(),
        path,
        temp.path().join("missing").display().to_string(),
    ];
    let populate = |root: std::path::PathBuf, seconds| {
        let nested = root.join("group/skill");
        std::fs::create_dir_all(&nested).unwrap();
        for (name, time) in [("SKILL.md", seconds), ("skip.MD", 900), ("draft.tmp", 950)] {
            std::fs::File::create(nested.join(name))
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::new(time, 750_000_000))
                .unwrap();
        }
    };

    populate(crate::runtime_layout::managed_skills_root(&runtime), 100);
    for (provider, dir, home_time, project_time) in [
        (ProviderKind::Claude, ".claude/commands", 200, 300),
        (ProviderKind::Codex, ".codex/skills", 500, 400),
        (ProviderKind::Antigravity, ".agents/skills", 600, 700),
    ] {
        let managed = fingerprint(&provider, &[]);
        populate(home.join(dir), home_time);
        populate(project.join(dir), project_time);
        let base = fingerprint(&provider, &[]);
        let single = fingerprint(&provider, &paths[..1]);
        assert_eq!(base.0 - managed.0, single.0 - base.0);
        assert_eq!(managed, (1, 100));
        assert_eq!(base, (2, home_time));
        let latest = home_time.max(project_time);
        assert_eq!(single, (3, latest));
        assert_eq!(fingerprint(&provider, &paths), (4, latest));
    }
    assert_eq!(
        fingerprint(&ProviderKind::Unsupported("other".into()), &paths),
        (0, 0)
    );
    let add = |root: &std::path::Path, dir: &str, name: &str| {
        let dir = root.join(dir).join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\ndescription: {name}\n---"),
        )
        .unwrap();
    };
    add(&home, ".agents/skills", "agy-home");
    add(&project, ".agents/skills", "agy-project");
    add(&home, ".codex/skills", "codex-only");
    let skills = super::skills_scan::scan_skills(&ProviderKind::Antigravity, Some(&paths[0]));
    for name in ["agy-home", "agy-project"] {
        assert!(skills.iter().any(|(n, d)| n == name && d == name));
    }
    assert!(!skills.iter().any(|(n, _)| n == "codex-only"));
}
