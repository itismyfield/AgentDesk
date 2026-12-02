use super::*;
use crate::services::discord::runtime_store;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    None,
    Before,
    #[cfg(any(test, feature = "test-support"))]
    AfterRename,
    Third,
    Read,
    Sync,
    BeforeProjection,
}

impl Owner {
    pub(super) fn prepare(&self, mut next: SnapshotV2) -> Result<(String, SnapshotV2), String> {
        next.prune_retry_wait();
        next.mark_unkeyed_departures(&self.snapshot);
        // An uncapped hold leaves in the commit that takes its original out of the queue.
        if !next.readiness_holds.is_empty() && self.snapshot.uncapped() {
            next.prune_readiness_holds();
        }
        next.prune_hold_notices();
        let bytes = if next.clear_postprocess.is_some() {
            let mut wire = next.clone();
            let namespace = next
                .namespace
                .as_deref()
                .ok_or("clear requires queue namespace")?;
            // Legacy V2 readers can inspect the file, while their adoption rejects this namespace.
            wire.namespace = Some(format!("{CLEAR_PENDING_NAMESPACE}{namespace}"));
            serde_json::to_string_pretty(&wire)
        } else {
            serde_json::to_string_pretty(&next)
        }
        .map_err(|error| error.to_string())?;
        Ok((bytes, next))
    }

    pub(super) fn commit(&mut self, next: SnapshotV2) -> Result<(), String> {
        let prepared = self.prepare(next)?;
        self.commit_prepared(prepared)
    }

    pub(super) fn commit_prepared(&mut self, prepared: (String, SnapshotV2)) -> Result<(), String> {
        let path = self.path.clone();
        let file = file::lock(&path, true)?;
        self.commit_under_lock(&file, prepared)
    }

    pub(super) fn commit_under_lock(
        &mut self,
        file: &file::QueueFile<'_>,
        prepared: (String, SnapshotV2),
    ) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("commit unknown: recovery required".into());
        }
        let (candidate, next) = prepared;
        let actual = file.read()?;
        if self.last_success_sequence == 0 {
            self.observe_snapshot(actual.bytes(), &candidate, false);
        }
        if !self.matches_base(&actual) {
            self.observe_snapshot(actual.bytes(), &candidate, true);
            return Err("snapshot changed outside owner".into());
        }
        if Some(candidate.as_str()) == self.bytes.as_deref() {
            self.snapshot = next;
            self.last_success_sequence = self.last_success_sequence.saturating_add(1);
            return Ok(());
        }
        let context = runtime_store::AtomicWriteContext::new("queued_input_v2");
        let result = if self.fault == Fault::Before {
            Err("before publish".into())
        } else {
            runtime_store::durable_publish::critical_publish_status(
                file.path(),
                &candidate,
                context,
            )
        };
        match result {
            Err(error) => Err(error),
            Ok(status) => {
                self.pending = Some((candidate, next));
                file::confirm_flush(status)?;
                if self.fault == Fault::Third {
                    std::fs::write(file.path(), b"third state")
                        .map_err(|error| error.to_string())?;
                }
                if self.fault != Fault::None {
                    return self.recover_under_lock(file);
                }
                let published = file.read()?;
                self.accept_candidate(&published)
            }
        }
    }

    pub fn recover(&mut self) -> Result<(), String> {
        if self.pending.is_none() {
            return Ok(());
        }
        let path = self.path.clone();
        self.recover_under_lock(&file::lock(&path, true)?)
    }

    fn recover_under_lock(&mut self, file: &file::QueueFile<'_>) -> Result<(), String> {
        let Some((candidate, _)) = self.pending.as_ref() else {
            return Ok(());
        };
        if self.fault == Fault::Read {
            return Err("commit read unavailable".into());
        }
        let actual = file.read()?;
        if actual.bytes() == Some(candidate.as_str()) {
            if self.fault == Fault::Sync {
                return Err("candidate sync unavailable".into());
            }
            file.confirm(&actual)?;
            self.accept_candidate(&actual)?;
            self.project_slots();
            Ok(())
        } else if actual.bytes() == self.bytes.as_deref() {
            file.confirm(&actual)?;
            self.file_identity = actual.identity();
            self.pending = None;
            Err("old snapshot confirmed; transition not committed".into())
        } else {
            Err("commit unknown: preserve original and candidate; inspect storage manually".into())
        }
    }

    fn accept_candidate(&mut self, published: &file::Observation) -> Result<(), String> {
        let Some((candidate, _)) = self.pending.as_ref() else {
            return Err("candidate disappeared".into());
        };
        if published.bytes() != Some(candidate.as_str()) {
            return Err("commit unknown: published snapshot changed".into());
        }
        let (bytes, snapshot) = self.pending.take().ok_or("candidate disappeared")?;
        self.file_identity = published.identity();
        self.bytes = Some(bytes);
        self.snapshot = snapshot;
        self.last_success_sequence = self.last_success_sequence.saturating_add(1);
        Ok(())
    }

    fn matches_base(&self, actual: &file::Observation) -> bool {
        actual.identity() == self.file_identity && actual.bytes() == self.bytes.as_deref()
    }

    pub(super) fn require_current_under_lock(
        &self,
        file: &file::QueueFile<'_>,
    ) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("queue snapshot durability unconfirmed".into());
        }
        if !self.matches_base(&file.read()?) {
            return Err("snapshot changed outside owner".into());
        }
        Ok(())
    }

    pub(super) fn confirmed_view(&self) -> Result<&SnapshotV2, String> {
        let file = file::lock(&self.path, false)?;
        self.require_current_under_lock(&file)?;
        Ok(&self.snapshot)
    }

    /// A confirmed reader can use this owner's state if the same durable snapshot still holds.
    pub fn require_confirmed_snapshot(&self) -> Result<(), String> {
        self.confirmed_view().map(drop)
    }

    /// Correlates adoptions and conflicts without exposing queue contents or namespace/path text.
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

fn fingerprint(bytes: Option<&[u8]>) -> String {
    use sha2::{Digest, Sha256};
    bytes.map_or_else(
        || "absent".into(),
        |bytes| hex::encode(Sha256::digest(bytes)),
    )
}
