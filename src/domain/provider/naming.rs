use super::ProviderKind;
use crate::utils::format::safe_prefix;
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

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

pub fn build_hosted_session_name(channel_id: u64) -> String {
    format!("adk-{channel_id}")
}

pub fn build_channel_session_name(channel_name: &str, thread_id: Option<u64>) -> Option<String> {
    let name = session_name_text(channel_name.nfc());
    name.contains(char::is_alphanumeric)
        .then(|| match thread_id {
            Some(thread_id) => format!("{name}-{thread_id}"),
            None => name,
        })
}

fn session_name_text(text: impl Iterator<Item = char>) -> String {
    let kept = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
    text.map(|c| if kept(c) { c } else { '-' }).collect()
}

pub fn legacy_thread_parts(name: &str) -> Option<(&str, &str)> {
    let (parent, id) = name.rsplit_once("-t")?;
    if parent.is_empty()
        || id.len() > 20
        || !id.bytes().all(|b| b.is_ascii_digit())
        || id.parse::<u64>().ok()? == 0
    {
        return None;
    }
    Some((parent, id))
}

pub fn parse_thread_channel_name(channel_name: &str) -> Option<(&str, &str)> {
    let (parent, id) = legacy_thread_parts(channel_name)?;
    (parent != "dm" && id.len() >= 15).then_some((parent, id))
}

impl ProviderKind {
    pub fn build_tmux_session_name(&self, channel_name: &str) -> String {
        let sanitized = session_name_text(channel_name.chars());
        let name = if let Some((parent, id)) = sanitized.rsplit_once("-t")
            && sanitized.len() > 44
            && !id.is_empty()
            && id.bytes().all(|byte| byte.is_ascii_digit())
        {
            let parent = safe_prefix(parent, 42_usize.saturating_sub(id.len()));
            format!("{parent}-t{id}")
        } else {
            safe_prefix(&sanitized, 44).to_string()
        };
        format!("{}-{}-{name}", tmux_session_prefix(), self.as_str())
    }
}
