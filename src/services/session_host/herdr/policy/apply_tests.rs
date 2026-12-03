use super::*;

const ORIGINAL: &[u8] = b"# retained\r\n[session]\r\nresume_agents_on_restore=true # keep\r\n";
fn check(path: &Path) -> Result<(), String> {
    let bytes = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    if editor::is_false(&bytes) {
        Ok(())
    } else {
        Err("full checker refuses candidate".into())
    }
}
struct Fixture {
    root: tempfile::TempDir,
    target: PathBuf,
    logical: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("actual");
        std::fs::create_dir(&directory).unwrap();
        let target = directory.join("config.toml");
        std::fs::write(&target, ORIGINAL).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        let logical = root.path().join("config.toml");
        std::os::unix::fs::symlink("actual/config.toml", &logical).unwrap();
        Self {
            root,
            target,
            logical,
        }
    }
}

#[test]
fn apply_absent_config_records_absence_and_uses_owner_only_mode() {
    let root = tempfile::tempdir().unwrap();
    let logical = root.path().join("missing.toml");
    let plan = preview(&logical).unwrap();
    let result = apply(&plan, &check).unwrap();
    assert!(result.original_absent);
    assert_eq!(result.before_hash, None);
    assert_eq!(result.backup, None);
    assert_eq!(
        std::fs::metadata(&logical).unwrap().mode() & 0o777,
        0o600,
        "absent_config_mode_contract"
    );
    assert!(editor::is_false(
        &std::fs::read_to_string(&logical).unwrap()
    ));
    assert!(!preview(&logical).unwrap().requires_write());
}

#[test]
fn apply_refuses_dangling_cycle_nonregular_and_incompatible_without_writes() {
    let fixture = Fixture::new();
    std::os::unix::fs::symlink("missing", fixture.root.path().join("dangling")).unwrap();
    std::os::unix::fs::symlink("cycle", fixture.root.path().join("cycle")).unwrap();
    for path in [
        fixture.root.path().join("dangling"),
        fixture.root.path().join("cycle"),
        fixture.root.path().join("actual"),
    ] {
        assert!(preview(&path).is_err(), "invalid_target_refusal_contract");
    }
    std::fs::write(
        &fixture.target,
        b"session={resume_agents_on_restore=true}\n",
    )
    .unwrap();
    let before = std::fs::read(&fixture.target).unwrap();
    assert!(
        preview(&fixture.logical).is_err(),
        "writer_refusal_prevents_writes_contract"
    );
    assert_eq!(std::fs::read(&fixture.target).unwrap(), before);
    assert!(
        !fixture
            .target
            .parent()
            .unwrap()
            .read_dir()
            .unwrap()
            .any(|p| p
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".agentdesk-"))
    );
}

#[test]
fn apply_stale_target_chain_owner_or_mode_never_publishes() {
    for change in ["target", "chain", "mode", "appeared"] {
        let fixture = Fixture::new();
        let logical = if change == "appeared" {
            fixture.root.path().join("absent")
        } else {
            fixture.logical.clone()
        };
        let plan = preview(&logical).unwrap();
        let checker = |_path: &Path| {
            match change {
                "target" => {
                    let replacement = fixture.root.path().join("replacement");
                    std::fs::write(&replacement, ORIGINAL).unwrap();
                    std::fs::rename(replacement, &fixture.target).unwrap();
                }
                "chain" => {
                    let replacement = fixture.root.path().join("replacement");
                    std::os::unix::fs::symlink("./actual/config.toml", &replacement).unwrap();
                    std::fs::rename(replacement, &fixture.logical).unwrap();
                }
                "mode" => std::fs::set_permissions(
                    &fixture.target,
                    std::fs::Permissions::from_mode(0o600),
                )
                .unwrap(),
                _ => std::fs::write(&logical, ORIGINAL).unwrap(),
            }
            Ok(())
        };
        let result = apply(&plan, &checker);
        assert!(
            matches!(&result, Err(error) if error.stage == Stage::Revalidate && !error.published),
            "rename_revalidation_contract: {change}: {result:?}"
        );
        let result = result.unwrap_err();
        assert_eq!(
            result.stage,
            Stage::Revalidate,
            "rename_revalidation_contract: {change}"
        );
        assert!(!result.published, "stale_preview_never_publishes_contract");
        assert_eq!(std::fs::read(&logical).unwrap(), ORIGINAL);
    }
}

#[test]
fn apply_checker_rejection_or_candidate_mutation_never_publishes() {
    for mutate in [false, true] {
        let fixture = Fixture::new();
        let plan = preview(&fixture.logical).unwrap();
        let checker = |path: &Path| {
            if mutate {
                std::fs::write(path, b"[session]\nresume_agents_on_restore=true\n").unwrap();
                Ok(())
            } else {
                Err("whole config diagnostic".into())
            }
        };
        let failure = apply(&plan, &checker);
        assert!(
            matches!(&failure, Err(error) if error.stage == Stage::Checker && !error.published),
            "checker_failure_prevents_publication_contract: {failure:?}"
        );
        let failure = failure.unwrap_err();
        assert_eq!(failure.stage, Stage::Checker);
        assert!(
            !failure.published,
            "checker_failure_prevents_publication_contract"
        );
        assert_eq!(std::fs::read(&fixture.target).unwrap(), ORIGINAL);
    }
}

#[test]
fn apply_postcheck_external_edit_is_retained_and_not_rolled_back() {
    let fixture = Fixture::new();
    let plan = preview(&fixture.logical).unwrap();
    let external = b"# external writer\n[session]\nresume_agents_on_restore=false\n";
    let checker = |path: &Path| {
        if path == fixture.logical {
            std::fs::write(path, external).unwrap();
        }
        check(path)
    };
    let error = apply(&plan, &checker);
    assert!(
        matches!(&error, Err(error) if error.stage == Stage::PostCheck && error.published),
        "postrename_external_edit_preserved_contract: {error:?}"
    );
    let error = error.unwrap_err();
    assert_eq!(error.stage, Stage::PostCheck);
    assert!(error.published);
    assert_eq!(
        std::fs::read(&fixture.target).unwrap(),
        external,
        "postrename_external_edit_preserved_contract"
    );
    assert_eq!(std::fs::read(error.backup.unwrap()).unwrap(), ORIGINAL);
}

#[test]
fn apply_parent_directory_swap_refuses_without_overwriting_replacement() {
    let fixture = Fixture::new();
    let plan = preview(&fixture.logical).unwrap();
    let checker = |_path: &Path| {
        let parent = fixture.target.parent().unwrap();
        std::fs::rename(parent, fixture.root.path().join("old-parent")).unwrap();
        std::fs::create_dir(parent).unwrap();
        std::fs::write(&fixture.target, ORIGINAL).unwrap();
        Ok(())
    };
    let result = apply(&plan, &checker);
    assert!(
        matches!(&result, Err(error) if !error.published),
        "parent_directory_replacement_never_publishes_contract: {result:?}"
    );
    assert_eq!(std::fs::read(&fixture.target).unwrap(), ORIGINAL);
}

struct CheckpointHook {
    stage: Stage,
    run: Box<dyn FnOnce()>,
}
thread_local! {
    static HOOK: std::cell::RefCell<Option<CheckpointHook>> = const { std::cell::RefCell::new(None) };
}
pub(super) fn run_hook(stage: Stage) {
    let hook = HOOK.with(|hook| {
        if hook
            .borrow()
            .as_ref()
            .is_some_and(|hook| hook.stage == stage)
        {
            hook.borrow_mut().take()
        } else {
            None
        }
    });
    if let Some(hook) = hook {
        (hook.run)();
    }
}

fn replacement_at_checkpoint(fixture: &Fixture, stage: Stage) -> PathBuf {
    let current = fixture.target.parent().unwrap().to_owned();
    let old = fixture.root.path().join("held-parent");
    let old_result = old.clone();
    HOOK.with(|hook| {
        *hook.borrow_mut() = Some(CheckpointHook {
            stage,
            run: Box::new(move || {
                std::fs::rename(&current, &old).unwrap();
                std::fs::create_dir(&current).unwrap();
                std::fs::write(current.join("config.toml"), ORIGINAL).unwrap();
                // A same-named decoy makes a path-based rename overwrite the replacement.
                for entry in std::fs::read_dir(&old).unwrap() {
                    let entry = entry.unwrap();
                    if entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".agentdesk-candidate-")
                    {
                        std::fs::copy(entry.path(), current.join(entry.file_name())).unwrap();
                    }
                }
            }),
        });
    });
    old_result
}

#[test]
fn apply_publish_remains_anchored_after_the_last_parent_check() {
    let fixture = Fixture::new();
    let plan = preview(&fixture.logical).unwrap();
    let held = replacement_at_checkpoint(&fixture, Stage::Publish);
    let result = apply(&plan, &check);
    assert_eq!(
        std::fs::read(&fixture.target).unwrap(),
        ORIGINAL,
        "descriptor_anchored_publish_never_overwrites_replacement_contract"
    );
    assert_eq!(
        std::fs::read(held.join("config.toml")).unwrap(),
        plan.candidate().as_bytes(),
        "publication_uses_held_directory_contract"
    );
    assert!(
        matches!(&result, Err(error) if error.stage == Stage::PostCheck && error.published),
        "detached_parent_publication_is_unverified_contract: {result:?}"
    );
}
