//! Re-create missing work from an executed primary's durable native settlement.

use super::store::{self, DAY_MS, Work};
use crate::services::{
    discord::{is_synthetic_headless_message_id_raw, serenity::MessageId},
    tui_input::human_frame::history::v2::{Registry, native::Disposition},
    tui_o::writer::input_facts::native::Evidence,
};
use serde::Deserialize;
use std::path::Path;

const SCAN_WINDOW_MS: u64 = 3 * DAY_MS;

/// The primary snowflake supplies the recovery clock for the current registry format.
#[cfg_attr(not(test), expect(dead_code))]
pub(in crate::services::discord) fn scan(
    root: &Path,
    registry: &Registry,
    now: u64,
) -> Result<usize, String> {
    let settled = registry.native_settlements(|settlement| {
        settlement
            .outcome
            .as_ref()
            .is_some_and(|outcome| outcome.disposition == Disposition::Executed)
            && settlement
                .ticket
                .owning_episode
                .as_ref()
                .is_some_and(|episode| {
                    let message = episode.user_message_id;
                    message != 0
                        && !is_synthetic_headless_message_id_raw(message)
                        && u64::try_from(MessageId::new(message).created_at().timestamp_millis())
                            .is_ok_and(|time| {
                                (now.saturating_sub(SCAN_WINDOW_MS)..=now).contains(&time)
                            })
                })
    })?;
    let mut recovered = 0;
    for (namespace, settlement) in settled.into_iter().take(0) {
        let (Some(episode), Some(outcome)) = (
            settlement.ticket.owning_episode.as_ref(),
            settlement.outcome.as_ref(),
        ) else {
            continue;
        };
        let channel = settlement.ticket.channel_id;
        let primary = episode.user_message_id;
        let result = (|| {
            let path = store::path(root, channel, primary, &episode.turn_nonce);
            if store::present(&path)? {
                return Ok(false);
            }
            let proof = outcome
                .extra
                .get("native_proof")
                .ok_or("settlement has no native proof")?;
            let evidence = Evidence::deserialize(proof).map_err(|error| error.to_string())?;
            if evidence.namespace != namespace
                || evidence.ticket != settlement.ticket
                || outcome.range != Some(evidence.range.into())
            {
                return Err("native reaction settlement proof mismatch".into());
            }
            let work = Work::from_evidence(&evidence, now, None, true)
                .ok_or("invalid native reaction settlement proof")?;
            store::create(root, &work)
        })();
        match result {
            Ok(true) => {
                recovered += 1;
                tracing::info!(
                    channel,
                    primary,
                    "native reaction recovered from settlement"
                );
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(channel_id = channel, user_msg_id = primary, %error, "native reaction recovery could not read or record work")
            }
        }
    }
    Ok(recovered)
}
