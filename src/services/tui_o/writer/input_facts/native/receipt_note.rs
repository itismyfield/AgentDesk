//! Names the first step that kept a turn's native membership receipt from being recorded.
use super::{Registration, SourceBinding, Ticket};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, PoisonError};

/// Warns once per channel, turn, binding and step; the writer repeats the same hold every poll.
pub(crate) fn held(
    channel: u64,
    (ticket, binding_seq): (Option<&Ticket>, u64),
    step: &'static str,
    error: &dyn std::fmt::Display,
) {
    report(channel, (ticket, binding_seq), step, error, true);
}

pub(super) fn report(
    channel: u64,
    (ticket, binding_seq): (Option<&Ticket>, u64),
    step: &'static str,
    error: &dyn std::fmt::Display,
    warn: bool,
) {
    static NOTED: OnceLock<Mutex<HashSet<(u64, Option<u64>, u64, &'static str, bool)>>> =
        OnceLock::new();
    let user_msg_id = ticket.and_then(crate::services::tui_o::writer::reply_anchor::anchor_of);
    let mut noted = NOTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if noted.len() >= 4096 {
        noted.clear();
    }
    if noted.insert((channel, user_msg_id, binding_seq, step, warn)) {
        if warn {
            tracing::warn!(channel_id = channel, ?user_msg_id, binding_seq, step, %error, "native membership receipt held");
        } else {
            tracing::debug!(channel_id = channel, ?user_msg_id, binding_seq, step, %error, "native membership receipt deferred");
        }
    }
}

/// Registrations of the channel still waiting for their first membership receipt.
pub(crate) fn pending(channel: u64, registrations: &[Registration]) -> Vec<&Registration> {
    let waiting =
        |r: &&Registration| r.candidate && r.ticket.source.is_some() && r.receipts.is_empty();
    (registrations.iter())
        .filter(|r| r.ticket.channel_id == channel && !r.not_sent)
        .filter(waiting)
        .collect()
}

/// A hold with no candidate yet belongs to every turn still waiting for its receipt.
pub(crate) fn held_pending(
    channel: u64,
    registrations: &[Registration],
    step: &'static str,
    error: &dyn std::fmt::Display,
) {
    for r in pending(channel, registrations) {
        held(channel, (Some(&r.ticket), 0), step, error);
    }
}

/// A waiting ticket naming this transcript's path but not its binding can never get a candidate here.
pub(crate) fn unbound(binding: &SourceBinding, registrations: &[Registration], devices: &[u64]) {
    let mut combined = Vec::new();
    for r in pending(binding.channel_id, registrations) {
        let Some(source) = r.ticket.source.as_ref() else {
            continue;
        };
        if source.transcript != binding.source.path {
            continue;
        }
        let devices = if devices.is_empty() {
            r.devices.as_slice()
        } else {
            combined.clear();
            combined.extend_from_slice(&r.devices);
            combined.extend_from_slice(devices);
            combined.as_slice()
        };
        if !r.ticket.matches_binding(binding, devices) {
            let note = format!("session {} file {:?}", source.session_id, source.file);
            held(
                binding.channel_id,
                (Some(&r.ticket), 0),
                "source_mismatch",
                &note,
            );
        }
    }
}
