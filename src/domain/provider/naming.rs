//! Provider session naming under the immutable process namespace.

use super::ProviderKind;
use crate::utils::format::safe_prefix;
use std::sync::OnceLock;

static TEST_PREFIX: OnceLock<String> = OnceLock::new();
const TMUX_SESSION_PREFIX: &str = "AgentDesk";

pub fn install_test_prefix(prefix: &str) -> Result<(), String> {
    let id = prefix
        .strip_prefix("AdkTest-")
        .ok_or("invalid test tmux prefix")?;
    if !uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id) {
        return Err("invalid test tmux prefix".into());
    }
    match TEST_PREFIX.set(prefix.to_string()) {
        Ok(()) => Ok(()),
        Err(value) if TEST_PREFIX.get() == Some(&value) => Ok(()),
        Err(_) => Err("test tmux prefix already installed".into()),
    }
}

pub fn tmux_session_prefix() -> &'static str {
    TEST_PREFIX
        .get()
        .map_or(TMUX_SESSION_PREFIX, String::as_str)
}

fn thread_parts<'a>(parent: &'a str, id: &'a str) -> Option<(&'a str, &'a str)> {
    if parent.is_empty()
        || id.len() > 20
        || !id.bytes().all(|b| b.is_ascii_digit())
        || id.parse::<u64>().ok()? == 0
    {
        return None;
    }
    Some((parent, id))
}

pub fn split_thread_name(name: &str) -> Option<(&str, &str)> {
    let (parent, suffix) = name.rsplit_once('-')?;
    thread_parts(parent, suffix.strip_prefix('t').unwrap_or(suffix))
}

pub fn parse_thread_channel_name(channel_name: &str) -> Option<(&str, &str)> {
    let (parent, id) = split_thread_name(channel_name)?;
    (parent != "dm" && id.len() >= 15).then_some((parent, id))
}

impl ProviderKind {
    pub fn build_tmux_session_name(&self, channel_name: &str) -> String {
        let sanitized: String = channel_name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let name = match sanitized
            .rsplit_once("-t")
            .and_then(|(parent, id)| thread_parts(parent, id))
        {
            Some((parent, id)) => {
                let separator = if TEST_PREFIX.get().is_some() {
                    "-t"
                } else {
                    "-"
                };
                let parent = safe_prefix(parent, 44 - separator.len() - id.len());
                format!("{parent}{separator}{id}")
            }
            None => safe_prefix(&sanitized, 44).to_string(),
        };
        match TEST_PREFIX.get() {
            Some(prefix) => format!("{prefix}-{}-{name}", self.as_str()),
            None => name,
        }
    }
}
