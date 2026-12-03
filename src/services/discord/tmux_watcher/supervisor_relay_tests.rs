//! #3479 Phase-1 rank-1: tests for the supervisor relay-FORWARD half. PURE MOVE
//! from `tmux_watcher.rs`'s `#[cfg(test)] mod tests` (zero logic change). Kept in
//! a sibling `*_tests.rs` so the production module stays within the
//! `src/services/discord/tmux_watcher/**` namespace LoC cap (test files are
//! excluded from the cap by the audit's `production_rust_files()` filter).

use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::services::cluster::session_matcher::{MatchedChannel, expected_rollout_path_for};
use crate::services::cluster::stream_relay::{
    RelayDroppedFrame, RelaySink, RelaySinkError, RelaySinkOutcome, RelayTurnIdentity, StreamFrame,
    spawn_stream_relay_with_buffer,
};
use crate::services::discord::inflight::InflightTurnIdentity;
use crate::services::provider::ProviderKind;
use async_trait::async_trait;

struct BlockingSink {
    first_started: tokio::sync::Notify,
    unblock: tokio::sync::Notify,
    block_first: AtomicBool,
}

#[async_trait]
impl RelaySink for BlockingSink {
    async fn deliver(&self, _frame: &StreamFrame) -> Result<RelaySinkOutcome, RelaySinkError> {
        if self.block_first.swap(false, Ordering::AcqRel) {
            self.first_started.notify_one();
            self.unblock.notified().await;
        }
        Ok(RelaySinkOutcome::FrameAccepted)
    }
}

fn matched(channel: &str) -> MatchedChannel {
    let session = ProviderKind::Claude.build_tmux_session_name(channel);
    MatchedChannel {
        channel_id: channel.to_string(),
        agent_id: format!("agent-{channel}"),
        provider: ProviderKind::Claude,
        expected_session_name: session.clone(),
        expected_rollout_path: expected_rollout_path_for(&session),
    }
}

fn turn_identity(
    session: &str,
    user_msg_id: u64,
    started_at: &str,
    turn_start_offset: u64,
) -> InflightTurnIdentity {
    InflightTurnIdentity {
        user_msg_id,
        started_at: started_at.to_string(),
        tmux_session_name: Some(session.to_string()),
        turn_start_offset: Some(turn_start_offset),
    }
}

/// #5948 (I18): a result+next-turn chunk is split at the terminal boundary, so
/// the source range must split with it. Handing the whole range to both frames
/// would make the sink read the tail's genuinely-new bytes as already folded and
/// drop the next turn's opening — a silent loss, not a dedupe.
#[test]
fn source_span_splits_at_the_same_boundary_as_the_payload() {
    assert_eq!(
        split_source_span_at_terminal_boundary(Some((100, 180)), 30),
        (Some((100, 130)), Some((130, 180))),
        "the terminal frame owns [start, boundary) and the tail owns [boundary, end)"
    );
    assert_eq!(
        split_source_span_at_terminal_boundary(Some((100, 180)), 80),
        (Some((100, 180)), None),
        "a chunk with no trailing turn keeps the whole range on the terminal frame"
    );
    assert_eq!(
        split_source_span_at_terminal_boundary(Some((100, 180)), 0),
        (None, Some((100, 180))),
        "an empty terminal part names nothing; the tail keeps the range"
    );
    assert_eq!(
        split_source_span_at_terminal_boundary(Some((100, 180)), 999),
        (Some((100, 180)), None),
        "a boundary past the range is clamped, never wrapped into an inverted span"
    );
    assert_eq!(
        split_source_span_at_terminal_boundary(None, 30),
        (None, None),
        "a caller that cannot name a range must not have one invented for it — the \
         sink treats a named range as authoritative"
    );
}
