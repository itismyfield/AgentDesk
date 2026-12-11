static INPUT_RESULT: std::sync::Mutex<Option<(u64, String)>> = std::sync::Mutex::new(None);

pub(in crate::services::discord::router::message_handler) struct ResultReset(u64);

impl Drop for ResultReset {
    fn drop(&mut self) {
        let mut result = INPUT_RESULT.lock().unwrap_or_else(|p| p.into_inner());
        if result
            .as_ref()
            .is_some_and(|(channel, _)| *channel == self.0)
        {
            result.take();
        }
    }
}

pub(in crate::services::discord::router::message_handler) fn set_result(
    channel: u64,
    result: String,
) -> ResultReset {
    assert!(
        INPUT_RESULT
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace((channel, result))
            .is_none()
    );
    ResultReset(channel)
}

pub(super) fn take_result(channel: u64) -> String {
    let mut result = INPUT_RESULT.lock().unwrap_or_else(|p| p.into_inner());
    if result
        .as_ref()
        .is_some_and(|(probed, _)| *probed == channel)
    {
        result.take().unwrap().1
    } else {
        "NO_REPLY".into()
    }
}
