pub struct LegacyState {
    pub session_transition_locks:
        adk_runtime::services::discord::session_transition::SessionTransitionLocks,
    pub core: tokio::sync::Mutex<super::session::CoreState>,
}
