//! Summaries of every session an agent has in flight, for the turn status endpoint.

use serde_json::{Value, json};

use super::turn::{AgentTurnSession, extract_tmux_name};

/// One entry per working session, most recent first, so concurrent channel and thread turns all show.
pub(super) fn active_sessions_json(sessions: &[AgentTurnSession]) -> Value {
    let active = sessions
        .iter()
        .filter(|session| session.is_working)
        .take(1)
        .map(|session| {
            json!({
                "session_key": session.session_key,
                "tmux_session": extract_tmux_name(&session.session_key),
                "provider": session.provider,
                "status": session.effective_status,
                "thread_channel_id": session.thread_channel_id,
                "active_dispatch_id": session.effective_active_dispatch_id,
                "session_created_at": session.created_at,
                "last_heartbeat": session.last_heartbeat,
            })
        })
        .collect();
    Value::Array(active)
}
