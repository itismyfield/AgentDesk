use std::collections::{HashMap, HashSet};

use crate::domain::ids::ChannelId;
use poise::serenity_prelude::Message;

use crate::db::turns;
use crate::domain::provider::ProviderKind;
use crate::services::discord::ChannelMailboxSnapshot;
use crate::services::discord::outbound::completed_turn_ledger::{self, CompletedTurnLedger};
use crate::services::discord::recovery_known_ids::RecoveryKnownIdArm;
use crate::services::tui_input::input_key::is_discord_key;

pub(super) async fn shared_delivered_ids(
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
    match turns::delivered_discord_turn_ids(pool, &keys).await {
        Ok(completed) => Some(
            completed
                .iter()
                .filter_map(|key| ids.get(key).copied())
                .collect(),
        ),
        Err(error) => {
            tracing::warn!(%phase, %channel, %error, "catch-up: shared delivery unread; preserving checkpoint");
            None
        }
    }
}

pub(in crate::services::discord) struct ScanLedger(Option<CompletedTurnLedger>);

pub(in crate::services::discord) fn read(
    provider: &ProviderKind,
    channel: ChannelId,
) -> ScanLedger {
    ScanLedger(completed_turn_ledger::read_ledger(provider, channel.get()))
}

impl ScanLedger {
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
