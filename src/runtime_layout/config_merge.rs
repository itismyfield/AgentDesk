use super::*;

fn same_credential(source: &Path, target: &Path) -> std::io::Result<bool> {
    Ok(fs::symlink_metadata(source)?.is_file()
        && fs::symlink_metadata(target)?.is_file()
        && fs::read(source)? == fs::read(target)?)
}

pub(super) fn remove_promoted_credential(
    root: &Path,
    name: &str,
    legacy: &str,
) -> anyhow::Result<()> {
    let source = credential_token_path(root, legacy);
    let target = credential_token_path(root, name);
    if path_exists(&source) && path_exists(&target) && same_credential(&source, &target)? {
        remove_file_if_present(&source)?;
    }
    Ok(())
}

pub(super) fn promote_bot(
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
        tracing::warn!(legacy, "bot credential cleanup deferred");
    }
    Ok(())
}

#[cfg(test)]
mod retirement_tests {
    use super::*;
    use crate::domain::atomic_write::{Stage, tests::FaultGuard};

    fn startup(root: &Path, path: &Path) -> crate::config::DiscordConfig {
        ensure_runtime_layout(root).unwrap();
        let mut config: crate::config::Config =
            serde_yaml::from_slice(&fs::read(path).unwrap()).unwrap();
        migrate_discord_bots(root, path, &mut config.discord);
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
        let mut settled = None;
        for _ in 0..2 {
            let active = startup(root, &path);
            for (slot, provider) in [
                ("provider", Some("claude")),
                ("provider_2", Some("codex")),
                ("command", None),
            ] {
                assert_eq!(active.bots[slot].provider.as_deref(), provider, "{slot}");
            }
            let written = fs::read(&path).unwrap();
            let yaml: serde_yaml::Value = serde_yaml::from_slice(&written).unwrap();
            let bots = &yaml["discord"]["bots"];
            assert!(bots.get("announce").is_none() && bots.get("command_2").is_none());
            assert_eq!(bots["provider"]["provider"].as_str(), Some("claude"));
            assert_eq!(
                bots["provider"]["auth"]["allow_all_users"].as_bool(),
                Some(false)
            );
            assert_eq!(bots["provider_2"]["provider"].as_str(), Some("codex"));
            assert_eq!(bots["provider_2"]["token"].as_str(), Some("inline"));
            assert!(bots["command"].get("provider").is_none());
            assert_eq!(bots["command"]["description"].as_str(), Some("utility"));
            assert_eq!(yaml["extra"].as_str(), Some("keep"));
            for (bot, expected) in [
                ("provider", "first"),
                ("provider_2", "second"),
                ("command", "third"),
            ] {
                assert_eq!(
                    fs::read_to_string(credential_token_path(root, bot)).unwrap(),
                    expected
                );
            }
            assert!(!credential_token_path(root, "announce").exists());
            assert!(!credential_token_path(root, "command_2").exists());
            assert_eq!(settled.get_or_insert_with(|| written.clone()), &written);
        }

        for bot in ["provider", "provider_2", "command"] {
            fs::remove_file(credential_token_path(root, bot)).unwrap();
        }
        fs::write(&path, "server: {}\ndiscord: {bots: {announce: {description: utility}, claude: {provider: claude}}}\n").unwrap();
        fs::write(credential_token_path(root, "announce"), "third").unwrap();
        for _ in 0..2 {
            let active = startup(root, &path);
            assert!(active.bots.contains_key("command") && active.bots.contains_key("claude"));
            assert_eq!(
                fs::read_to_string(credential_token_path(root, "command")).unwrap(),
                "third"
            );
            assert!(!credential_token_path(root, "provider").exists());
            assert!(!credential_token_path(root, "announce").exists());
        }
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
        let command_token = || crate::credential::read_utility_bot_token(UtilityBotRole::Command);
        assert_eq!(command_token(), None);
        let announce = credential_token_path(root, "announce");
        fs::write(&announce, "utility").unwrap();
        assert_eq!(command_token().as_deref(), Some("utility"));
        assert!(startup(root, &path).bots.contains_key("command"));
        assert_eq!(fs::read_to_string(&announce).unwrap(), "utility");
        fs::remove_file(&announce).unwrap();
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
