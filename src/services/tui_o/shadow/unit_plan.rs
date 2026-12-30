use sha2::{Digest, Sha256};

use super::identity::UnitContent;
use super::{IDENTITY_VERSION, PieceDigest, THINKING_FENCE_REPAIR_VERSION, THINKING_LABEL_VERSION};
use crate::domain::message_split::{
    DISCORD_MSG_LIMIT, discord_message_units, split_for_shadow, split_for_shadow_with_prefix_budget,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitPlan {
    Pieces(Vec<PieceDigest>),
    Excluded(&'static str),
}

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
        UnitContent::Payload(text)
        | UnitContent::Progress(text)
        | UnitContent::PayloadIfStarted(text) => {
            let text = text.trim();
            let pieces = if identity_version < super::BODY_NEWLINE_VERSION {
                split_for_shadow(text)
            } else {
                crate::domain::message_split::split_message(text)
                    .into_iter()
                    .map(|piece| {
                        let units = discord_message_units(&piece);
                        (piece, units)
                    })
                    .collect()
            };
            (pieces, false)
        }
        UnitContent::Thinking(text) => split_thinking(text, identity_version),
        UnitContent::Excluded(_) => (Vec::new(), false),
    }
}

pub fn split_thinking(text: &str, identity_version: u32) -> (Vec<(String, usize)>, bool) {
    let text = text.trim();
    let mut pieces = split_for_shadow(text);
    if identity_version < THINKING_LABEL_VERSION {
        return (pieces, false);
    }
    let label_units = discord_message_units(super::THINKING_LABEL);
    let Some((_, first_units)) = pieces.first() else {
        return (pieces, false);
    };
    if first_units + label_units > DISCORD_MSG_LIMIT {
        if identity_version < THINKING_FENCE_REPAIR_VERSION {
            return (pieces, false);
        }
        pieces = split_for_shadow_with_prefix_budget(text, label_units);
    }
    let Some((first, units)) = pieces.first_mut() else {
        return (pieces, false);
    };
    first.insert_str(0, super::THINKING_LABEL);
    *units += label_units;
    (pieces, true)
}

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
