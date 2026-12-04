//! Splits a unit's payload exactly as Legacy does before posting and digests the pieces.

use sha2::{Digest, Sha256};

use super::identity::{THINKING_LABEL, UnitContent};
use super::{IDENTITY_VERSION, PieceDigest, THINKING_FENCE_REPAIR_VERSION, THINKING_LABEL_VERSION};
use crate::domain::message_split::{
    DISCORD_MSG_LIMIT, discord_message_units, split_for_shadow, split_for_shadow_with_prefix_budget,
};

/// A planned unit: the pieces O would post, or why it posts nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitPlan {
    Pieces(Vec<PieceDigest>),
    Excluded(&'static str),
}

/// Plans one unit; `Err` carries the reason the unit must stay schema-blocked.
pub fn plan(content: &UnitContent) -> Result<UnitPlan, String> {
    plan_with_version(content, IDENTITY_VERSION)
}

pub(crate) fn plan_with_version(
    content: &UnitContent,
    identity_version: u32,
) -> Result<UnitPlan, String> {
    if let UnitContent::Excluded(reason) = content {
        return Ok(UnitPlan::Excluded(reason));
    }
    let (pieces, _) = split_payload(content, identity_version);
    if pieces.is_empty() {
        return Ok(UnitPlan::Excluded("empty_payload"));
    }
    digest_pieces(pieces).map(UnitPlan::Pieces)
}

pub(crate) fn split_payload(
    content: &UnitContent,
    identity_version: u32,
) -> (Vec<(String, usize)>, bool) {
    match content {
        UnitContent::Payload(text) => (split_for_shadow(text.trim()), false),
        UnitContent::Thinking(text) => split_thinking(text, identity_version),
        UnitContent::Excluded(_) => (Vec::new(), false),
    }
}

/// The pieces and whether the first carries the display label under these identity rules.
pub fn split_thinking(text: &str, identity_version: u32) -> (Vec<(String, usize)>, bool) {
    let text = text.trim();
    let mut pieces = split_for_shadow(text);
    if identity_version < THINKING_LABEL_VERSION {
        return (pieces, false);
    }
    let label_units = discord_message_units(THINKING_LABEL);
    if pieces
        .first()
        .is_some_and(|(_, units)| units + label_units > DISCORD_MSG_LIMIT)
    {
        if identity_version < THINKING_FENCE_REPAIR_VERSION {
            return (pieces, false);
        }
        let repaired = split_for_shadow_with_prefix_budget(text, label_units);
        if repaired.ends_with(pieces.get(2..).unwrap_or_default()) {
            pieces = repaired;
        } else {
            // Split the first legacy piece in place if reflow shifts later boundaries.
            let first = split_for_shadow_with_prefix_budget(&pieces[0].0, label_units);
            pieces.splice(..1, first);
        }
    }
    let Some((first, units)) = pieces.first_mut() else {
        return (pieces, false);
    };
    first.insert_str(0, THINKING_LABEL);
    *units += label_units;
    (pieces, true)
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
