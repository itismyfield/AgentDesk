use super::*;

impl TurnLifecycleStopResult {
    pub fn host_guard_kept(&self) -> bool {
        matches!(
            self.lifecycle_path,
            HOST_GUARD_KEPT_PATH
                | "stop-unobserved-kept"
                | "actor-unreachable-kept"
                | "native-stop-pending"
                | "native-stop-unconfirmed"
                | "native-stop-completed"
        )
    }

    pub fn refusal_reason(&self) -> &'static str {
        match self.lifecycle_path {
            "actor-unreachable-kept" => "actor_unreachable",
            "stop-unobserved-kept" => "stop_unobserved",
            "native-stop-pending" => "native_stop_pending",
            "native-stop-unconfirmed" => "native_stop_unconfirmed",
            "native-stop-completed" => "native_stop_completed",
            _ => "session host is not legacy tmux",
        }
    }
}
