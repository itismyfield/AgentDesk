//! Catch-up settlement evidence from the local delivery ledger and shared turn receipts.
//! Checkpoints and scan frontiers alone do not prove completion.

use std::collections::{HashMap, HashSet};

use poise::serenity_prelude::{ChannelId, Message};

use crate::db::turns;
use crate::services::discord::ChannelMailboxSnapshot;
use crate::services::discord::outbound::completed_turn_ledger::{self, CompletedTurnLedger};
use crate::services::discord::recovery_known_ids::RecoveryKnownIdArm;
use crate::services::provider::ProviderKind;
use crate::services::tui_input::input_key::is_discord_key;

/// Read shared receipts for this batch before accepting any of its inputs.
pub(super) async fn shared_completed_ids(
    pool: Option<&sqlx::PgPool>,
    channel: ChannelId,
    messages: &[Message],
    phase: &'static str,
) -> Option<HashSet<u64>> {
    let Some(pool) = pool else {
        return Some(HashSet::new());
    };
    let ids: HashMap<_, _> = messages
        .iter()
        .map(|message| message.id.get())
        .filter(|&id| is_discord_key(id))
        .map(|id| (turns::discord_turn_id(channel.get(), id), id))
        .collect();
    if ids.is_empty() {
        return Some(HashSet::new());
    }
    let keys: Vec<_> = ids.keys().map(String::as_str).collect();
    match turns::completed_turn_ids(pool, &keys).await {
        Ok(completed) => Some(
            completed
                .iter()
                .filter_map(|key| ids.get(key).copied())
                .collect(),
        ),
        Err(error) => {
            tracing::warn!(%phase, %channel, %error, "catch-up: shared turn completion unread; preserving checkpoint");
            None
        }
    }
}

/// One channel's completed-turn ledger, read once per scan. Absent or
/// malformed reads as `None`, which settles nothing.
pub(in crate::services::discord) struct ScanLedger(Option<CompletedTurnLedger>);

pub(in crate::services::discord) fn read(
    provider: &ProviderKind,
    channel: ChannelId,
) -> ScanLedger {
    ScanLedger(completed_turn_ledger::read_ledger(provider, channel.get()))
}

impl ScanLedger {
    /// Settled ids from this one read. After `snapshot` is read, the active episode's durable
    /// absorbed ids also join `known`/`arms` as `AbsorbedActiveTurn` (a restored actor has none).
    pub(in crate::services::discord) fn settle(
        &self,
        snapshot: &ChannelMailboxSnapshot,
        arms: &mut HashMap<u64, RecoveryKnownIdArm>,
        known: &mut HashSet<u64>,
    ) -> HashSet<u64> {
        let Some(ledger) = self.0.as_ref() else {
            return HashSet::new();
        };
        if let (Some(primary), Some(turn_nonce)) = (
            snapshot.active_user_message_id,
            snapshot.active_turn_nonce.as_deref(),
        ) {
            for absorbed in ledger.absorbed_by_episode(primary.get(), turn_nonce) {
                let arm = arms
                    .entry(absorbed)
                    .or_insert(RecoveryKnownIdArm::AbsorbedActiveTurn);
                if *arm != RecoveryKnownIdArm::ActiveTurn {
                    *arm = RecoveryKnownIdArm::AbsorbedActiveTurn;
                }
                known.insert(absorbed);
            }
        }
        ledger.settled_ids()
    }
}
