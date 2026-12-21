use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::environment::home_at;
use super::{agy_cell, checked_path, json_path, rejected, require_exact_keys, slots};

#[derive(Debug)]
pub(super) struct ClaudeLogin {
    pub(super) home: PathBuf,
    pub(super) config_dir: PathBuf,
    pub(super) cli: PathBuf,
    pub(super) account_slot: u64,
    pub(super) slot: Option<PathBuf>,
    user: String,
}

impl ClaudeLogin {
    pub(super) fn load(root: &Path, manifest: &Value) -> Result<Option<Self>, String> {
        let Some(value) = manifest.get("claude_login") else {
            return Ok(None);
        };
        if !require_exact_keys(
            value,
            &["mode", "account_slot", "login_home", "config_dir", "cli"],
        ) || !matches!(value["mode"].as_str(), Some("default_active" | slots::MODE))
            || !matches!(value["account_slot"].as_u64(), Some(2 | 3))
        {
            return Err(rejected("claude_login.schema"));
        }
        let path = |key| json_path(value, key, "claude_login.path");
        let home = path("login_home")?;
        let config_dir = path("config_dir")?;
        let cli = path("cli")?;
        let account_slot = value["account_slot"]
            .as_u64()
            .ok_or_else(|| rejected("claude_login.slot"))?;
        if root.parent() != Some(home.join(".adk/dev/instances").as_path())
            || config_dir != home_at(root, "claude")?
            || !cli.starts_with(home.join(".local"))
        {
            return Err(rejected("claude_login.layout"));
        }
        let slot =
            (value["mode"] == slots::MODE).then(|| slots::directory(&home, "claude", account_slot));
        for p in [&home, &config_dir, &cli].into_iter().chain(&slot) {
            checked_path(p)?;
        }
        let user = Command::new("/usr/bin/id")
            .arg("-un")
            .env_clear()
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| rejected("claude_login.user"))?;
        Ok(Some(Self {
            home,
            config_dir,
            cli,
            account_slot,
            slot,
            user: user.trim().to_owned(),
        }))
    }

    pub(super) fn provider_env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("HOME".into(), self.home.to_string_lossy().into_owned()),
            (
                "CLAUDE_CONFIG_DIR".into(),
                self.config_dir.to_string_lossy().into_owned(),
            ),
            ("USER".into(), self.user.clone()),
            ("LOGNAME".into(), self.user.clone()),
            (
                "CLAUDE_SECURESTORAGE_CONFIG_DIR".into(),
                self.slot
                    .as_ref()
                    .map(|slot| slot.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            ("DISABLE_AUTOUPDATER".into(), "1".into()),
            ("AGENTDESK_TEST_CLAUDE_LOGIN".into(), "1".into()),
        ])
    }
}

#[derive(Debug)]
pub(super) struct CodexLogin {
    login_home: PathBuf,
    codex_home: PathBuf,
    pub(super) cli: PathBuf,
}

impl CodexLogin {
    pub(super) fn load(root: &Path, manifest: &Value) -> Result<Option<Self>, String> {
        let Some(value) = manifest.get("codex_login") else {
            return Ok(None);
        };
        if !agy_cell::profile(manifest).providers.contains(&"codex")
            || !require_exact_keys(
                value,
                &["mode", "account_slot", "login_home", "codex_home", "cli"],
            )
            || value["mode"] != slots::MODE
        {
            return Err(rejected("codex_login.schema"));
        }
        let slot = value["account_slot"]
            .as_u64()
            .filter(|n| (1..=3).contains(n))
            .ok_or_else(|| rejected("codex_login.slot"))?;
        let path = |key| json_path(value, key, "codex_login.path");
        let login = Self {
            login_home: path("login_home")?,
            codex_home: path("codex_home")?,
            cli: path("cli")?,
        };
        let instances = root
            .parent()
            .ok_or_else(|| rejected("codex_login.layout"))?;
        let home = instances
            .ancestors()
            .nth(3)
            .filter(|home| instances == home.join(".adk/dev/instances"))
            .ok_or_else(|| rejected("codex_login.layout"))?;
        if login.login_home != slots::directory(home, "codex", slot)
            || login.codex_home != home_at(root, "codex")?
        {
            return Err(rejected("codex_login.layout"));
        }
        login.verify()?;
        Ok(Some(login))
    }

    pub(super) fn verify(&self) -> Result<(), String> {
        for path in [&self.login_home, &self.codex_home, &self.cli] {
            checked_path(path)?;
        }
        if !slots::codex_logged_in(&self.login_home)
            || !slots::codex_logged_in(&self.codex_home)
            || !slots::codex_executable(&self.cli)
        {
            return Err(rejected("codex_login.metadata"));
        }
        Ok(())
    }
}
