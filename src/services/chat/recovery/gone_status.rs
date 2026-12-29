pub(in crate::services::chat) fn is_permanent_message_gone_status(status: u16) -> bool {
    matches!(status, 404 | 403 | 410)
}
