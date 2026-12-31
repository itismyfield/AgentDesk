use super::*;
use crate::services::session_host::resolve_session_temp_path;

pub fn tmux_session_auth_profile_matches(session_name: &str, requested_profile_id: &str) -> bool {
    let marker = resolve_session_temp_path(session_name, TMUX_AUTH_PROFILE_TEMP_EXT)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|value| value.trim().to_string());
    match marker.as_deref() {
        Some(profile_id) => profile_id == requested_profile_id,
        None => requested_profile_id == crate::services::provider_auth_profile::DEFAULT_PROFILE_ID,
    }
}

pub fn write_claude_session_auth(
    session_name: &str,
    session_id: &str,
    profile_id: &str,
) -> Result<(), String> {
    std::fs::write(
        session_temp_path(session_name, CLAUDE_SESSION_AUTH_TEMP_EXT),
        format!("{session_id}\n{}", profile_id.trim()),
    )
    .map_err(|error| format!("write claude session auth marker: {error}"))
}

#[derive(Debug, Default)]
pub struct AuthMarkers {
    profile: Option<String>,
    session: Option<String>,
}

impl AuthMarkers {
    pub fn read(session_name: &str) -> Self {
        let raw = |ext| {
            resolve_session_temp_path(session_name, ext)
                .and_then(|path| std::fs::read_to_string(path).ok())
        };
        Self {
            profile: raw(TMUX_AUTH_PROFILE_TEMP_EXT),
            session: raw(CLAUDE_SESSION_AUTH_TEMP_EXT),
        }
    }

    pub fn restore(&self, session_name: &str) -> Result<(), String> {
        for (ext, body) in [
            (TMUX_AUTH_PROFILE_TEMP_EXT, &self.profile),
            (CLAUDE_SESSION_AUTH_TEMP_EXT, &self.session),
        ] {
            if let Some(body) = body {
                std::fs::write(session_temp_path(session_name, ext), body)
                    .map_err(|error| format!("restore {ext} marker: {error}"))?;
            }
        }
        Ok(())
    }
}

pub fn claude_session_auth_matches(
    session_name: &str,
    session_id: &str,
    profile_id: &str,
) -> Result<bool, String> {
    if resolve_session_temp_path(session_name, CLAUDE_SESSION_AUTH_TEMP_EXT).is_none() {
        return Ok(tmux_session_auth_profile_matches(session_name, profile_id));
    }
    Ok(claude_session_auth(session_name, session_id)?.as_deref() == Some(profile_id.trim()))
}

pub fn advance_claude_session_auth(session_name: &str, from: &str, to: &str) -> Result<(), String> {
    match claude_session_auth(session_name, from)? {
        Some(profile) => write_claude_session_auth(session_name, to, &profile),
        None => Ok(()),
    }
}

pub fn claude_session_auth(session_name: &str, session_id: &str) -> Result<Option<String>, String> {
    let Some(path) = resolve_session_temp_path(session_name, CLAUDE_SESSION_AUTH_TEMP_EXT) else {
        return Ok(None);
    };
    let body = std::fs::read_to_string(&path)
        .map_err(|error| format!("read claude session auth marker: {error}"))?;
    let own = body.split_once('\n').filter(|(id, _)| *id == session_id);
    Ok(own.map(|(_, profile)| profile.to_owned()))
}

#[cfg(any(test, feature = "test-support"))]
pub fn write_tmux_runtime_kind_marker(
    tmux_session_name: &str,
    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        let fence = runtime_hint_fence::RuntimeHintFence::acquire(tmux_session_name)?;
        write_tmux_runtime_kind_marker_under_fence(&fence, tmux_session_name, runtime_kind)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(
            session_temp_path(tmux_session_name, TMUX_RUNTIME_KIND_TEMP_EXT),
            runtime_kind.as_str(),
        )
        .map_err(|error| format!("write runtime kind marker: {error}"))
    }
}

#[cfg(all(unix, any(test, feature = "test-support")))]
pub fn write_tmux_runtime_kind_marker_under_fence(
    fence: &runtime_hint_fence::RuntimeHintFence,
    tmux_session_name: &str,
    runtime_kind: crate::services::agent_protocol::RuntimeHandoffKind,
) -> Result<(), String> {
    fence.validate(tmux_session_name)?;
    let path = session_temp_path(tmux_session_name, TMUX_RUNTIME_KIND_TEMP_EXT);
    std::fs::write(&path, runtime_kind.as_str())
        .map_err(|e| format!("Failed to write tmux runtime kind marker: {}", e))
}

#[cfg(any(test, feature = "test-support"))]
pub fn resolve_tmux_runtime_kind_marker(
    tmux_session_name: &str,
) -> Option<crate::services::agent_protocol::RuntimeHandoffKind> {
    let path = resolve_session_temp_path(tmux_session_name, TMUX_RUNTIME_KIND_TEMP_EXT)?;
    let raw = std::fs::read_to_string(path).ok()?;
    crate::services::agent_protocol::RuntimeHandoffKind::from_label(&raw)
}
