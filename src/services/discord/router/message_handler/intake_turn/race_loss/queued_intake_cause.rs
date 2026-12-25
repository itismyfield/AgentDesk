#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::services::discord::router::message_handler) enum QueuedIntakeCause {
    RaceLoss,
    SessionTransitionBusy,
    ExpiryDeferred,
}
