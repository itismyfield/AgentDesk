use super::*;

fn same_credential(source: &Path, target: &Path) -> std::io::Result<bool> {
    Ok(fs::symlink_metadata(source)?.is_file()
        && fs::symlink_metadata(target)?.is_file()
        && fs::read(source)? == fs::read(target)?)
}

pub(super) fn promote_provider_bot(
    root: &Path,
    path: &Path,
    name: &str,
    legacy: &str,
    rename: bool,
) -> anyhow::Result<()> {
    use crate::domain::file_sync::fsync_parent_dir;

    let source = credential_token_path(root, legacy);
    let target = credential_token_path(root, name);
    let staged = match fs::symlink_metadata(&source) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
        Ok(metadata) => {
            anyhow::ensure!(
                metadata.is_file()
                    && crate::utils::secret_file::audit_or_harden_secret_file(
                        &source,
                        "discord-bot-token"
                    ),
                "invalid credential source"
            );
            if let Err(error) = fs::hard_link(&source, &target) {
                anyhow::ensure!(
                    error.kind() == std::io::ErrorKind::AlreadyExists
                        && same_credential(&source, &target)?,
                    "credential collision"
                );
            }
            fsync_parent_dir(&target)?;
            true
        }
    };
    if rename {
        let file = crate::utils::secret_file::replacement_target(path)?;
        let original = fs::read(&file)?;
        let mut yaml: serde_yaml::Value = serde_yaml::from_slice(&original)?;
        let bots = yaml
            .get_mut("discord")
            .and_then(|value| value.get_mut("bots"))
            .and_then(serde_yaml::Value::as_mapping_mut)
            .ok_or_else(|| anyhow::anyhow!("missing bot settings"))?;
        anyhow::ensure!(!bots.contains_key(name), "slot collision");
        let bot = bots
            .remove(legacy)
            .ok_or_else(|| anyhow::anyhow!("missing legacy bot"))?;
        bots.insert(name.into(), bot);
        let rendered = serde_yaml::to_string(&yaml)?;
        let prepared = crate::domain::atomic_write::prepare_with_permissions(
            &file,
            &rendered,
            fs::metadata(&file)?.permissions(),
        )
        .map_err(|failure| failure.error)?;
        anyhow::ensure!(
            fs::read(&file)? == original,
            "concurrent configuration update"
        );
        prepared.publish().map_err(|failure| failure.error)?;
        fsync_parent_dir(&file)?;
    }
    if staged
        && (!same_credential(&source, &target).unwrap_or(false)
            || !remove_file_if_present(&source).unwrap_or(false))
    {
        tracing::warn!(legacy, "provider bot credential cleanup deferred");
    }
    Ok(())
}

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

    fn startup(root: &Path, path: &Path) -> crate::config::DiscordConfig {
        ensure_runtime_layout(root).unwrap();
        let mut config: crate::config::Config =
            serde_yaml::from_slice(&fs::read(path).unwrap()).unwrap();
        migrate_provider_bots(root, path, &mut config.discord);
        config.discord
    }

    #[test]
    fn startup_moves_both_provider_bots_and_credentials_without_losing_metadata() {
        let fixture = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let root = fixture.path();
        let path = config_file_path(root);
        crate::config::test_env::assert_test_config_write_within_root(root, &path);
        fs::create_dir_all(config_dir(root)).unwrap();
        fs::create_dir_all(credential_dir(root)).unwrap();
        fs::write(&path, "server: {}\ndiscord:\n  bots:\n    command: {provider: claude, auth: {allow_all_users: false}}\n    command_2: {provider: codex, token: inline}\n    announce: {description: utility}\nextra: keep\n").unwrap();
        fs::write(credential_token_path(root, "command"), "first").unwrap();
        fs::write(credential_token_path(root, "command_2"), "second").unwrap();
        fs::write(credential_token_path(root, "announce"), "third").unwrap();
        let active = startup(root, &path);
        assert!(active.bots.contains_key("provider") && active.bots.contains_key("provider_2"));
        let first = fs::read(&path).unwrap();
        let yaml: serde_yaml::Value = serde_yaml::from_slice(&first).unwrap();
        let bots = &yaml["discord"]["bots"];
        assert!(bots.get("command").is_none() && bots.get("command_2").is_none());
        assert_eq!(bots["provider"]["provider"].as_str(), Some("claude"));
        assert_eq!(
            bots["provider"]["auth"]["allow_all_users"].as_bool(),
            Some(false)
        );
        assert_eq!(bots["provider_2"]["provider"].as_str(), Some("codex"));
        assert_eq!(bots["provider_2"]["token"].as_str(), Some("inline"));
        assert_eq!(bots["announce"]["description"].as_str(), Some("utility"));
        assert_eq!(yaml["extra"].as_str(), Some("keep"));
        for (bot, expected) in [
            ("provider", "first"),
            ("provider_2", "second"),
            ("announce", "third"),
        ] {
            assert_eq!(
                fs::read_to_string(credential_token_path(root, bot)).unwrap(),
                expected
            );
        }
        assert!(!credential_token_path(root, "command").exists());
        assert!(!credential_token_path(root, "command_2").exists());
        startup(root, &path);
        assert_eq!(fs::read(&path).unwrap(), first);
    }

    #[test]
    fn conflicting_credential_keeps_the_original_slot_until_it_can_move() {
        let fixture = crate::config::TestRuntimeRootGuard::with_isolated_config();
        let root = fixture.path();
        let path = config_file_path(root);
        crate::config::test_env::assert_test_config_write_within_root(root, &path);
        fs::create_dir_all(config_dir(root)).unwrap();
        fs::create_dir_all(credential_dir(root)).unwrap();
        let original = "server: {}\ndiscord: {bots: {command: {provider: claude}}}\n";
        fs::write(&path, original).unwrap();
        let legacy = credential_token_path(root, "command");
        let canonical = credential_token_path(root, "provider");
        fs::write(&legacy, "before").unwrap();
        fs::write(&canonical, "unrelated").unwrap();
        let active = startup(root, &path);
        assert!(active.bots.contains_key("command"));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(fs::read_to_string(&legacy).unwrap(), "before");
        assert_eq!(fs::read_to_string(&canonical).unwrap(), "unrelated");
        fs::write(&canonical, "before").unwrap();
        let fault = FaultGuard::new(&path.canonicalize().unwrap(), Stage::Write, 28);
        assert!(startup(root, &path).bots.contains_key("command"));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(fs::read_to_string(&legacy).unwrap(), "before");
        drop(fault);
        startup(root, &path);
        assert!(!legacy.exists());
        assert_eq!(fs::read_to_string(&canonical).unwrap(), "before");
        let yaml: serde_yaml::Value = serde_yaml::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(yaml["discord"]["bots"].get("provider").is_some());
    }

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
