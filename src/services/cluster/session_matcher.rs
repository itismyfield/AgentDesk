#[cfg(unix)]
use crate::services::session_host::session_temp_path;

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
