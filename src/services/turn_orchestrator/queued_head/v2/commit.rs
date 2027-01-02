use super::*;
use crate::services::runtime_store;
use std::collections::HashSet;

const ADMISSION_RECEIPT_CAP: usize = 256;

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    Before,
    AfterRename,
    Third,
    Read,
    Sync,
    BeforeProjection,
}

impl Owner {
    pub(super) fn confirms_unpublished(&self) -> bool {
        self.pending.is_none()
            && super::super::super::pending_queue_persistence::refuse_dispatch_marker(&self.path)
                .is_ok()
            && Self::read_bytes(&self.path).is_ok_and(|actual| actual == self.bytes)
    }

    pub(super) fn commit(&mut self, mut next: SnapshotV2) -> Result<(), String> {
        super::super::super::pending_queue_persistence::refuse_dispatch_marker(&self.path)?;
        next.prune_retry_wait();
        next.forget_departed_unkeyed_attempts();
        next.prune_hold_notices();
        if self.pending.is_some() {
            return Err("commit unknown: recovery required".into());
        }
        for bind in &mut next.admission_binds {
            if matches!(bind.at, BindAt::Settled { .. })
                && let Some(context) = &mut bind.context
                && let Some(original) = &context.original
                && let Some(generation) = original["queued_generation"].as_u64()
                && bind
                    .receipt
                    .rsplit_once(':')
                    .is_some_and(|(_, hash)| hash == source_admission::digest(original))
            {
                context.settled_generation = Some(generation);
                context.original = None;
            }
        }
        next.cap_admission_receipts();
        let candidate = serde_json::to_string_pretty(&next).map_err(|e| e.to_string())?;
        let actual = Self::read_bytes(&self.path)?;
        if self.last_success_sequence == 0 {
            self.observe_snapshot(actual.as_deref(), &candidate, false);
        }
        if actual != self.bytes {
            self.observe_snapshot(actual.as_deref(), &candidate, true);
            self.alarm_unproved_snapshot("snapshot changed outside owner");
            return Err("snapshot changed outside owner".into());
        }
        if Some(&candidate) == self.bytes.as_ref() {
            self.snapshot = next;
            self.last_success_sequence = self.last_success_sequence.saturating_add(1);
            self.warm |= std::mem::take(&mut self.warming);
            return Ok(());
        }
        let mut sync_unconfirmed = false;
        let result = self.publish(&candidate, &mut sync_unconfirmed);
        if result.is_err() {
            #[cfg(any(test, feature = "test-support"))]
            if self.fault == Fault::Third {
                std::fs::write(&self.path, b"third state").map_err(|e| e.to_string())?;
            }
            self.pending = Some((candidate, next));
            if sync_unconfirmed {
                return Err("directory sync unconfirmed; recover before proceeding".into());
            }
            return self.recover();
        }
        self.accept_published(candidate, next);
        Ok(())
    }

    fn accept_published(&mut self, bytes: String, snapshot: SnapshotV2) {
        if snapshot.items.is_empty()
            && snapshot.head_injection.is_none()
            && let Some(channel) = self.snapshot.items.first().and_then(|item| item.channel_id)
        {
            adk_runtime::services::observability::ops_alerts::released_input(channel, true);
        }
        self.bytes = Some(bytes);
        self.snapshot = snapshot;
        self.drive_changes.send_replace(());
        self.last_success_sequence = self.last_success_sequence.saturating_add(1);
        self.warm |= std::mem::take(&mut self.warming);
    }

    fn publish(&self, candidate: &str, sync_unconfirmed: &mut bool) -> Result<(), String> {
        #[cfg(any(test, feature = "test-support"))]
        if self.fault == Fault::Before {
            return Err("before publish".into());
        }
        #[cfg(windows)]
        let status = runtime_store::durable_publish::publish_queue(&self.path, candidate)?;
        #[cfg(unix)]
        let status = runtime_store::durable_publish::critical_publish_status(
            &self.path,
            candidate,
            runtime_store::AtomicWriteContext::new("queued_input_v2"),
        )?;
        if matches!(
            status,
            runtime_store::durable_publish::FlushStatus::SyncFailed { .. }
        ) {
            *sync_unconfirmed = true;
            return Err("directory sync unconfirmed".into());
        }
        #[cfg(any(test, feature = "test-support"))]
        if self.fault != Fault::None {
            return Err("after publish".into());
        }
        Ok(())
    }

    pub fn recover(&mut self) -> Result<(), String> {
        super::super::super::pending_queue_persistence::refuse_dispatch_marker(&self.path)?;
        let Some((candidate, _)) = self.pending.as_ref() else {
            return Ok(());
        };
        #[cfg(any(test, feature = "test-support"))]
        if self.fault == Fault::Read {
            return Err("commit read unavailable".into());
        }
        let actual = Self::read_bytes(&self.path)?;
        if actual.as_ref() == Some(candidate) {
            #[cfg(any(test, feature = "test-support"))]
            if self.fault == Fault::Sync {
                return Err("candidate sync unavailable".into());
            }
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.path)
                .and_then(|file| file.sync_all())
                .map_err(|e| e.to_string())?;
            let status = runtime_store::durable_publish::retry_published_status(
                &self.path,
                runtime_store::AtomicWriteContext::new("queued_input_v2"),
            );
            if matches!(
                status,
                runtime_store::durable_publish::FlushStatus::SyncFailed { .. }
            ) {
                return Err("candidate directory sync unavailable".into());
            }
            let (bytes, snapshot) = self.pending.take().ok_or("candidate disappeared")?;
            self.accept_published(bytes, snapshot);
            self.project_slots();
            Ok(())
        } else if actual == self.bytes {
            self.pending = None;
            self.warming = false;
            Err("old snapshot confirmed; transition not committed".into())
        } else {
            self.alarm_unproved_snapshot("neither original nor candidate");
            Err("commit unknown: preserve original and candidate; inspect storage manually".into())
        }
    }

    fn alarm_unproved_snapshot(&self, reason: &'static str) {
        use adk_failure_policy::{Failure, resolve};
        resolve(Failure::IntegrityUnproved, |alarm| {
            tracing::error!(
                owner_incarnation = %self.incarnation,
                path_sha256 = %fingerprint(Some(self.path.as_os_str().as_encoded_bytes())),
                reason,
                ?alarm,
                "queued input custody preserved without commit authority"
            );
        });
    }

    fn observe_snapshot(&self, actual: Option<&str>, candidate: &str, mismatch: bool) {
        let expected = self.bytes.as_deref();
        let observation = if mismatch { "cas_mismatch" } else { "adopt" };
        macro_rules! record {
            ($level:path) => {
                tracing::event!(
                    $level,
                    observation,
                    namespace_sha256 = %fingerprint(self.snapshot.namespace.as_deref().map(str::as_bytes)),
                    path_sha256 = %fingerprint(Some(self.path.as_os_str().as_encoded_bytes())),
                    owner_pid = std::process::id(),
                    owner_incarnation = %self.incarnation,
                    last_success_sequence = self.last_success_sequence,
                    last_admission_sequence = self.snapshot.admission_sequence,
                    expected_sha256 = %fingerprint(expected.map(str::as_bytes)),
                    expected_bytes = expected.map_or(0, str::len),
                    expected_present = expected.is_some(),
                    actual_sha256 = %fingerprint(actual.map(str::as_bytes)),
                    actual_bytes = actual.map_or(0, str::len),
                    actual_present = actual.is_some(),
                    candidate_sha256 = %fingerprint(Some(candidate.as_bytes())),
                    candidate_bytes = candidate.len(),
                    "queued input owner snapshot observation"
                );
            };
        }
        if mismatch {
            record!(tracing::Level::WARN);
        } else {
            record!(tracing::Level::INFO);
        }
    }
}

impl SnapshotV2 {
    fn cap_admission_receipts(&mut self) {
        let mut overflow = self
            .admission_receipts
            .len()
            .saturating_sub(ADMISSION_RECEIPT_CAP);
        if overflow == 0 && self.unbound_admission_members.is_empty() {
            return;
        }
        let retained = self
            .retained_inputs
            .iter()
            .filter(|entry| entry.owed_to_owner());
        let owned = self
            .items
            .iter()
            .chain(retained.clone().flat_map(|entry| entry.input.members()));
        let digests: HashSet<_> = owned.map(source_admission::original_digest).collect();
        self.unbound_admission_members
            .retain(|_, member| digests.contains(member));
        let attempts: HashSet<_> = self
            .head_injection
            .iter()
            .chain(retained.map(|entry| &entry.input))
            .filter_map(|input| input.attempt.as_ref().map(|attempt| &attempt.nonce))
            .collect();
        let binds = || {
            self.items
                .iter()
                .flat_map(|item| &item.entry.binds)
                .chain(&self.admission_binds)
        };
        let bound: HashSet<_> = binds()
            .filter_map(|bind| match &bind.at {
                BindAt::Queued { .. } => Some(&bind.receipt),
                BindAt::Attempt { attempt, .. } if attempts.contains(&attempt.nonce) => {
                    Some(&bind.receipt)
                }
                _ => None,
            })
            .collect();
        let named: HashSet<_> = binds().map(|bind| &bind.receipt).collect();
        self.admission_receipts.retain(|receipt| {
            if overflow == 0
                || bound.contains(receipt)
                || self.unbound_admission_members.contains_key(receipt)
            {
                return true;
            }
            let ticket = receipt
                .strip_prefix("tk:")
                .and_then(|value| value.split_once(':'));
            let protects_custody = ticket.is_some_and(|(_, digest)| {
                digests.contains(digest)
                    || (!digests.is_empty()
                        && !named.contains(receipt)
                        && !self.routine_withdrawals.contains_key(receipt))
            });
            if protects_custody {
                return true;
            }
            overflow -= 1;
            false
        });
    }
}

fn fingerprint(bytes: Option<&[u8]>) -> String {
    use sha2::{Digest, Sha256};
    bytes.map_or_else(
        || "absent".into(),
        |bytes| hex::encode(Sha256::digest(bytes)),
    )
}

impl Owner {
    pub(in super::super) fn read_bytes(path: &std::path::Path) -> Result<Option<String>, String> {
        match runtime_store::durable_publish::read_queue(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
}
