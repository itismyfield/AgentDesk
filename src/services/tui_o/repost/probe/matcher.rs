use std::collections::{BTreeMap, BTreeSet};

use super::evidence::EvidenceScope;
use crate::services::tui_o::payload::{echo_text, payload_sha256};
use crate::services::tui_o::repost::identity::marker;
use crate::services::tui_o::repost::o_piece_delivery::{PieceKey, Receipt, ReceiptMethod};
use crate::services::tui_o::repost::send::{REPOST_NOTE, RepostIds, names_a_piece};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedMessage {
    pub id: u64,
    pub channel_id: u64,
    pub author_id: u64,
    pub content: String,
    pub rich_embeds: usize,
    pub notice: Option<String>,
    pub footers: Vec<String>,
    pub nonce: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttributionSnapshot {
    Known {
        receipts: BTreeMap<u64, PieceKey>,
        same_payload: Vec<PieceKey>,
    },
    Unknown(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryKind {
    OriginalRecovered,
    Reposted,
    OriginUnknown,
}

mod validated_receipt {
    use super::{Receipt, RecoveryKind};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct ValidatedReceipt {
        pub(crate) receipt: Receipt,
        pub recovery: RecoveryKind,
        pub observed_marker: Option<String>,
    }
}

pub(crate) use validated_receipt::ValidatedReceipt;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attribution {
    pub found: BTreeMap<u64, ValidatedReceipt>,
    pub(crate) recorded: BTreeSet<u64>,
    pub(crate) unattributed: BTreeSet<u64>,
    pub damaged: BTreeSet<u64>,
    pub unreadable: BTreeSet<u64>,
}

impl Attribution {
    pub(crate) fn is_clear(&self) -> bool {
        self.found.is_empty()
            && self.recorded.is_empty()
            && self.unattributed.is_empty()
            && self.damaged.is_empty()
            && self.unreadable.is_empty()
    }
}

fn carried(message: &ObservedMessage, ids: Option<&RepostIds>) -> bool {
    ids.is_some_and(|ids| message.footers.iter().any(|footer| ids.names(footer)))
}

fn noted(footer: &str) -> bool {
    let footer = footer.trim();
    footer.starts_with(REPOST_NOTE) || (!footer.is_empty() && REPOST_NOTE.starts_with(footer))
}

fn marker_claim(footer: &str, channel: u64) -> Option<bool> {
    if names_a_piece(footer) {
        return Some(true);
    }
    let at = match footer.find(" o:") {
        Some(space) => space + 1,
        None if footer.starts_with("o:") => 0,
        None => return noted(footer).then_some(false),
    };
    let rest = footer[at..].strip_prefix(&format!("o:{channel}:"));
    let readable = rest.and_then(|rest| {
        let (fields, index) = rest.rsplit_once('#')?;
        let mut fields = fields.splitn(3, ':');
        let (provider, kind, native) = (fields.next()?, fields.next()?, fields.next()?);
        let digits = !index.is_empty() && index.bytes().all(|b| b.is_ascii_digit());
        let named =
            ["claude", "codex"].contains(&provider) && ["body", "tool_result"].contains(&kind);
        (digits && named && !native.is_empty()).then_some(())
    });
    Some(readable.is_some())
}

pub fn match_observations<'m>(
    scope: &EvidenceScope,
    snapshot: &AttributionSnapshot,
    seen: impl IntoIterator<Item = &'m ObservedMessage>,
    into: &mut Attribution,
) {
    let own = marker(&scope.key);
    let ids = RepostIds::for_piece(&own);
    let nonce = ids.as_ref().map(RepostIds::nonce);
    let (receipts, rivals) = match snapshot {
        AttributionSnapshot::Known {
            receipts,
            same_payload,
        } => (Some(receipts), same_payload.as_slice()),
        AttributionSnapshot::Unknown(_) => (None, &[][..]),
    };
    let channel = scope.key.unit().channel_id;
    let unit = scope.key.unit();
    for message in seen {
        if message.channel_id != channel || message.author_id != scope.sender_id {
            continue;
        }
        match receipts.and_then(|receipts| receipts.get(&message.id)) {
            Some(key) if *key == scope.key => {
                into.recorded.insert(message.id);
                continue;
            }
            Some(_) => continue,
            None => {}
        }
        let content = echo_text(&message.content);
        let exact = !content.is_empty() && payload_sha256(content) == scope.echo_sha256;
        let own_nonce = message.nonce.is_some() && message.nonce.as_deref() == nonce;
        let decorated = own_nonce
            && exact
            && message.rich_embeds == 1
            && message.notice.as_deref() == Some("답변 확인")
            && unit.kind == crate::services::tui_o::shadow::UnitKind::Body
            && (unit.native_key.ends_with("#terminal_error")
                || unit.native_key.ends_with("#safety_classifier"));
        let found = |method, recovery, slot| ValidatedReceipt {
            receipt: Receipt {
                key: scope.key.clone(),
                message_id: message.id,
                author_id: message.author_id,
                slot,
                method,
            },
            recovery,
            observed_marker: (method == ReceiptMethod::Marker).then(|| own.clone()),
        };
        let attributed = if carried(message, ids.as_ref()) {
            Some(found(ReceiptMethod::Marker, RecoveryKind::Reposted, None))
        } else if (message.rich_embeds > 0 && !decorated) || !message.footers.is_empty() {
            let elsewhere = rivals
                .iter()
                .any(|rival| carried(message, RepostIds::for_piece(&marker(rival)).as_ref()));
            let unreadable = message
                .footers
                .iter()
                .any(|footer| marker_claim(footer, channel) == Some(false));
            if (exact || own_nonce) && !elsewhere {
                into.damaged.insert(message.id);
            } else if unreadable && !elsewhere {
                into.unreadable.insert(message.id);
            }
            None
        } else if message.nonce.is_some() {
            let (recovery, slot) = if scope.additional_sent() {
                (RecoveryKind::OriginUnknown, None)
            } else {
                (RecoveryKind::OriginalRecovered, Some(0))
            };
            let rival_nonce = rivals.iter().any(|rival| {
                let theirs = RepostIds::for_piece(&marker(rival));
                theirs.is_some_and(|ids| message.nonce.as_deref() == Some(ids.nonce()))
            });
            if exact && !own_nonce && !rival_nonce {
                into.unattributed.insert(message.id);
            }
            own_nonce.then(|| found(ReceiptMethod::Nonce, recovery, slot))
        } else if exact && receipts.is_some() && rivals.is_empty() {
            Some(found(
                ReceiptMethod::ExactMatch,
                RecoveryKind::OriginUnknown,
                None,
            ))
        } else {
            if exact {
                into.unattributed.insert(message.id);
            }
            None
        };
        if let Some(receipt) = attributed {
            into.found.entry(message.id).or_insert(receipt);
        }
    }
}
