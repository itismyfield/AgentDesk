use super::*;

pub(super) fn update_org_yaml_prompt_paths(root: &Path) -> Result<(), String> {
    let path = org_schema_path(root);
    if !path.is_file() {
        return Ok(());
    }
    let target = crate::utils::secret_file::replacement_target(&path)
        .map_err(|e| format!("Failed to resolve '{}': {e}", path.display()))?;
    let content = fs::read_to_string(&target)
        .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    let mut yaml: serde_yaml::Value = serde_yaml::from_str(&content)
        .map_err(|e| format!("Failed to parse '{}': {e}", path.display()))?;
    rewrite_prompt_paths_yaml(&mut yaml, root);
    let rendered = serde_yaml::to_string(&yaml)
        .map_err(|e| format!("Failed to serialize '{}': {e}", path.display()))?;
    let permissions = fs::metadata(&target)
        .map_err(|e| format!("Failed to read permissions of '{}': {e}", path.display()))?
        .permissions();
    crate::domain::atomic_write::prepare_with_permissions(&target, &rendered, permissions)
        .and_then(|prepared| prepared.publish())
        .map(|crate::domain::atomic_write::Published| ())
        .map_err(|failure| format!("Failed to write '{}': {}", path.display(), failure.error))
}

fn rewrite_prompt_paths_yaml(value: &mut serde_yaml::Value, root: &Path) {
    match value {
        serde_yaml::Value::Mapping(map) => {
            for (key, child) in map.iter_mut() {
                let key_str = key.as_str().unwrap_or_default();
                if matches!(key_str, "promptFile" | "prompt_file") {
                    if let Some(raw) = child.as_str() {
                        *child = serde_yaml::Value::String(rewrite_prompt_path(raw));
                    }
                } else if key_str == "shared_prompt" {
                    *child =
                        serde_yaml::Value::String(shared_prompt_path(root).display().to_string());
                } else {
                    rewrite_prompt_paths_yaml(child, root);
                }
            }
        }
        serde_yaml::Value::Sequence(items) => {
            for child in items {
                rewrite_prompt_paths_yaml(child, root);
            }
        }
        _ => {}
    }
}

fn rewrite_prompt_path(raw: &str) -> String {
    raw.replace("role-context/", "agents/")
        .replace("role-context\\", "agents\\")
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    use crate::domain::atomic_write::{Stage, tests::FaultGuard};

    #[test]
    fn org_yaml_write_failure_preserves_original_without_leaving_a_temp_file() {
        let root = tempfile::tempdir().unwrap();
        let path = org_schema_path(root.path());
        let original = "promptFile: role-context/example.md\n";
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, original).unwrap();
        let target = path.canonicalize().unwrap();
        let _fault = FaultGuard::new(&target, Stage::Write, 28);

        let result = update_org_yaml_prompt_paths(root.path());

        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        assert!(result.unwrap_err().contains("Failed to write"));
    }

    #[cfg(unix)]
    #[test]
    fn org_yaml_rewrite_keeps_symlink_and_mode() {
        use std::io::Read;
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        let path = org_schema_path(root.path());
        let target = root.path().join("organization.yaml");
        let original = "promptFile: role-context/example.md\n";
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&target, original).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&target, &path).unwrap();
        let mut before = fs::File::open(&path).unwrap();

        update_org_yaml_prompt_paths(root.path()).unwrap();

        let mut old_content = String::new();
        before.read_to_string(&mut old_content).unwrap();
        assert_eq!(old_content, original);
        assert_eq!(fs::read_link(&path).unwrap(), target);
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "promptFile: agents/example.md\n"
        );
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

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
}
