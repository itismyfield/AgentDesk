//! The origins of inputs the owner removes unrun, and the terminal receipts it owes for them until
//! the database holds them; a reader outside the actor finds an origin still in a queue file.
use super::super::compat::SnapshotRead;
use super::super::v2_types::{AdmissionBind, BindAt, InputAttempt, OwedDrop, SnapshotV2};
use super::Owner;
use super::file;
use crate::db::turns::TerminalOutcome;
use std::path::PathBuf;

/// Wall-clock milliseconds, the instant a removal owes its receipt at.
pub(super) fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

/// The origin an HTTP start or delivery was admitted under, read from its kept provenance.
fn origin_of(bind: &AdmissionBind) -> Option<String> {
    let execution = bind.context.as_ref()?.execution.as_ref()?;
    let origin = execution
        .pointer("/metadata/human_input/origin_id")?
        .as_str()?;
    let origin = origin.trim();
    (!origin.is_empty()).then(|| origin.to_string())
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
            let origins = (self.admission_binds.iter())
                .filter(|b| matches!(b.at, BindAt::Queued { index: at, .. } if at == index))
                .filter_map(origin_of)
                .collect();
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
            .filter_map(origin_of)
            .collect();
        self.owe(input.original.message_id, origins, outcome, at_ms);
    }

    fn owe(&mut self, message_id: u64, origins: Vec<String>, outcome: TerminalOutcome, at: u64) {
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

/// Read-only fallback for a channel without its mailbox.
pub fn waiting_origin(
    provider: &str,
    channel: u64,
    origin: &str,
) -> Result<Option<Waiting>, String> {
    let mut unavailable = None;
    for (path, namespace) in queue_paths(provider, channel)? {
        match waiting_on_disk(&path, &namespace, origin) {
            Ok(Some(found)) => return Ok(Some(found)),
            Ok(None) => {}
            Err(error) => unavailable = Some(error),
        }
    }
    unavailable.map_or(Ok(None), Err)
}

pub(super) fn queue_paths(provider: &str, channel: u64) -> Result<Vec<(PathBuf, String)>, String> {
    let root = crate::services::discord::runtime_store::discord_pending_queue_root()
        .ok_or("pending queue root unavailable")?;
    if channel == 0
        || provider.is_empty()
        || provider.contains(['/', '\\'])
        || matches!(provider, "." | "..")
    {
        return Err("invalid queue address".into());
    }
    let dir = root.join(provider);
    // An empty token hash keeps its file directly under the provider directory.
    let name = format!("{channel}.json");
    let mut paths = vec![(dir.join(&name), format!("{provider}/"))];
    let tokens = match std::fs::read_dir(&dir) {
        Ok(tokens) => tokens,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(paths),
        Err(error) => return Err(format!("read {}: {error}", dir.display())),
    };
    for token in tokens {
        let token = token.map_err(|error| error.to_string())?;
        if token
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            let token_hash = token.file_name();
            let token_hash = token_hash.to_str().ok_or("invalid queue token path")?;
            paths.push((token.path().join(&name), format!("{provider}/{token_hash}")));
        }
    }
    Ok(paths)
}

pub(super) fn waiting_on_disk(
    path: &std::path::Path,
    namespace: &str,
    origin: &str,
) -> Result<Option<Waiting>, String> {
    match file::confirmed_snapshot(path, namespace)? {
        Some(SnapshotRead::ReadOnlyV2(snapshot)) => Ok(waiting_in(&snapshot, origin)),
        _ => Ok(None),
    }
}

pub(super) fn waiting_in(snapshot: &SnapshotV2, origin: &str) -> Option<Waiting> {
    if let Some(owed) = snapshot
        .owed_drop_receipts
        .iter()
        .find(|owed| owed.origins.iter().any(|name| name == origin))
    {
        return Some(Waiting::Owed(owed.clone()));
    }
    snapshot
        .admission_binds
        .iter()
        .any(|bind| {
            let live = match bind.at {
                BindAt::Queued { index, .. } => index < snapshot.items.len(),
                BindAt::Settled { .. } => false,
                BindAt::Opaque | BindAt::Attempt { .. } => true,
            };
            live && origin_of(bind).as_deref() == Some(origin)
        })
        .then_some(Waiting::Accepted)
}
