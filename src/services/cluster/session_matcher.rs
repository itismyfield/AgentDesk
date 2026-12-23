#[cfg(unix)]
use crate::services::session_host::session_temp_path;

/// The expected rollout / jsonl file path that AgentDesk's session wrapper
/// writes for the given session. Today both Claude and Codex wrappers route
/// their structured stream through the same `session_temp_path(session, "jsonl")`
/// location, so this is provider-independent.
pub fn expected_rollout_path_for(session_name: &str) -> String {
    #[cfg(unix)]
    {
        session_temp_path(session_name, "jsonl")
    }
    #[cfg(not(unix))]
    {
        format!(
            "{}/agentdesk-{}.jsonl",
            std::env::temp_dir().display(),
            session_name
        )
    }
}
