//! RED shell: the waiting-input API surface with wrong answers, so its tests compile and fail.
use super::*;
use crate::services::discord::health::HealthRegistry;

/// One input still waiting in a channel mailbox.
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct WaitingInput {
    pub(crate) message_id: u64,
    pub(crate) author_id: u64,
    pub(crate) author_kind: &'static str,
    pub(crate) queued_at_ms: Option<u64>,
    pub(crate) source: &'static str,
    pub(crate) text: String,
}

/// Why no single runtime answered for a channel's waiting inputs.
pub(crate) enum WaitingInputsError {
    Ambiguous(Vec<String>),
    Unreadable(String),
}

/// What one HTTP cancel removed.
#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct WaitingCancelReport {
    pub(crate) outcome: &'static str,
    pub(crate) provider: Option<String>,
    pub(crate) removed: Vec<WaitingInput>,
    pub(crate) removed_count: usize,
    pub(crate) remaining: Option<usize>,
    pub(crate) kept: usize,
    pub(crate) error: Option<String>,
}

impl HealthRegistry {
    /// Shell: always reports no runtime and no waiting inputs.
    pub(crate) async fn waiting_inputs(
        &self,
        _channel_id: ChannelId,
        _provider: Option<&str>,
    ) -> Result<(Option<String>, Vec<WaitingInput>), WaitingInputsError> {
        Ok((None, Vec::new()))
    }

    /// Shell: removes nothing and reports nothing removed.
    pub(crate) async fn cancel_waiting_inputs(
        &self,
        _channel_id: ChannelId,
        _provider: Option<&str>,
        _target: Option<MessageId>,
    ) -> Result<WaitingCancelReport, WaitingInputsError> {
        Ok(WaitingCancelReport {
            outcome: "not_waiting",
            remaining: Some(0),
            ..Default::default()
        })
    }
}
