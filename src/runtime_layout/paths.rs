use std::path::{Path, PathBuf};

pub(super) use crate::utils::home_path::current_home_dir;
pub use crate::utils::home_path::expand_user_path;

pub fn config_dir(root: &Path) -> PathBuf {
    root.join("config")
}

pub fn credential_dir(root: &Path) -> PathBuf {
    root.join("credential")
}

pub fn legacy_credential_dir(root: &Path) -> PathBuf {
    config_dir(root).join("credential")
}

pub fn credential_token_path(root: &Path, bot_name: &str) -> PathBuf {
    credential_dir(root).join(format!("{bot_name}_bot_token"))
}

pub(crate) fn read_trimmed_token(path: &Path) -> Option<String> {
    if !crate::utils::secret_file::audit_or_harden_secret_file(path, "discord-bot-token") {
        return None;
    }
    let token = std::fs::read_to_string(path).ok()?;
    let trimmed = token.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        crate::utils::redact::register_known_secret(&trimmed);
        Some(trimmed)
    }
}

pub fn is_valid_bot_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    name.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn read_secret(name: &str) -> Option<String> {
    let env = std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned());
    env.filter(|value| !value.is_empty()).or_else(|| {
        let root = crate::config::runtime_root().filter(|_| is_valid_bot_name(name))?;
        read_trimmed_token(&credential_token_path(&root, name))
    })
}

pub fn config_file_path(root: &Path) -> PathBuf {
    crate::config::config_path::selection::config_file_path(root)
}

pub fn org_schema_path(root: &Path) -> PathBuf {
    config_dir(root).join("org.yaml")
}

pub fn memory_backend_path(root: &Path) -> PathBuf {
    config_dir(root).join("memory-backend.json")
}

pub fn managed_agents_root(root: &Path) -> PathBuf {
    config_dir(root).join("agents")
}

pub fn shared_prompt_path(root: &Path) -> PathBuf {
    managed_agents_root(root).join("_shared.prompt.md")
}

pub fn managed_memories_root(root: &Path) -> PathBuf {
    config_dir(root).join("memories")
}

pub fn shared_agent_knowledge_dir(root: &Path) -> PathBuf {
    managed_memories_root(root).join("shared-agent-knowledge")
}

pub fn memories_archive_root(root: &Path) -> PathBuf {
    managed_memories_root(root).join("archive")
}

pub fn managed_skills_root(root: &Path) -> PathBuf {
    root.join("skills")
}

pub fn managed_skills_manifest_path(root: &Path) -> PathBuf {
    managed_skills_root(root).join("manifest.json")
}

pub fn resolve_memory_path(root: &Path, raw: &str) -> PathBuf {
    let raw_path = expand_user_path(raw).unwrap_or_else(|| PathBuf::from(raw));
    if raw_path.is_absolute() {
        raw_path
    } else {
        config_dir(root).join(raw_path)
    }
}

pub mod boot_id {
    use std::{fs, path::Path, time::UNIX_EPOCH};

    pub fn current_boot_id_at(root: &Path) -> Result<String, String> {
        let pid_file = root.join("runtime").join("dcserver.pid");
        let pid = fs::read_to_string(&pid_file)
            .map_err(|error| format!("read dcserver pid file {}: {error}", pid_file.display()))?
            .trim()
            .to_string();
        if pid.is_empty() {
            return Err(format!("dcserver pid file {} is empty", pid_file.display()));
        }
        let mtime = fs::metadata(&pid_file)
            .and_then(|meta| meta.modified())
            .map_err(|error| {
                format!(
                    "read dcserver pid file metadata {}: {error}",
                    pid_file.display()
                )
            })?
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("dcserver pid file mtime before epoch: {error}"))?
            .as_secs();
        Ok(format!("{pid}-{mtime}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_resolve_memory_path_absolute() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let raw = if cfg!(windows) {
            "C:\\absolute\\path"
        } else {
            "/absolute/path"
        };
        let resolved = resolve_memory_path(root, raw);
        assert_eq!(resolved, PathBuf::from(raw));
    }

    #[test]
    fn test_resolve_memory_path_relative() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let resolved = resolve_memory_path(root, "relative/path");
        assert_eq!(resolved, config_dir(root).join("relative/path"));
    }
}
