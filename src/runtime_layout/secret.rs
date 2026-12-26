use std::path::Path;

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
        read_trimmed_token(&super::paths::credential_token_path(&root, name))
    })
}
