pub use super::o_piece_delivery::PieceKey;
use super::o_piece_delivery::{kind_name, provider_name};
pub use crate::services::tui_o::payload::payload_sha256;
use crate::services::tui_o::shadow::UnitKey;
use crate::services::tui_o::store::ledger::PieceRecord;

pub const IDENTITY_VERSION: i32 = 1;
pub const SPLIT_VERSION: i32 = 1;

pub fn piece_of(record: &PieceRecord) -> Option<PieceKey> {
    if !record.has_nonblank_payload() {
        return None;
    }
    PieceKey::new(record.unit_key.clone(), record.piece_index)
}

pub fn marker(key: &PieceKey) -> String {
    marker_for(key.unit(), key.piece_index())
}

pub(crate) fn marker_for(unit: &UnitKey, index: u32) -> String {
    let (provider, kind) = (provider_name(unit.provider), kind_name(unit.kind));
    format!(
        "o:{}:{provider}:{kind}:{}#{index}",
        unit.channel_id, unit.native_key
    )
}
