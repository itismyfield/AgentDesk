//! Splits a unit's payload exactly as Legacy does before posting and digests the pieces.

use sha2::{Digest, Sha256};

use super::PieceDigest;
use super::identity::{THINKING_LABEL, UnitContent};
use crate::domain::message_split::{DISCORD_MSG_LIMIT, split_for_shadow};

/// A planned unit: the pieces O would post, or why it posts nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitPlan {
    Pieces(Vec<PieceDigest>),
    Excluded(&'static str),
}

/// Plans one unit; `Err` carries the reason the unit must stay schema-blocked.
pub fn plan(content: &UnitContent) -> Result<UnitPlan, String> {
    if let UnitContent::Excluded(reason) = content {
        return Ok(UnitPlan::Excluded(reason));
    }
    let (pieces, _) = split_payload(content);
    if pieces.is_empty() {
        return Ok(UnitPlan::Excluded("empty_payload"));
    }
    digest_pieces(pieces).map(UnitPlan::Pieces)
}

pub(crate) fn split_payload(content: &UnitContent) -> (Vec<(String, usize)>, bool) {
    let (UnitContent::Payload(text) | UnitContent::Thinking(text)) = content else {
        return (Vec::new(), false);
    };
    let mut pieces = split_for_shadow(text.trim());
    let label_units = THINKING_LABEL.encode_utf16().count();
    if matches!(content, UnitContent::Thinking(_))
        && let Some((first, units)) = pieces.first_mut()
        && *units + label_units <= DISCORD_MSG_LIMIT
    {
        first.insert_str(0, THINKING_LABEL);
        *units += label_units;
        return (pieces, true);
    }
    (pieces, false)
}

/// Digests split pieces; a piece over the Discord unit limit blocks the whole unit.
pub fn digest_pieces(pieces: Vec<(String, usize)>) -> Result<Vec<PieceDigest>, String> {
    let digest = |(index, (piece, units)): (usize, (String, usize))| {
        if units > DISCORD_MSG_LIMIT {
            return Err(format!("split piece {index} has {units} UTF-16 units"));
        }
        Ok(PieceDigest {
            index: u32::try_from(index).unwrap_or(u32::MAX),
            units: u32::try_from(units).unwrap_or(u32::MAX),
            sha256: hex::encode(Sha256::digest(piece.as_bytes())),
        })
    };
    pieces.into_iter().enumerate().map(digest).collect()
}
