//! The origins of inputs the owner removes unrun, and the terminal receipts it owes for them until
//! the database holds them; a reader outside the actor finds an origin still in a queue file.
use super::super::compat::{SnapshotRead, inspect};
use super::super::v2_types::{AdmissionBind, BindAt, InputAttempt, OwedDrop, SnapshotV2};
use super::Owner;
use crate::db::turns::TerminalOutcome;
#[cfg(unix)]
use crate::domain::agent_handoff::InterruptPolicy;
use crate::services::agents::origin_metadata::metadata_receipt_origins;

/// Wall-clock milliseconds, the instant a removal owes its receipt at.
pub(super) fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn origins_of(bind: &AdmissionBind) -> impl Iterator<Item = String> {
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
        self.owe_queued_with_reason(removed, outcome, at_ms, None);
    }

    pub(super) fn owe_queued_with_reason(
        &mut self,
        removed: impl IntoIterator<Item = usize>,
        outcome: TerminalOutcome,
        at_ms: u64,
        retained_reason: Option<&str>,
    ) {
        for index in removed {
            let Some(message_id) = self.items.get(index).map(|item| item.message_id) else {
                continue;
            };
            let origins = self.queued_binds(index).flat_map(origins_of).collect();
            self.owe(message_id, origins, outcome, at_ms, retained_reason);
        }
    }

    /// Owes a receipt for a retained input through the binds its attempt carries.
    pub(super) fn owe_attempt(
        &mut self,
        input: &InputAttempt,
        outcome: TerminalOutcome,
        at_ms: u64,
    ) {
        self.owe_attempt_with_reason(input, outcome, at_ms, None);
    }

    pub(super) fn owe_attempt_with_reason(
        &mut self,
        input: &InputAttempt,
        outcome: TerminalOutcome,
        at_ms: u64,
        retained_reason: Option<&str>,
    ) {
        let Some(attempt) = &input.attempt else {
            return;
        };
        let origins = (self.admission_binds.iter())
            .filter(|b| matches!(&b.at, BindAt::Attempt { attempt: a, .. } if a == attempt))
            .flat_map(origins_of)
            .collect();
        let message_id = input.original.message_id;
        self.owe(message_id, origins, outcome, at_ms, retained_reason);
    }

    pub(super) fn owe(
        &mut self,
        message_id: u64,
        origins: Vec<String>,
        outcome: TerminalOutcome,
        at: u64,
        retained_reason: Option<&str>,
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
            retained_reason: retained_reason.map(str::to_owned),
        });
    }
}

impl Owner {
    pub fn message_of(&self, origin: &str, skip: usize) -> Option<u64> {
        let snapshot = &self.snapshot;
        let named = |bind: &AdmissionBind| origins_of(bind).any(|id| id == origin);
        (skip..snapshot.items.len())
            .find(|at| snapshot.queued_binds(*at).any(named))
            .map(|at| snapshot.items[at].message_id)
            .or_else(|| {
                let mut binds = snapshot.admission_binds.iter().filter(|bind| named(bind));
                binds.find_map(|bind| {
                    let BindAt::Attempt { identity, attempt } = &bind.at else {
                        return None;
                    };
                    let mut retained = snapshot.retained_inputs.iter();
                    let entry =
                        retained.find(|entry| entry.input.attempt.as_ref() == Some(attempt))?;
                    entry.input.member_named(identity)
                })
            })
    }

    #[cfg(unix)]
    pub fn front_waits_for_turn(&self) -> bool {
        self.snapshot.queued_binds(0).any(|bind| {
            let context = bind.context.as_ref().and_then(|c| c.execution.as_ref());
            InterruptPolicy::waits_for_turn(context.and_then(|kept| kept.get("metadata")))
        })
    }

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
    Running { message_id: u64 },
    Owed(OwedDrop),
}

/// Reads `channel`'s queue file under every token of `provider`, the empty one included, without
/// its owner; an unreadable file is an error, never an absent origin.
pub fn waiting_origin(
    provider: &str,
    channel: u64,
    origin: &str,
) -> Result<Option<Waiting>, String> {
    for path in kept_files(provider, channel)? {
        let Some(kept) = read_kept(&path)? else {
            continue;
        };
        let snapshot = match kept {
            SnapshotRead::ReadOnlyV2(snapshot) => snapshot,
            SnapshotRead::Legacy(items, meta) => {
                let head = meta.as_ref().and_then(|m| m.head_injection.as_ref());
                if items.iter().chain(head.map(|h| &h.original)).any(|item| {
                    item.source_message_queued_generations
                        .iter()
                        .any(|source| source.origin_id.as_deref() == Some(origin))
                }) {
                    return Ok(Some(Waiting::Accepted));
                }
                continue;
            }
        };
        let names = |origins: &[String]| origins.iter().any(|o| o == origin);
        let mut owed = snapshot.owed_drop_receipts.iter();
        if let Some(owed) = owed.find(|owed| names(&owed.origins)) {
            return Ok(Some(Waiting::Owed(owed.clone())));
        }
        let sent = snapshot.binds().find_map(|bind| match &bind.at {
            BindAt::Attempt { attempt, .. } if origins_of(bind).any(|id| id == origin) => {
                snapshot.sent_message(attempt)
            }
            _ => None,
        });
        if let Some(message_id) = sent {
            return Ok(Some(Waiting::Running { message_id }));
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

fn kept_files(provider: &str, channel: u64) -> Result<Vec<std::path::PathBuf>, String> {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root();
    let Some(dir) = root.map(|root| root.join(provider)) else {
        return Ok(Vec::new());
    };
    let tokens = match std::fs::read_dir(&dir) {
        Ok(tokens) => tokens,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("read {}: {error}", dir.display())),
    };
    let name = format!("{channel}.json");
    let dirs = tokens
        .map(|token| token.map(|token| token.path()))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| format!("read {}: {error}", dir.display()))?
        .into_iter()
        .filter(|path| path.is_dir());
    Ok(std::iter::once(dir.join(&name))
        .chain(dirs.map(|token| token.join(&name)))
        .collect())
}

fn read_kept(path: &std::path::Path) -> Result<Option<SnapshotRead>, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => inspect(&raw).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("read {}: {error}", path.display())),
    }
}

pub fn live_origins(provider: &str, channel: u64) -> Result<Vec<(u64, String)>, String> {
    let mut found = Vec::new();
    for path in kept_files(provider, channel)? {
        match read_kept(&path)? {
            Some(SnapshotRead::ReadOnlyV2(snapshot)) => {
                for (at, item) in snapshot.items.iter().enumerate() {
                    let origins = snapshot.queued_binds(at).flat_map(origins_of);
                    found.extend(origins.map(|origin| (item.message_id, origin)));
                }
                for bind in &snapshot.admission_binds {
                    let BindAt::Attempt { attempt, .. } = &bind.at else {
                        continue;
                    };
                    let head = (snapshot.head_injection.iter())
                        .find(|head| head.attempt.as_ref() == Some(attempt))
                        .map(|head| head.original.message_id);
                    if let Some(message) = head.or_else(|| snapshot.sent_message(attempt)) {
                        found.extend(origins_of(bind).map(|origin| (message, origin)));
                    }
                }
            }
            Some(SnapshotRead::Legacy(items, meta)) => {
                let head = meta.as_ref().and_then(|meta| meta.head_injection.as_ref());
                for item in items.iter().chain(head.map(|head| &head.original)) {
                    let sources = item.source_message_queued_generations.iter();
                    let origins = sources.filter_map(|source| source.origin_id.clone());
                    found.extend(origins.map(|origin| (item.message_id, origin)));
                }
            }
            None => {}
        }
    }
    Ok(found)
}
