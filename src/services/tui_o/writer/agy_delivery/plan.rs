use std::ops::Range;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::domain::message_split::split_with_source_ranges;
use crate::services::cluster::intake_router_hook::owner_record::output::{Artifact, Origin};
use crate::services::tui_o::store::agy_delivery::{Hash, PlanStamp, TurnKey};

/// Terminal output after the spool reader verifies custody and the committed prefix.
pub(crate) struct Seal {
    pub key: TurnKey,
    pub last_seq: u64,
    pub terminal: Terminal,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Terminal {
    Done {
        conversation: Uuid,
        body: String,
        sha256: Hash,
        split_version: u32,
    },
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recorded {
    pub terminal: Terminal,
    pub output_origin: Option<Origin>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub key: TurnKey,
    pub last_seq: u64,
    pub fingerprint: Hash,
    legacy_fingerprint: Hash,
    recorded: Recorded,
    pub body: Vec<Piece>,
    pub footer: Piece,
}

/// The footer after a completed body; it reports progress, not the reply.
pub const DONE_FOOTER: &str = "-# 완료";

#[derive(Debug, PartialEq, Eq)]
pub struct Piece {
    pub source: Range<usize>,
    pub payload: String,
    pub correlation: String,
    pub payload_hash: Hash,
    pub output_origin: Option<Artifact>,
}

impl Plan {
    pub(crate) fn stamp(&self) -> PlanStamp<'_> {
        PlanStamp {
            key: self.key,
            fingerprint: self.fingerprint,
            legacy_fingerprint: self.legacy_fingerprint,
            recorded: &self.recorded,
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
                Piece::new(key, range, payload, output_origin)
            })
            .collect();
        let footer = Piece::new(
            identity.clone().chain_update(b"footer"),
            0..0,
            footer.into(),
            output_origin,
        );

        let mut fingerprint = Sha256::new();
        fingerprint.update(terminal);
        for piece in body.iter().chain(std::iter::once(&footer)) {
            fingerprint.update((piece.source.end as u64).to_be_bytes());
            fingerprint.update(piece.payload_hash);
        }
        let legacy_fingerprint: Hash = fingerprint.finalize().into();
        identity.update(b"journal-v3");
        identity.update(legacy_fingerprint);
        identity.update(serde_json::to_vec(&output_origin).map_err(|_| "invalid agy origin")?);
        Ok(Self {
            key: seal.key,
            last_seq: seal.last_seq,
            fingerprint: identity.finalize().into(),
            legacy_fingerprint,
            recorded: Recorded {
                terminal: seal.terminal,
                output_origin: output_origin.cloned(),
            },
            body,
            footer,
        })
    }
}

impl Piece {
    fn new(key: Sha256, source: Range<usize>, payload: String, origin: Option<&Origin>) -> Self {
        let key = format!("{:x}", key.finalize());
        Self {
            source,
            payload_hash: hash(&payload),
            output_origin: origin.map(|origin| origin.seal(&payload)),
            payload,
            correlation: format!("agy:{}", &key[..32]),
        }
    }
}

pub fn hash(text: &str) -> Hash {
    Sha256::digest(text.as_bytes()).into()
}
