//! Last ownership check before a common cleanup deletes a Discord message: only a proven absence
//! in every material permits the delete, and an unreadable material keeps the message.
#![cfg_attr(not(test), allow(dead_code))]
use poise::serenity_prelude::{ChannelId, MessageId};

use super::SharedData;
use super::inflight::InflightTurnState;
use super::placeholder_cleanup::TerminalCleanupDeleteProtection;
use crate::services::provider::ProviderKind;
use crate::services::tui_o::cutover::{CleanupReach, cleanup_reach};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum OwnerSource {
    Terminal(TerminalCleanupDeleteProtection),
    PendingStart,
    AbortMarker,
    Inflight,
    QueuedCard,
    ResponseAnchor,
    BoundNotice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum DeleteOwnership {
    ConfirmedAbsent,
    Owned(OwnerSource),
    Unreadable(OwnerSource),
}

/// Which materials a check reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::services::discord) enum Extent {
    /// Terminal cleanup, pending start, abort marker and inflight row.
    Base,
    /// Base, response anchor and bound notice, for the gate under the queue persist lock; the
    /// queue mapping there is the gate's own, and the durable copy may lag a batch in progress.
    LockedGate,
    /// Base, both queue-card copies, response anchor and bound notice, outside that lock.
    OReach,
}

#[derive(Clone, Copy)]
pub(in crate::services::discord) struct DeleteTarget<'a> {
    pub provider: &'a ProviderKind,
    pub token_hash: &'a str,
    pub channel_id: u64,
    pub message_id: u64,
}

/// `None` leaves a Legacy channel on its caller's existing path.
pub(in crate::services::discord) fn extent_for(
    reach: CleanupReach,
    locked_gate: bool,
) -> Option<Extent> {
    match reach {
        CleanupReach::Legacy => None,
        CleanupReach::O | CleanupReach::Unknown if locked_gate => Some(Extent::LockedGate),
        CleanupReach::O | CleanupReach::Unknown => Some(Extent::OReach),
    }
}

/// The channel's cleanup reach, judged with the kind of its inflight row; an absent or
/// unreadable row falls back to the boot kind.
pub(in crate::services::discord) fn reach_for_target(
    provider: &ProviderKind,
    channel_id: u64,
) -> CleanupReach {
    let row = super::inflight::load_inflight_state_read_only_result(provider, channel_id);
    cleanup_reach(
        channel_id,
        row.ok().flatten().and_then(|row| row.runtime_kind),
    )
}

/// The last check before an unlocked cleanup DELETE. O or unknown reach reads `OReach`; Legacy
/// reads `legacy`, and `None` leaves the caller's own check final. A kept message is observed.
pub(in crate::services::discord) fn delete_permitted(
    shared: &SharedData,
    target: DeleteTarget<'_>,
    legacy: Option<Extent>,
    source: &str,
) -> bool {
    let reach = reach_for_target(target.provider, target.channel_id);
    let Some(extent) = extent_for(reach, false).or(legacy) else {
        return true;
    };
    let verdict = recheck(shared, target, extent);
    if verdict == DeleteOwnership::ConfirmedAbsent {
        return true;
    }
    observe_kept(target, reach, verdict, source);
    false
}

/// Reads TM, PS, AM, IF, then QCm, QCd, RA and BN as `extent` allows, stopping at the first
/// owner or failed read. Queue cards are compared by card id, never by the queued input id.
pub(in crate::services::discord) fn recheck(
    shared: &SharedData,
    target: DeleteTarget<'_>,
    extent: Extent,
) -> DeleteOwnership {
    use DeleteOwnership::{ConfirmedAbsent, Owned, Unreadable};
    let DeleteTarget {
        provider,
        token_hash,
        channel_id,
        message_id,
    } = target;
    let (channel, message) = (ChannelId::new(channel_id), MessageId::new(message_id));
    let judged = |read: Result<bool, ()>, source| match read {
        Ok(false) => ConfirmedAbsent,
        Ok(true) => Owned(source),
        Err(()) => Unreadable(source),
    };
    let cleanup = &shared.ui.placeholder_cleanup;
    if let Some(protection) = super::placeholder_cleanup::terminal_cleanup_protects_delete(
        cleanup, provider, channel, message,
    ) {
        return Owned(OwnerSource::Terminal(protection));
    }
    let pending = super::tui_direct_pending_start::holds_for_retention(
        provider,
        channel_id,
        Some(message_id),
    );
    let verdict = judged(pending.map_err(drop), OwnerSource::PendingStart);
    if verdict != ConfirmedAbsent {
        return verdict;
    }
    let marker =
        super::tui_direct_abort_marker::holds_for_retention(provider, channel_id, message_id);
    let verdict = judged(marker.map_err(drop), OwnerSource::AbortMarker);
    if verdict != ConfirmedAbsent {
        return verdict;
    }
    let row = super::inflight::load_inflight_state_read_only_result(provider, channel_id);
    let names = |row: InflightTurnState| {
        row.provider != provider.as_str()
            || row.channel_id != channel_id
            || [
                row.user_msg_id,
                row.current_msg_id,
                row.status_message_id.unwrap_or(0),
                row.injected_prompt_message_id.unwrap_or(0),
            ]
            .contains(&message_id)
    };
    let verdict = judged(
        row.map(|row| row.is_some_and(names)).map_err(drop),
        OwnerSource::Inflight,
    );
    if verdict != ConfirmedAbsent || extent == Extent::Base {
        return verdict;
    }
    if extent == Extent::OReach {
        let in_memory = shared
            .queued
            .queued_placeholders
            .iter()
            .any(|entry| entry.key().0 == channel && *entry.value() == message);
        if in_memory {
            return Owned(OwnerSource::QueuedCard);
        }
        let durable = super::queued_placeholders_store::load_channel_queued_placeholders_checked(
            provider, token_hash, channel,
        );
        let durable = durable.map(|cards| cards.values().any(|card| *card == message));
        let verdict = judged(durable.map_err(drop), OwnerSource::QueuedCard);
        if verdict != ConfirmedAbsent {
            return verdict;
        }
    }
    if crate::services::tui_prompt_dedupe::prompt_anchor_names(
        provider.as_str(),
        channel_id,
        message_id,
    ) {
        return Owned(OwnerSource::ResponseAnchor);
    }
    let notice = super::busy_followup_retry_store::notice_bound_in_channel_checked(
        provider, channel_id, message_id,
    );
    judged(notice.map_err(drop), OwnerSource::BoundNotice)
}

impl OwnerSource {
    fn outcomes(self) -> (&'static str, &'static str) {
        match self {
            Self::Terminal(protection) => (
                protection.relay_delete_outcome(),
                "skipped_unreadable:terminal",
            ),
            Self::PendingStart => (
                "skipped_owned:pending_start",
                "skipped_unreadable:pending_start",
            ),
            Self::AbortMarker => (
                "skipped_owned:abort_marker",
                "skipped_unreadable:abort_marker",
            ),
            Self::Inflight => ("skipped_owned:inflight", "skipped_unreadable:inflight"),
            Self::QueuedCard => (
                "skipped_owned:queued_card",
                "skipped_unreadable:queued_card",
            ),
            Self::ResponseAnchor => (
                "skipped_owned:response_anchor",
                "skipped_unreadable:response_anchor",
            ),
            Self::BoundNotice => (
                "skipped_owned:bound_notice",
                "skipped_unreadable:bound_notice",
            ),
        }
    }
}

impl DeleteOwnership {
    pub(in crate::services::discord) fn relay_delete_outcome(&self) -> &'static str {
        match self {
            Self::ConfirmedAbsent => "confirmed_absent",
            Self::Owned(source) => source.outcomes().0,
            Self::Unreadable(source) => source.outcomes().1,
        }
    }
}

/// Records a kept message; an unknown reach is named apart from a known O channel.
fn observe_kept(
    target: DeleteTarget<'_>,
    reach: CleanupReach,
    verdict: DeleteOwnership,
    source: &str,
) {
    crate::services::observability::emit_relay_delete(
        target.provider.as_str(),
        target.channel_id,
        target.message_id,
        None,
        None,
        source,
        super::placeholder_cleanup::PlaceholderCleanupOperation::DeleteNonterminal.as_str(),
        verdict.relay_delete_outcome(),
        (reach == CleanupReach::Unknown).then_some("reach=unknown"),
    );
}

#[cfg(test)]
mod tests {
    use super::DeleteOwnership::{ConfirmedAbsent as A, Owned as O, Unreadable as U};
    use super::OwnerSource::*;
    use super::*;
    use crate::services::discord::{busy_followup_retry_store, runtime_store as rs};
    use std::path::PathBuf;

    const CH: u64 = 848_001;
    const MSG: u64 = 848_101;
    const INPUT: u64 = 848_201;

    fn write(path: Option<PathBuf>, tail: &str, bytes: &[u8]) {
        let path = path.unwrap().join(tail);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn json(value: impl serde::Serialize) -> Vec<u8> {
        serde_json::to_vec(&value).unwrap()
    }

    fn setup(case: &str, shared: &SharedData) {
        let row = |current| {
            json(InflightTurnState::new(
                ProviderKind::Claude,
                CH,
                None,
                0,
                INPUT,
                current,
                String::new(),
                None,
                None,
                None,
                None,
                0,
            ))
        };
        let card = |key: u64, card: u64| {
            let queued = shared.queued.queued_placeholders.insert(
                (ChannelId::new(CH), MessageId::new(key)),
                MessageId::new(card),
            );
            assert!(queued.is_none());
        };
        let disk = |input: u64, card: u64| {
            let body =
                serde_json::json!([{"user_message_id": input, "placeholder_message_id": card}]);
            write(
                rs::discord_queued_placeholders_root(),
                &format!("claude/hash/{CH}.json"),
                &json(body),
            );
        };
        let start = super::super::tui_direct_pending_start::TuiDirectPendingStart {
            provider: "claude".into(),
            channel_id: CH,
            anchor_message_id: MSG,
            ..Default::default()
        };
        let marker = serde_json::json!({"provider": "claude", "channel_id": CH, "anchor_message_id": MSG,
            "tmux_session_name": "recheck", "aborted_at_ms": 1u64});
        let (file, row_file) = (
            format!("claude_{CH}_{MSG}.json"),
            format!("claude/{CH}.json"),
        );
        match case {
            "pending start" => write(rs::tui_direct_pending_start_root(), &file, &json(start)),
            "pending start unreadable" => write(rs::tui_direct_pending_start_root(), &file, b"{"),
            "abort marker" => write(rs::tui_direct_abort_marker_root(), &file, &json(marker)),
            "inflight names it" => write(rs::discord_inflight_root(), &row_file, &row(MSG)),
            "inflight other" => write(rs::discord_inflight_root(), &row_file, &row(MSG + 1)),
            "inflight unreadable" => write(rs::discord_inflight_root(), &row_file, b"{"),
            "queue memory card" => card(INPUT, MSG),
            "queue memory key" => card(MSG, INPUT),
            "queue disk card" => disk(INPUT, MSG),
            "queue disk key" => disk(MSG, INPUT),
            "queue disk zero id" => disk(0, MSG + 1),
            "response anchor" => crate::services::tui_prompt_dedupe::record_prompt_anchor(
                "claude", "recheck", CH, MSG,
            ),
            "bound notice" => {
                busy_followup_retry_store::bind_notice_if_absent(
                    &ProviderKind::Claude,
                    CH,
                    INPUT,
                    MSG,
                )
                .unwrap();
            }
            "bound notice unreadable" => write(
                rs::discord_busy_followup_retries_root(),
                &format!("claude/{CH}/{INPUT}.json"),
                b"{",
            ),
            _ => {}
        }
    }

    // Each material owns or fails only within the extent that reads it; a queue card is matched by
    // its card id, never by the queued input id.
    #[test]
    fn recheck_reads_each_material_only_within_its_extent_and_keeps_failed_reads() {
        let provider = ProviderKind::Claude;
        let cases = [
            ("nothing", [A, A, A]),
            ("pending start", [O(PendingStart); 3]),
            ("pending start unreadable", [U(PendingStart); 3]),
            ("abort marker", [O(AbortMarker); 3]),
            ("inflight names it", [O(Inflight); 3]),
            ("inflight other", [A, A, A]),
            ("inflight unreadable", [U(Inflight); 3]),
            ("queue memory card", [A, A, O(QueuedCard)]),
            ("queue memory key", [A, A, A]),
            ("queue disk card", [A, A, O(QueuedCard)]),
            ("queue disk key", [A, A, A]),
            ("queue disk zero id", [A, A, U(QueuedCard)]),
            ("response anchor", [A, O(ResponseAnchor), O(ResponseAnchor)]),
            ("bound notice", [A, O(BoundNotice), O(BoundNotice)]),
            (
                "bound notice unreadable",
                [A, U(BoundNotice), U(BoundNotice)],
            ),
        ];
        for (case, expected) in cases {
            let _root = crate::config::TestRuntimeRootGuard::new();
            let shared = crate::services::discord::make_shared_data_for_tests();
            setup(case, &shared);
            let target = DeleteTarget {
                provider: &provider,
                token_hash: "hash",
                channel_id: CH,
                message_id: MSG,
            };
            let got = [Extent::Base, Extent::LockedGate, Extent::OReach]
                .map(|e| recheck(&shared, target, e));
            let anchor = crate::services::tui_prompt_dedupe::TuiPromptAnchor {
                channel_id: CH,
                message_id: MSG,
            };
            crate::services::tui_prompt_dedupe::clear_prompt_anchor_for_response(
                "claude", "recheck", anchor,
            );
            assert_eq!(got, expected, "{case}");
        }
    }
}
