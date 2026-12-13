//! A fresh O writer poll confirms delivery through a source boundary.

use poise::serenity_prelude::ChannelId;
use std::{path::Path, time::Duration};

const OWED_READ_LIMIT: Duration = Duration::from_secs(3);

pub enum ODeliveryError {
    Pending(String),
    Unknown(String),
}

/// O, asked after the native end was read, owes nothing and captured that source through it.
pub async fn o_delivered_through(
    channel: ChannelId,
    path: &Path,
    end: u64,
) -> Result<(), ODeliveryError> {
    let readiness = crate::services::tui_o::writer::host::process_readiness();
    let Some(owed) = readiness
        .undelivered_after(channel.get(), OWED_READ_LIMIT)
        .await
    else {
        let hosted = readiness.undelivered(channel.get()).is_some();
        return Err(ODeliveryError::Unknown(format!(
            "o_unanswered:hosted={hosted}"
        )));
    };
    let drained = owed.owed == owed.notice_owed
        && owed.prepared == 0
        && owed.unsealed == 0
        && owed.uncaptured == 0
        && owed.binding_pending == 0
        && owed.verified_work == 0
        && owed.posting == 0;
    if !drained {
        return Err(ODeliveryError::Pending(format!(
            "o_owes:owed={} prepared={} unsealed={} uncaptured={} binding_pending={} \
             verified_work={} posting={} notice_owed={}",
            owed.owed,
            owed.prepared,
            owed.unsealed,
            owed.uncaptured,
            owed.binding_pending,
            owed.verified_work,
            owed.posting,
            owed.notice_owed
        )));
    }
    let source = owed
        .captured
        .iter()
        .find(|(captured, _)| same_source(captured, path));
    match source {
        Some((_, through)) if *through >= end => Ok(()),
        Some((_, through)) => Err(ODeliveryError::Pending(format!(
            "o_capture_behind:{through}<{end}"
        ))),
        None => Err(ODeliveryError::Unknown(format!(
            "o_source_unbound:sources={}",
            owed.captured.len()
        ))),
    }
}

fn same_source(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

#[cfg(unix)]
pub(super) use live::{Action, Proof, action, read};

#[cfg(unix)]
mod live {
    use crate::services::claude::herdr_turn::{EndedTurn, ended_turn};
    use crate::services::codex_tui::rollout_tail::RolloutRecordDecoder;
    use crate::services::discord::inflight::removal::custody_notice::output_replay::{
        BodyDelivery, live_body_delivery,
    };
    use crate::services::discord::recovery_engine::witness::LiveBinding;
    use crate::services::provider::cancel_token_claude_interrupt::HerdrTurnStart;
    use crate::services::provider::{CancelToken, ProviderKind};
    use crate::services::tui_o::shadow::{IDENTITY_VERSION, capture::Fingerprint};
    use crate::services::tui_o::store::delivery_evidence;
    use crate::services::tui_o::writer::{
        input_facts::{InputFacts, PreparedPhysicalEnd},
        pieces::physical_body_pieces,
    };
    use std::{fs::File, path::Path, sync::Arc};
    use tokio::time::Instant;

    pub(in crate::services::discord::recovery_engine) enum Proof {
        Terminal,
        Mixed,
        Delivery {
            source: SourceSnapshot,
            binding: LiveBinding,
            body: BodyDelivery,
            window: Window,
            candidate: Option<PreparedPhysicalEnd>,
        },
    }

    #[derive(Clone, Copy)]
    pub(in crate::services::discord::recovery_engine) enum Window {
        NoOpen,
        OwnOpen,
        EndWitness,
    }

    pub(in crate::services::discord::recovery_engine) enum Action {
        DeliverNotice,
        WriteWitness,
        Settle,
        Hold,
    }

    pub(in crate::services::discord::recovery_engine) fn action(
        body: BodyDelivery,
        window: Window,
        noticed: bool,
    ) -> Action {
        use Action::{DeliverNotice, Hold, Settle, WriteWitness};
        use BodyDelivery::{Empty, Pending, Posted, Rejected, Unknown};
        use Window::{EndWitness, NoOpen, OwnOpen};
        match (body, window, noticed) {
            (Empty | Posted, EndWitness, _) | (Empty, NoOpen, true) => Settle,
            (Empty, NoOpen, false) | (Empty | Posted, OwnOpen, false) => DeliverNotice,
            (Empty | Posted, OwnOpen, true) | (Pending, OwnOpen, _) => WriteWitness,
            (Posted, NoOpen, _)
            | (Pending, NoOpen | EndWitness, _)
            | (Rejected | Unknown, _, _) => Hold,
        }
    }

    pub(in crate::services::discord::recovery_engine) struct SourceSnapshot {
        pub stamp: Fingerprint,
        pub native: EndedTurn,
    }

    impl SourceSnapshot {
        pub fn is_current(&self, path: &Path) -> bool {
            std::fs::metadata(path)
                .and_then(|meta| Fingerprint::of(&meta))
                .is_ok_and(|now| now == self.stamp)
        }
    }

    fn read_native(
        provider: &ProviderKind,
        start: &HerdrTurnStart,
        actor: &Arc<CancelToken>,
    ) -> Option<SourceSnapshot> {
        let mut file = File::open(&start.source).ok()?;
        let stamp = Fingerprint::of(&file.metadata().ok()?).ok()?;
        if start.file != Some((stamp.dev, stamp.ino)) || stamp.len < start.offset {
            return None;
        }
        let native = match provider {
            ProviderKind::Claude => ended_turn(&mut file, start.submitted_at?, stamp.len).ok(),
            ProviderKind::Codex => RolloutRecordDecoder::replay_ended_herdr_turn(
                &mut file,
                start.offset,
                stamp.len,
                actor,
            ),
            _ => None,
        }?;
        let snapshot = SourceSnapshot { stamp, native };
        (Fingerprint::of(&file.metadata().ok()?).ok()? == snapshot.stamp
            && snapshot.is_current(&start.source))
        .then_some(snapshot)
    }

    pub(in crate::services::discord::recovery_engine) fn read(
        root: &Path,
        provider: &ProviderKind,
        channel: u64,
        logical: &str,
        start: &HerdrTurnStart,
        actor: &Arc<CancelToken>,
        end_id: String,
    ) -> Option<Proof> {
        let source = read_native(provider, start, actor)?;
        match source.native {
            EndedTurn::Terminal => return Some(Proof::Terminal),
            EndedTurn::Mixed => return Some(Proof::Mixed),
            EndedTurn::NoTerminal => {}
        }
        let binding =
            LiveBinding::read(root, provider, channel, logical, &start.execution_nonce).ok()?;
        if binding.source.source.path != start.source
            || binding.source.source.ino != source.stamp.ino
        {
            return None;
        }
        let deadline = Instant::now() + super::OWED_READ_LIMIT;
        let mut ends = binding.ends.clone();
        let existing = ends.iter().find(|end| end.cutoff > start.offset);
        let (window, candidate) = match existing {
            Some(end) => {
                if end.cutoff != source.stamp.len
                    || end.binding_seq != binding.event.seq
                    || end.open_after <= start.offset
                {
                    return None;
                }
                (Window::EndWitness, None)
            }
            None => {
                let mut facts = InputFacts::open(binding.source.clone()).ok()?;
                facts.set_restart_ends(ends.clone());
                let candidate = facts
                    .prepare_physical_end(end_id, &binding.event, &source.stamp)
                    .ok()?;
                if let Some(end) = candidate.as_ref() {
                    if end.end().open_after <= start.offset {
                        return None;
                    }
                    let checked = end.verified(ends.last().map_or(0, |old| old.cutoff)).ok()?;
                    ends.push(checked);
                    (Window::OwnOpen, candidate)
                } else {
                    (Window::NoOpen, None)
                }
            }
        };
        let (cursor, version) = delivery_evidence::source_for_turn(
            root,
            channel,
            &start.source,
            start.file?,
            (start.offset, source.stamp.len),
            Some(IDENTITY_VERSION),
            deadline,
        )?;
        if cursor.source != binding.source.source {
            return None;
        }
        let pieces = physical_body_pieces(
            &binding.event,
            &cursor,
            start.offset,
            &source.stamp,
            version,
            ends,
            deadline,
        )?;
        let body = live_body_delivery(root, channel, &pieces, deadline);
        (source.is_current(&start.source) && binding.is_current()).then_some(Proof::Delivery {
            source,
            binding,
            body,
            window,
            candidate,
        })
    }
}
