pub(super) fn end_process(session_name: &str) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(handle) = crate::services::session_backend::remove_process_session(session_name) {
        crate::services::session_backend::terminate_process_handle(handle);
        return true;
    }
    let _ = session_name;
    false
}
