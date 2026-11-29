//! Records stream observations for bridge and admission tests.

pub(crate) static STREAM_TEST_EVENTS: std::sync::Mutex<Vec<(u64, String)>> =
    std::sync::Mutex::new(Vec::new());

pub(crate) fn record_stream_test_event(channel: u64, event: impl Into<String>) {
    STREAM_TEST_EVENTS
        .lock()
        .unwrap()
        .push((channel, event.into()));
}
