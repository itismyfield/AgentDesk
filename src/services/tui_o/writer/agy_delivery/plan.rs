use std::ops::Range;

use sha2::{Digest, Sha256};

use crate::domain::message_split::split_with_source_ranges;
use crate::services::cluster::intake_router_hook::owner_record::output::{Artifact, Origin};
pub(crate) use crate::services::tui_o::store::agy_delivery::Terminal;
use crate::services::tui_o::store::agy_delivery::{Hash, PlanStamp, Recorded, TurnKey};

/// Terminal output after the spool reader verifies custody and the committed prefix.
pub(crate) struct Seal {
    pub key: TurnKey,
    pub last_seq: u64,
    pub terminal: Terminal,
}

pub struct Plan {
    recorded: Recorded,
    pub key: TurnKey,
    pub last_seq: u64,
    pub fingerprint: Hash,
    v1_fingerprint: Hash,
    pub body: Vec<Piece>,
    pub footer: Piece,
}

/// The footer after a completed body; it reports progress, not the reply.
pub const DONE_FOOTER: &str = "-# 완료";

pub struct Piece {
    pub source: Range<usize>,
    pub payload: String,
    pub correlation: String,
    pub payload_hash: Hash,
    pub output_origin: Option<Artifact>,
}

impl Plan {
    pub(super) fn stamp(&self) -> PlanStamp {
        PlanStamp {
            recorded: self.recorded.clone(),
            key: self.key,
            fingerprint: self.fingerprint,
            v1_fingerprint: self.v1_fingerprint,
            last_seq: self.last_seq,
            pieces: self.body.len(),
        }
    }

    /// `output_origin` comes from the turn's original admission, including on replay.
    pub(crate) fn derive(seal: Seal, output_origin: Option<&Origin>) -> Result<Self, &'static str> {
        if seal.key.nonce.is_nil() || seal.last_seq == 0 {
            return Err("invalid agy seal identity");
        }
        let mut fingerprint = Sha256::new();
        fingerprint.update(seal.last_seq.to_be_bytes());
        let (body, footer) = match &seal.terminal {
            Terminal::Done {
                conversation,
                body,
                sha256,
                split_version: 1,
            } if !conversation.is_nil() && !body.trim().is_empty() && hash(body) == *sha256 => {
                fingerprint.update([1]);
                fingerprint.update(conversation.as_bytes());
                fingerprint.update(sha256);
                (split_with_source_ranges(body), DONE_FOOTER)
            }
            Terminal::Done { .. } => return Err("invalid or unsupported agy Done"),
            Terminal::Failed => (Vec::new(), "-# Antigravity 실행 실패"),
        };
        let mut identity = Sha256::new();
        identity.update(b"agy-delivery-v1");
        identity.update(seal.key.destination.get().to_be_bytes());
        identity.update(seal.key.id.get().to_be_bytes());
        identity.update(seal.key.nonce.as_bytes());

        let terminal: Hash = fingerprint.finalize().into();
        identity.update(terminal);
        let body: Vec<_> = body
            .into_iter()
            .enumerate()
            .map(|(index, (payload, range))| {
                let mut key = identity.clone();
                key.update((index as u64).to_be_bytes());
                Piece::new(key, range, payload, output_origin, seal.key)
            })
            .collect();
        identity.update(b"footer");
        let footer = Piece::new(identity, 0..0, footer.into(), output_origin, seal.key);

        let mut fingerprint = Sha256::new();
        fingerprint.update(terminal);
        for piece in body.iter().chain(std::iter::once(&footer)) {
            fingerprint.update((piece.source.end as u64).to_be_bytes());
            fingerprint.update(piece.payload_hash);
        }
        let v1_fingerprint = fingerprint.clone().finalize().into();
        let recorded = Recorded {
            terminal: seal.terminal,
            origin: output_origin.cloned(),
        };
        fingerprint.update(seal.key.destination.get().to_be_bytes());
        fingerprint.update(seal.key.id.get().to_be_bytes());
        fingerprint.update(seal.key.nonce.as_bytes());
        fingerprint.update(serde_json::to_vec(&recorded.origin).map_err(|_| "invalid agy origin")?);
        Ok(Self {
            recorded,
            key: seal.key,
            last_seq: seal.last_seq,
            fingerprint: fingerprint.finalize().into(),
            v1_fingerprint,
            body,
            footer,
        })
    }
}

impl Piece {
    fn new(
        key: Sha256,
        source: Range<usize>,
        payload: String,
        origin: Option<&Origin>,
        turn: TurnKey,
    ) -> Self {
        let key = format!("{:x}", key.finalize());
        Self {
            source,
            payload_hash: hash(&payload),
            output_origin: origin.map(|origin| origin.seal_recorded(&payload, turn.id)),
            payload,
            correlation: format!("agy:{}", &key[..32]),
        }
    }
}

pub fn hash(text: &str) -> Hash {
    Sha256::digest(text.as_bytes()).into()
}
