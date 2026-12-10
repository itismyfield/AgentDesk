//! Names the first step that kept a turn's native membership receipt from being recorded.
use super::Ticket;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, PoisonError};

/// Warns once per channel, turn, binding and step; the writer repeats the same hold every poll.
pub(crate) fn held(
    channel: u64,
    (ticket, binding_seq): (Option<&Ticket>, u64),
    step: &'static str,
    error: &dyn std::fmt::Display,
) {
    static NOTED: OnceLock<Mutex<HashSet<(u64, Option<u64>, u64, &'static str)>>> = OnceLock::new();
    let user_msg_id = ticket.and_then(crate::services::tui_o::writer::reply_anchor::anchor_of);
    let mut noted = NOTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if noted.len() >= 4096 {
        noted.clear();
    }
    if noted.insert((channel, user_msg_id, binding_seq, step)) {
        tracing::warn!(channel_id = channel, ?user_msg_id, binding_seq, step, %error, "native membership receipt held");
    }
}
