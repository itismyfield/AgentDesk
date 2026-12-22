//! The origins of inputs the owner removes unrun, and the terminal receipts it owes for them until
//! the database holds them; a reader outside the actor finds an origin still in a queue file.
use super::super::compat::{SnapshotRead, inspect};
use super::super::v2_types::{AdmissionBind, BindAt, InputAttempt, OwedDrop, SnapshotV2};
use super::Owner;
use crate::db::turns::TerminalOutcome;
use crate::services::agents::origin_metadata::metadata_receipt_origins;

/// Wall-clock milliseconds, the instant a removal owes its receipt at.
pub(super) fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

pub(super) fn origins_of(bind: &AdmissionBind) -> impl Iterator<Item = String> {
    let metadata = bind
        .context
        .as_ref()
        .and_then(|context| context.execution.as_ref())
        .and_then(|execution| execution.get("metadata"));
    metadata_receipt_origins(metadata)
}

impl SnapshotV2 {
    /// Owes a receipt for each queued item at `removed` that carries an origin; runs before the
    /// removal in the same snapshot, so the commit that removes it also owes it.
    pub(super) fn owe_queued(
        &mut self,
        removed: impl IntoIterator<Item = usize>,
        outcome: TerminalOutcome,
        at_ms: u64,
    ) {
        for index in removed {
            let Some(message_id) = self.items.get(index).map(|item| item.message_id) else {
                continue;
            };
            let origins = self.queued_binds(index).flat_map(origins_of).collect();
            self.owe(message_id, origins, outcome, at_ms);
        }
    }

    /// Owes a receipt for a retained input through the binds its attempt carries.
    pub(super) fn owe_attempt(
        &mut self,
        input: &InputAttempt,
        outcome: TerminalOutcome,
        at_ms: u64,
    ) {
        let Some(attempt) = &input.attempt else {
            return;
        };
        let origins = (self.admission_binds.iter())
            .filter(|b| matches!(&b.at, BindAt::Attempt { attempt: a, .. } if a == attempt))
            .flat_map(origins_of)
            .collect();
        self.owe(input.original.message_id, origins, outcome, at_ms);
    }

    pub(super) fn owe(
        &mut self,
        message_id: u64,
        origins: Vec<String>,
        outcome: TerminalOutcome,
        at: u64,
    ) {
        let owed = (self.owed_drop_receipts.iter()).any(|o| o.message_id == message_id);
        if origins.is_empty() || owed {
            return;
        }
        self.owed_drop_receipts.push(OwedDrop {
            message_id,
            origins,
            outcome,
            at_ms: at,
        });
    }
}

impl Owner {
    /// The owed receipts as committed; reading leaves them owed.
    pub fn owed_drops(&self) -> Vec<OwedDrop> {
        self.snapshot.owed_drop_receipts.clone()
    }

    /// Removes exactly the owed receipts the database now holds.
    pub fn ack_owed_drops(&mut self, done: &[OwedDrop]) -> Result<(), String> {
        let mut next = self.snapshot.clone();
        next.owed_drop_receipts.retain(|owed| !done.contains(owed));
        if next.owed_drop_receipts.len() == self.snapshot.owed_drop_receipts.len() {
            return Ok(());
        }
        self.commit(next)
    }
}

/// Where a queue file still holds an origin: admitted and waiting, or removed with its receipt owed.
#[derive(Debug, PartialEq, Eq)]
pub enum Waiting {
    Accepted,
    Owed(OwedDrop),
}

/// Reads `channel`'s queue file under every token of `provider`, the empty one included, without
/// its owner; an unreadable file is an error, never an absent origin.
pub fn waiting_origin(
    provider: &str,
    channel: u64,
    origin: &str,
) -> Result<Option<Waiting>, String> {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root();
    let Some(dir) = root.map(|root| root.join(provider)) else {
        return Ok(None);
    };
    let tokens = match std::fs::read_dir(&dir) {
        Ok(tokens) => tokens,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("read {}: {error}", dir.display())),
    };
    // An empty token hash keeps its file directly under the provider directory.
    let name = format!("{channel}.json");
    let dirs = tokens
        .map(|token| token.map(|token| token.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| format!("read {}: {error}", dir.display()))?
        .into_iter()
        .filter(|path| path.is_dir());
    let marker = format!("{channel}.dispatch");
    let item_names = |item: &super::super::PendingQueueItem| {
        item.source_message_queued_generations
            .iter()
            .any(|source| source.origin_id.as_deref() == Some(origin))
    };
    for namespace in std::iter::once(dir).chain(dirs) {
        let path = namespace.join(&name);
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => Some(raw),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("read {}: {error}", path.display())),
        };
        let names = |origins: &[String]| origins.iter().any(|o| o == origin);
        let owed = |drops: &[OwedDrop]| drops.iter().find(|owed| names(&owed.origins)).cloned();
        let snapshot = match raw.as_deref().map(inspect).transpose()? {
            Some(SnapshotRead::ReadOnlyV2(snapshot)) => snapshot,
            legacy => {
                if let Some(SnapshotRead::Legacy(items, meta)) = legacy {
                    if let Some(owed) = meta
                        .as_ref()
                        .and_then(|meta| owed(&meta.owed_drop_receipts))
                    {
                        return Ok(Some(Waiting::Owed(owed)));
                    }
                    let head = meta.as_ref().and_then(|m| m.head_injection.as_ref());
                    if items
                        .iter()
                        .chain(head.map(|h| &h.original))
                        .any(item_names)
                    {
                        return Ok(Some(Waiting::Accepted));
                    }
                }
                if provider == "antigravity" {
                    let path = namespace.join(&marker);
                    match std::fs::read_to_string(&path) {
                        Ok(raw) => {
                            let item = serde_json::from_str(&raw)
                                .map_err(|error| format!("parse {}: {error}", path.display()))?;
                            if item_names(&item) {
                                return Ok(Some(Waiting::Accepted));
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(format!("read {}: {error}", path.display())),
                    }
                }
                continue;
            }
        };
        if let Some(owed) = owed(&snapshot.owed_drop_receipts) {
            return Ok(Some(Waiting::Owed(owed)));
        }
        let waits = snapshot.binds().any(|b| {
            let live = match b.at {
                BindAt::Queued { .. } => true,
                BindAt::Slot { .. } => false,
                BindAt::Settled { .. } => false,
                BindAt::Opaque => !snapshot.closes_opaque_bind(&b.receipt),
                BindAt::Attempt { .. } => true,
            };
            live && origins_of(b).any(|id| id == origin)
        });
        if waits {
            return Ok(Some(Waiting::Accepted));
        }
    }
    Ok(None)
}
