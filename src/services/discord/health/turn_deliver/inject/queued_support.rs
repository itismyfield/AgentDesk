//! Checks and reporting only the queued-head owner needs: whether the pane it resolved is still
//! the one it would type into, and how its finished attempt reads to an operator.
use std::sync::Arc;

use super::queued_provider::QueuedProvider;
use super::{
    HumanInputRequest, Target, binding_key, busy_turn, live_tui_session, observe, row_key,
};
use crate::services::discord::SharedData;
pub(super) use crate::services::discord::queue_io::human_input::{HEAD_UNKNOWN, RECONCILED};

/// The paste could not be named in its transcript before it started, so it was not typed.
pub(super) const ATTEMPT_UNNAMED: &str = "queued_paste_unnamed";

pub(super) async fn queued_target_matches(
    shared: &SharedData,
    request: &HumanInputRequest,
    target: &Target,
    before_effect: bool,
) -> bool {
    let Some(provider) = QueuedProvider::select(&request.provider, request.channel_id.get()) else {
        return false;
    };
    let runtime = provider.runtime();
    let (snapshot, row) = observe(shared, request).await;
    let claim = match (&snapshot.cancel_token, &target.claim) {
        (None, None) => true,
        (Some(token), Some((expected, kind, message))) => {
            Arc::ptr_eq(token, expected)
                && snapshot.active_turn_kind == *kind
                && snapshot.active_user_message_id == *message
        }
        _ => false,
    };
    claim
        && row.as_ref().map(row_key) == target.row
        && binding_key(&target.session) == target.binding
        && live_tui_session(
            shared,
            request.channel_id,
            &request.provider,
            runtime,
            row.as_ref(),
        )
        .await
        .is_some_and(|(session, transcript, pane)| {
            session == target.session && transcript == target.transcript && pane == target.herdr
        })
        && (!before_effect || busy_turn(runtime, &target.transcript).is_ok())
}
