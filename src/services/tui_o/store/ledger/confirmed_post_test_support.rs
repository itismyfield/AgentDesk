use super::*;

/// The message a durable confirmation of the latest attempt of `piece` names for `bot_id`.
pub fn confirmed_post(
    root: &Path,
    channel: u64,
    piece: &(UnitKey, u32),
    bot_id: u64,
) -> Option<u64> {
    let store = crate::services::tui_o::store::OStore::existing(root)?;
    let ledger = std::fs::read(store.channel_dir(channel).join("ledger.jsonl")).ok()?;
    let mut prepared = None;
    let mut posted = None;
    let mut confirmed = None;
    for line in ledger
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let seen = match serde_json::from_slice::<LedgerLine>(line).ok()?.entry {
            LedgerEntry::Prepared {
                serial,
                unit_key,
                piece_index,
                payload,
                ..
            } if (&unit_key, piece_index) == (&piece.0, piece.1) => {
                prepared = Some((serial, hex::encode(Sha256::digest(payload.as_bytes()))));
                (posted, confirmed) = (None, None);
                None
            }
            LedgerEntry::Posted {
                serial,
                msg_id,
                confirmation,
                ..
            } if prepared.as_ref().is_some_and(|(open, _)| *open == serial) => {
                posted = Some(msg_id);
                confirmation
            }
            LedgerEntry::ThoughtTranslation { seen, .. } => Some(seen),
            _ => None,
        };
        if let (Some(seen), Some((serial, sha)), Some(msg_id)) = (seen, &prepared, posted)
            && *seen
                == (PostConfirmation {
                    version: 1,
                    serial: *serial,
                    unit_key: piece.0.clone(),
                    piece_index: piece.1,
                    msg_id,
                    bot_id,
                    payload_sha256: sha.clone(),
                })
        {
            confirmed = posted;
        }
    }
    confirmed
}
