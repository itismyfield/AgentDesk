pub fn current_process_stamp() -> crate::db::dispatched_sessions::hosted_execution::ProcessStamp {
    super::process_stamp(std::process::id()).unwrap()
}
