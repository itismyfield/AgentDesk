use super::super::compat::read;
use super::super::v2_types::{
    AdmissionBind, AttemptIdentity, BindAt, InputAttempt, OwedDrop, SnapshotV2,
};
use super::Owner;
use crate::db::turns::TerminalOutcome;
use crate::domain::agent_handoff::{InterruptPolicy, ROUTINE_SOURCE, is_ops_origin};
use crate::services::agents::origin_metadata::metadata_receipt_origins;

pub(super) fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

fn origins_of(bind: &AdmissionBind) -> impl Iterator<Item = String> {
    let metadata = bind
        .execution()
        .and_then(|execution| execution.get("metadata"));
    metadata_receipt_origins(metadata)
}

fn ops_only<'a>(mut binds: impl Iterator<Item = &'a AdmissionBind>) -> bool {
    let Some(bind) = binds.next() else {
        return false;
    };
    binds.next().is_none()
        && bind
            .execution()
            .is_some_and(|ctx| ctx["origin"] == "headless" && ctx["source"] == ROUTINE_SOURCE)
        && origins_of(bind).any(|id| is_ops_origin(&id))
}

impl SnapshotV2 {
    pub(super) fn ops_queued(&self, index: usize) -> bool {
        ops_only(self.queued_binds(index))
    }

    pub(super) fn ops_attempt(&self, input: &InputAttempt) -> bool {
        input.members().count() == 1
            && input.attempt.as_ref().is_some_and(|attempt| {
                ops_only(
                    self.admission_binds
                        .iter()
                        .filter(|bind| bind.for_attempt(attempt)),
                )
            })
    }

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
        let origins = self.attempt_origins(attempt);
        let message_id = input.original.message_id;
        self.owe(message_id, origins, outcome, at_ms, retained_reason);
    }

    pub(super) fn attempt_origins(&self, attempt: &AttemptIdentity) -> Vec<String> {
        self.admission_binds
            .iter()
            .filter(|bind| bind.for_attempt(attempt))
            .flat_map(origins_of)
            .collect()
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

    pub fn waits_for_turn(&self, index: usize) -> bool {
        self.snapshot.queued_binds(index).any(|bind| {
            InterruptPolicy::waits_for_turn(bind.execution().and_then(|kept| kept.get("metadata")))
        })
    }

    pub fn owed_drops(&self) -> Vec<OwedDrop> {
        self.snapshot.owed_drop_receipts.clone()
    }

    pub fn ack_owed_drops(&mut self, done: &[OwedDrop]) -> Result<(), String> {
        let mut next = self.snapshot.clone();
        next.owed_drop_receipts.retain(|owed| !done.contains(owed));
        if next.owed_drop_receipts.len() == self.snapshot.owed_drop_receipts.len() {
            return Ok(());
        }
        self.commit(next)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Waiting {
    Accepted,
    Running { message_id: u64 },
    Owed(OwedDrop),
}

pub fn waiting_origin(
    provider: &str,
    channel: u64,
    origin: &str,
) -> Result<Option<Waiting>, String> {
    for path in kept_files(provider, channel)? {
        let Some(snapshot) = read(&path)? else {
            continue;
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
    let root = crate::services::runtime_store::discord_pending_queue_root();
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

impl crate::services::turn_orchestrator::ChannelMailboxHandle {
    pub async fn origin_waits_behind(&self, origin: String) -> Result<bool, String> {
        self.own_turn(move |state| {
            let Some(owner) = &state.queued_head.v2 else {
                return Ok(false);
            };
            let queue = &owner.snapshot;
            let Some((index, item)) = queue.items.iter().enumerate().find(|(i, _)| {
                queue
                    .queued_binds(*i)
                    .flat_map(origins_of)
                    .any(|id| id == origin)
            }) else {
                return Ok(false);
            };
            if let Some(head) = &queue.head_injection {
                return Ok(!head
                    .members()
                    .any(|member| member.message_id == item.message_id));
            }
            Ok(index > 0
                || state.cancel_token.is_some()
                    && state.active_user_message_id.map(|id| id.get()) != Some(item.message_id))
        })
        .await
    }
}

pub fn live_origins(provider: &str, channel: u64) -> Result<Vec<(u64, String, bool)>, String> {
    let mut found = Vec::new();
    for path in kept_files(provider, channel)? {
        match read(&path)? {
            Some(snapshot) => {
                for (at, item) in snapshot.items.iter().enumerate() {
                    let origins = snapshot.queued_binds(at).flat_map(origins_of);
                    found.extend(origins.map(|origin| (item.message_id, origin, false)));
                }
                for bind in &snapshot.admission_binds {
                    let BindAt::Attempt { attempt, .. } = &bind.at else {
                        continue;
                    };
                    let head = (snapshot.head_injection.iter())
                        .find(|head| head.attempt.as_ref() == Some(attempt))
                        .map(|head| head.original.message_id);
                    let sent = snapshot.sent_message(attempt);
                    if let Some(message) = head.or(sent) {
                        found.extend(
                            origins_of(bind).map(|origin| (message, origin, sent.is_some())),
                        );
                    }
                }
            }
            None => {}
        }
    }
    Ok(found)
}
